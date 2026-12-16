//! The events of a `text/event-stream` answer, as rakitrad writes them
//! for a log stream (ADR 0015).
//!
//! - A [`Parser`] is fed the body as it comes, in pieces cut anywhere, and
//!   gives back whole events. It follows the HTML event stream format for
//!   the fields rakitrad writes: `event`, `data` and `id`; comments, which
//!   keep the stream alive, and other fields are skipped.
//! - Lines end with LF or CRLF. A bare CR, which rakitrad never writes, is
//!   refused rather than guessed at.
//! - A line longer than [`MAX_LINE`], an event whose data is larger than
//!   [`MAX_DATA`], and text that is not UTF-8 are refused, so a hostile
//!   peer cannot fill the client's memory.
//! - An `id` counts once the event it is in ends, as the format says, so
//!   a stream cut in the middle of an event goes on from before it. It is
//!   kept only when it is visible ASCII, so it can be sent back as
//!   `Last-Event-ID`; one with anything else is refused, and an empty one
//!   forgets the last.

/// The longest line a stream may hold: far above a log event, whose
/// message is at most 4 KiB before JSON escaping.
pub const MAX_LINE: usize = 64 * 1024;

/// The most data one event may gather.
pub const MAX_DATA: usize = 64 * 1024;

/// One event of a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Its type: `message` when the stream names none.
    pub name: String,
    /// Its data lines, joined with LF.
    pub data: String,
    /// The last `id` of the stream when it ended, its own or an earlier
    /// one: where to go on from once it is handled.
    pub id: Option<String>,
}

/// Why a stream cannot be read on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StreamError {
    /// A line is longer than [`MAX_LINE`].
    #[error("a line is longer than {MAX_LINE} bytes")]
    LineTooLong,
    /// An event's data is larger than [`MAX_DATA`].
    #[error("an event is larger than {MAX_DATA} bytes")]
    EventTooLarge,
    /// A line is not UTF-8.
    #[error("a line is not UTF-8")]
    NotUtf8,
    /// A line ends with a bare CR.
    #[error("a line ends with a bare CR")]
    BareCr,
    /// An `id` holds what cannot be sent back as `Last-Event-ID`.
    #[error("an event id is not visible ASCII")]
    InvalidId,
    /// The answer is not `text/event-stream`.
    #[error("the answer is not an event stream")]
    NotAStream,
}

/// Reads events from a stream fed to it in pieces.
#[derive(Debug, Default)]
pub struct Parser {
    /// The line read so far.
    line: Vec<u8>,
    /// The event read so far: its type, its data, and its `id` when it
    /// has one (empty to forget the last).
    name: Option<String>,
    data: Option<String>,
    id: Option<String>,
    /// The `id` of the last event that ended.
    last_id: Option<String>,
}

impl Parser {
    /// A parser at the start of a stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `bytes`, the next piece of the stream, and adds every event it
    /// ends to `events`.
    ///
    /// # Errors
    ///
    /// The [`StreamError`] that stops the stream. The events read before
    /// it are in `events`.
    pub fn push(&mut self, bytes: &[u8], events: &mut Vec<Event>) -> Result<(), StreamError> {
        let mut rest = bytes;
        while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
            let (piece, after) = rest.split_at(end);
            self.extend(piece)?;
            rest = after.get(1..).unwrap_or_default();
            let mut line = std::mem::take(&mut self.line);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if let Some(event) = self.line_ended(&line)? {
                events.push(event);
            }
        }
        self.extend(rest)
    }

    /// The last `id` the stream gave, for `Last-Event-ID`.
    #[must_use]
    pub fn last_id(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    /// Adds `piece`, which holds no LF, to the line read so far.
    fn extend(&mut self, piece: &[u8]) -> Result<(), StreamError> {
        // A CR is only taken as the last byte of the line so far: the LF
        // that makes it a CRLF may come in the next piece.
        if self.line.last() == Some(&b'\r') && !piece.is_empty() {
            return Err(StreamError::BareCr);
        }
        // The CR of a CRLF is part of the end, not of the line.
        let content = piece.strip_suffix(b"\r").unwrap_or(piece);
        if content.contains(&b'\r') {
            return Err(StreamError::BareCr);
        }
        if self.line.len().saturating_add(content.len()) > MAX_LINE {
            return Err(StreamError::LineTooLong);
        }
        self.line.extend_from_slice(piece);
        Ok(())
    }

    /// Takes in `line`, without its end; a blank line ends the event.
    fn line_ended(&mut self, line: &[u8]) -> Result<Option<Event>, StreamError> {
        let line = std::str::from_utf8(line).map_err(|_| StreamError::NotUtf8)?;
        if line.is_empty() {
            if let Some(id) = self.id.take() {
                self.last_id = (!id.is_empty()).then_some(id);
            }
            let name = self.name.take();
            return Ok(self.data.take().map(|data| Event {
                name: name.unwrap_or_else(|| "message".to_owned()),
                data,
                id: self.last_id.clone(),
            }));
        }
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.name = Some(value.to_owned()),
            "data" => {
                // Each line after the first starts with an LF.
                let mut data = match self.data.take() {
                    Some(mut data) => {
                        data.push('\n');
                        data
                    }
                    None => String::new(),
                };
                if data.len().saturating_add(value.len()) > MAX_DATA {
                    return Err(StreamError::EventTooLarge);
                }
                data.push_str(value);
                self.data = Some(data);
            }
            "id" => {
                if !value.bytes().all(|byte| byte.is_ascii_graphic()) {
                    return Err(StreamError::InvalidId);
                }
                self.id = Some(value.to_owned());
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
