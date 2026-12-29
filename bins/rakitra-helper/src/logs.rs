//! Reads an app's log from the journal (ADR 0015).
//!
//! `rakitrad` is not in the `systemd-journal` group, so it asks the helper,
//! which runs `journalctl` for the entries of the app's user `rk-<app>`
//! and nothing else. The answer holds only entries whose `_SYSTEMD_UNIT`,
//! which journald sets and an app cannot write, is one of the app's
//! instance units: not those of a user that had the same uid before.

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rakitra_core::{AppName, AppPort, LogCursor, LogLines, MAX_LOG_CURSOR_LEN};
use rakitra_ipc::helper::{
    HelperFailure, HelperResponse, LogEntry, MAX_LOG_ENTRIES_LEN, MAX_LOG_MESSAGE_LEN, unit_name,
    unit_prefix,
};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::docker;
use crate::runner::{JOURNALCTL, Line, OutputLimits, Runner, SystemCommand};
use crate::system::{Failure, System};
use crate::unit::APP_LOG_FIELD;
use crate::users;

/// How many reads of the journal may run at once. Each holds a connection
/// slot, and about 250 KiB of the helper's memory while it runs.
pub(crate) const MAX_LOG_READS: usize = 2;

/// One of the [`MAX_LOG_READS`] places, held while a read runs.
struct LogRead<'a>(&'a AtomicUsize);

impl<'a> LogRead<'a> {
    /// Takes a place, or refuses with `in_use` while every one is held:
    /// `rakitrad` tries again at its next round.
    fn take(reads: &'a AtomicUsize) -> Result<Self, Failure> {
        reads
            .try_update(Ordering::AcqRel, Ordering::Acquire, |running| {
                (running < MAX_LOG_READS).then(|| running.saturating_add(1))
            })
            .map(|_| Self(reads))
            .map_err(|_| {
                Failure::new(
                    HelperFailure::InUse,
                    format!("{MAX_LOG_READS} reads of the journal are running"),
                )
            })
    }
}

impl Drop for LogRead<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// How long `journalctl` may run.
pub(crate) const LOG_TIMEOUT: Duration = Duration::from_secs(10);

/// How much of `journalctl`'s output is read: lines of 64 KiB, enough for
/// the longest line journald takes from a program's output (48 KiB) as
/// plain text, and 4 MiB in all, which bounds the work of one read.
///
/// Only one line is held at a time: a longer one, which only the app can
/// write, through journald's own protocol, is left out, and only its
/// cursor read as it streams past. Reading stops at the total with the
/// entries before it answered. An entry cut there before its cursor came
/// stops the app's log in front of it; only the app can write one, and
/// only its own log stops.
pub(crate) const LOG_OUTPUT_LIMITS: OutputLimits = OutputLimits {
    total: 4 * 1024 * 1024,
    line: 64 * 1024,
};

/// The `journalctl` command that reads the log of `app`, whose entries `uid`
/// writes: the app's user, or root for a Docker app.
///
/// Entries are matched by `_UID`, which journald sets, and by the field
/// the app's units add to them: not the entries of the app's builds, also
/// run as its user, nor those another app writes with that field. A
/// `--unit` pattern is not used: one that matches no unit in the journal
/// yet makes `journalctl` fail, and it also takes systemd's own messages
/// about the unit, which count against `--lines`. `--all` keeps fields over
/// 4096 bytes, which `journalctl` otherwise writes as `null`.
pub(crate) fn command(
    app: &AppName,
    uid: u32,
    after: Option<&LogCursor>,
    max: LogLines,
) -> SystemCommand {
    let mut args = vec![
        "--no-pager".to_owned(),
        "--quiet".to_owned(),
        "--all".to_owned(),
        "--output=json".to_owned(),
        "--output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT".to_owned(),
        format!("--lines={max}"),
    ];
    if let Some(after) = after {
        args.push(format!("--after-cursor={after}"));
    }
    args.push("--".to_owned());
    args.push(format!("_UID={uid}"));
    args.push(format!("{APP_LOG_FIELD}={app}"));
    SystemCommand::new(JOURNALCTL, args).with_timeout(LOG_TIMEOUT)
}

/// Answers [`rakitra_ipc::helper::HelperRequest::ReadLogs`].
pub(crate) async fn read<R: Runner>(
    system: &System<R>,
    app: &AppName,
    after: Option<&LogCursor>,
    max: LogLines,
) -> Result<HelperResponse, Failure> {
    let _read = LogRead::take(&system.log_reads)?;
    if system.init == crate::manager::Init::OpenRc {
        let (log_dir, init_d) = (system.paths.log_dir.clone(), system.paths.init_d.clone());
        let (app, after) = (app.clone(), after.cloned());
        return crate::system::blocking(move || {
            crate::filelog::read(&log_dir, &init_d, &app, after.as_ref(), max)
        })
        .await;
    }
    let mut journal = Journal::new(app, after.cloned());
    // No user, no instance yet: nothing to read.
    let Some(user) = users::find_ours(system, app).await? else {
        return Ok(journal.finish());
    };
    // Docker's client runs as root, and it is what writes the app's log.
    let uid = if docker::is_marked(system, app) {
        0
    } else {
        user.uid
    };
    system
        .runner
        .read_lines(&command(app, uid, after, max), LOG_OUTPUT_LIMITS, |line| {
            journal.line(line)
        })
        .await
        .map_err(|error| Failure::run("reading the journal", &error))?;
    Ok(journal.finish())
}

/// One line of `journalctl --output=json`. Other fields are ignored.
#[derive(Deserialize)]
struct Record {
    #[serde(rename = "__CURSOR")]
    cursor: String,
    #[serde(rename = "__REALTIME_TIMESTAMP")]
    time: String,
    #[serde(rename = "_SYSTEMD_UNIT", default)]
    unit: Option<Field>,
    #[serde(rename = "PRIORITY", default)]
    priority: Option<Field>,
    #[serde(rename = "MESSAGE", default)]
    message: Option<Field>,
}

/// A field's value: text, an array of byte values when it is not UTF-8,
/// or anything else, such as the array of values of a field written more
/// than once.
#[derive(Deserialize)]
#[serde(untagged)]
enum Field {
    Text(String),
    Bytes(Vec<u8>),
    Other(IgnoredAny),
}

/// Builds the answer from `journalctl`'s lines, as they come.
#[derive(Debug)]
pub(crate) struct Journal<'a> {
    app: &'a AppName,
    entries: Vec<LogEntry>,
    /// The entries' length in JSON, with a comma after each.
    len: usize,
    cursor: Option<LogCursor>,
    /// The cursor of the line too long that is streaming past.
    long: CursorSearch,
}

impl<'a> Journal<'a> {
    pub(crate) fn new(app: &'a AppName, after: Option<LogCursor>) -> Self {
        Self {
            app,
            entries: Vec::new(),
            len: 0,
            cursor: after,
            long: CursorSearch::default(),
        }
    }

    /// Takes one line. Breaks once the next entry would not fit the
    /// answer: the cursor then stays at the last entry taken, so the next
    /// read starts with the one left out.
    pub(crate) fn line(&mut self, line: Line<'_>) -> ControlFlow<()> {
        let bytes = match line {
            Line::Whole(bytes) => bytes,
            Line::Long(piece) => {
                self.long.feed(piece);
                return ControlFlow::Continue(());
            }
            Line::LongEnd => {
                // Left out, but gone past, so that one entry too big to
                // read never holds the logs up.
                if let CursorSearch::Found(cursor) = std::mem::take(&mut self.long) {
                    self.cursor = Some(cursor);
                }
                return ControlFlow::Continue(());
            }
        };
        // A line not of journalctl's form names no cursor to go on from.
        let Ok(record) = serde_json::from_slice::<Record>(bytes) else {
            return ControlFlow::Continue(());
        };
        let Ok(cursor) = record.cursor.parse::<LogCursor>() else {
            return ControlFlow::Continue(());
        };
        if let Some(entry) = self.entry(record) {
            let len = serde_json::to_vec(&entry)
                .map_or(usize::MAX, |json| json.len())
                .saturating_add(1);
            let total = self.len.saturating_add(len);
            if total > MAX_LOG_ENTRIES_LEN {
                return ControlFlow::Break(());
            }
            self.len = total;
            self.entries.push(entry);
        }
        self.cursor = Some(cursor);
        ControlFlow::Continue(())
    }

    /// The entry `record` gives, if it is the app's and has a message.
    fn entry(&self, record: Record) -> Option<LogEntry> {
        let Some(Field::Text(unit)) = record.unit else {
            return None;
        };
        let port: AppPort = unit
            .strip_prefix(&unit_prefix(self.app))?
            .strip_suffix(".service")?
            .parse()
            .ok()?;
        if unit != unit_name(self.app, port) {
            return None;
        }
        let message = match record.message? {
            Field::Text(text) => text,
            Field::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Field::Other(_) => return None,
        };
        let priority = match record.priority {
            Some(Field::Text(text)) => text.parse::<u8>().ok().filter(|priority| *priority <= 7),
            _ => None,
        };
        Some(LogEntry {
            time: record.time.parse().ok()?,
            port,
            priority,
            message: cut(message),
        })
    }

    pub(crate) fn finish(self) -> HelperResponse {
        HelperResponse::Logs {
            entries: self.entries,
            cursor: self.cursor,
        }
    }
}

/// What `journalctl --output=json` writes before an entry's cursor.
const CURSOR_KEY: &[u8] = br#""__CURSOR":""#;

/// Looks for the cursor in a line too long to hold, piece by piece.
/// `journalctl` writes the fields in no set order, so the cursor may come
/// anywhere, even after a long message. Inside a JSON string every `"` is
/// escaped, so [`CURSOR_KEY`] is only found where the field starts: no
/// message can fake it. A cursor holds no `"` or `\`, so it ends at the
/// next `"`.
#[derive(Debug, PartialEq, Eq)]
enum CursorSearch {
    /// Not found yet: the last bytes seen, fewer than the key's, in case
    /// the key starts there.
    Seeking(Vec<u8>),
    /// After the key: the cursor so far.
    Reading(Vec<u8>),
    Found(LogCursor),
    /// What follows the key is no cursor.
    Lost,
}

impl Default for CursorSearch {
    fn default() -> Self {
        Self::Seeking(Vec::new())
    }
}

impl CursorSearch {
    fn feed(&mut self, piece: &[u8]) {
        let mut piece = piece;
        if let Self::Seeking(tail) = self {
            let Some(rest) = after_key(tail, piece) else {
                return;
            };
            piece = rest;
            *self = Self::Reading(Vec::new());
        }
        if let Self::Reading(cursor) = self {
            let end = piece.iter().position(|byte| *byte == b'"');
            // One byte past the longest cursor is enough to know it is not.
            let room = MAX_LOG_CURSOR_LEN
                .saturating_add(1)
                .saturating_sub(cursor.len());
            let take = end.unwrap_or(piece.len()).min(room);
            cursor.extend_from_slice(piece.get(..take).unwrap_or(piece));
            if end.is_some() || cursor.len() > MAX_LOG_CURSOR_LEN {
                *self = std::str::from_utf8(cursor)
                    .ok()
                    .and_then(|cursor| cursor.parse().ok())
                    .map_or(Self::Lost, Self::Found);
            }
        }
    }
}

/// What follows [`CURSOR_KEY`] in `piece`, if the key ends there, having
/// started in `tail` or in `piece`. Otherwise `tail` becomes the last bytes
/// seen, fewer than the key's.
fn after_key<'a>(tail: &mut Vec<u8>, piece: &'a [u8]) -> Option<&'a [u8]> {
    let short = CURSOR_KEY.len().saturating_sub(1);
    // A key that starts in the tail ends in the first bytes of the piece.
    let mut joined = tail.clone();
    joined.extend_from_slice(piece.get(..short).unwrap_or(piece));
    if let Some(start) = joined
        .windows(CURSOR_KEY.len())
        .position(|bytes| bytes == CURSOR_KEY)
    {
        let end = start
            .saturating_add(CURSOR_KEY.len())
            .saturating_sub(tail.len());
        return piece.get(end..);
    }
    if let Some(start) = piece
        .windows(CURSOR_KEY.len())
        .position(|bytes| bytes == CURSOR_KEY)
    {
        return piece.get(start.saturating_add(CURSOR_KEY.len())..);
    }
    let last = piece.len().saturating_sub(short);
    tail.extend_from_slice(piece.get(last..).unwrap_or(piece));
    let drop = tail.len().saturating_sub(short);
    tail.drain(..drop);
    None
}

/// `message` cut at [`MAX_LOG_MESSAGE_LEN`] bytes, on a character boundary.
fn cut(mut message: String) -> String {
    let end = message.floor_char_boundary(MAX_LOG_MESSAGE_LEN);
    message.truncate(end);
    message
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
