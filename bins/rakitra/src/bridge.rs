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
//! - The end of stdin between two requests ends the bridge, and so does
//!   its end in a request rakitrad has already answered: the client read
//!   the answer and went away. It sets no
//!   deadline of its own: rakitrad closes idle and long-lived connections
//!   ([ADR 0015]), and ssh ends the bridge with the session.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport
//! [ADR 0004]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0004-local-api.md
//! [ADR 0015]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0015-env-file-and-app-logs.md#api-log

use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;

use crate::framing::{self, FramingError, Head};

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
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect(_) => "cannot connect to rakitrad",
            Self::Socket(_) => "the connection to rakitrad failed",
            Self::Output(_) => "cannot write to stdout",
            Self::Request(_) => "cannot read a request from stdin",
        })
    }
}

impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect(source) | Self::Socket(source) | Self::Output(source) => Some(source),
            Self::Request(source) => Some(source),
        }
    }
}

/// Reads each request from `input`, sends it over a connection of its own
/// to `socket`, and copies its answer to `output`, until `input` ends.
///
/// # Errors
///
/// [`BridgeError`] when a request cannot be read, the socket cannot be
/// reached, reading it fails, or `output` cannot be written.
pub(crate) fn bridge<R>(socket: &Path, input: R, output: &mut dyn Write) -> Result<(), BridgeError>
where
    R: Read + Send + 'static,
{
    let mut input = BufReader::with_capacity(CHUNK, input);
    loop {
        let Some(head) = framing::read_head(&mut input).map_err(BridgeError::Request)? else {
            return Ok(());
        };
        let mut downstream = UnixStream::connect(socket).map_err(BridgeError::Connect)?;
        let upstream = downstream.try_clone().map_err(BridgeError::Connect)?;
        let sender = std::thread::spawn(move || {
            let sent = send(&head, &mut input, upstream);
            (input, sent)
        });
        let answered = match pump(&mut downstream, output) {
            Ok(answered) => answered,
            Err(error) => {
                // Left running: it may be blocked on stdin, and the process
                // ends with the bridge.
                let _ = downstream.shutdown(Shutdown::Both);
                return Err(error);
            }
        };
        // Waits for the rest of a request rakitrad did not read. The thread
        // does not panic; were it to, the bug shows as it is.
        let (back, sent) = sender
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        match sent {
            Ok(()) => input = back,
            Err(FramingError::Truncated) if answered => return Ok(()),
            Err(error) => return Err(BridgeError::Request(error)),
        }
    }
}

/// Writes `head` and the body after it in `input` to `socket`. Once rakitrad
/// stops reading, the rest of the body is read and dropped. A request that
/// cannot be read shuts the connection, which ends its answer.
fn send<R: Read>(
    head: &Head,
    input: &mut BufReader<R>,
    socket: UnixStream,
) -> Result<(), FramingError> {
    let mut out = Lossy {
        socket,
        gone: false,
    };
    // A failed write only drops the bytes, so `Lossy` never fails.
    let _ = out.write_all(&head.bytes);
    let copied = framing::copy_body(input, head.body, &mut out);
    if copied.is_err() {
        let _ = out.socket.shutdown(Shutdown::Both);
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
