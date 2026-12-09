//! Runs `rakitra-helper`, measures it idle and under load, and stops it.

use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use rakitra_core::RequestId;
use rakitra_ipc::helper::{HelperResponse, helper_limits};
use rakitra_ipc::{Envelope, IpcError, payload_len, prefix_for};
use thiserror::Error;

use crate::status;

/// What the helper logs once its socket is ready.
const READY_LINE: &str = "rakitra-helper listening";

/// Clients sending at once: as many as the helper serves at once.
const CLIENTS: usize = 8;

/// Requests per client; the first [`BAD_REQUESTS`] are outside the allowlist,
/// so the helper's refusal path is part of the load.
const REQUESTS: u32 = 1000;

/// Requests per client that the helper must refuse.
const BAD_REQUESTS: u32 = 10;

/// Why a measurement could not be made.
#[derive(Debug, Error)]
pub(crate) enum Fault {
    /// An operating-system call failed.
    #[error("{action}: {source}")]
    Io { action: String, source: io::Error },
    /// The process ended before it logged that it was ready.
    #[error("the measured process exited before it was ready; its log:\n{log}")]
    ExitedEarly { log: String },
    /// The process stayed silent.
    #[error("the measured process was not ready after {after:?}")]
    NotReady { after: Duration },
    /// A memory figure could not be read.
    #[error(transparent)]
    Status(#[from] status::StatusError),
    /// The helper answered something other than what was asked.
    #[error("unexpected answer from the helper: {0}")]
    WrongAnswer(String),
    /// The load ran but the helper answered nothing.
    #[error("the helper answered none of the requests")]
    NothingAnswered,
}

impl Fault {
    fn io(action: impl Into<String>) -> impl FnOnce(io::Error) -> Self {
        let action = action.into();
        move |source| Self::Io { action, source }
    }
}

/// What was measured, in KiB, and how the load went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Measurement {
    pub(crate) size_kib: u64,
    pub(crate) idle_kib: u64,
    pub(crate) peak_kib: u64,
    pub(crate) load: Tally,
}

/// How the requests of the load ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    /// Pings answered with a pong.
    pub(crate) answered: u64,
    /// Bad requests refused with a reason.
    pub(crate) rejected: u64,
    /// Connections closed without an answer: over the connection cap.
    pub(crate) refused: u64,
}

impl Tally {
    const fn add(self, other: Self) -> Self {
        Self {
            answered: self.answered.saturating_add(other.answered),
            rejected: self.rejected.saturating_add(other.rejected),
            refused: self.refused.saturating_add(other.refused),
        }
    }
}

/// A started process, killed when this is dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Fails only when the process has exited already, which is fine.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs `program args… --allowed-uid … --allowed-gid … --socket-dir …`,
/// waits up to `patience` for it to listen, and measures it. The socket
/// directory is `socket_dir`, or a new one in a private temporary directory.
pub(crate) fn helper(
    program: &OsStr,
    args: &[OsString],
    socket_dir: Option<PathBuf>,
    patience: Duration,
) -> Result<Measurement, Fault> {
    let size = fs::metadata(program)
        .map_err(Fault::io(format!("reading {}", program.display())))?
        .len();
    let parent = tempfile::tempdir().map_err(Fault::io("creating a socket directory"))?;
    fs::set_permissions(parent.path(), Permissions::from_mode(0o700))
        .map_err(Fault::io("making the socket directory private"))?;
    let owner = fs::metadata(parent.path()).map_err(Fault::io("reading the socket directory"))?;
    let dir = socket_dir.unwrap_or_else(|| parent.path().join("helper"));
    let mut child = Command::new(program)
        .args(args)
        .arg("--allowed-uid")
        .arg(owner.uid().to_string())
        .arg("--allowed-gid")
        .arg(owner.gid().to_string())
        .arg("--socket-dir")
        .arg(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Fault::io(format!("starting {}", program.display())))?;
    let lines = forward(child.stderr.take());
    let running = Running(child);
    wait_ready(&lines, patience)?;

    let idle_kib = memory(&running, "VmRSS")?;
    let load = load(&dir.join("helper.sock"), patience)?;
    let peak_kib = memory(&running, "VmHWM")?;
    Ok(Measurement {
        size_kib: size.div_ceil(1024),
        idle_kib,
        peak_kib,
        load,
    })
}

/// Forwards the process's log line by line, so waiting for one can time out.
fn forward(stderr: Option<impl Read + Send + 'static>) -> Receiver<String> {
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        // Stops at the end of the log, at a read error, or once nobody
        // listens any more; none of those needs handling.
        let _ = stderr
            .into_iter()
            .flat_map(|s| BufReader::new(s).lines())
            .map_while(Result::ok)
            .try_for_each(|line| send.send(line));
    });
    lines
}

fn wait_ready(lines: &Receiver<String>, patience: Duration) -> Result<(), Fault> {
    let mut log = String::new();
    loop {
        match lines.recv_timeout(patience) {
            Ok(line) if line.contains(READY_LINE) => return Ok(()),
            Ok(line) => {
                log.push_str(&line);
                log.push('\n');
            }
            Err(RecvTimeoutError::Timeout) => return Err(Fault::NotReady { after: patience }),
            Err(RecvTimeoutError::Disconnected) => return Err(Fault::ExitedEarly { log }),
        }
    }
}

fn memory(process: &Running, field: &str) -> Result<u64, Fault> {
    let path = format!("/proc/{}/status", process.0.id());
    let text = fs::read_to_string(&path).map_err(Fault::io(format!("reading {path}")))?;
    Ok(status::kib(&text, field)?)
}

/// [`CLIENTS`] threads send [`REQUESTS`] requests each, one per connection.
fn load(socket: &Path, patience: Duration) -> Result<Tally, Fault> {
    let (send, results) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..CLIENTS {
            let send = send.clone();
            scope.spawn(move || {
                // The receiver outlives the scope, so this cannot fail.
                let _ = send.send(client(socket, patience));
            });
        }
    });
    drop(send);
    let total = results
        .into_iter()
        .try_fold(Tally::default(), |total, result| {
            result.map(|t| total.add(t))
        })?;
    if total.answered == 0 {
        return Err(Fault::NothingAnswered);
    }
    Ok(total)
}

fn client(socket: &Path, patience: Duration) -> Result<Tally, Fault> {
    let mut tally = Tally::default();
    for n in 0..REQUESTS {
        let mut stream = UnixStream::connect(socket)
            .map_err(Fault::io(format!("connecting to {}", socket.display())))?;
        stream
            .set_read_timeout(Some(patience))
            .and_then(|()| stream.set_write_timeout(Some(patience)))
            .map_err(Fault::io("setting socket timeouts"))?;
        let body = if n < BAD_REQUESTS { "reboot" } else { "ping" };
        let id = RequestId::generate();
        match exchange(
            &mut stream,
            &format!(r#"{{"v":1,"id":"{id}","body":"{body}"}}"#),
        ) {
            Ok(_) => tally.answered = tally.answered.saturating_add(1),
            Err(Exchange::Ipc(IpcError::Rejected { .. })) => {
                tally.rejected = tally.rejected.saturating_add(1);
            }
            // Over the connection cap the helper closes without a word.
            Err(Exchange::Closed) => tally.refused = tally.refused.saturating_add(1),
            Err(Exchange::Ipc(error)) => return Err(Fault::WrongAnswer(error.to_string())),
        }
    }
    Ok(tally)
}

/// How one exchange ended when it did not return an answer.
#[derive(Debug)]
enum Exchange {
    /// The helper closed the connection.
    Closed,
    /// The answer was not a valid frame or message.
    Ipc(IpcError),
}

impl From<io::Error> for Exchange {
    fn from(_: io::Error) -> Self {
        Self::Closed
    }
}

impl From<IpcError> for Exchange {
    fn from(error: IpcError) -> Self {
        Self::Ipc(error)
    }
}

/// Sends one frame and reads one back, with blocking I/O.
fn exchange(stream: &mut UnixStream, message: &str) -> Result<Envelope<HelperResponse>, Exchange> {
    let limits = helper_limits();
    stream.write_all(&prefix_for(message.len(), limits)?)?;
    stream.write_all(message.as_bytes())?;
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix)?;
    let mut payload = vec![0; payload_len(prefix, limits)?];
    stream.read_exact(&mut payload)?;
    Ok(Envelope::from_payload(&payload)?)
}
