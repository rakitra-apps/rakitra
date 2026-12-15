//! Reads an app's log from the journal (ADR 0015).
//!
//! `rakitrad` is not in the `systemd-journal` group, so it asks the helper,
//! which runs `journalctl` for the units of that one app and nothing else.
//! The answer holds only entries whose `_SYSTEMD_UNIT`, which journald sets
//! and an app cannot write, is one of the app's instance units, even if
//! `journalctl` were to read more than it was asked for.

use std::ops::ControlFlow;
use std::time::Duration;

use rakitra_core::{AppName, AppPort, LogCursor, LogLines};
use rakitra_ipc::helper::{
    HelperResponse, LogEntry, MAX_LOG_ENTRIES_LEN, MAX_LOG_MESSAGE_LEN, unit_name, unit_prefix,
};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::runner::{JOURNALCTL, Line, OutputLimits, Runner, SystemCommand};
use crate::system::{Failure, System};

/// How long `journalctl` may run.
pub(crate) const LOG_TIMEOUT: Duration = Duration::from_secs(10);

/// How much of `journalctl`'s output is read: 4 MiB in all, and lines of
/// 64 KiB, enough for the longest line journald takes from a program's
/// output (48 KiB) as plain text. Only one line is held at a time, so the
/// helper's 8 connections stay well within its 3 MB: a longer line is
/// left out, and only its cursor read.
pub(crate) const LOG_OUTPUT_LIMITS: OutputLimits = OutputLimits {
    total: 4 * 1024 * 1024,
    line: 64 * 1024,
};

/// The `journalctl` command that reads `app`'s log.
pub(crate) fn command(app: &AppName, after: Option<&LogCursor>, max: LogLines) -> SystemCommand {
    let mut args = vec![
        "--no-pager".to_owned(),
        "--quiet".to_owned(),
        "--output=json".to_owned(),
        "--output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT".to_owned(),
        format!("--unit={}*.service", unit_prefix(app)),
        format!("--lines={max}"),
    ];
    if let Some(after) = after {
        args.push(format!("--after-cursor={after}"));
    }
    SystemCommand::new(JOURNALCTL, args).with_timeout(LOG_TIMEOUT)
}

/// Answers [`rakitra_ipc::helper::HelperRequest::ReadLogs`].
pub(crate) async fn read<R: Runner>(
    system: &System<R>,
    app: &AppName,
    after: Option<&LogCursor>,
    max: LogLines,
) -> Result<HelperResponse, Failure> {
    let mut journal = Journal::new(app, after.cloned());
    system
        .runner
        .read_lines(&command(app, after, max), LOG_OUTPUT_LIMITS, |line| {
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
}

impl<'a> Journal<'a> {
    pub(crate) fn new(app: &'a AppName, after: Option<LogCursor>) -> Self {
        Self {
            app,
            entries: Vec::new(),
            len: 0,
            cursor: after,
        }
    }

    /// Takes one line. Breaks once the next entry would not fit the
    /// answer: the cursor then stays at the last entry taken, so the next
    /// read starts with the one left out.
    pub(crate) fn line(&mut self, line: Line<'_>) -> ControlFlow<()> {
        let bytes = match line {
            Line::Whole(bytes) => bytes,
            Line::TooLong { head } => {
                // Left out, but gone past, so that one entry too big to
                // read never holds the logs up.
                if let Some(cursor) = head_cursor(head) {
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

/// The cursor at the start of a line of `journalctl --output=json`, which
/// writes `__CURSOR` first: `{"__CURSOR":"<cursor>"`, with or without
/// blanks around the colon, as older versions write it. A cursor holds no
/// `"` or `\`, so it ends at the first `"`.
fn head_cursor(head: &[u8]) -> Option<LogCursor> {
    let rest = head.trim_ascii_start().strip_prefix(b"{")?;
    let rest = rest.trim_ascii_start().strip_prefix(br#""__CURSOR""#)?;
    let rest = rest.trim_ascii_start().strip_prefix(b":")?;
    let rest = rest.trim_ascii_start().strip_prefix(b"\"")?;
    let end = rest.iter().position(|byte| *byte == b'"')?;
    std::str::from_utf8(rest.get(..end)?).ok()?.parse().ok()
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
