//! What builds print, for the panel to show while they run (ADR 0055).
//!
//! Each deployment has one file, under a directory only root can open: a
//! build runs as the app's user, which must not be able to put a link where
//! the helper writes. A file holds at most about [`LOG_CAP`] bytes of a
//! build, and the last [`TAIL`] bytes of what each step printed after that,
//! since a failure is at the end. An app keeps the logs of its last
//! [`KEPT`] builds.

use std::collections::VecDeque;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rakitra_core::{AppName, DeploymentId};
use rakitra_ipc::helper::{BUILD_LOG_CHUNK, HelperResponse};
use tracing::warn;

use crate::system::{Failure, System, blocking};

/// The directory of the logs, in the build cache. No app name starts with a
/// dot, so it is never an app's build directory.
const DIR: &str = ".logs";

/// The size past which only the end of what follows is kept.
pub(crate) const LOG_CAP: u64 = 1024 * 1024;

/// How much of the end of a step's output is kept past [`LOG_CAP`].
pub(crate) const TAIL: usize = 16 * 1024;

/// How many logs an app keeps.
const KEPT: usize = 5;

/// What is written where output was left out.
const CUT: &[u8] = b"\n[rakitra: the log is too long, output was left out here]\n";

fn app_dir<R>(system: &System<R>, app: &AppName) -> PathBuf {
    system.paths.build_cache.join(DIR).join(app.as_str())
}

fn file<R>(system: &System<R>, app: &AppName, deployment: DeploymentId) -> PathBuf {
    app_dir(system, app).join(format!("{deployment}.log"))
}

/// Makes the empty log of a build and drops the app's oldest ones.
pub(crate) async fn start<R>(
    system: &System<R>,
    app: &AppName,
    deployment: DeploymentId,
) -> Result<PathBuf, Failure> {
    let root = system.paths.build_cache.clone();
    let dir = app_dir(system, app);
    let path = file(system, app, deployment);
    blocking(move || {
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&root)
            .map_err(Failure::io_with("making", &root))?;
        for dir in [root.join(DIR), dir.clone()] {
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(Failure::io("making", &dir, &error)),
            }
        }
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(Failure::io_with("making", &path))?;
        prune(&dir);
        Ok(path)
    })
    .await
}

/// Removes all but the [`KEPT`] newest logs in `dir`. A log that stays is
/// only disk, so a failure is not the build's.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // Deployment ids grow with time, so their names sort by age.
    let mut logs: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    logs.sort_unstable_by(|a, b| b.cmp(a));
    for path in logs.into_iter().skip(KEPT) {
        if let Err(error) = std::fs::remove_file(&path) {
            warn!(path = %path.display(), %error, "removing an old build log failed");
        }
    }
}

/// Adds the line `line` to the log at `path`. A log that cannot be written
/// does not fail its build.
pub(crate) async fn note(path: &Path, line: String) {
    let path = path.to_owned();
    let written = blocking(move || {
        let mut log = Writer::open(&path).map_err(Failure::io_with("opening", &path))?;
        log.append(format!("{line}\n").as_bytes());
        log.finish();
        Ok(())
    })
    .await;
    if let Err(failure) = written {
        warn!(detail = %failure.detail, "writing a build log failed");
    }
}

/// Removes every log of `app`.
pub(crate) async fn remove<R>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    let dir = app_dir(system, app);
    blocking(move || match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::io("removing the build logs", &dir, &error)),
    })
    .await
}

/// Appends output to a log, keeping it within its cap.
#[derive(Debug)]
pub(crate) struct Writer {
    file: File,
    written: u64,
    tail: VecDeque<u8>,
    left_out: bool,
}

impl Writer {
    /// Opens the log at `path`, which [`start`] made.
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        let file = OpenOptions::new().append(true).open(path)?;
        let written = file.metadata()?.len();
        Ok(Self {
            file,
            written,
            tail: VecDeque::new(),
            left_out: false,
        })
    }

    /// Takes the next piece of output. A write that fails is dropped: the
    /// program goes on whether or not its log can be kept.
    pub(crate) fn append(&mut self, bytes: &[u8]) {
        let room = usize::try_from(LOG_CAP.saturating_sub(self.written)).unwrap_or(usize::MAX);
        let (now, later) = bytes.split_at(room.min(bytes.len()));
        if self.file.write_all(now).is_ok() {
            self.written = self
                .written
                .saturating_add(u64::try_from(now.len()).unwrap_or(u64::MAX));
        }
        self.tail.extend(later);
        let extra = self.tail.len().saturating_sub(TAIL);
        if extra > 0 {
            self.tail.drain(..extra);
            self.left_out = true;
        }
    }

    /// Writes the end that was held back.
    pub(crate) fn finish(&mut self) {
        if self.tail.is_empty() {
            return;
        }
        let cut = if self.left_out { CUT } else { &[] };
        let (first, second) = self.tail.as_slices();
        for piece in [cut, first, second] {
            if self.file.write_all(piece).is_err() {
                break;
            }
        }
        self.tail.clear();
    }
}

/// How many bytes of `chunk` to answer: all of them, except the start of a
/// character that the next read has the rest of.
fn whole_characters(chunk: &[u8]) -> usize {
    if chunk.len() < BUILD_LOG_CHUNK {
        return chunk.len();
    }
    match std::str::from_utf8(chunk) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => chunk.len(),
    }
}

/// Answers [`rakitra_ipc::helper::HelperRequest::ReadBuildLog`]. A
/// deployment without a log has an empty one.
pub(crate) async fn read<R>(
    system: &System<R>,
    app: &AppName,
    deployment: DeploymentId,
    offset: u64,
) -> Result<HelperResponse, Failure> {
    let path = file(system, app, deployment);
    blocking(move || {
        let mut log = match OpenOptions::new().read(true).open(&path) {
            Ok(log) => log,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(HelperResponse::BuildLog {
                    text: String::new(),
                    next: offset,
                });
            }
            Err(error) => return Err(Failure::io("opening", &path, &error)),
        };
        log.seek(SeekFrom::Start(offset))
            .map_err(Failure::io_with("reading", &path))?;
        let mut chunk = Vec::with_capacity(BUILD_LOG_CHUNK);
        log.take(u64::try_from(BUILD_LOG_CHUNK).unwrap_or(u64::MAX))
            .read_to_end(&mut chunk)
            .map_err(Failure::io_with("reading", &path))?;
        chunk.truncate(whole_characters(&chunk));
        Ok(HelperResponse::BuildLog {
            next: offset.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX)),
            text: String::from_utf8_lossy(&chunk).into_owned(),
        })
    })
    .await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
