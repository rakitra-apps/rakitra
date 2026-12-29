//! `rakitra bridge`: joins stdin and stdout to rakitrad's socket ([ADR 0016]).
//!
//! On a laptop, `rakitra --remote ssh://…` runs `ssh <host> rakitra bridge`
//! and speaks HTTP through its pipes, one request after the other. rakitrad
//! answers one request per connection ([ADR 0004]), so the bridge gives each
//! request a connection of its own:
//!
//! - It reads where each request on stdin ends ([`crate::framing`]), and
//!   only that: the bytes go on as they came. A request it cannot read ends
//!   the bridge, since the requests after it could not be told apart.
//! - For each request it connects to the socket path it is given, which
//!   `rakitra` fixes at [`rakitra_client::SOCKET_PATH`]; no argument chooses
//!   it. It has no right beyond those of the user ssh signed in, so
//!   rakitrad sees an ordinary local connection from that user.
//! - The request goes to the socket on a thread of its own, while the
//!   answer goes to stdout on the calling thread, flushed after every read,
//!   so a stream of log events is not held back.
//! - When rakitrad closes the connection, the next request is read. If
//!   rakitrad answered before it read the whole request (a refused upload),
//!   the rest of that request is read from stdin and dropped. A reset after
//!   the answer ends the connection as a plain close does; one in the
//!   middle of an answer, the same way, and the client sees the answer cut
//!   short through HTTP's own framing.
//! - rakitrad closing a connection without an answer (one past its limit)
//!   ends the bridge, so that the client sees the end at once.
//! - The end of stdin ends the bridge, between two requests or in the
//!   middle of one: the client went away, and its error, if any, is its
//!   own to tell. It sets no
//!   deadline of its own: rakitrad closes idle and long-lived connections
//!   ([ADR 0015]), and ssh ends the bridge with the session.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport
//! [ADR 0004]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0004-local-api.md
//! [ADR 0015]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0015-env-file-and-app-logs.md#api-log
//!
//! A request that asks to switch protocols (the terminal of a container) is
//! the last one: once rakitrad switched, the bytes go both ways as they
//! come until it closes.

use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, SyncSender};

use crate::framing::{self, Body, FramingError, Head};

/// The most bytes read from the socket before they are written on, and
/// from stdin at a time.
const CHUNK: usize = 16 * 1024;

/// Why the bridge stopped before stdin ended.
#[derive(Debug)]
pub(crate) enum BridgeError {
    /// The socket could not be reached.
    Connect(io::Error),
    /// Reading from rakitrad failed.
    Socket(io::Error),
    /// stdout could not be written: ssh went away.
    Output(io::Error),
    /// A request on stdin could not be read.
    Request(FramingError),
    /// rakitrad closed a connection without an answer.
    Unanswered,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect(_) => "cannot connect to rakitrad",
            Self::Socket(_) => "the connection to rakitrad failed",
            Self::Output(_) => "cannot write to stdout",
            Self::Request(_) => "cannot read a request from stdin",
            Self::Unanswered => "rakitrad closed the connection without an answer",
        })
    }
}

impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect(source) | Self::Socket(source) | Self::Output(source) => Some(source),
            Self::Request(source) => Some(source),
            Self::Unanswered => None,
        }
    }
}

/// Reads each request from `input`, sends it over a connection of its own
/// to `socket`, and copies its answer to `output`, until `input` ends.
///
/// # Errors
///
/// [`BridgeError`] when a request cannot be read, the socket cannot be
/// reached, reading it fails, rakitrad does not answer, or `output` cannot
/// be written.
pub(crate) fn bridge<R>(socket: &Path, input: R, output: &mut dyn Write) -> Result<(), BridgeError>
where
    R: Read + Send + 'static,
{
    let mut input = BufReader::with_capacity(CHUNK, input);
    loop {
        let head = match framing::read_head(&mut input) {
            Ok(Some(head)) => head,
            Ok(None) | Err(FramingError::Truncated) => return Ok(()),
            Err(error) => return Err(BridgeError::Request(error)),
        };
        let mut downstream = UnixStream::connect(socket).map_err(BridgeError::Connect)?;
        let mut upstream = downstream.try_clone().map_err(BridgeError::Connect)?;
        if asks_upgrade(&head) {
            if !switched(&head, &mut downstream, output)? {
                continue;
            }
            // Both ways as they come, until rakitrad closes. The thread may
            // be blocked on stdin then; the process ends with the bridge.
            std::thread::spawn(move || {
                // Either side gone ends the copy; the other half tells.
                let _ = io::copy(&mut input, &mut upstream);
                let _ = upstream.shutdown(Shutdown::Write);
            });
            pump(&mut downstream, output)?;
            return Ok(());
        }
        let (failure, failed) = mpsc::sync_channel(1);
        let sender = std::thread::spawn(move || {
            let sent = send(&head, &mut input, upstream, &failure);
            (input, sent)
        });
        let answered = pump(&mut downstream, output).inspect_err(|_| {
            // The sender is left running: it may be blocked on stdin, and
            // the process ends with the bridge.
            let _ = downstream.shutdown(Shutdown::Both);
        })?;
        // Without an answer, the connection ended either because the
        // request could not be read, which the sender has told, or because
        // rakitrad closed it; the sender may then be blocked on stdin.
        if !answered && failed.try_recv().is_err() {
            let _ = downstream.shutdown(Shutdown::Both);
            return Err(BridgeError::Unanswered);
        }
        // Waits for the rest of a request rakitrad did not read, or for the
        // sender that failed to end. The thread does not panic; were it to,
        // the bug shows as it is.
        let (back, sent) = sender
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        match sent {
            Ok(()) => input = back,
            Err(FramingError::Truncated) => return Ok(()),
            Err(error) => return Err(BridgeError::Request(error)),
        }
    }
}

/// Whether the request of `head` asks to switch to another protocol: it
/// has no body and an `Upgrade` field.
fn asks_upgrade(head: &Head) -> bool {
    head.body == Body::Empty
        && head.bytes.split(|&byte| byte == b'\n').skip(1).any(|line| {
            line.get(..8)
                .is_some_and(|name| name.eq_ignore_ascii_case(b"upgrade:"))
        })
}

/// Sends the request of `head` and passes on the start of its answer:
/// whether it switched protocols. When it did not, the whole answer is
/// passed on.
fn switched(
    head: &Head,
    socket: &mut UnixStream,
    output: &mut dyn Write,
) -> Result<bool, BridgeError> {
    const SWITCHED: &[u8] = b"HTTP/1.1 101";
    // A refusal to read is what an answer says.
    let _ = socket.write_all(&head.bytes);
    let mut start = Vec::with_capacity(SWITCHED.len());
    socket
        .take(u64::try_from(SWITCHED.len()).unwrap_or(u64::MAX))
        .read_to_end(&mut start)
        .map_err(BridgeError::Socket)?;
    if start.is_empty() {
        return Err(BridgeError::Unanswered);
    }
    output
        .write_all(&start)
        .and_then(|()| output.flush())
        .map_err(BridgeError::Output)?;
    if start == SWITCHED {
        return Ok(true);
    }
    pump(socket, output)?;
    Ok(false)
}

/// Writes `head` and the body after it in `input` to `socket`. Once rakitrad
/// stops reading, the rest of the body is read and dropped. A request that
/// cannot be read is told on `failure`, then ends the request side of the
/// connection: rakitrad sees the request end, answers if it will, and
/// closes. It is the error.
fn send<R: Read>(
    head: &Head,
    input: &mut BufReader<R>,
    socket: UnixStream,
    failure: &SyncSender<()>,
) -> Result<(), FramingError> {
    let mut out = Lossy {
        socket,
        gone: false,
    };
    // A failed write only drops the bytes, so `Lossy` never fails.
    let _ = out.write_all(&head.bytes);
    let copied = framing::copy_body(input, head.body, &mut out);
    if copied.is_err() {
        // Told first, so that it is known when the connection ends.
        let _ = failure.send(());
        let _ = out.socket.shutdown(Shutdown::Write);
    }
    copied
}

/// The socket as the request goes to it: once a write fails, rakitrad
/// closed, and the rest is dropped.
struct Lossy {
    socket: UnixStream,
    gone: bool,
}

impl Write for Lossy {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.gone && self.socket.write_all(bytes).is_err() {
            self.gone = true;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Copies `from` to `output` until its end, flushing after every read;
/// whether there was anything to copy.
fn pump(from: &mut dyn Read, output: &mut dyn Write) -> Result<bool, BridgeError> {
    let mut buffer = vec![0; CHUNK];
    let mut copied = false;
    loop {
        let read = match from.read(&mut buffer) {
            // Linux resets the reads once rakitrad has closed with
            // requests left unread, after its answer has been read:
            // the connection ended as with a plain close.
            Ok(0) => return Ok(copied),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => return Ok(copied),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(BridgeError::Socket(error)),
        };
        // `read` is at most the buffer's length.
        let bytes = buffer.get(..read).unwrap_or_default();
        output
            .write_all(bytes)
            .and_then(|()| output.flush())
            .map_err(BridgeError::Output)?;
        copied = true;
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
