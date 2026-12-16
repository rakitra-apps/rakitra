//! `rakitra bridge`: joins stdin and stdout to rakitrad's socket ([ADR 0016]).
//!
//! On a laptop, `rakitra --remote ssh://…` runs `ssh <host> rakitra bridge`
//! and speaks HTTP through its pipes. On the server, the bridge copies bytes
//! both ways without reading them:
//!
//! - It connects to the socket path it is given, which `rakitra` fixes at
//!   [`rakitra_client::SOCKET_PATH`]; no argument chooses it. It has no right
//!   beyond those of the user ssh signed in, so rakitrad sees an ordinary
//!   local connection from that user.
//! - stdin goes to the socket on a thread of its own. When stdin ends, the
//!   socket's write side is shut, so rakitrad sees the end of the requests.
//! - The socket goes to stdout on the calling thread, flushed after every
//!   read, so a stream of log events is not held back. When rakitrad closes
//!   the connection, the bridge ends without waiting for stdin, also when
//!   requests were left unread and the socket reports a reset. A reset in
//!   the middle of an answer ends it the same way; the client sees the
//!   answer cut short through HTTP's own framing.
//! - It sets no deadline of its own: rakitrad closes idle and long-lived
//!   connections ([ADR 0015]), and ssh ends the bridge with the session.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport
//! [ADR 0015]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0015-env-file-and-app-logs.md#api-log

use std::fmt;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The most bytes read from the socket before they are written on.
const CHUNK: usize = 16 * 1024;

/// Why the bridge stopped before rakitrad closed the connection.
#[derive(Debug)]
pub(crate) enum BridgeError {
    /// The socket could not be reached.
    Connect(io::Error),
    /// Reading from rakitrad failed.
    Socket(io::Error),
    /// stdout could not be written: ssh went away.
    Output(io::Error),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect(_) => "cannot connect to rakitrad",
            Self::Socket(_) => "the connection to rakitrad failed",
            Self::Output(_) => "cannot write to stdout",
        })
    }
}

impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect(source) | Self::Socket(source) | Self::Output(source) => Some(source),
        }
    }
}

/// Connects to `socket` and copies `input` to it and its answers to
/// `output`, until rakitrad closes the connection.
///
/// # Errors
///
/// [`BridgeError`] when the socket cannot be reached, reading it fails, or
/// `output` cannot be written.
pub(crate) fn bridge<R>(
    socket: &Path,
    mut input: R,
    output: &mut dyn Write,
) -> Result<(), BridgeError>
where
    R: Read + Send + 'static,
{
    let mut downstream = UnixStream::connect(socket).map_err(BridgeError::Connect)?;
    let mut upstream = downstream.try_clone().map_err(BridgeError::Connect)?;
    // Left running when rakitrad closes first: it is blocked on stdin, and
    // the process ends with the bridge.
    std::thread::spawn(move || {
        // A failed read ends the requests as the end of stdin does; a failed
        // write means rakitrad closed, which the other direction reports.
        let _ = io::copy(&mut input, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    pump(&mut downstream, output)
}

/// Copies `from` to `output` until its end, flushing after every read.
fn pump(from: &mut dyn Read, output: &mut dyn Write) -> Result<(), BridgeError> {
    let mut buffer = vec![0; CHUNK];
    loop {
        let read = match from.read(&mut buffer) {
            // Linux resets the reads once rakitrad has closed with
            // requests left unread, after its answer has been read:
            // the connection ended as with a plain close.
            Ok(0) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => return Ok(()),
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
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
