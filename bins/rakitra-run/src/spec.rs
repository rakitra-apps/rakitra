//! Reading the spec file safely (ADR 0039).
//!
//! `rakitra-run` runs as root and the spec says what to run, so the file is
//! trusted only when root alone can have written it.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

use rakitra_ipc::helper::UnitSpec;
use rustix::fs::{FileType, Mode, OFlags};

use crate::plan::instance_name;

/// The largest spec file accepted, in bytes. A real one is a few hundred.
pub const MAX_SPEC_LEN: u64 = 64 * 1024;

/// Why a spec file was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// The file could not be opened or read.
    #[error("reading {path}: {source}")]
    Io {
        /// The spec file.
        path: String,
        /// What failed.
        source: io::Error,
    },
    /// The file is not what only root writes.
    #[error("{path} is {what}")]
    Untrusted {
        /// The spec file.
        path: String,
        /// Why it is not trusted.
        what: &'static str,
    },
    /// The file is not a valid spec.
    #[error("{path} is not a valid spec: {source}")]
    Invalid {
        /// The spec file.
        path: String,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The file's name is not the instance the spec describes.
    #[error("{path} describes {expected}, which is not its name")]
    WrongName {
        /// The spec file.
        path: String,
        /// The name the file should have had.
        expected: String,
    },
}

/// Reads and checks the spec at `path`: a regular file reached without
/// following a symlink, owned by root, not writable by group or others,
/// at most [`MAX_SPEC_LEN`] bytes, named `<app>--<port>.json` after what it
/// holds.
///
/// # Errors
///
/// A [`SpecError`] for each way the file can be refused.
pub fn load(path: &Path) -> Result<UnitSpec, SpecError> {
    let shown = path.display().to_string();
    let io_error = |source| SpecError::Io {
        path: shown.clone(),
        source,
    };
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| io_error(errno.into()))?;
    let stat = rustix::fs::fstat(&fd).map_err(|errno| io_error(errno.into()))?;
    let untrusted = |what| SpecError::Untrusted {
        path: shown.clone(),
        what,
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(untrusted("not a regular file"));
    }
    if stat.st_uid != 0 {
        return Err(untrusted("not owned by root"));
    }
    if stat.st_mode & 0o022 != 0 {
        return Err(untrusted("writable by group or others"));
    }
    let mut text = Vec::new();
    File::from(fd)
        .take(MAX_SPEC_LEN.saturating_add(1))
        .read_to_end(&mut text)
        .map_err(io_error)?;
    if u64::try_from(text.len()).map_or(true, |len| len > MAX_SPEC_LEN) {
        return Err(untrusted("too large"));
    }
    let spec: UnitSpec = serde_json::from_slice(&text).map_err(|source| SpecError::Invalid {
        path: shown.clone(),
        source,
    })?;
    let expected = format!("{}.json", instance_name(&spec.app, spec.port.get()));
    if path.file_name().and_then(|name| name.to_str()) != Some(expected.as_str()) {
        return Err(SpecError::WrongName {
            path: shown,
            expected,
        });
    }
    Ok(spec)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    fn json() -> String {
        format!(
            r#"{{"app":"web","port":20001,"release":"{RELEASE}","program":{{"release":"bin/server"}},"args":[],"memory":null,"cpu":null}}"#
        )
    }

    fn write(dir: &Path, name: &str, text: &str, mode: u32) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    // The tests run as an ordinary user, so a file they make is never owned
    // by root: that one refusal is checked here, and the acceptance of a
    // root-owned file by the system test of 8.1d.
    #[test]
    fn a_file_not_owned_by_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "web--20001.json", &json(), 0o600);

        let error = load(&path).unwrap_err();

        if rustix::process::getuid().is_root() {
            assert!(load(&path).is_ok());
        } else {
            assert!(
                matches!(
                    error,
                    SpecError::Untrusted {
                        what: "not owned by root",
                        ..
                    }
                ),
                "{error}"
            );
        }
    }

    #[test]
    fn a_missing_file_a_symlink_and_a_directory_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = write(dir.path(), "web--20001.json", &json(), 0o600);
        let link = dir.path().join("link--20001.json");
        symlink(&real, &link).unwrap();

        assert!(matches!(
            load(&dir.path().join("none.json")),
            Err(SpecError::Io { .. })
        ));
        assert!(matches!(load(&link), Err(SpecError::Io { .. })));
        assert!(matches!(
            load(dir.path()),
            Err(SpecError::Untrusted {
                what: "not a regular file",
                ..
            })
        ));
    }

    #[test]
    fn a_file_others_can_write_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "web--20001.json", "{", 0o666);

        let error = load(&path).unwrap_err();

        assert!(matches!(error, SpecError::Untrusted { .. }), "{error}");
    }
}
