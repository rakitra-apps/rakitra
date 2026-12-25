//! Reads an app's log from the file the `OpenRC` supervisor writes (ADR 0040).
//!
//! `supervise-daemon` appends the app's stdout and stderr to
//! `<log_dir>/<app>.log`, which only root can read. The helper reads it for
//! `rakitrad`, and rotates it: at [`MAX_LOG_FILE`] the file is copied to
//! `<app>.log.1` and truncated, and a counter in `<app>.gen` goes up. A
//! cursor is `g=<generation>;o=<offset>`: the offset just after the last
//! line given, in the file of that generation. A cursor one generation old
//! continues in `<app>.log.1`, then in the file; an older one starts at the
//! oldest line kept.
//!
//! The file has no timestamps and no priorities, so an entry's time is the
//! file's last write, and its priority is none. An unfinished last line is
//! not given until its newline comes.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use rakitra_core::{AppName, AppPort, LogCursor, LogLines};
use rakitra_ipc::helper::{
    HelperResponse, LogEntry, MAX_LOG_ENTRIES_LEN, MAX_LOG_MESSAGE_LEN, unit_prefix,
};

use crate::system::Failure;

/// The size at which the log is rotated.
pub(crate) const MAX_LOG_FILE: u64 = 8 * 1024 * 1024;

/// How much of the end of the file a read without a cursor looks at.
fn tail_window() -> u64 {
    wide(MAX_LOG_ENTRIES_LEN).saturating_mul(2)
}

/// `bytes` as a file offset, saturating where `usize` is wider.
fn wide(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// The longest line held: a longer one is cut, the rest of it skipped.
const MAX_LINE: usize = 64 * 1024;

/// Rotation and reading never run together.
static FILES: Mutex<()> = Mutex::new(());

/// Where in the log: the generation of the file and an offset in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Position {
    generation: u64,
    offset: u64,
}

impl Position {
    /// `None` for a cursor that is not of this form.
    fn parse(cursor: &LogCursor) -> Option<Self> {
        let (generation, offset) = cursor.as_str().strip_prefix("g=")?.split_once(";o=")?;
        Some(Self {
            generation: generation.parse().ok()?,
            offset: offset.parse().ok()?,
        })
    }

    fn cursor(self) -> Option<LogCursor> {
        format!("g={};o={}", self.generation, self.offset)
            .parse()
            .ok()
    }
}

/// The places of one app's log.
struct Files {
    log: PathBuf,
    old: PathBuf,
    generation: PathBuf,
}

impl Files {
    fn new(dir: &Path, app: &AppName) -> Self {
        Self {
            log: dir.join(format!("{app}.log")),
            old: dir.join(format!("{app}.log.1")),
            generation: dir.join(format!("{app}.gen")),
        }
    }

    /// The generation of the file now. 0 when there was no rotation yet.
    fn generation(&self) -> u64 {
        std::fs::read_to_string(&self.generation)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    /// Everything of the app's log, for when the app goes.
    pub(crate) fn remove_all(dir: &Path, app: &AppName) -> Result<(), Failure> {
        let files = Self::new(dir, app);
        let _lock = lock();
        for path in [&files.log, &files.old, &files.generation] {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(Failure::io("removing", path, &error)),
            }
        }
        Ok(())
    }
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    // Nothing under the lock can leave the files half-changed in a way the
    // next holder cannot read, so a poisoned lock is still a lock.
    FILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Removes the log files of `app`.
pub(crate) fn remove_logs(dir: &Path, app: &AppName) -> Result<(), Failure> {
    Files::remove_all(dir, app)
}

/// Rotates the log of `app` if it is past [`MAX_LOG_FILE`].
///
/// The file is copied, then truncated: `supervise-daemon` keeps it open and
/// goes on writing at its end. What it writes between the copy and the
/// truncation is lost, which a log of an app that wrote 8 MiB can bear.
pub(crate) fn rotate(dir: &Path, app: &AppName) -> Result<(), Failure> {
    let files = Files::new(dir, app);
    let _lock = lock();
    let len = match std::fs::metadata(&files.log) {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Failure::io("reading", &files.log, &error)),
    };
    if len < MAX_LOG_FILE {
        return Ok(());
    }
    let part = dir.join(format!("{app}.log.1.part"));
    std::fs::copy(&files.log, &part).map_err(Failure::io_with("copying", &files.log))?;
    std::fs::rename(&part, &files.old).map_err(Failure::io_with("renaming", &part))?;
    let next = files.generation().saturating_add(1);
    let gen_part = dir.join(format!("{app}.gen.part"));
    std::fs::write(&gen_part, next.to_string()).map_err(Failure::io_with("writing", &gen_part))?;
    std::fs::rename(&gen_part, &files.generation)
        .map_err(Failure::io_with("renaming", &gen_part))?;
    // After the counter: a cursor of the old generation is never read
    // against the file already emptied.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&files.log)
        .and_then(|file| file.set_len(0))
        .map_err(Failure::io_with("truncating", &files.log))
}

/// [`rotate`]s the log of every app in `dir`, so that a log nobody reads
/// does not fill the disk. One that cannot be rotated does not keep the
/// others from it; the first failure is what is returned.
pub(crate) fn rotate_all(dir: &Path) -> Result<(), Failure> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Failure::io("listing", dir, &error)),
    };
    let mut outcome = Ok(());
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", dir))?;
        let name = entry.file_name();
        let Some(app) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".log"))
            .and_then(|name| name.parse::<AppName>().ok())
        else {
            continue;
        };
        outcome = outcome.and(rotate(dir, &app));
    }
    outcome
}

/// Answers a read of the log of `app` from its files in `init_d` and
/// `dir`. The port of an entry is that of the app's newest instance script.
pub(crate) fn read(
    dir: &Path,
    init_d: &Path,
    app: &AppName,
    after: Option<&LogCursor>,
    max: LogLines,
) -> Result<HelperResponse, Failure> {
    rotate(dir, app)?;
    let files = Files::new(dir, app);
    let _lock = lock();
    let Some(port) = newest_port(init_d, app)? else {
        return Ok(empty(after));
    };
    // A cursor that is not ours (from the journal, say) starts the read over.
    let after = after.and_then(Position::parse);
    let generation = files.generation();
    let time = modified(&files.log)
        .or_else(|| modified(&files.old))
        .unwrap_or(0);
    let max = usize::from(max.get());
    let mut taken = Taken::new(max);
    let cursor = match after {
        Some(position) => forward(&files, generation, position, &mut taken)?,
        None => tail(&files, generation, &mut taken)?,
    };
    let entries = taken
        .lines
        .into_iter()
        .map(|message| LogEntry {
            time,
            port,
            priority: None,
            message,
        })
        .collect();
    Ok(HelperResponse::Logs {
        entries,
        cursor: cursor.and_then(Position::cursor),
    })
}

fn empty(after: Option<&LogCursor>) -> HelperResponse {
    HelperResponse::Logs {
        entries: Vec::new(),
        cursor: after.cloned(),
    }
}

/// Lines being collected, within the count and the size of one answer.
struct Taken {
    max: usize,
    /// The lines' length in JSON, with a comma after each, approximated by
    /// the message plus the fixed part of an entry.
    len: usize,
    lines: Vec<String>,
}

/// What an entry takes in JSON besides its message, rounded up.
const ENTRY_OVERHEAD: usize = 96;

impl Taken {
    const fn new(max: usize) -> Self {
        Self {
            max,
            len: 0,
            lines: Vec::new(),
        }
    }

    /// Whether `message` fits; takes it if so.
    fn push(&mut self, message: String) -> bool {
        // A message of control characters or quotes grows when escaped.
        let size = message
            .len()
            .saturating_mul(2)
            .saturating_add(ENTRY_OVERHEAD);
        if self.lines.len() >= self.max || self.len.saturating_add(size) > MAX_LOG_ENTRIES_LEN {
            return false;
        }
        self.len = self.len.saturating_add(size);
        self.lines.push(message);
        true
    }
}

/// The lines after `from`, and the position after the last one taken.
fn forward(
    files: &Files,
    generation: u64,
    from: Position,
    taken: &mut Taken,
) -> Result<Option<Position>, Failure> {
    let mut cursor = Some(from);
    let mut segments: Vec<(&Path, u64, u64)> = Vec::new();
    match from.generation.cmp(&generation) {
        std::cmp::Ordering::Equal => segments.push((&files.log, generation, from.offset)),
        std::cmp::Ordering::Less if from.generation.saturating_add(1) == generation => {
            segments.push((&files.old, from.generation, from.offset));
            segments.push((&files.log, generation, 0));
        }
        std::cmp::Ordering::Less => {
            segments.push((&files.old, generation.saturating_sub(1), 0));
            segments.push((&files.log, generation, 0));
        }
        // From the future: the counter was lost. Start over.
        std::cmp::Ordering::Greater => segments.push((&files.log, generation, 0)),
    }
    for (path, segment_generation, offset) in segments {
        let Some(mut file) = open(path)? else {
            continue;
        };
        let len = file
            .metadata()
            .map_err(Failure::io_with("reading", path))?
            .len();
        // A file shorter than the cursor was emptied behind our back.
        let offset = if offset > len { 0 } else { offset };
        file.seek(SeekFrom::Start(offset))
            .map_err(Failure::io_with("seeking in", path))?;
        let mut reader = BufReader::with_capacity(16 * 1024, file);
        let mut at = offset;
        while let Some((line, used)) = next_line(&mut reader, path)? {
            if !taken.push(line) {
                return Ok(cursor);
            }
            at = at.saturating_add(used);
            cursor = Some(Position {
                generation: segment_generation,
                offset: at,
            });
        }
        // The old file ended: the next segment goes on from its start.
        cursor = Some(Position {
            generation: segment_generation,
            offset: at,
        });
    }
    Ok(cursor)
}

/// The last lines of the log, and the position after the last.
fn tail(files: &Files, generation: u64, taken: &mut Taken) -> Result<Option<Position>, Failure> {
    let mut lines = tail_of(&files.log)?;
    let end = lines.1;
    if lines.0.len() < taken.max {
        let mut all = tail_of(&files.old)?.0;
        all.append(&mut lines.0);
        lines.0 = all;
    }
    // The newest that fit, kept in order.
    let mut kept: Vec<String> = Vec::new();
    let mut probe = Taken::new(taken.max);
    for line in lines.0.into_iter().rev() {
        if !probe.push(line.clone()) {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    for line in kept {
        taken.push(line);
    }
    Ok(Some(Position {
        generation,
        offset: end,
    }))
}

/// The complete lines in the last [`tail_window`] bytes of `path`, and the
/// offset after the last of them.
fn tail_of(path: &Path) -> Result<(Vec<String>, u64), Failure> {
    let Some(mut file) = open(path)? else {
        return Ok((Vec::new(), 0));
    };
    let len = file
        .metadata()
        .map_err(Failure::io_with("reading", path))?
        .len();
    let start = len.saturating_sub(tail_window());
    file.seek(SeekFrom::Start(start))
        .map_err(Failure::io_with("seeking in", path))?;
    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let mut at = start;
    if start > 0 {
        // Begins in the middle of a line: skip to the next one.
        let mut skipped = Vec::new();
        loop {
            skipped.clear();
            let used = reader
                .by_ref()
                .take(wide(MAX_LINE))
                .read_until(b'\n', &mut skipped)
                .map_err(Failure::io_with("reading", path))?;
            at = at.saturating_add(wide(used));
            if used == 0 || skipped.last() == Some(&b'\n') {
                break;
            }
        }
    }
    let mut lines = Vec::new();
    while let Some((line, used)) = next_line(&mut reader, path)? {
        lines.push(line);
        at = at.saturating_add(used);
    }
    Ok((lines, at))
}

/// The next complete line and the bytes it took, with its newline; `None`
/// at the end, or at a last line that has no newline yet.
fn next_line(reader: &mut BufReader<File>, path: &Path) -> Result<Option<(String, u64)>, Failure> {
    let mut bytes = Vec::new();
    let mut used = 0u64;
    loop {
        let read = reader
            .by_ref()
            .take(wide(MAX_LINE))
            .read_until(b'\n', &mut bytes)
            .map_err(Failure::io_with("reading", path))?;
        used = used.saturating_add(wide(read));
        if bytes.last() == Some(&b'\n') {
            break;
        }
        if read == 0 {
            // The end, or an unfinished line to wait for.
            return Ok(None);
        }
        // A line past the limit: keep its start, drop the rest of it.
        if bytes.len() >= MAX_LINE {
            let mut rest = Vec::new();
            loop {
                rest.clear();
                let skipped = reader
                    .by_ref()
                    .take(wide(MAX_LINE))
                    .read_until(b'\n', &mut rest)
                    .map_err(Failure::io_with("reading", path))?;
                used = used.saturating_add(wide(skipped));
                if skipped == 0 {
                    return Ok(None);
                }
                if rest.last() == Some(&b'\n') {
                    break;
                }
            }
            bytes.push(b'\n');
            break;
        }
    }
    bytes.pop();
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    let mut message = String::from_utf8_lossy(&bytes).into_owned();
    let end = message.floor_char_boundary(MAX_LOG_MESSAGE_LEN);
    message.truncate(end);
    Ok(Some((message, used)))
}

/// The file, or `None` when it is not there.
fn open(path: &Path) -> Result<Option<File>, Failure> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Failure::io("opening", path, &error)),
    }
}

/// The last write to `path`, in microseconds since the epoch.
fn modified(path: &Path) -> Option<u64> {
    let time = std::fs::metadata(path).ok()?.modified().ok()?;
    let micros = time.duration_since(UNIX_EPOCH).ok()?.as_micros();
    u64::try_from(micros).ok()
}

/// The port of the newest script of `app`'s instances: the one that runs.
fn newest_port(init_d: &Path, app: &AppName) -> Result<Option<AppPort>, Failure> {
    let prefix = unit_prefix(app);
    let entries = match std::fs::read_dir(init_d) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Failure::io("listing", init_d, &error)),
    };
    let mut newest: Option<(std::time::SystemTime, AppPort)> = None;
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", init_d))?;
        let Some(port) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|port| port.parse::<AppPort>().ok())
        else {
            continue;
        };
        let Ok(time) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        // The newest script; of two made in the same instant, the higher port.
        newest = newest.max(Some((time, port)));
    }
    Ok(newest.map(|(_, port)| port))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
