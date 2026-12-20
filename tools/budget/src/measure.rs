//! Runs `rakitra-helper`, `rakitrad`, `rakitra-proxy` or `rakitra bridge`,
//! measures it idle and under load, and stops it.

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use rakitra_core::{CertificateId, RequestId};
use rakitra_ipc::PROTOCOL_VERSION;
use rakitra_ipc::helper::{HelperResponse, helper_limits};
use rakitra_ipc::proxy::{MAX_ROUTES, PROXY_MAX_FRAME_LEN, ProxyResponse, proxy_limits};
use rakitra_ipc::{Envelope, IpcError, Limits, payload_len, prefix_for};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use thiserror::Error;

use crate::status;

pub(crate) mod h2spec;
mod http2;

/// What the helper logs once its socket is ready.
const HELPER_READY: &str = "rakitra-helper listening";

/// What rakitrad logs once its socket is ready.
const RAKITRAD_READY: &str = "rakitrad listening";

/// Clients sending at once to rakitrad: a quarter of the connections it
/// serves at once, which keeps all of them answered.
const HTTP_CLIENTS: usize = 16;

/// Requests per rakitrad client; every [`HTTP_MISS_EVERY`]th asks for a
/// path that does not exist, so the not-found path is part of the load.
const HTTP_REQUESTS: u32 = 250;

/// One request in this many is for a missing path.
const HTTP_MISS_EVERY: u32 = 10;

/// Clients sending at once: as many as the helper serves at once.
const CLIENTS: usize = 8;

/// Requests per client; the first [`BAD_REQUESTS`] are outside the allowlist,
/// so the helper's refusal path is part of the load.
const REQUESTS: u32 = 1000;

/// Requests per client that the helper must refuse.
const BAD_REQUESTS: u32 = 10;

/// What the proxy logs once its control socket is ready.
const PROXY_READY: &str = "rakitra-proxy listening";

/// Clients that push tables to the proxy at once: it serves them one by
/// one, so the rest wait in the listen queue.
const PROXY_CLIENTS: usize = 4;

/// Requests per proxy client: every other one a table that fills a whole
/// frame and differs from the last, so the proxy decodes it, writes it to
/// disk and swaps it in while the old one is still held.
const PROXY_REQUESTS: u32 = 24;

/// Every this many proxy requests, one the proxy must refuse.
const PROXY_BAD_EVERY: u32 = 8;

/// What the proxy logs for each address it serves visitors on.
const PROXY_SERVING: &str = "serving visitors";

/// The host the fake app is routed at.
const APP_HOST: &str = "app.example";

/// Visitors of the fake app at once, each on two connections: one for
/// plain requests, one for a WebSocket open meanwhile.
const PROXY_VISITORS: usize = 32;

/// Certificates each visitor over TLS has the proxy read from disk: all
/// visitors together fill the proxy's cache of 128.
const CERTIFICATES_EACH: usize = 4;

/// Requests per visitor, one after another on a keep-alive connection.
const PROXY_VISITS: u32 = 64;

/// Messages per visitor through its WebSocket, each echoed by the app.
const PROXY_MESSAGES: u32 = 16;

/// The bytes of each answer of the fake app, and of each message.
const APP_BODY: usize = 16 * 1024;

/// The fake app's switch to WebSocket.
const APP_SWITCH: &str = "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\n\
    Upgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";

/// Gives every table pushed a revision, and its routes ports, of its own.
static PROXY_REVISION: AtomicU64 = AtomicU64::new(1);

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
    /// The process answered something other than what was asked.
    #[error("unexpected answer from the {who}: {detail}")]
    WrongAnswer { who: &'static str, detail: String },
    /// The load ran but the process answered nothing.
    #[error("the {who} answered none of the requests")]
    NothingAnswered { who: &'static str },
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
    /// Pings answered with a pong, health checks, or proxy status requests.
    pub(crate) answered: u64,
    /// Route tables the proxy wrote and swapped in.
    pub(crate) applied: u64,
    /// Bad requests refused with a reason.
    pub(crate) rejected: u64,
    /// Connections closed without an answer: over the connection cap.
    pub(crate) refused: u64,
    /// Requests the proxy forwarded to an app and answered from it.
    pub(crate) forwarded: u64,
    /// Messages the app echoed through a WebSocket the proxy tunnels.
    pub(crate) tunneled: u64,
    /// Certificates the proxy wrote to disk.
    pub(crate) stored: u64,
    /// TLS handshakes finished with the proxy.
    pub(crate) handshakes: u64,
    /// Requests an app answered over HTTP/2, several at once on one
    /// connection.
    pub(crate) multiplexed: u64,
}

impl Tally {
    const fn add(self, other: Self) -> Self {
        Self {
            answered: self.answered.saturating_add(other.answered),
            applied: self.applied.saturating_add(other.applied),
            rejected: self.rejected.saturating_add(other.rejected),
            refused: self.refused.saturating_add(other.refused),
            forwarded: self.forwarded.saturating_add(other.forwarded),
            tunneled: self.tunneled.saturating_add(other.tunneled),
            stored: self.stored.saturating_add(other.stored),
            handshakes: self.handshakes.saturating_add(other.handshakes),
            multiplexed: self.multiplexed.saturating_add(other.multiplexed),
        }
    }
}

/// A started process, killed when this is dropped.
///
/// Its log is not read once it is ready, so its stderr pipe closes: the
/// binaries must keep serving when nothing reads their log any more (a
/// write to a closed log must not stop them), and every measurement checks
/// that they do.
struct Running {
    child: Child,
    /// What the process logged before it was ready.
    log: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        // Fails only when the process has exited already, which is fine.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A private temporary directory that holds whatever the measured process
/// needs, removed when this is dropped.
fn private_parent() -> Result<tempfile::TempDir, Fault> {
    let parent = tempfile::tempdir().map_err(Fault::io("creating a socket directory"))?;
    fs::set_permissions(parent.path(), Permissions::from_mode(0o700))
        .map_err(Fault::io("making the socket directory private"))?;
    Ok(parent)
}

/// Starts `command`, waits up to `patience` for `ready` in its log, and
/// returns it running with its binary's size.
fn start(
    program: &OsStr,
    command: &mut Command,
    ready: &str,
    patience: Duration,
) -> Result<(Running, u64), Fault> {
    let size = fs::metadata(program)
        .map_err(Fault::io(format!("reading {}", program.display())))?
        .len();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Fault::io(format!("starting {}", program.display())))?;
    let lines = forward(child.stderr.take());
    let log = wait_ready(&lines, ready, patience).inspect_err(|_| {
        // Fails only when the process has exited already, which is fine.
        let _ = child.kill();
        let _ = child.wait();
    })?;
    Ok((Running { child, log }, size))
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
    // Read before anything else, so a missing program is reported as such.
    fs::metadata(program).map_err(Fault::io(format!("reading {}", program.display())))?;
    let parent = private_parent()?;
    let owner = fs::metadata(parent.path()).map_err(Fault::io("reading the socket directory"))?;
    let dir = socket_dir.unwrap_or_else(|| parent.path().join("helper"));
    let (running, size) = start(
        program,
        Command::new(program)
            .args(args)
            .arg("--allowed-uid")
            .arg(owner.uid().to_string())
            .arg("--allowed-gid")
            .arg(owner.gid().to_string())
            .arg("--socket-dir")
            .arg(&dir),
        HELPER_READY,
        patience,
    )?;

    let idle_kib = memory(&running, "VmRSS")?;
    let load = load(
        &dir.join("helper.sock"),
        patience,
        Load {
            clients: CLIENTS,
            client,
            who: "helper",
        },
    )?;
    let peak_kib = memory(&running, "VmHWM")?;
    Ok(Measurement {
        size_kib: size.div_ceil(1024),
        idle_kib,
        peak_kib,
        load,
    })
}

/// Makes `parent/keys`, private, holding one throwaway encryption key,
/// `master-1.key`: rakitrad does not start without a key, and the database
/// it measures is fresh, so no secret is ever sealed with this one.
fn key_dir(parent: &Path) -> Result<PathBuf, Fault> {
    let dir = parent.join("keys");
    fs::create_dir(&dir).map_err(Fault::io("creating the key directory"))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))
        .map_err(Fault::io("making the key directory private"))?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("master-1.key"))
        .and_then(|mut file| file.write_all(&[0x5a; 32]))
        .map_err(Fault::io("writing the encryption key"))?;
    Ok(dir)
}

/// Runs `program args… --data-dir … --socket-dir … --key-dir …` with a fresh
/// database and a throwaway key, waits up to `patience` for it to listen,
/// and measures it. The socket directory is `socket_dir`, or a new one in a
/// private temporary directory.
pub(crate) fn rakitrad(
    program: &OsStr,
    args: &[OsString],
    socket_dir: Option<PathBuf>,
    patience: Duration,
) -> Result<Measurement, Fault> {
    let parent = private_parent()?;
    let dir = socket_dir.unwrap_or_else(|| parent.path().join("rakitrad"));
    let keys = key_dir(parent.path())?;
    let (running, size) = start(
        program,
        Command::new(program)
            .args(args)
            .arg("--data-dir")
            .arg(parent.path().join("data"))
            .arg("--socket-dir")
            .arg(&dir)
            .arg("--key-dir")
            .arg(&keys),
        RAKITRAD_READY,
        patience,
    )?;

    let idle_kib = memory(&running, "VmRSS")?;
    let load = load(
        &dir.join("api.sock"),
        patience,
        Load {
            clients: HTTP_CLIENTS,
            client: http_client,
            who: "API",
        },
    )?;
    let peak_kib = memory(&running, "VmHWM")?;
    Ok(Measurement {
        size_kib: size.div_ceil(1024),
        idle_kib,
        peak_kib,
        load,
    })
}

/// Runs `program args… --allowed-uid … --socket-dir … --state-dir …
/// --listen 127.0.0.1:0 --listen-tls 127.0.0.1:0` with an empty state
/// directory inside `parent`, waits up to `patience` for it to listen, and
/// returns it running with its binary's size.
fn start_proxy(
    program: &OsStr,
    args: &[OsString],
    parent: &Path,
    socket_dir: &Path,
    patience: Duration,
) -> Result<(Running, u64), Fault> {
    let owner = fs::metadata(parent).map_err(Fault::io("reading the socket directory"))?;
    start(
        program,
        Command::new(program)
            .args(args)
            .arg("--allowed-uid")
            .arg(owner.uid().to_string())
            .arg("--socket-dir")
            .arg(socket_dir)
            .arg("--state-dir")
            .arg(parent.join("state"))
            .arg("--listen")
            .arg("127.0.0.1:0")
            .arg("--listen-tls")
            .arg("127.0.0.1:0"),
        PROXY_READY,
        patience,
    )
}

/// Runs the proxy as [`start_proxy`] does and measures it. The socket
/// directory is `socket_dir`, or a new one in a private temporary directory.
pub(crate) fn proxy(
    program: &OsStr,
    args: &[OsString],
    socket_dir: Option<PathBuf>,
    patience: Duration,
) -> Result<Measurement, Fault> {
    let parent = private_parent()?;
    let dir = socket_dir.unwrap_or_else(|| parent.path().join("proxy"));
    let (running, size) = start_proxy(program, args, parent.path(), &dir, patience)?;

    let idle_kib = memory(&running, "VmRSS")?;
    let load = load(
        &dir.join("proxy.sock"),
        patience,
        Load {
            clients: PROXY_CLIENTS,
            client: proxy_client,
            who: "proxy",
        },
    )?
    .add(forwarding(
        &dir.join("proxy.sock"),
        visitor_address(&running.log, false)?,
        patience,
    )?)
    .add(forwarding_tls(
        &dir.join("proxy.sock"),
        visitor_address(&running.log, true)?,
        patience,
    )?);
    let peak_kib = memory(&running, "VmHWM")?;
    Ok(Measurement {
        size_kib: size.div_ceil(1024),
        idle_kib,
        peak_kib,
        load,
    })
}

/// Sends [`PROXY_REQUESTS`] requests to the proxy, one per connection:
/// whole tables and status requests in turn, and every
/// [`PROXY_BAD_EVERY`]th one it must refuse. Each table differs from every
/// other, so the proxy must answer that it changed.
fn proxy_client(socket: &Path, patience: Duration) -> Result<Tally, Fault> {
    let mut tally = Tally::default();
    for n in 0..PROXY_REQUESTS {
        let mut stream = UnixStream::connect(socket)
            .map_err(Fault::io(format!("connecting to {}", socket.display())))?;
        stream
            .set_read_timeout(Some(patience))
            .and_then(|()| stream.set_write_timeout(Some(patience)))
            .map_err(Fault::io("setting socket timeouts"))?;
        let table = n % 2 == 0;
        let message = if n % PROXY_BAD_EVERY == 0 {
            proxy_message(r#""reload""#)
        } else if table {
            proxy_table(PROXY_REVISION.fetch_add(1, Ordering::Relaxed))
        } else {
            proxy_message(r#""status""#)
        };
        let decode = Envelope::<ProxyResponse>::from_payload;
        match exchange(&mut stream, &message, proxy_limits(), decode) {
            Ok(answer) => match (table, answer.body()) {
                (true, ProxyResponse::Applied { changed: true, .. }) => {
                    tally.applied = tally.applied.saturating_add(1);
                }
                (false, ProxyResponse::Status { .. }) => {
                    tally.answered = tally.answered.saturating_add(1);
                }
                (_, other) => {
                    return Err(Fault::WrongAnswer {
                        who: "proxy",
                        detail: format!("{other:?}"),
                    });
                }
            },
            Err(Exchange::Ipc(IpcError::Rejected { .. })) => {
                tally.rejected = tally.rejected.saturating_add(1);
            }
            // The proxy has no connection cap; a close is counted all the
            // same, and a load that only closes fails as unanswered.
            Err(Exchange::Closed) => tally.refused = tally.refused.saturating_add(1),
            Err(Exchange::Ipc(error)) => {
                return Err(Fault::WrongAnswer {
                    who: "proxy",
                    detail: error.to_string(),
                });
            }
        }
    }
    Ok(tally)
}

/// A request to the proxy with `body`, a JSON value.
fn proxy_message(body: &str) -> String {
    let id = RequestId::generate();
    format!(r#"{{"v":{PROTOCOL_VERSION},"id":"{id}","body":{body}}}"#)
}

/// A table push that fills a frame as far as whole routes go: as many
/// routes as fit, at most [`MAX_ROUTES`], each with its own host and a port
/// that depends on `revision`, so two revisions never have the same routes.
fn proxy_table(revision: u64) -> String {
    proxy_table_within(revision, PROXY_MAX_FRAME_LEN, None)
}

/// A request for a table of as many routes as fit in `limit` bytes. With
/// `app`, the first route sends [`APP_HOST`] to that port.
fn proxy_table_within(revision: u64, limit: usize, app: Option<u16>) -> String {
    let id = RequestId::generate();
    let mut message = format!(
        r#"{{"v":{PROTOCOL_VERSION},"id":"{id}","body":{{"apply_routes":{{"revision":{revision},"routes":["#
    );
    let tail = "]}}}";
    for at in (0_u64..).take(MAX_ROUTES) {
        let (host, port) = match app {
            Some(port) if at == 0 => (APP_HOST.to_owned(), u64::from(port)),
            _ => (
                format!("h{at}.example"),
                20_000_u64.saturating_add(revision.wrapping_add(at) % 10_000),
            ),
        };
        let comma = if at == 0 { "" } else { "," };
        let route = format!(
            r#"{comma}{{"app_id":"01890a5d-ac96-774b-bcce-b302099a{at:04x}","host":"{host}","path_prefix":"/","strip_prefix":false,"upstreams":[{{"loopback":{port}}}]}}"#,
        );
        let len = message
            .len()
            .saturating_add(route.len())
            .saturating_add(tail.len());
        if len > limit {
            break;
        }
        message.push_str(&route);
    }
    message.push_str(tail);
    message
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

/// Waits up to `patience` for `ready` in the log; what came before it.
fn wait_ready(lines: &Receiver<String>, ready: &str, patience: Duration) -> Result<String, Fault> {
    let mut log = String::new();
    loop {
        match lines.recv_timeout(patience) {
            Ok(line) if line.contains(ready) => return Ok(log),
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
    let path = format!("/proc/{}/status", process.child.id());
    let text = fs::read_to_string(&path).map_err(Fault::io(format!("reading {path}")))?;
    Ok(status::kib(&text, field)?)
}

/// A client that sends its requests, one per connection.
type Client = fn(&Path, Duration) -> Result<Tally, Fault>;

/// How many clients run at once, which kind, and who they talk to.
#[derive(Clone, Copy)]
struct Load {
    clients: usize,
    client: Client,
    /// Names the process in errors: "helper" or "API".
    who: &'static str,
}

/// `load.clients` threads run `load.client` at once.
fn load(socket: &Path, patience: Duration, load: Load) -> Result<Tally, Fault> {
    let Load {
        clients,
        client,
        who,
    } = load;
    let total = together(clients, || client(socket, patience))?;
    if total.answered == 0 {
        return Err(Fault::NothingAnswered { who });
    }
    Ok(total)
}

/// Runs `work` on `count` threads at once; the sum of what they counted.
fn together(count: usize, work: impl Fn() -> Result<Tally, Fault> + Sync) -> Result<Tally, Fault> {
    let (send, results) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..count {
            let (send, work) = (send.clone(), &work);
            scope.spawn(move || {
                // The receiver outlives the scope, so this cannot fail.
                let _ = send.send(work());
            });
        }
    });
    drop(send);
    results
        .into_iter()
        .try_fold(Tally::default(), |total, result| {
            result.map(|t| total.add(t))
        })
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
            &format!(r#"{{"v":{PROTOCOL_VERSION},"id":"{id}","body":"{body}"}}"#),
            helper_limits(),
            Envelope::<HelperResponse>::from_payload,
        ) {
            Ok(_) => tally.answered = tally.answered.saturating_add(1),
            Err(Exchange::Ipc(IpcError::Rejected { .. })) => {
                tally.rejected = tally.rejected.saturating_add(1);
            }
            // Over the connection cap the helper closes without a word.
            Err(Exchange::Closed) => tally.refused = tally.refused.saturating_add(1),
            Err(Exchange::Ipc(error)) => {
                return Err(Fault::WrongAnswer {
                    who: "helper",
                    detail: error.to_string(),
                });
            }
        }
    }
    Ok(tally)
}

/// The address the proxy serves visitors on, over TLS or not, from what it
/// logged.
fn visitor_address(log: &str, tls: bool) -> Result<SocketAddr, Fault> {
    let kind = format!("tls={tls}");
    log.lines()
        .filter(|line| line.contains(PROXY_SERVING) && line.contains(&kind))
        .flat_map(str::split_whitespace)
        .find_map(|word| word.strip_prefix("address=")?.parse().ok())
        .ok_or_else(|| Fault::WrongAnswer {
            who: "proxy",
            detail: format!("no visitors' address in its log:\n{log}"),
        })
}

/// Forwards through the proxy at `visitors` to a fake app, routed there by
/// a full table pushed on `socket`: [`PROXY_VISITORS`] visitors at once,
/// each with a WebSocket open while it sends its requests.
fn forwarding(socket: &Path, visitors: SocketAddr, patience: Duration) -> Result<Tally, Fault> {
    route_app(socket, patience)?;
    let applied = Tally {
        applied: 1,
        ..Tally::default()
    };
    let visitors = Visitors {
        address: visitors,
        tls: None,
        patience,
    };
    Ok(applied.add(together(PROXY_VISITORS, || visit(&visitors))?))
}

/// Starts a fake app and has the proxy route [`APP_HOST`] to it, with a full
/// table pushed on `socket`.
fn route_app(socket: &Path, patience: Duration) -> Result<(), Fault> {
    let port = fake_app().map_err(Fault::io("starting the fake app"))?;
    let revision = PROXY_REVISION.fetch_add(1, Ordering::Relaxed);
    let table = proxy_table_within(revision, PROXY_MAX_FRAME_LEN, Some(port));
    tell_proxy(socket, &table, patience, |answer| {
        matches!(answer, ProxyResponse::Applied { changed: true, .. })
    })
}

/// Gives the proxy a certificate for each of `hosts`; returns TLS settings
/// that trust them.
fn certify(socket: &Path, hosts: &[String], patience: Duration) -> Result<ClientConfig, Fault> {
    let (puts, trusting) = certificates(hosts)
        .map_err(io::Error::other)
        .map_err(Fault::io("making the certificates"))?;
    for put in puts {
        tell_proxy(socket, &put, patience, |answer| {
            matches!(answer, ProxyResponse::Stored)
        })?;
    }
    Ok(trusting)
}

/// The same visits over TLS, to the app [`forwarding`] routed: first the
/// proxy gets a certificate for [`APP_HOST`] and [`CERTIFICATES_EACH`] for
/// each visitor, who opens a connection to each of those before its visit.
/// Once all of them are done, as many visitors come over HTTP/2.
fn forwarding_tls(socket: &Path, visitors: SocketAddr, patience: Duration) -> Result<Tally, Fault> {
    let mut hosts: Vec<String> = (0..PROXY_VISITORS.saturating_mul(CERTIFICATES_EACH))
        .map(|at| format!("h{at}.example"))
        .collect();
    hosts.push(APP_HOST.to_owned());
    let trusting = certify(socket, &hosts, patience)?;
    let tally = Tally {
        stored: u64::try_from(hosts.len()).unwrap_or(u64::MAX),
        ..Tally::default()
    };
    let visitors = Visitors {
        address: visitors,
        tls: Some(Arc::new(trusting)),
        patience,
    };
    let next = AtomicUsize::new(0);
    let visits = together(PROXY_VISITORS, || {
        let own = hosts
            .iter()
            .skip(next.fetch_add(CERTIFICATES_EACH, Ordering::Relaxed))
            .take(CERTIFICATES_EACH);
        let mut tally = Tally::default();
        for host in own {
            visitors
                .connect(host)
                .map_err(Fault::io("connecting to the proxy"))?;
            tally.handshakes = tally.handshakes.saturating_add(1);
        }
        let visited = visit(&visitors)?;
        // The visit has two connections.
        tally.handshakes = tally.handshakes.saturating_add(2);
        Ok(tally.add(visited))
    })?;
    let visitors = http2::asking(&visitors);
    let multiplexed = together(PROXY_VISITORS, || http2::visit(&visitors))?;
    Ok(tally.add(visits).add(multiplexed))
}

/// One self-signed certificate that names every one of `hosts`: the
/// messages that give it to the proxy for each of them, and TLS settings
/// that trust it.
fn certificates(
    hosts: &[String],
) -> Result<(Vec<String>, ClientConfig), Box<dyn std::error::Error + Send + Sync>> {
    let key = rcgen::KeyPair::generate()?;
    let certificate = rcgen::CertificateParams::new(hosts.to_vec())?.self_signed(&key)?;
    let mut roots = RootCertStore::empty();
    roots.add(certificate.der().clone())?;
    let json = |pem: &str| pem.replace('\r', "\\r").replace('\n', "\\n");
    let (chain, key) = (json(&certificate.pem()), json(&key.serialize_pem()));
    let puts = hosts
        .iter()
        .map(|host| {
            let id = CertificateId::generate();
            proxy_message(&format!(
                r#"{{"put_certificate":{{"host":"{host}","id":"{id}","chain":"{chain}","key":"{key}"}}}}"#
            ))
        })
        .collect();
    let trusting = ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok((puts, trusting))
}

/// The cryptography visitors use: the proxy's (ADR 0018).
fn provider() -> CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Sends `message` to the proxy on a connection of its own; anything but an
/// answer that is `expected` is an error.
fn tell_proxy(
    socket: &Path,
    message: &str,
    patience: Duration,
    expected: fn(&ProxyResponse) -> bool,
) -> Result<(), Fault> {
    let mut stream = UnixStream::connect(socket)
        .map_err(Fault::io(format!("connecting to {}", socket.display())))?;
    stream
        .set_read_timeout(Some(patience))
        .and_then(|()| stream.set_write_timeout(Some(patience)))
        .map_err(Fault::io("setting socket timeouts"))?;
    match exchange(
        &mut stream,
        message,
        proxy_limits(),
        Envelope::<ProxyResponse>::from_payload,
    ) {
        Ok(answer) if expected(answer.body()) => Ok(()),
        answer => Err(Fault::WrongAnswer {
            who: "proxy",
            detail: format!("{answer:?}"),
        }),
    }
}

/// Starts a fake app on a free port of the app range: it answers every
/// request with [`APP_BODY`] bytes, and a WebSocket handshake with a
/// switch, after which it echoes. It serves until the measurement ends.
fn fake_app() -> io::Result<u16> {
    let start = u16::try_from(std::process::id() % 10_000).unwrap_or_default();
    let (listener, port) = (0..10_000_u16)
        .map(|step| 20_000_u16.saturating_add(start.wrapping_add(step) % 10_000))
        .find_map(|port| {
            TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .ok()
                .map(|listener| (listener, port))
        })
        .ok_or(io::ErrorKind::AddrInUse)?;
    std::thread::spawn(move || {
        // Serves until the measurement ends; it is measured, not this.
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || app_connection(&stream));
        }
    });
    Ok(port)
}

/// One of the fake app's connections, until the proxy closes it or an
/// error ends it.
fn app_connection(stream: &TcpStream) {
    let mut reading = BufReader::new(stream);
    let mut writing = stream;
    let answer = app_answer();
    while let Ok(Some(head)) = read_head(&mut reading) {
        if head.to_ascii_lowercase().contains("upgrade: websocket") {
            let _ = writing
                .write_all(APP_SWITCH.as_bytes())
                .and_then(|()| io::copy(&mut reading, &mut writing));
            return;
        }
        // A failed write ends the connection at the next read.
        let _ = writing.write_all(&answer);
    }
}

/// The fake app's answer to a plain request, head and body in one piece:
/// written apart, the body would wait for the head's ack.
fn app_answer() -> Vec<u8> {
    let mut answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {APP_BODY}\r\n\r\n").into_bytes();
    answer.resize(answer.len().saturating_add(APP_BODY), b'a');
    answer
}

/// The most lines a head read by the budget may have.
const HEAD_LINES: usize = 64;

/// A head up to its blank line, or `None` when the stream ends first.
fn read_head(reading: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut head = String::new();
    for _ in 0..HEAD_LINES {
        if reading.read_line(&mut head)? == 0 {
            return Ok(None);
        }
        if head.ends_with("\r\n\r\n") {
            return Ok(Some(head));
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

/// A visitor's connection, plain or over TLS.
trait Stream: Read + Write {}

impl<T: Read + Write> Stream for T {}

/// Where visitors reach the proxy, and how.
struct Visitors {
    address: SocketAddr,
    /// Set for TLS.
    tls: Option<Arc<ClientConfig>>,
    patience: Duration,
}

impl Visitors {
    /// Opens a connection; over TLS, one that asked for `host` and finished
    /// its handshake.
    fn connect(&self, host: &str) -> io::Result<BufReader<Box<dyn Stream>>> {
        let mut stream = TcpStream::connect(self.address)?;
        stream
            .set_read_timeout(Some(self.patience))
            .and_then(|()| stream.set_write_timeout(Some(self.patience)))?;
        let Some(tls) = &self.tls else {
            return Ok(BufReader::new(Box::new(stream)));
        };
        let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        let mut session = ClientConnection::new(Arc::clone(tls), name).map_err(io::Error::other)?;
        session.complete_io(&mut stream)?;
        Ok(BufReader::new(Box::new(StreamOwned::new(session, stream))))
    }
}

/// One visitor: opens a WebSocket, sends [`PROXY_VISITS`] requests on
/// another connection meanwhile, then [`PROXY_MESSAGES`] messages through
/// the WebSocket.
fn visit(visitors: &Visitors) -> Result<Tally, Fault> {
    let mut tally = Tally::default();
    let connect = || {
        visitors
            .connect(APP_HOST)
            .map_err(Fault::io("connecting to the proxy"))
    };
    let (mut socket, mut http) = (connect()?, connect()?);
    let handshake = format!(
        "GET /socket HTTP/1.1\r\nHost: {APP_HOST}\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    answer(&mut socket, &handshake, "101")?;
    let request = format!("GET / HTTP/1.1\r\nHost: {APP_HOST}\r\n\r\n");
    let mut body = vec![0; APP_BODY];
    for _ in 0..PROXY_VISITS {
        answer(&mut http, &request, "200")?;
        http.read_exact(&mut body)
            .map_err(Fault::io("reading an answer through the proxy"))?;
        tally.forwarded = tally.forwarded.saturating_add(1);
    }
    let message = vec![b'w'; APP_BODY];
    for _ in 0..PROXY_MESSAGES {
        socket
            .get_mut()
            .write_all(&message)
            .and_then(|()| socket.get_mut().flush())
            .and_then(|()| socket.read_exact(&mut body))
            .map_err(Fault::io("echoing through a WebSocket"))?;
        if body != message {
            return Err(Fault::WrongAnswer {
                who: "proxy",
                detail: "a WebSocket message came back changed".to_owned(),
            });
        }
        tally.tunneled = tally.tunneled.saturating_add(1);
    }
    Ok(tally)
}

/// Sends `request` and reads the answer's head, which must have `status`.
fn answer(
    stream: &mut BufReader<Box<dyn Stream>>,
    request: &str,
    status: &str,
) -> Result<(), Fault> {
    stream
        .get_mut()
        .write_all(request.as_bytes())
        .and_then(|()| stream.get_mut().flush())
        .map_err(Fault::io("sending through the proxy"))?;
    let head = read_head(stream).map_err(Fault::io("reading an answer through the proxy"))?;
    match head {
        Some(head) if head.split(' ').nth(1) == Some(status) => Ok(()),
        head => Err(Fault::WrongAnswer {
            who: "proxy",
            detail: format!("expected {status}, got {head:?}"),
        }),
    }
}

/// How one exchange ended when it did not return an answer.
#[derive(Debug)]
enum Exchange {
    /// The process closed the connection.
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

/// How an answer frame's payload is decoded.
type Decode<T> = fn(&[u8]) -> Result<Envelope<T>, IpcError>;

/// Sends one frame and reads one back, with blocking I/O.
fn exchange<T>(
    stream: &mut UnixStream,
    message: &str,
    limits: Limits,
    decode: Decode<T>,
) -> Result<Envelope<T>, Exchange> {
    let prefix = prefix_for(message.len(), limits)?;
    stream
        .write_all(&prefix)
        .and_then(|()| stream.write_all(message.as_bytes()))?;
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix)?;
    let mut payload = vec![0; payload_len(prefix, limits)?];
    stream.read_exact(&mut payload)?;
    Ok(decode(&payload)?)
}

/// Sends [`HTTP_REQUESTS`] requests to rakitrad, one per connection: health
/// checks, and every [`HTTP_MISS_EVERY`]th a path that does not exist.
fn http_client(socket: &Path, patience: Duration) -> Result<Tally, Fault> {
    let mut tally = Tally::default();
    for n in 0..HTTP_REQUESTS {
        let mut stream = UnixStream::connect(socket)
            .map_err(Fault::io(format!("connecting to {}", socket.display())))?;
        stream
            .set_read_timeout(Some(patience))
            .and_then(|()| stream.set_write_timeout(Some(patience)))
            .map_err(Fault::io("setting socket timeouts"))?;
        let path = if n % HTTP_MISS_EVERY == 0 {
            "/nowhere"
        } else {
            "/v1/health"
        };
        match http_status(&mut stream, path) {
            Some(200) => tally.answered = tally.answered.saturating_add(1),
            Some(404) => tally.rejected = tally.rejected.saturating_add(1),
            // Over the connection cap rakitrad closes without a word.
            None => tally.refused = tally.refused.saturating_add(1),
            Some(status) => {
                return Err(Fault::WrongAnswer {
                    who: "API",
                    detail: format!("status {status} for {path}"),
                });
            }
        }
    }
    Ok(tally)
}

/// Sends one `GET` and returns the answer's status, or `None` when the
/// connection closed without a readable status line.
fn http_status(stream: &mut UnixStream, path: &str) -> Option<u16> {
    let request = format!("GET {path} HTTP/1.1\r\nHost: rakitrad\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut answer = Vec::new();
    // rakitrad closes after one answer; a reset still leaves what arrived.
    let _ = stream.read_to_end(&mut answer);
    // `split` always yields at least one piece.
    let line = answer
        .split(|&byte| byte == b'\r')
        .next()
        .unwrap_or_default();
    let line = std::str::from_utf8(line).ok()?;
    line.strip_prefix("HTTP/1.1 ")?.get(..3)?.parse().ok()
}

/// The path the bridge connects to, inside the namespace it runs in.
const BRIDGE_SOCKET_DIR: &str = "/run/rakitra/rakitrad";

/// Bytes sent through the bridge and echoed back, in pieces of
/// [`BRIDGE_PIECE`]: enough to fill its buffers and the pipes many times.
const BRIDGE_LOAD: usize = 32 * 1024 * 1024;

/// One piece of the load: one write to the bridge's stdin.
const BRIDGE_PIECE: usize = 64 * 1024;

/// Runs `program args… bridge` in a user and mount namespace of its own
/// (`unshare -Urm`), where [`BRIDGE_SOCKET_DIR`] is a private directory
/// holding an echo socket, waits up to `patience` for a probe request to
/// come back through it, and measures it idle and while a request with
/// [`BRIDGE_LOAD`] bytes of body goes through it. The
/// bridge takes no socket path, so the namespace is how it finds the fake
/// one; the binary measured is the one shipped.
pub(crate) fn bridge(
    program: &OsStr,
    args: &[OsString],
    socket_dir: Option<PathBuf>,
    patience: Duration,
) -> Result<Measurement, Fault> {
    let size = fs::metadata(program)
        .map_err(Fault::io(format!("reading {}", program.display())))?
        .len();
    let parent = private_parent()?;
    let dir = socket_dir.unwrap_or_else(|| parent.path().join("rakitrad"));
    fs::create_dir_all(&dir).map_err(Fault::io("creating the socket directory"))?;
    let listener = std::os::unix::net::UnixListener::bind(dir.join("api.sock"))
        .map_err(Fault::io("binding the echo socket"))?;
    let me = std::env::current_exe().map_err(Fault::io("finding rakitra-budget itself"))?;
    let mut child = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--"])
        .arg(me)
        .arg(crate::ENTER_BRIDGE)
        .arg(&dir)
        .arg(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Fault::io("starting unshare"))?;
    let lines = forward(child.stderr.take());
    let pipes = (child.stdin.take(), child.stdout.take());
    let running = Running {
        child,
        log: String::new(),
    };
    let (Some(input), Some(output)) = pipes else {
        return Err(Fault::NothingAnswered { who: "bridge" });
    };

    std::thread::spawn(move || {
        // Serves until the measurement ends; it is measured, not this.
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let _ = echo_body(&stream);
            });
        }
    });

    let (input, output) =
        settle(input, output, patience).map_err(|fault| with_log(fault, &lines, patience))?;
    let idle_kib = memory(&running, "VmRSS")?;
    let (echoed, peak_kib) = echo_load(&running, input, output, patience)?;
    Ok(Measurement {
        size_kib: size.div_ceil(1024),
        idle_kib,
        peak_kib,
        load: Tally {
            answered: echoed,
            ..Tally::default()
        },
    })
}

/// `fault`, or the process's log when it wrote one before its stderr
/// closed: waits up to `patience` for that, so a bridge that failed is shown
/// with its own words.
fn with_log(fault: Fault, lines: &Receiver<String>, patience: Duration) -> Fault {
    let now = std::time::Instant::now();
    let deadline = now.checked_add(patience).unwrap_or(now);
    let mut log = String::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                log.push_str(&line);
                log.push('\n');
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
        }
    }
    if log.is_empty() {
        fault
    } else {
        Fault::ExitedEarly { log }
    }
}

/// Answers one request, as rakitrad does one per connection: sends its
/// body back as it comes, then closes. The requests are this tool's own,
/// framed by `content-length`.
fn echo_body(stream: &UnixStream) -> io::Result<u64> {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    let mut line = String::new();
    // Up to the empty line; a head that ends early has no body to echo.
    while reader.read_line(&mut line).unwrap_or(0) > 2 {
        if let Some(value) = line.strip_prefix("content-length: ") {
            length = value.trim_end().parse().unwrap_or(0);
        }
        line.clear();
    }
    io::copy(&mut reader.take(length), &mut &*stream)
}

/// The head of a request whose body is `length` bytes.
fn request_head(length: usize) -> Vec<u8> {
    format!("POST /echo HTTP/1.1\r\ncontent-length: {length}\r\n\r\n").into_bytes()
}

/// Echoes one small probe request through the bridge, so it has made its
/// first connection and its stdin thread runs before its idle RSS is read,
/// and hands the pipes back.
fn settle(
    mut input: ChildStdin,
    mut output: ChildStdout,
    patience: Duration,
) -> Result<(ChildStdin, ChildStdout), Fault> {
    const PROBE: &[u8; 5] = b"ready";
    let (done, result) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut back = [0; PROBE.len()];
        let echoed = input
            .write_all(&request_head(PROBE.len()))
            .and_then(|()| input.write_all(PROBE))
            .and_then(|()| output.read_exact(&mut back))
            .is_ok()
            && back == *PROBE;
        let _ = done.send(echoed.then_some((input, output)));
    });
    match result.recv_timeout(patience) {
        Ok(Some(pipes)) => Ok(pipes),
        Ok(None) => Err(Fault::NothingAnswered { who: "bridge" }),
        Err(_) => Err(Fault::NotReady { after: patience }),
    }
}

/// Writes a request with [`BRIDGE_LOAD`] bytes of body to `input` and
/// reads the body back from `output`, and returns how many pieces came back intact and the bridge's
/// peak RSS. stdin stays open until the peak is read, so the bridge is
/// still running then.
fn echo_load(
    bridge: &Running,
    mut input: ChildStdin,
    mut output: ChildStdout,
    patience: Duration,
) -> Result<(u64, u64), Fault> {
    let piece: Vec<u8> = (0..=u8::MAX).cycle().take(BRIDGE_PIECE).collect();
    let pieces = BRIDGE_LOAD.div_ceil(BRIDGE_PIECE);
    let sent = piece.clone();
    let writer = std::thread::spawn(move || {
        let head = request_head(BRIDGE_LOAD);
        let load = std::iter::repeat_n(sent.as_slice(), pieces);
        // Stops at the first write that fails: the bridge is gone.
        let _ = std::iter::once(head.as_slice())
            .chain(load)
            .try_for_each(|part| input.write_all(part));
        // Kept in `writer` until the peak is read: closing it ends the
        // bridge.
        input
    });
    let (done, result) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut back = vec![0; BRIDGE_PIECE];
        let mut intact = 0_u64;
        for _ in 0..pieces {
            if output.read_exact(&mut back).is_err() || back != piece {
                break;
            }
            intact = intact.saturating_add(1);
        }
        let _ = done.send(intact);
    });
    let deadline = patience.saturating_mul(10);
    let intact = result
        .recv_timeout(deadline)
        .map_err(|_| Fault::NotReady { after: deadline })?;
    if intact == 0 {
        return Err(Fault::NothingAnswered { who: "bridge" });
    }
    let expected = u64::try_from(pieces).unwrap_or(u64::MAX);
    if intact != expected {
        return Err(Fault::WrongAnswer {
            who: "bridge",
            detail: format!("{intact} of {expected} pieces came back intact"),
        });
    }
    let peak_kib = memory(bridge, "VmHWM")?;
    drop(writer);
    Ok((intact, peak_kib))
}

/// Runs `mount args…`; `action` says what for, in errors.
fn mount(args: &[&OsStr], action: &str) -> Result<(), Fault> {
    let status = Command::new("mount")
        .args(args)
        .status()
        .map_err(Fault::io(format!("{action}: running mount")))?;
    if status.success() {
        Ok(())
    } else {
        Err(Fault::Io {
            action: action.to_owned(),
            source: io::Error::other(format!("mount ended with {status}")),
        })
    }
}

/// Inside the namespace `unshare -Urm` made: puts a fresh tmpfs on `/run`,
/// binds `dir` at [`BRIDGE_SOCKET_DIR`], and becomes `program args… bridge`.
/// Returns only when one of those steps fails.
///
/// `dir` is opened before the tmpfs goes on and bound through that open
/// file, so a `dir` under `/run` (a `TMPDIR` of `/run/user/<uid>`) is not
/// hidden by the tmpfs. `program` itself is run by its path after the
/// mounts, so it must not live under `/run`.
pub(crate) fn enter_bridge(dir: &OsStr, program: &OsStr, args: &[OsString]) -> Fault {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let held = match fs::File::open(dir) {
        Ok(held) => held,
        Err(error) => return Fault::io(format!("opening {}", dir.to_string_lossy()))(error),
    };
    let source = OsString::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        held.as_raw_fd()
    ));
    let steps = mount(
        &["-t", "tmpfs", "tmpfs", "/run"].map(OsStr::new),
        "mounting a tmpfs on /run",
    )
    .and_then(|()| {
        fs::create_dir_all(BRIDGE_SOCKET_DIR)
            .map_err(Fault::io(format!("creating {BRIDGE_SOCKET_DIR}")))
    })
    .and_then(|()| {
        mount(
            &[
                OsStr::new("--bind"),
                source.as_os_str(),
                OsStr::new(BRIDGE_SOCKET_DIR),
            ],
            "binding the socket directory",
        )
    });
    match steps {
        Err(fault) => fault,
        Ok(()) => Fault::io(format!("running {}", program.display()))(
            Command::new(program).args(args).arg("bridge").exec(),
        ),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn routes(message: &str) -> usize {
        message.matches("\"app_id\"").count()
    }

    #[test]
    fn a_table_that_fills_the_limit_exactly_keeps_its_last_route() {
        let empty = proxy_table_within(7, 0, None);
        // One route is longer than half of this room, so only one fits.
        let one = proxy_table_within(7, empty.len().saturating_add(200), None);
        assert_eq!((routes(&empty), routes(&one)), (0, 1));

        let exact = proxy_table_within(7, one.len(), None);
        let short = proxy_table_within(7, one.len().saturating_sub(1), None);

        assert_eq!((routes(&exact), exact.len()), (1, one.len()));
        assert_eq!(routes(&short), 0);
    }

    const PATIENCE: Duration = Duration::from_secs(2);

    /// How a fake app behind a visitor misbehaves.
    #[derive(Clone, Copy)]
    enum Script {
        /// Answers every request with an empty 200, a handshake too.
        NotSwitched,
        /// Switches, but cuts a plain answer's body short.
        CutShort,
        /// Switches, then sends back other bytes than it got.
        Altered,
        /// Switches, then hangs up.
        HangUp,
        /// Switches, but answers a plain request with an error.
        Failing,
        /// Never answers.
        Silent,
    }

    /// A fake app at the returned address that follows `script`.
    fn serve(script: Script) -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || scripted(&stream, script));
            }
        });
        address
    }

    /// Follows `script` on one connection; errors only end it.
    fn scripted(stream: &TcpStream, script: Script) {
        let mut reading = BufReader::new(stream);
        let mut writing = stream;
        while let Ok(Some(head)) = read_head(&mut reading) {
            let websocket = head.contains("Upgrade: websocket");
            match script {
                Script::NotSwitched => {
                    let _ = writing.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                }
                Script::CutShort if !websocket => {
                    let _ = writing.write_all(b"HTTP/1.1 200 OK\r\n\r\nshort");
                    return;
                }
                Script::Failing if !websocket => {
                    let _ =
                        writing.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
                }
                Script::Altered if websocket => {
                    let _ = writing.write_all(APP_SWITCH.as_bytes());
                    let mut buffer = [0; 1024];
                    while let Ok(read @ 1..) = reading.read(&mut buffer) {
                        let _ = writing.write_all(&vec![b'x'; read]);
                    }
                    return;
                }
                Script::HangUp if websocket => {
                    let _ = writing.write_all(APP_SWITCH.as_bytes());
                    return;
                }
                Script::Silent => {
                    let _ = reading.read_to_end(&mut Vec::new());
                    return;
                }
                _ if websocket => {
                    let _ = writing
                        .write_all(APP_SWITCH.as_bytes())
                        .and_then(|()| io::copy(&mut reading, &mut writing));
                    return;
                }
                _ => {
                    let _ = writing.write_all(&app_answer());
                }
            }
        }
    }

    fn plain(address: SocketAddr, patience: Duration) -> Visitors {
        Visitors {
            address,
            tls: None,
            patience,
        }
    }

    fn wrong_answer(result: Result<Tally, Fault>) -> String {
        match result {
            Err(Fault::WrongAnswer {
                who: "proxy",
                detail,
            }) => detail,
            other => panic!("{other:?}"),
        }
    }

    fn failed_io(result: Result<Tally, Fault>) -> String {
        match result {
            Err(Fault::Io { action, .. }) => action,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_visit_through_a_working_app_counts_every_request_and_message() {
        let port = fake_app().unwrap();
        let tally = visit(&plain(
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            PATIENCE,
        ))
        .unwrap();
        assert_eq!(
            (tally.forwarded, tally.tunneled),
            (u64::from(PROXY_VISITS), u64::from(PROXY_MESSAGES))
        );
    }

    #[test]
    fn a_visit_with_nothing_listening_fails_to_connect() {
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .unwrap();
        assert_eq!(
            failed_io(visit(&plain(closed, PATIENCE))),
            "connecting to the proxy"
        );
    }

    #[test]
    fn a_websocket_that_is_not_switched_is_a_wrong_answer() {
        let detail = wrong_answer(visit(&plain(serve(Script::NotSwitched), PATIENCE)));
        assert!(
            detail.starts_with("expected 101, got Some(\"HTTP/1.1 200"),
            "{detail}"
        );
    }

    #[test]
    fn an_error_in_place_of_the_apps_answer_is_a_wrong_answer() {
        let detail = wrong_answer(visit(&plain(serve(Script::Failing), PATIENCE)));
        assert!(
            detail.starts_with("expected 200, got Some(\"HTTP/1.1 502"),
            "{detail}"
        );
    }

    #[test]
    fn an_answer_cut_short_fails_to_read() {
        assert_eq!(
            failed_io(visit(&plain(serve(Script::CutShort), PATIENCE))),
            "reading an answer through the proxy"
        );
    }

    #[test]
    fn a_websocket_message_that_comes_back_changed_is_a_wrong_answer() {
        assert_eq!(
            wrong_answer(visit(&plain(serve(Script::Altered), PATIENCE))),
            "a WebSocket message came back changed"
        );
    }

    #[test]
    fn a_websocket_that_hangs_up_fails_to_echo() {
        assert_eq!(
            failed_io(visit(&plain(serve(Script::HangUp), PATIENCE))),
            "echoing through a WebSocket"
        );
    }

    #[test]
    fn a_silent_app_fails_to_answer_in_time() {
        assert_eq!(
            failed_io(visit(&plain(
                serve(Script::Silent),
                Duration::from_millis(50)
            ))),
            "reading an answer through the proxy"
        );
    }

    #[test]
    fn the_visitors_address_comes_from_the_proxys_log() {
        let log = format!(
            "x\nINFO {PROXY_SERVING} address=127.0.0.1:8080 tls=false\n\
             INFO {PROXY_SERVING} address=127.0.0.1:8443 tls=true\n"
        );
        for (tls, port) in [(false, 8080), (true, 8443)] {
            assert_eq!(
                visitor_address(&log, tls).unwrap(),
                SocketAddr::from((Ipv4Addr::LOCALHOST, port))
            );
        }
        for log in [
            String::new(),
            format!("INFO {PROXY_SERVING} address=nowhere tls=true\n"),
            "INFO elsewhere address=127.0.0.1:8080 tls=true\n".to_owned(),
            format!("INFO {PROXY_SERVING} address=127.0.0.1:8080 tls=false\n"),
        ] {
            match visitor_address(&log, true) {
                Err(Fault::WrongAnswer {
                    who: "proxy",
                    detail,
                }) => {
                    assert!(detail.ends_with(&log), "{detail}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn forwarding_needs_the_proxy_to_apply_the_table() {
        let dir = private_parent().unwrap();
        let visitors = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
        let missing = dir.path().join("missing.sock");
        assert_eq!(
            failed_io(forwarding(&missing, visitors, PATIENCE)),
            format!("connecting to {}", missing.display())
        );

        // A proxy that answers with a frame longer than any it may send.
        let detail = wrong_answer(forwarding(
            &answering(dir.path(), vec![0xff; 4]),
            visitors,
            PATIENCE,
        ));
        assert!(detail.starts_with("Err(Ipc("), "{detail}");

        // A proxy that kept the table it had.
        let kept = proxy_message(r#"{"applied":{"revision":1,"changed":false}}"#);
        let mut frame = prefix_for(kept.len(), proxy_limits()).unwrap().to_vec();
        frame.extend_from_slice(kept.as_bytes());
        let detail = wrong_answer(forwarding(
            &answering(dir.path(), frame),
            visitors,
            PATIENCE,
        ));
        assert!(detail.contains("changed: false"), "{detail}");
    }

    #[test]
    fn forwarding_fails_when_visitors_cannot_reach_the_proxy() {
        let dir = private_parent().unwrap();
        let applied = proxy_message(r#"{"applied":{"revision":1,"changed":true}}"#);
        let mut frame = prefix_for(applied.len(), proxy_limits()).unwrap().to_vec();
        frame.extend_from_slice(applied.as_bytes());
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .unwrap();

        assert_eq!(
            failed_io(forwarding(&answering(dir.path(), frame), closed, PATIENCE)),
            "connecting to the proxy"
        );
    }

    #[test]
    fn no_patience_at_all_is_refused() {
        // The system takes a timeout of zero for no timeout, so a client
        // without patience would wait for ever.
        let dir = private_parent().unwrap();
        let silent = serve(Script::Silent);
        assert_eq!(
            failed_io(forwarding(
                &answering(dir.path(), Vec::new()),
                silent,
                Duration::ZERO
            )),
            "setting socket timeouts"
        );
        assert_eq!(
            failed_io(visit(&plain(silent, Duration::ZERO))),
            "connecting to the proxy"
        );
        let clients: [Client; 3] = [client, proxy_client, http_client];
        for client in clients {
            assert_eq!(
                failed_io(client(&answering(dir.path(), vec![0]), Duration::ZERO)),
                "setting socket timeouts"
            );
            std::fs::remove_file(dir.path().join("proxy-1.sock")).unwrap();
        }
    }

    #[test]
    fn a_client_without_a_socket_names_it() {
        let dir = private_parent().unwrap();
        let missing = dir.path().join("missing.sock");
        let clients: [Client; 3] = [client, proxy_client, http_client];
        for client in clients {
            assert_eq!(
                failed_io(client(&missing, PATIENCE)),
                format!("connecting to {}", missing.display())
            );
        }
    }

    #[test]
    fn a_message_over_the_limit_is_not_sent() {
        let (mut ours, mut theirs) = UnixStream::pair().unwrap();
        let sent = exchange(
            &mut ours,
            &"x".repeat(PROXY_MAX_FRAME_LEN.saturating_add(1)),
            proxy_limits(),
            Envelope::<ProxyResponse>::from_payload,
        );
        assert!(matches!(sent, Err(Exchange::Ipc(_))), "{sent:?}");

        drop(ours);
        let mut received = Vec::new();
        theirs.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"");
    }

    #[test]
    fn sending_to_a_closed_connection_fails() {
        let closed = || UnixStream::pair().unwrap().0;

        let sent = exchange(
            &mut closed(),
            &proxy_message(r#""status""#),
            proxy_limits(),
            Envelope::<ProxyResponse>::from_payload,
        );
        assert!(matches!(sent, Err(Exchange::Closed)), "{sent:?}");

        assert_eq!(http_status(&mut closed(), "/v1/health"), None);

        let mut visitor: BufReader<Box<dyn Stream>> = BufReader::new(Box::new(closed()));
        let sent = answer(&mut visitor, "GET / HTTP/1.1\r\n\r\n", "200");
        assert_eq!(
            failed_io(sent.map(|()| Tally::default())),
            "sending through the proxy"
        );
    }

    #[test]
    fn a_bridge_that_echoes_nothing_is_given_up_on() {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        // Stopped when it is dropped, not after its minute.
        let bridge = Running {
            child,
            log: String::new(),
        };

        let echoed = echo_load(&bridge, input, output, Duration::from_millis(1));

        assert!(
            matches!(echoed, Err(Fault::NotReady { after }) if after == Duration::from_millis(10)),
            "{echoed:?}"
        );
    }

    #[test]
    fn memory_needs_a_running_process_and_a_field_it_has() {
        let mut running = Running {
            child: Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
            log: String::new(),
        };
        assert!(memory(&running, "VmRSS").is_ok());
        let unknown = memory(&running, "VmNone");
        assert!(matches!(unknown, Err(Fault::Status(_))), "{unknown:?}");

        // `wait` closes its input, which ends it.
        running.child.wait().unwrap();

        let gone = memory(&running, "VmRSS");
        assert!(matches!(gone, Err(Fault::Io { .. })), "{gone:?}");
    }

    #[test]
    fn a_certificate_needs_ascii_names() {
        assert!(certificates(&["münchen.example".to_owned()]).is_err());
    }

    #[test]
    fn forwarding_over_tls_needs_the_proxy_to_store_every_certificate() {
        let dir = private_parent().unwrap();
        let refused = proxy_message(r#""refused""#);
        let mut frame = prefix_for(refused.len(), proxy_limits()).unwrap().to_vec();
        frame.extend_from_slice(refused.as_bytes());

        let detail = wrong_answer(forwarding_tls(
            &answering(dir.path(), frame),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 9)),
            PATIENCE,
        ));

        assert!(detail.contains("Refused"), "{detail}");
    }

    #[test]
    fn forwarding_over_tls_fails_when_visitors_cannot_reach_the_proxy() {
        let dir = private_parent().unwrap();
        let stored = proxy_message(r#""stored""#);
        let mut frame = prefix_for(stored.len(), proxy_limits()).unwrap().to_vec();
        frame.extend_from_slice(stored.as_bytes());
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .unwrap();

        assert_eq!(
            failed_io(forwarding_tls(
                &answering(dir.path(), frame),
                closed,
                PATIENCE
            )),
            "connecting to the proxy"
        );
    }

    #[test]
    fn a_visitor_over_tls_needs_a_handshake_and_a_hostname() {
        let (_, trusting) = certificates(&[APP_HOST.to_owned()]).unwrap();
        let visitors = Visitors {
            address: serve(Script::NotSwitched),
            tls: Some(Arc::new(trusting)),
            patience: Duration::from_millis(50),
        };

        assert!(visitors.connect("not a name").is_err());
        assert_eq!(failed_io(visit(&visitors)), "connecting to the proxy");
    }

    /// A fake proxy's control socket in `dir` that sends `answer` to the
    /// every connection, one after the other.
    fn answering(dir: &Path, answer: Vec<u8>) -> PathBuf {
        let socket = dir.join(format!("proxy-{}.sock", answer.len()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.write_all(&answer);
                let _ = stream.read_to_end(&mut Vec::new());
            }
        });
        socket
    }

    #[test]
    fn a_head_is_read_up_to_its_blank_line_within_its_lines() {
        let read = |bytes: &[u8]| read_head(&mut &bytes[..]).map_err(|error| error.kind());
        assert_eq!(
            read(b"A\r\nB: c\r\n\r\nrest"),
            Ok(Some("A\r\nB: c\r\n\r\n".to_owned()))
        );
        assert_eq!(read(b""), Ok(None));
        assert_eq!(read(b"A\r\nB: c\r\n"), Ok(None));

        let longest = format!("{}\r\n", "A\r\n".repeat(HEAD_LINES - 1));
        assert_eq!(read(longest.as_bytes()), Ok(Some(longest.clone())));
        let longer = format!("A\r\n{longest}");
        assert_eq!(read(longer.as_bytes()), Err(io::ErrorKind::InvalidData));
    }

    #[test]
    fn the_fake_app_answers_with_a_16_kib_body() {
        let answer = app_answer();
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 16384\r\n\r\n";
        assert_eq!(&answer[..head.len()], head);
        assert_eq!(answer[head.len()..], [b'a'; 16 * 1024]);
    }
}
