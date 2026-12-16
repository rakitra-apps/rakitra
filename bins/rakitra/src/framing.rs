//! Where one HTTP/1.1 request ends, for `rakitra bridge` ([ADR 0016]).
//!
//! rakitrad answers one request per connection ([ADR 0004]), while a client
//! over ssh sends all of its requests through the one pair of pipes. The
//! bridge therefore reads each request's framing, and only that, to give
//! every request a connection of its own:
//!
//! - [`read_head`] reads the request line and the header fields, up to the
//!   empty line, as they came: at most [`MAX_HEAD`] bytes, every line ended
//!   by CRLF. Of the fields, only `Content-Length` and `Transfer-Encoding`
//!   are read, to learn how the body ends; everything else is rakitrad's to
//!   judge.
//! - [`copy_body`] passes the body on as it came: `Content-Length` bytes, or
//!   chunks up to the last one and its trailer fields.
//!
//! The rules are strict, so that the bridge never reads a request's end
//! where rakitrad would not: a `Content-Length` of digits only, at most one
//! of it; `Transfer-Encoding` only as `chunked` alone, at most once, and
//! never together with `Content-Length`; no folded lines; a field name of
//! token characters. Anything else ends the bridge with
//! [`FramingError`], since the requests after it could not be told apart.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport
//! [ADR 0004]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0004-api-http-socket.md

use std::fmt;
use std::io::{self, BufRead, Write};

/// The most bytes of a request head: rakitrad's own limit ([ADR 0004]).
///
/// [ADR 0004]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0004-api-http-socket.md
pub const MAX_HEAD: usize = 16 * 1024;

/// The most bytes of one chunk-size line, with its extensions.
pub const MAX_CHUNK_LINE: usize = 1024;

/// The most bytes of the trailer fields after the last chunk.
pub const MAX_TRAILERS: usize = 16 * 1024;

/// The most hex digits of a chunk size: a `u64`.
const MAX_SIZE_DIGITS: usize = 16;

/// The most decimal digits of a `Content-Length`, as many as `u64::MAX`
/// has; a longer one cannot fit a `u64`.
const MAX_LENGTH_DIGITS: usize = 20;

/// How the body of a request ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Body {
    /// There is none.
    Empty,
    /// After this many bytes.
    Length(u64),
    /// With the last chunk and the trailer fields after it.
    Chunked,
}

/// A request head as it came, and how its body ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The request line and the header fields, with the empty line.
    pub bytes: Vec<u8>,
    /// How the body after it ends.
    pub body: Body,
}

/// Why a request could not be read.
#[derive(Debug)]
pub enum FramingError {
    /// Reading the requests failed.
    Read(io::Error),
    /// Writing the request on failed.
    Write(io::Error),
    /// The requests ended in the middle of one.
    Truncated,
    /// A head, a chunk-size line or the trailer fields are too long.
    TooLong,
    /// The request does not follow HTTP/1.1's framing, as said in the
    /// module's documentation.
    Invalid(&'static str),
}

impl fmt::Display for FramingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(_) => f.write_str("cannot read the request"),
            Self::Write(_) => f.write_str("cannot pass the request on"),
            Self::Truncated => f.write_str("the request ended early"),
            Self::TooLong => f.write_str("a line of the request is too long"),
            Self::Invalid(what) => write!(f, "the request is malformed: {what}"),
        }
    }
}

impl std::error::Error for FramingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(source) | Self::Write(source) => Some(source),
            Self::Truncated | Self::TooLong | Self::Invalid(_) => None,
        }
    }
}

/// Reads the next request head from `input`; `None` when `input` ends
/// before one starts.
///
/// # Errors
///
/// [`FramingError`] when `input` cannot be read, ends in the middle of
/// the head, or the head is too long or malformed.
pub fn read_head(input: &mut dyn BufRead) -> Result<Option<Head>, FramingError> {
    let mut bytes = Vec::new();
    if !read_line(input, &mut bytes, MAX_HEAD)? {
        return Ok(None);
    }
    if bytes == b"\r\n" {
        return Err(FramingError::Invalid("the request line is empty"));
    }
    let mut length = None;
    let mut chunked = false;
    loop {
        let start = bytes.len();
        let room = MAX_HEAD.saturating_sub(start);
        if !read_line(input, &mut bytes, room)? {
            return Err(FramingError::Truncated);
        }
        // Each line read ends with CRLF.
        let line = bytes
            .get(start..bytes.len().saturating_sub(2))
            .unwrap_or_default();
        if line.is_empty() {
            break;
        }
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            return Err(FramingError::Invalid("a header line is folded"));
        }
        let (name, value) = field(line)?;
        if name.eq_ignore_ascii_case(b"content-length") {
            if length.replace(content_length(value)?).is_some() {
                return Err(FramingError::Invalid("Content-Length is given twice"));
            }
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if !value.eq_ignore_ascii_case(b"chunked") {
                return Err(FramingError::Invalid(
                    "Transfer-Encoding is other than chunked",
                ));
            }
            if chunked {
                return Err(FramingError::Invalid("Transfer-Encoding is given twice"));
            }
            chunked = true;
        }
    }
    let body = match (length, chunked) {
        (Some(_), true) => {
            return Err(FramingError::Invalid(
                "Content-Length and Transfer-Encoding are both given",
            ));
        }
        (Some(0) | None, false) => Body::Empty,
        (Some(length), false) => Body::Length(length),
        (None, true) => Body::Chunked,
    };
    Ok(Some(Head { bytes, body }))
}

/// Passes the body that `body` says comes next in `input` on to `output`,
/// as it came.
///
/// # Errors
///
/// [`FramingError`] when `input` cannot be read or ends early, `output`
/// cannot be written, or a chunk is malformed or too long.
pub fn copy_body(
    input: &mut dyn BufRead,
    body: Body,
    output: &mut dyn Write,
) -> Result<(), FramingError> {
    match body {
        Body::Empty => Ok(()),
        Body::Length(length) => pass(input, length, output),
        Body::Chunked => chunks(input, output),
    }
}

/// The chunks of a body, the last one, and the trailer fields after it.
fn chunks(input: &mut dyn BufRead, output: &mut dyn Write) -> Result<(), FramingError> {
    let mut line = Vec::with_capacity(MAX_CHUNK_LINE);
    loop {
        line.clear();
        if !read_line(input, &mut line, MAX_CHUNK_LINE)? {
            return Err(FramingError::Truncated);
        }
        let size = chunk_size(&line)?;
        output.write_all(&line).map_err(FramingError::Write)?;
        if size == 0 {
            return trailers(input, output);
        }
        pass(input, size, output)?;
        line.clear();
        pass(input, 2, &mut line)?;
        if line != b"\r\n" {
            return Err(FramingError::Invalid("a chunk is longer than its size"));
        }
        output.write_all(&line).map_err(FramingError::Write)?;
    }
}

/// The trailer fields after the last chunk, up to the empty line.
fn trailers(input: &mut dyn BufRead, output: &mut dyn Write) -> Result<(), FramingError> {
    let mut bytes = Vec::new();
    loop {
        let start = bytes.len();
        let room = MAX_TRAILERS.saturating_sub(start);
        if !read_line(input, &mut bytes, room)? {
            return Err(FramingError::Truncated);
        }
        let line = bytes
            .get(start..bytes.len().saturating_sub(2))
            .unwrap_or_default();
        if line.is_empty() {
            return output.write_all(&bytes).map_err(FramingError::Write);
        }
        field(line)?;
    }
}

/// The size of a chunk from its size line, ended by CRLF: hex digits,
/// then extensions after `;`, which are passed on unread.
fn chunk_size(line: &[u8]) -> Result<u64, FramingError> {
    let line = line.get(..line.len().saturating_sub(2)).unwrap_or_default();
    let digits = line
        .iter()
        .position(|byte| *byte == b';')
        .map_or(line, |end| line.get(..end).unwrap_or_default());
    if digits.is_empty()
        || digits.len() > MAX_SIZE_DIGITS
        || !digits.iter().all(u8::is_ascii_hexdigit)
    {
        return Err(FramingError::Invalid("a chunk size is not hex digits"));
    }
    // At most 16 hex digits always fit a `u64`.
    std::str::from_utf8(digits)
        .ok()
        .and_then(|text| u64::from_str_radix(text, 16).ok())
        .ok_or(FramingError::Invalid("a chunk size is not hex digits"))
}

/// The name and the value of a header line without its CRLF, the value
/// without the spaces and tabs around it.
fn field(line: &[u8]) -> Result<(&[u8], &[u8]), FramingError> {
    let colon = line
        .iter()
        .position(|byte| *byte == b':')
        .ok_or(FramingError::Invalid("a header line has no colon"))?;
    let (name, value) = line.split_at(colon);
    if name.is_empty() || !name.iter().copied().all(is_token) {
        return Err(FramingError::Invalid("a header name is not a token"));
    }
    let value = value.get(1..).unwrap_or_default();
    let blank = |byte: &u8| *byte == b' ' || *byte == b'\t';
    let start = value
        .iter()
        .position(|byte| !blank(byte))
        .unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|byte| !blank(byte))
        .map_or(start, |last| last.saturating_add(1));
    Ok((name, value.get(start..end).unwrap_or_default()))
}

/// Whether `byte` may be part of a header name (RFC 9110's `tchar`).
const fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// A `Content-Length` value: decimal digits that fit a `u64`.
fn content_length(value: &[u8]) -> Result<u64, FramingError> {
    let invalid = FramingError::Invalid("Content-Length is not a number");
    if value.is_empty() || value.len() > MAX_LENGTH_DIGITS || !value.iter().all(u8::is_ascii_digit)
    {
        return Err(invalid);
    }
    std::str::from_utf8(value)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(invalid)
}

/// Appends the next line of `input`, with its CRLF, to `bytes`, reading at
/// most `max` bytes; `false` when `input` ends before the line starts.
fn read_line(
    input: &mut dyn BufRead,
    bytes: &mut Vec<u8>,
    max: usize,
) -> Result<bool, FramingError> {
    let start = bytes.len();
    loop {
        let read = bytes.len().saturating_sub(start);
        let buffer = match input.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(FramingError::Read(error)),
        };
        if buffer.is_empty() {
            return if read == 0 {
                Ok(false)
            } else {
                Err(FramingError::Truncated)
            };
        }
        let window = buffer
            .get(..buffer.len().min(max.saturating_sub(read)))
            .unwrap_or_default();
        let (piece, ended) = match window.iter().position(|byte| *byte == b'\n') {
            Some(end) => (window.get(..=end).unwrap_or_default(), true),
            None => (window, false),
        };
        bytes.extend_from_slice(piece);
        let taken = piece.len();
        input.consume(taken);
        if ended {
            // Without its LF, the line ends with its one CR.
            let line = bytes
                .get(start..bytes.len().saturating_sub(1))
                .unwrap_or_default();
            return match line.split_last() {
                Some((b'\r', rest)) if !rest.contains(&b'\r') => Ok(true),
                _ => Err(FramingError::Invalid(
                    "a line does not end with its one CRLF",
                )),
            };
        }
        if bytes.len().saturating_sub(start) >= max {
            return Err(FramingError::TooLong);
        }
    }
}

/// Passes the next `length` bytes of `input` on to `output`.
fn pass(
    input: &mut dyn BufRead,
    mut length: u64,
    output: &mut dyn Write,
) -> Result<(), FramingError> {
    while length > 0 {
        let buffer = match input.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(FramingError::Read(error)),
        };
        if buffer.is_empty() {
            return Err(FramingError::Truncated);
        }
        let taken = usize::try_from(length).map_or(buffer.len(), |left| left.min(buffer.len()));
        output
            .write_all(buffer.get(..taken).unwrap_or_default())
            .map_err(FramingError::Write)?;
        input.consume(taken);
        length = length.saturating_sub(u64::try_from(taken).unwrap_or(u64::MAX));
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
