//! `rakitrad --role agent`: the worker's side of the channel (ADR 0028).
//!
//! No database, no API socket and no Web UI. The agent keeps its
//! credentials and the versions of the desired state in one directory
//! (`--agent-state-dir`), dials main on 443 with the ALPN of ADR 0027 and,
//! while it is connected, answers main's pings. When main is down or the
//! connection drops it keeps what it has and dials again after a growing
//! pause: what a worker runs does not depend on the channel.
//!
//! The directory holds, written by `rakitra join` (7.5):
//!
//! - `main`: where main is, as `host:port`;
//! - `ca.pem`: the internal CA's certificate, the only one main may show;
//! - `worker.pem`: the worker's certificate;
//! - `worker.key`: its private key, readable by its user only;
//! - `desired/`: the versions of the desired state ([`crate::desired`]).

use std::fs;
use std::io::{Read, Write as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rakitra_crypto::WorkerSecretKey;
use rakitra_ipc::helper::{BUILD_ANSWER_TIMEOUT, HelperRequest, HelperResponse};
use rakitra_ipc::proxy::ProxyRequest;
use rakitra_link::{
    Backoff, DiskOutcome, DiskRequest, IDLE_LIMIT, LinkError, Message, Outcome, ProxyOutcome,
    may_relay, send,
};
use rakitra_pki::{RENEW_WITHIN_SECS, WorkerRequest, not_after_of};
use rakitra_runtime::HelperClient;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::deploy::layout::Layout;
use crate::desired::Store;
use crate::proxy_routes::ProxyLink;
use crate::worker_disk::Disks;
use crate::{Ready, Shutdown};

/// The largest credential file read.
const FILE_LIMIT: u64 = 64 * 1024;

/// How long opening the channel may take, TLS and hello together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// What the agent needs to dial main.
pub(crate) struct Credentials {
    /// `host:port`.
    pub(crate) main: String,
    pub(crate) ca_pem: String,
    pub(crate) certificate_pem: String,
    pub(crate) key_pem: SecretString,
}

/// Reads a file of at most [`FILE_LIMIT`] bytes, through no link.
fn read_file(path: &Path, private: bool, owner: u32) -> Result<String> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    ensure!(meta.is_file(), "{} is not a regular file", path.display());
    if private {
        ensure!(
            meta.mode().trailing_zeros() >= 6 && meta.uid() == owner,
            "{} must belong to the user of rakitrad and be readable by it alone (mode 0600)",
            path.display()
        );
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(crate::keys::OPEN_FLAGS)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let opened = file.metadata()?;
    ensure!(
        (opened.dev(), opened.ino()) == (meta.dev(), meta.ino()),
        "{} was replaced while it was read",
        path.display()
    );
    let mut text = String::new();
    file.take(FILE_LIMIT + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        u64::try_from(text.len()).is_ok_and(|len| len <= FILE_LIMIT),
        "{} is too large",
        path.display()
    );
    Ok(text)
}

/// `host:port` with a plain host and a port.
fn address(text: &str) -> Result<String> {
    let text = text.trim();
    let Some((host, port)) = text.rsplit_once(':') else {
        bail!("`main` must be host:port");
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b));
    ensure!(host_ok, "`main` names no usable host");
    ensure!(
        port.parse::<u16>().is_ok_and(|port| port != 0),
        "`main` names no usable port"
    );
    Ok(text.to_owned())
}

impl Credentials {
    /// Reads the credentials in `dir`, as the user `owner`.
    ///
    /// # Errors
    ///
    /// When a file is missing, not a plain file, too large or not
    /// readable, when `worker.key` is open to others or owned by someone
    /// else, and when `main` is not `host:port`.
    pub(crate) fn load(dir: &Path, owner: u32) -> Result<Self> {
        Ok(Self {
            main: address(&read_file(&dir.join("main"), false, owner)?)?,
            ca_pem: read_file(&dir.join("ca.pem"), false, owner)?,
            certificate_pem: read_file(&dir.join("worker.pem"), false, owner)?,
            key_pem: SecretString::from(read_file(&dir.join("worker.key"), true, owner)?),
        })
    }
}

/// Runs the agent until `shutdown` completes.
///
/// # Errors
///
/// When the credentials or the desired-state directory cannot be used.
/// A main that cannot be reached is not an error: it is retried.
pub(crate) async fn run(
    dir: &Path,
    owner: u32,
    proxy: Option<ProxyLink>,
    ready: Ready,
    shutdown: Shutdown,
) -> Result<()> {
    let state_dir = dir.to_owned();
    let (dir, store_dir): (PathBuf, PathBuf) = (dir.to_owned(), dir.join("desired"));
    let (credentials, store) = tokio::task::spawn_blocking(move || {
        let credentials = Credentials::load(&dir, owner)?;
        let store = Store::open(&store_dir)?;
        Ok::<_, anyhow::Error>((credentials, store))
    })
    .await
    .context("reading the agent's state")??;
    let (mut credentials, mut config) = {
        let config = rakitra_link::client_config(
            &credentials.ca_pem,
            &credentials.certificate_pem,
            credentials.key_pem.expose_secret(),
        )
        .context("the agent's credentials do not fit together")?;
        (credentials, config)
    };
    let key = {
        let dir = state_dir.clone();
        tokio::task::spawn_blocking(move || load_box_key(&dir, owner))
            .await
            .context("reading the agent's box key")??
    };
    let disks = Arc::new(Disks::new(Layout::installed(&state_dir), key));
    let kept = store.latest()?.map(|desired| desired.version);
    info!(main = %credentials.main, desired = ?kept, "rakitrad agent started");
    ready();
    let agent = format!("rakitrad/{}", env!("CARGO_PKG_VERSION"));
    let helper = Arc::new(HelperClient::default());
    let proxy = proxy.map(Arc::new);
    let mut backoff = Backoff::new();
    let mut shutdown = shutdown;
    loop {
        // A renewed certificate is on disk by now: read the credentials
        // again, and keep the ones in hand when they cannot be used.
        let reloaded = {
            let dir = state_dir.clone();
            tokio::task::spawn_blocking(move || reload(&dir, owner))
                .await
                .context("reading the agent's credentials")?
        };
        match reloaded {
            Ok((fresh, fresh_config)) => (credentials, config) = (fresh, fresh_config),
            Err(error) => warn!(%error, "the agent's credentials could not be read again"),
        }
        let renewing = renewal(&state_dir, &credentials, unix_secs());
        let attempt = async {
            let opened = rakitra_link::connect(
                &credentials.main,
                Arc::clone(&config),
                &agent,
                CONNECT_TIMEOUT,
            )
            .await;
            match opened {
                Ok(channel) => {
                    backoff.reset();
                    info!("connected to main");
                    let ended = answer_renewing(
                        channel,
                        Arc::clone(&helper),
                        Arc::clone(&disks),
                        proxy.clone(),
                        renewing,
                    )
                    .await;
                    warn!(reason = %ended, "the channel to main ended");
                }
                Err(error) => warn!(%error, "connecting to main failed"),
            }
            sleep(backoff.next_wait()).await;
        };
        tokio::select! {
            () = &mut shutdown => break,
            () = attempt => {}
        }
    }
    info!("rakitrad agent stopping");
    Ok(())
}

/// The credentials in `dir` and the TLS configuration they make.
fn reload(dir: &Path, owner: u32) -> Result<(Credentials, Arc<rustls::ClientConfig>)> {
    let credentials = Credentials::load(dir, owner)?;
    let config = rakitra_link::client_config(
        &credentials.ca_pem,
        &credentials.certificate_pem,
        credentials.key_pem.expose_secret(),
    )
    .context("the agent's credentials do not fit together")?;
    Ok((credentials, config))
}

/// Seconds since the Unix epoch.
fn unix_secs() -> i64 {
    crate::now_unix_ms().div_euclid(1000)
}

/// What the agent needs to ask for a new certificate and keep the answer
/// (ADR 0038).
struct Renewing {
    dir: PathBuf,
    csr_pem: String,
    ca_pem: String,
    key_pem: SecretString,
}

/// A renewal, when the certificate in `credentials` ends within
/// [`RENEW_WITHIN_SECS`] of `now_secs`. A certificate that cannot be read
/// or a key that makes no request is not renewed: the connection will fail
/// on its own account.
fn renewal(dir: &Path, credentials: &Credentials, now_secs: i64) -> Option<Renewing> {
    let not_after = not_after_of(&credentials.certificate_pem).ok()?;
    if not_after.saturating_sub(now_secs) > RENEW_WITHIN_SECS {
        return None;
    }
    let csr_pem = WorkerRequest::renewal(credentials.key_pem.expose_secret()).ok()?;
    Some(Renewing {
        dir: dir.to_owned(),
        csr_pem,
        ca_pem: credentials.ca_pem.clone(),
        key_pem: credentials.key_pem.clone(),
    })
}

/// Checks the certificate main sent and replaces `worker.pem` with it: the
/// new file is written beside the old one and moved over it, so the old
/// one stays whole if anything fails. The key does not change.
fn install_certificate(renewing: &Renewing, pem: &str) -> Result<()> {
    ensure!(
        u64::try_from(pem.len()).is_ok_and(|len| len <= FILE_LIMIT),
        "the new certificate is too large"
    );
    not_after_of(pem).map_err(|error| anyhow::anyhow!("the new certificate: {error}"))?;
    rakitra_link::client_config(&renewing.ca_pem, pem, renewing.key_pem.expose_secret())
        .context("the new certificate does not fit the key and the CA")?;
    let (target, scratch) = (
        renewing.dir.join("worker.pem"),
        renewing.dir.join("worker.pem.new"),
    );
    match fs::remove_file(&scratch) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("clearing an earlier renewal"),
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(crate::keys::OPEN_FLAGS)
        .open(&scratch)
        .context("creating the new certificate file")?;
    file.write_all(pem.as_bytes())
        .and_then(|()| file.sync_all())
        .context("writing the new certificate")?;
    fs::rename(&scratch, &target).context("replacing worker.pem")?;
    Ok(())
}

/// Reads `box.key`, the worker's private key for secrets (ADR 0029): 64
/// lowercase hex digits, readable by the user of `rakitrad` alone. `None`
/// when the file is not there: a worker without it refuses every secret.
fn load_box_key(dir: &Path, owner: u32) -> Result<Option<WorkerSecretKey>> {
    let path = dir.join("box.key");
    if !path.exists() {
        return Ok(None);
    }
    let text = SecretString::from(read_file(&path, true, owner)?);
    let key = WorkerSecretKey::from_hex(text.expose_secret().trim())
        .map_err(|_| anyhow::anyhow!("{} is not a key", path.display()))?;
    Ok(Some(key))
}

/// How long the agent waits for its proxy to answer a call of main's.
const PROXY_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// How many of main's calls the agent works on at once.
const RELAYED_AT_ONCE: usize = 4;

/// How many reads and writes of terminals run together. Apart from the
/// others, since each open terminal keeps a read waiting.
const TERMINAL_CALLS_AT_ONCE: usize = 8;

/// Whatever answers main's calls: `rakitra-helper`, or a stand-in in tests.
pub(crate) trait Helper: Send + Sync + 'static {
    /// Carries out `request`; `None` when the helper cannot be reached.
    fn ask(
        &self,
        request: HelperRequest,
    ) -> impl std::future::Future<Output = Option<HelperResponse>> + Send;
}

impl Helper for HelperClient {
    async fn ask(&self, request: HelperRequest) -> Option<HelperResponse> {
        HelperClient::ask(self, request).await.ok()
    }
}

async fn write_to_main<W>(writer: &mut W, message: &Message) -> Result<(), LinkError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    tokio::time::timeout(IDLE_LIMIT, send(writer, message))
        .await
        .map_err(|_| LinkError::TimedOut(IDLE_LIMIT))?
}

/// Answers main on an open channel until it ends; why it ended.
///
/// Pings are answered at once. A call is passed on to the helper unless
/// [`may_relay`] says no; up to [`RELAYED_AT_ONCE`] run together and the
/// next is answered `busy`, so a slow build never holds up the heartbeat.
#[cfg(test)]
async fn answer<S, H>(
    channel: S,
    helper: Arc<H>,
    disks: Arc<Disks>,
    proxy: Option<Arc<ProxyLink>>,
) -> LinkError
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    H: Helper,
{
    answer_renewing(channel, helper, disks, proxy, None).await
}

/// Starts a call of main's on the helper, or answers at once when it may not
/// be relayed or no slot is free. `None`: the answer comes later, on `answers`.
fn relay_call<H: Helper>(
    id: u64,
    request: HelperRequest,
    permits: &Arc<tokio::sync::Semaphore>,
    helper: &Arc<H>,
    answers: &tokio::sync::mpsc::Sender<Message>,
) -> Option<Message> {
    if !may_relay(&request) {
        return Some(Message::Reply {
            id,
            outcome: Outcome::NotAllowed,
        });
    }
    let Ok(permit) = Arc::clone(permits).try_acquire_owned() else {
        return Some(Message::Reply {
            id,
            outcome: Outcome::Busy,
        });
    };
    let (helper, answers) = (Arc::clone(helper), answers.clone());
    tokio::spawn(async move {
        let outcome = match tokio::time::timeout(BUILD_ANSWER_TIMEOUT, helper.ask(request)).await {
            Ok(Some(response)) => Outcome::Answered { response },
            _ => Outcome::Unavailable,
        };
        drop(permit);
        // Main may be gone by now.
        let _ = answers.send(Message::Reply { id, outcome }).await;
    });
    None
}

/// Starts a disk task, or answers `Busy` when no slot is free.
fn relay_work(
    id: u64,
    request: DiskRequest,
    permits: &Arc<tokio::sync::Semaphore>,
    disks: &Arc<Disks>,
    answers: &tokio::sync::mpsc::Sender<Message>,
) -> Option<Message> {
    let Ok(permit) = Arc::clone(permits).try_acquire_owned() else {
        return Some(Message::Worked {
            id,
            outcome: DiskOutcome::Busy,
        });
    };
    let (disks, answers) = (Arc::clone(disks), answers.clone());
    tokio::spawn(async move {
        let outcome = disks.run_async(request).await;
        drop(permit);
        let _ = answers.send(Message::Worked { id, outcome }).await;
    });
    None
}

/// Starts a call on the proxy's socket, or answers at once when there is no
/// proxy or no slot is free.
fn relay_proxy(
    id: u64,
    request: ProxyRequest,
    permits: &Arc<tokio::sync::Semaphore>,
    proxy: Option<&Arc<ProxyLink>>,
    answers: &tokio::sync::mpsc::Sender<Message>,
) -> Option<Message> {
    let Some(link) = proxy else {
        return Some(Message::Proxied {
            id,
            outcome: ProxyOutcome::Unavailable,
        });
    };
    let Ok(permit) = Arc::clone(permits).try_acquire_owned() else {
        return Some(Message::Proxied {
            id,
            outcome: ProxyOutcome::Busy,
        });
    };
    let (link, answers) = (Arc::clone(link), answers.clone());
    tokio::spawn(async move {
        let outcome = match tokio::time::timeout(PROXY_ANSWER_TIMEOUT, link.ask(request)).await {
            Ok(Ok(response)) => ProxyOutcome::Answered { response },
            _ => ProxyOutcome::Unavailable,
        };
        drop(permit);
        let _ = answers.send(Message::Proxied { id, outcome }).await;
    });
    None
}

/// Keeps the certificate main sent, if it sent one.
async fn install_renewed(asked: Renewing, certificate_pem: Option<String>) {
    let Some(pem) = certificate_pem else {
        warn!("main declined to renew the worker's certificate");
        return;
    };
    match tokio::task::spawn_blocking(move || install_certificate(&asked, &pem)).await {
        Ok(Ok(())) => info!("the worker's certificate was renewed"),
        Ok(Err(error)) => warn!(%error, "the renewed certificate was not kept"),
        Err(error) => warn!(%error, "installing the renewed certificate failed"),
    }
}

/// [`answer`], asking main once for a new certificate when `renewing` is
/// given. The new one is written to disk and used from the next connection:
/// the open channel runs on the old one, which stays valid.
async fn answer_renewing<S, H>(
    channel: S,
    helper: Arc<H>,
    disks: Arc<Disks>,
    proxy: Option<Arc<ProxyLink>>,
    mut renewing: Option<Renewing>,
) -> LinkError
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    H: Helper,
{
    let (reader, mut writer) = tokio::io::split(channel);
    // `receive` is not cancel-safe, so one task owns the reading.
    let (inbox, mut messages) = tokio::sync::mpsc::channel(8);
    let reading = tokio::spawn(crate::agent_endpoint::read_messages(reader, inbox));
    let at_once = RELAYED_AT_ONCE.saturating_add(TERMINAL_CALLS_AT_ONCE);
    let (answers, mut finished) = tokio::sync::mpsc::channel(at_once.saturating_mul(2));
    let permits = Arc::new(tokio::sync::Semaphore::new(RELAYED_AT_ONCE));
    let terminal_permits = Arc::new(tokio::sync::Semaphore::new(TERMINAL_CALLS_AT_ONCE));
    if let Some(due) = &renewing {
        let ask = Message::Renew {
            csr_pem: due.csr_pem.clone(),
        };
        if let Err(error) = write_to_main(&mut writer, &ask).await {
            reading.abort();
            return error;
        }
    }
    let ended = loop {
        // What goes to main: the answer to a message of main's, or the
        // answer of a call that has finished.
        let message = tokio::select! {
            received = messages.recv() => match received {
                Some(Ok(message)) => Some(message),
                Some(Err(error)) => break error,
                None => break LinkError::Unexpected,
            },
            Some(reply) = finished.recv() => {
                if let Err(error) = write_to_main(&mut writer, &reply).await {
                    break error;
                }
                continue;
            }
        };
        let Some(message) = message else { continue };
        let outgoing = match message {
            Message::Ping { seq } => Message::Pong { seq },
            Message::Pong { .. } => continue,
            Message::Call { id, request } => match disks.open_item(request) {
                None => Message::Reply {
                    id,
                    outcome: Outcome::NotAllowed,
                },
                Some(request) => {
                    let slots = match request {
                        HelperRequest::ReadTerminal { .. }
                        | HelperRequest::WriteTerminal { .. } => &terminal_permits,
                        _ => &permits,
                    };
                    match relay_call(id, request, slots, &helper, &answers) {
                        Some(reply) => reply,
                        None => continue,
                    }
                }
            },
            Message::Work { id, request } => {
                match relay_work(id, request, &permits, &disks, &answers) {
                    Some(reply) => reply,
                    None => continue,
                }
            }
            Message::Proxy { id, request } => {
                match relay_proxy(id, request, &permits, proxy.as_ref(), &answers) {
                    Some(reply) => reply,
                    None => continue,
                }
            }
            Message::Renewed { certificate_pem } => {
                // Only an answer to a request of ours.
                let Some(asked) = renewing.take() else {
                    break LinkError::Unexpected;
                };
                install_renewed(asked, certificate_pem).await;
                continue;
            }
            _ => break LinkError::Unexpected,
        };
        if let Err(error) = write_to_main(&mut writer, &outgoing).await {
            break error;
        }
    };
    reading.abort();
    ended
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt;

    use rakitra_link::receive;

    use super::*;

    fn write(dir: &Path, name: &str, text: &str, mode: u32) {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn me() -> u32 {
        crate::server::tests::own_uid()
    }

    fn state() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "main", "main.example.com:443\n", 0o644);
        write(dir.path(), "ca.pem", "ca", 0o644);
        write(dir.path(), "worker.pem", "cert", 0o644);
        write(dir.path(), "worker.key", "key", 0o600);
        dir
    }

    #[test]
    fn the_credentials_are_read() {
        rakitra_testkit::log::init();
        let dir = state();

        let credentials = Credentials::load(dir.path(), me()).unwrap();

        assert_eq!(credentials.main, "main.example.com:443");
        assert_eq!(credentials.ca_pem, "ca");
        assert_eq!(credentials.certificate_pem, "cert");
        assert_eq!(credentials.key_pem.expose_secret(), "key");
    }

    #[test]
    fn a_key_open_to_others_is_refused() {
        rakitra_testkit::log::init();
        let dir = state();
        write(dir.path(), "worker.key", "key", 0o640);

        let error = Credentials::load(dir.path(), me()).err().unwrap();

        assert!(format!("{error:#}").contains("0600"), "{error:#}");
    }

    #[test]
    fn a_key_of_another_user_is_refused() {
        rakitra_testkit::log::init();
        let dir = state();

        assert!(Credentials::load(dir.path(), me() + 1).is_err());
    }

    #[test]
    fn a_missing_file_is_named() {
        rakitra_testkit::log::init();
        let dir = state();
        fs::remove_file(dir.path().join("ca.pem")).unwrap();

        let error = Credentials::load(dir.path(), me()).err().unwrap();

        assert!(format!("{error:#}").contains("ca.pem"), "{error:#}");
    }

    #[test]
    fn a_link_is_not_a_credential() {
        rakitra_testkit::log::init();
        let dir = state();
        fs::remove_file(dir.path().join("ca.pem")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("worker.pem"), dir.path().join("ca.pem"))
            .unwrap();

        assert!(Credentials::load(dir.path(), me()).is_err());
    }

    #[test]
    fn an_oversized_file_is_refused() {
        rakitra_testkit::log::init();
        let dir = state();
        write(
            dir.path(),
            "ca.pem",
            &"a".repeat(usize::try_from(FILE_LIMIT).unwrap() + 1),
            0o644,
        );

        assert!(Credentials::load(dir.path(), me()).is_err());
    }

    #[test]
    fn addresses_need_a_host_and_a_port() {
        rakitra_testkit::log::init();
        assert_eq!(address("a.b:443\n").unwrap(), "a.b:443");
        assert_eq!(address("10.0.0.1:8443").unwrap(), "10.0.0.1:8443");
        for bad in [
            "",
            "a.b",
            ":443",
            "a.b:0",
            "a.b:70000",
            "a b:443",
            "a/b:443",
            "a.b:x",
        ] {
            assert!(address(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_host_name_longer_than_a_name_can_be_is_refused() {
        rakitra_testkit::log::init();
        let longest = "a".repeat(253);
        assert!(address(&format!("{longest}:443")).is_ok());
        assert!(address(&format!("{longest}a:443")).is_err());
    }

    /// A state directory for a worker `edge-1` of `ca`, and main's server
    /// configuration, listening on a local port.
    fn world() -> (
        tempfile::TempDir,
        tokio::net::TcpListener,
        tokio_rustls::TlsAcceptor,
    ) {
        let now = crate::now_unix_ms() / 1000;
        let (ca, _key) = rakitra_pki::Ca::generate(now).unwrap();
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let request = rakitra_pki::WorkerRequest::generate(&name).unwrap();
        let issued = ca.sign_worker(&request.csr_pem, &name, now).unwrap();
        let (main_cert, main_key) = ca.issue_endpoint(rakitra_link::SERVER_NAME, now).unwrap();
        let server =
            rakitra_link::server_config(ca.certificate_pem(), &main_cert, &main_key).unwrap();
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "main", &format!("127.0.0.1:{port}"), 0o644);
        write(dir.path(), "ca.pem", ca.certificate_pem(), 0o644);
        write(dir.path(), "worker.pem", &issued.certificate_pem, 0o644);
        write(dir.path(), "worker.key", &request.key_pem, 0o600);
        (
            dir,
            tokio::net::TcpListener::from_std(std_listener).unwrap(),
            tokio_rustls::TlsAcceptor::from(server),
        )
    }

    #[tokio::test]
    async fn the_agent_connects_answers_pings_and_stops_on_request() {
        rakitra_testkit::log::init();
        let (dir, listener, acceptor) = world();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let state = dir.path().to_owned();
        let agent = tokio::spawn(async move {
            run(
                &state,
                me(),
                None,
                Box::new(|| {}),
                Box::pin(async {
                    let _ = stopped.await;
                }),
            )
            .await
        });

        let (tcp, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.unwrap();
        let hello = rakitra_link::accept_hello(&mut tls, 1).await.unwrap();
        send(&mut tls, &Message::Ping { seq: 9 }).await.unwrap();
        let answer = receive(&mut tls).await.unwrap();

        assert!(hello.starts_with("rakitrad/"), "{hello}");
        assert_eq!(answer, Message::Pong { seq: 9 });
        stop.send(()).unwrap();
        agent.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn the_agent_dials_again_after_the_channel_drops() {
        rakitra_testkit::log::init();
        let (dir, listener, acceptor) = world();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let state = dir.path().to_owned();
        let agent = tokio::spawn(async move {
            run(
                &state,
                me(),
                None,
                Box::new(|| {}),
                Box::pin(async {
                    let _ = stopped.await;
                }),
            )
            .await
        });

        let (tcp, _) = listener.accept().await.unwrap();
        drop(acceptor.accept(tcp).await.unwrap());
        let (tcp, _) = listener.accept().await.unwrap();
        let mut second = acceptor.accept(tcp).await.unwrap();

        assert!(rakitra_link::accept_hello(&mut second, 1).await.is_ok());
        stop.send(()).unwrap();
        agent.await.unwrap().unwrap();
    }

    /// A helper that answers `pong` after `delay`, and counts what it was
    /// asked.
    struct Fake {
        asked: std::sync::Mutex<Vec<HelperRequest>>,
        delay: Duration,
        gone: bool,
    }

    impl Helper for Fake {
        async fn ask(&self, request: HelperRequest) -> Option<HelperResponse> {
            self.asked.lock().unwrap().push(request);
            tokio::time::sleep(self.delay).await;
            (!self.gone).then_some(HelperResponse::Pong)
        }
    }

    fn fake(delay: Duration, gone: bool) -> Arc<Fake> {
        Arc::new(Fake {
            asked: std::sync::Mutex::new(Vec::new()),
            delay,
            gone,
        })
    }

    fn layout_in(root: &Path) -> Layout {
        Layout {
            apps: root.join("apps"),
            units: root.join("units"),
            env_staging: root.join("env-staging"),
            toolchains: root.join("toolchains"),
            build_cache: root.join("cache"),
        }
    }

    /// Disks that are not there: for tests that never touch the disk.
    fn nowhere() -> Arc<Disks> {
        Arc::new(Disks::new(layout_in(Path::new("/nonexistent")), None))
    }

    async fn call(main: &mut tokio::io::DuplexStream, id: u64, request: HelperRequest) {
        send(main, &Message::Call { id, request }).await.unwrap();
    }

    #[tokio::test]
    async fn a_call_is_passed_to_the_helper_and_answered() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        let helper = fake(Duration::ZERO, false);
        tokio::spawn(answer(worker, Arc::clone(&helper), nowhere(), None));

        call(&mut main, 5, HelperRequest::Version).await;

        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Reply {
                id: 5,
                outcome: Outcome::Answered {
                    response: HelperResponse::Pong
                }
            }
        );
        assert_eq!(*helper.asked.lock().unwrap(), [HelperRequest::Version]);
    }

    #[tokio::test]
    async fn the_firewall_never_travels_the_channel() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        let helper = fake(Duration::ZERO, false);
        tokio::spawn(answer(worker, Arc::clone(&helper), nowhere(), None));

        call(&mut main, 1, HelperRequest::ConfirmFirewall).await;

        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Reply {
                id: 1,
                outcome: Outcome::NotAllowed
            }
        );
        assert!(helper.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_helper_that_cannot_be_reached_is_unavailable() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        tokio::spawn(answer(worker, fake(Duration::ZERO, true), nowhere(), None));

        call(&mut main, 2, HelperRequest::Ping).await;

        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Reply {
                id: 2,
                outcome: Outcome::Unavailable
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn too_many_calls_at_once_are_busy_and_pings_still_get_answered() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(64 * 1024);
        tokio::spawn(answer(
            worker,
            fake(Duration::from_secs(60), false),
            nowhere(),
            None,
        ));
        for id in 0..=u64::try_from(RELAYED_AT_ONCE).unwrap() {
            call(&mut main, id, HelperRequest::Ping).await;
        }
        send(&mut main, &Message::Ping { seq: 3 }).await.unwrap();

        let first = receive(&mut main).await.unwrap();
        let second = receive(&mut main).await.unwrap();

        let busy = Message::Reply {
            id: u64::try_from(RELAYED_AT_ONCE).unwrap(),
            outcome: Outcome::Busy,
        };
        assert_eq!(first, busy);
        assert_eq!(second, Message::Pong { seq: 3 });
    }

    #[tokio::test]
    async fn a_message_only_the_worker_sends_ends_the_channel() {
        rakitra_testkit::log::init();
        for message in [
            Message::Reply {
                id: 1,
                outcome: Outcome::Busy,
            },
            Message::Welcome {
                version: 2,
                unix_ms: 0,
            },
        ] {
            let (mut main, worker) = tokio::io::duplex(16 * 1024);
            let ended = tokio::spawn(answer(worker, fake(Duration::ZERO, false), nowhere(), None));

            send(&mut main, &message).await.unwrap();

            assert!(matches!(ended.await.unwrap(), LinkError::Unexpected));
        }
    }

    #[tokio::test]
    async fn disk_work_is_done_on_the_workers_own_layout() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("apps/shop")).unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        tokio::spawn(answer(worker, fake(Duration::ZERO, false), disks, None));

        send(
            &mut main,
            &Message::Work {
                id: 9,
                request: rakitra_link::DiskRequest::Apps,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Worked {
                id: 9,
                outcome: DiskOutcome::Names {
                    names: vec!["shop".to_owned()]
                }
            }
        );
    }

    #[tokio::test]
    async fn disk_work_that_cannot_be_done_says_so_without_ending_the_channel() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        tokio::spawn(answer(worker, fake(Duration::ZERO, false), nowhere(), None));

        send(
            &mut main,
            &Message::Work {
                id: 1,
                request: rakitra_link::DiskRequest::RemoveCurrent {
                    app: "Not An App!".to_owned(),
                },
            },
        )
        .await
        .unwrap();
        let first = receive(&mut main).await.unwrap();
        send(&mut main, &Message::Ping { seq: 4 }).await.unwrap();

        assert!(matches!(
            first,
            Message::Worked {
                id: 1,
                outcome: DiskOutcome::Failed { .. }
            }
        ));
        assert_eq!(receive(&mut main).await.unwrap(), Message::Pong { seq: 4 });
    }

    #[test]
    fn the_credential_files_are_read_up_to_64_kib() {
        assert_eq!(FILE_LIMIT, 65_536);
    }

    #[test]
    fn the_time_is_in_seconds_since_the_epoch() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let read = u64::try_from(unix_secs()).unwrap();
        assert!(read.abs_diff(now) <= 5, "{read} {now}");
    }

    #[tokio::test]
    async fn a_pong_is_taken_without_an_answer() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        let ended = tokio::spawn(answer(worker, fake(Duration::ZERO, false), nowhere(), None));

        send(&mut main, &Message::Pong { seq: 1 }).await.unwrap();
        send(&mut main, &Message::Ping { seq: 2 }).await.unwrap();

        assert_eq!(receive(&mut main).await.unwrap(), Message::Pong { seq: 2 });
        ended.abort();
    }

    #[tokio::test]
    async fn the_real_helper_client_answers_through_the_trait() {
        use rakitra_ipc::helper::helper_limits;
        use rakitra_ipc::{Envelope, receive as receive_frame, send as send_frame};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request: Envelope<HelperRequest> =
                receive_frame(&mut stream, helper_limits()).await.unwrap();
            let reply = Envelope::new(request.id(), HelperResponse::Pong);
            send_frame(&mut stream, &reply, helper_limits())
                .await
                .unwrap();
        });
        let client = HelperClient::expecting_uid(socket.clone(), me());

        assert_eq!(
            Helper::ask(&client, HelperRequest::Ping).await,
            Some(HelperResponse::Pong)
        );
        serving.await.unwrap();
        let gone = HelperClient::expecting_uid(dir.path().join("none.sock"), me());
        assert_eq!(Helper::ask(&gone, HelperRequest::Ping).await, None);
    }

    #[tokio::test]
    async fn a_proxy_that_answers_is_relayed_and_one_that_does_not_is_unavailable() {
        use rakitra_ipc::proxy::{ProxyResponse, proxy_limits};
        use rakitra_ipc::{Envelope, receive as receive_frame, send as send_frame};

        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("proxy.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request: Envelope<ProxyRequest> =
                receive_frame(&mut stream, proxy_limits()).await.unwrap();
            let reply = Envelope::new(
                request.id(),
                ProxyResponse::Status {
                    revision: None,
                    routes: 3,
                },
            );
            send_frame(&mut stream, &reply, proxy_limits())
                .await
                .unwrap();
        });
        let link = Arc::new(ProxyLink {
            socket: socket.clone(),
            uid: me(),
        });
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        tokio::spawn(answer(
            worker,
            fake(Duration::ZERO, false),
            nowhere(),
            Some(Arc::clone(&link)),
        ));

        send(
            &mut main,
            &Message::Proxy {
                id: 1,
                request: ProxyRequest::Status,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Proxied {
                id: 1,
                outcome: ProxyOutcome::Answered {
                    response: ProxyResponse::Status {
                        revision: None,
                        routes: 3
                    }
                }
            }
        );
        serving.await.unwrap();

        // Nobody listens any more.
        send(
            &mut main,
            &Message::Proxy {
                id: 2,
                request: ProxyRequest::Status,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Proxied {
                id: 2,
                outcome: ProxyOutcome::Unavailable
            }
        );
    }

    #[tokio::test]
    async fn a_proxy_call_without_a_proxy_is_unavailable() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        tokio::spawn(answer(worker, fake(Duration::ZERO, false), nowhere(), None));

        send(
            &mut main,
            &Message::Proxy {
                id: 9,
                request: rakitra_ipc::proxy::ProxyRequest::Status,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Proxied {
                id: 9,
                outcome: ProxyOutcome::Unavailable
            }
        );
    }

    #[tokio::test]
    async fn work_and_proxy_calls_are_turned_away_when_no_slot_is_free() {
        rakitra_testkit::log::init();
        let none = Arc::new(tokio::sync::Semaphore::new(0));
        let (answers, _unread) = tokio::sync::mpsc::channel(1);
        let link = Arc::new(ProxyLink {
            socket: PathBuf::from("/nonexistent/proxy.sock"),
            uid: 1,
        });

        let work = relay_work(
            3,
            rakitra_link::DiskRequest::Apps,
            &none,
            &nowhere(),
            &answers,
        );
        let proxied = relay_proxy(
            4,
            rakitra_ipc::proxy::ProxyRequest::Status,
            &none,
            Some(&link),
            &answers,
        );

        assert_eq!(
            work,
            Some(Message::Worked {
                id: 3,
                outcome: DiskOutcome::Busy
            })
        );
        assert_eq!(
            proxied,
            Some(Message::Proxied {
                id: 4,
                outcome: ProxyOutcome::Busy
            })
        );
    }

    #[tokio::test]
    async fn a_main_that_hangs_up_before_the_answer_ends_the_channel() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        send(&mut main, &Message::Ping { seq: 1 }).await.unwrap();
        drop(main);

        let ended = answer(worker, fake(Duration::ZERO, false), nowhere(), None).await;

        assert!(
            !ended.to_string().is_empty(),
            "the channel says why it ended"
        );
    }

    #[tokio::test]
    async fn a_renewal_cannot_be_asked_of_a_main_that_is_gone() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, _ca, _request) = enrolled(issued_at);
        let renewing = due(dir.path(), issued_at + rakitra_pki::WORKER_VALIDITY_SECS);
        let (main, worker) = tokio::io::duplex(16 * 1024);
        drop(main);

        let ended = answer_renewing(
            worker,
            fake(Duration::ZERO, false),
            nowhere(),
            None,
            renewing,
        )
        .await;

        assert_ne!(ended.to_string(), "");
    }

    #[tokio::test]
    async fn a_proxy_that_cannot_be_reached_is_unavailable() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        let link = ProxyLink {
            socket: PathBuf::from("/nonexistent/proxy.sock"),
            uid: 1,
        };
        tokio::spawn(answer(
            worker,
            fake(Duration::ZERO, false),
            nowhere(),
            Some(Arc::new(link)),
        ));

        send(
            &mut main,
            &Message::Proxy {
                id: 2,
                request: rakitra_ipc::proxy::ProxyRequest::Status,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            receive(&mut main).await.unwrap(),
            Message::Proxied {
                id: 2,
                outcome: ProxyOutcome::Unavailable
            }
        );
    }

    #[test]
    fn a_box_key_is_read_only_when_it_is_private() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let owner = std::fs::metadata(dir.path()).unwrap().uid();
        assert!(load_box_key(dir.path(), owner).unwrap().is_none());
        let key = WorkerSecretKey::generate().unwrap();
        let hex = key.to_bytes().iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });

        write(dir.path(), "box.key", &format!("{hex}\n"), 0o644);
        assert!(load_box_key(dir.path(), owner).is_err());
        write(dir.path(), "box.key", &format!("{hex}\n"), 0o600);
        assert!(load_box_key(dir.path(), owner).unwrap().is_some());
        write(dir.path(), "box.key", "not a key", 0o600);
        assert!(load_box_key(dir.path(), owner).is_err());
    }

    const DAY: i64 = 24 * 3600;

    /// A worker `edge-1` with a certificate issued at `issued_at`, in a
    /// state directory, and the CA's certificate.
    fn enrolled(issued_at: i64) -> (tempfile::TempDir, rakitra_pki::Ca, WorkerRequest) {
        let (ca, _key) = rakitra_pki::Ca::generate(issued_at).unwrap();
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let request = WorkerRequest::generate(&name).unwrap();
        let issued = ca.sign_worker(&request.csr_pem, &name, issued_at).unwrap();
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "main", "main.example.com:443\n", 0o644);
        write(dir.path(), "ca.pem", ca.certificate_pem(), 0o644);
        write(dir.path(), "worker.pem", &issued.certificate_pem, 0o644);
        write(dir.path(), "worker.key", &request.key_pem, 0o600);
        (dir, ca, request)
    }

    fn due(dir: &Path, now_secs: i64) -> Option<Renewing> {
        renewal(dir, &Credentials::load(dir, me()).unwrap(), now_secs)
    }

    #[test]
    fn a_certificate_is_renewed_only_inside_the_window() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, _ca, _request) = enrolled(issued_at);
        let end = issued_at + rakitra_pki::WORKER_VALIDITY_SECS;

        assert!(due(dir.path(), issued_at).is_none());
        assert!(due(dir.path(), end - RENEW_WITHIN_SECS - 1).is_none());
        assert!(due(dir.path(), end - RENEW_WITHIN_SECS).is_some());
        assert!(due(dir.path(), end + DAY).is_some());
    }

    #[test]
    fn a_certificate_that_cannot_be_read_is_not_renewed() {
        rakitra_testkit::log::init();
        let (dir, _ca, _request) = enrolled(crate::now_unix_ms() / 1000);
        write(dir.path(), "worker.pem", "not a certificate", 0o644);
        let credentials = Credentials::load(dir.path(), me()).unwrap();

        assert!(renewal(dir.path(), &credentials, i64::MAX).is_none());
    }

    #[test]
    fn a_renewed_certificate_replaces_the_old_one_whole() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, ca, request) = enrolled(issued_at);
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let csr = WorkerRequest::renewal(&request.key_pem).unwrap();
        let renewed = ca.sign_worker(&csr, &name, issued_at + 340 * DAY).unwrap();
        let end = issued_at + rakitra_pki::WORKER_VALIDITY_SECS;
        let renewing = due(dir.path(), end).unwrap();

        install_certificate(&renewing, &renewed.certificate_pem).unwrap();

        let kept = fs::read_to_string(dir.path().join("worker.pem")).unwrap();
        assert_eq!(kept, renewed.certificate_pem);
        let mode = fs::metadata(dir.path().join("worker.pem")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o644);
        assert!(!dir.path().join("worker.pem.new").exists());
        assert!(due(dir.path(), end).is_none());
    }

    #[test]
    fn a_bad_certificate_leaves_the_old_one_alone() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, _ca, _request) = enrolled(issued_at);
        let before = fs::read_to_string(dir.path().join("worker.pem")).unwrap();
        let end = issued_at + rakitra_pki::WORKER_VALIDITY_SECS;
        let renewing = due(dir.path(), end).unwrap();
        let huge = "A".repeat(usize::try_from(FILE_LIMIT).unwrap() + 1);

        for bad in ["", "junk", huge.as_str()] {
            assert!(install_certificate(&renewing, bad).is_err(), "{bad:.10?}");
        }

        assert_eq!(
            fs::read_to_string(dir.path().join("worker.pem")).unwrap(),
            before
        );
    }

    #[test]
    fn a_leftover_scratch_file_does_not_block_a_renewal() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, ca, request) = enrolled(issued_at);
        write(dir.path(), "worker.pem.new", "left by a crash", 0o644);
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let csr = WorkerRequest::renewal(&request.key_pem).unwrap();
        let renewed = ca.sign_worker(&csr, &name, issued_at + 340 * DAY).unwrap();
        let renewing = due(dir.path(), issued_at + rakitra_pki::WORKER_VALIDITY_SECS).unwrap();

        install_certificate(&renewing, &renewed.certificate_pem).unwrap();

        assert!(!dir.path().join("worker.pem.new").exists());
    }

    #[tokio::test]
    async fn the_agent_asks_once_and_keeps_the_certificate_main_sends() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, ca, _request) = enrolled(issued_at);
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let renewing = due(dir.path(), issued_at + rakitra_pki::WORKER_VALIDITY_SECS);
        let (mut main, worker) = tokio::io::duplex(64 * 1024);
        tokio::spawn(answer_renewing(
            worker,
            fake(Duration::ZERO, false),
            nowhere(),
            None,
            renewing,
        ));

        let Message::Renew { csr_pem } = receive(&mut main).await.unwrap() else {
            panic!("the agent did not ask to renew");
        };
        let renewed = ca
            .sign_worker(&csr_pem, &name, issued_at + 340 * DAY)
            .unwrap();
        send(
            &mut main,
            &Message::Renewed {
                certificate_pem: Some(renewed.certificate_pem.clone()),
            },
        )
        .await
        .unwrap();
        // A ping, answered after the renewal was handled.
        send(&mut main, &Message::Ping { seq: 1 }).await.unwrap();

        assert_eq!(receive(&mut main).await.unwrap(), Message::Pong { seq: 1 });
        let kept = fs::read_to_string(dir.path().join("worker.pem")).unwrap();
        assert_eq!(kept, renewed.certificate_pem);
    }

    #[tokio::test]
    async fn a_declined_renewal_changes_nothing_and_an_unasked_one_ends_the_channel() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, _ca, _request) = enrolled(issued_at);
        let before = fs::read_to_string(dir.path().join("worker.pem")).unwrap();
        let renewing = due(dir.path(), issued_at + rakitra_pki::WORKER_VALIDITY_SECS);
        let (mut main, worker) = tokio::io::duplex(64 * 1024);
        tokio::spawn(answer_renewing(
            worker,
            fake(Duration::ZERO, false),
            nowhere(),
            None,
            renewing,
        ));
        assert!(matches!(
            receive(&mut main).await.unwrap(),
            Message::Renew { .. }
        ));

        send(
            &mut main,
            &Message::Renewed {
                certificate_pem: None,
            },
        )
        .await
        .unwrap();
        send(&mut main, &Message::Ping { seq: 2 }).await.unwrap();
        assert_eq!(receive(&mut main).await.unwrap(), Message::Pong { seq: 2 });
        // The request is spent: a second answer is not one the agent asked for.
        send(
            &mut main,
            &Message::Renewed {
                certificate_pem: None,
            },
        )
        .await
        .unwrap();

        assert!(receive(&mut main).await.is_err());
        assert_eq!(
            fs::read_to_string(dir.path().join("worker.pem")).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn an_agent_that_did_not_ask_refuses_an_answer() {
        rakitra_testkit::log::init();
        let (mut main, worker) = tokio::io::duplex(16 * 1024);
        tokio::spawn(answer(worker, fake(Duration::ZERO, false), nowhere(), None));

        send(
            &mut main,
            &Message::Renewed {
                certificate_pem: None,
            },
        )
        .await
        .unwrap();

        assert!(receive(&mut main).await.is_err());
    }

    fn run_in(dir: &Path) -> impl std::future::Future<Output = Result<()>> + use<> {
        let dir = dir.to_owned();
        async move {
            run(
                &dir,
                me(),
                None,
                Box::new(|| {}),
                Box::pin(std::future::ready(())),
            )
            .await
        }
    }

    #[tokio::test]
    async fn an_agent_without_credentials_does_not_start() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();

        let error = run_in(dir.path()).await.unwrap_err();

        assert!(format!("{error:#}").contains("main"), "{error:#}");
    }

    #[tokio::test]
    async fn an_agent_whose_credentials_do_not_fit_does_not_start() {
        rakitra_testkit::log::init();
        let dir = state();

        let error = run_in(dir.path()).await.unwrap_err();

        assert!(format!("{error:#}").contains("do not fit"), "{error:#}");
    }

    #[tokio::test]
    async fn an_agent_with_a_box_key_that_is_no_key_does_not_start() {
        rakitra_testkit::log::init();
        let (dir, _listener, _acceptor) = world();
        write(dir.path(), "box.key", "not a key", 0o600);

        let error = run_in(dir.path()).await.unwrap_err();

        assert!(format!("{error:#}").contains("not a key"), "{error:#}");
    }

    #[tokio::test]
    async fn an_agent_with_a_state_directory_it_cannot_use_does_not_start() {
        rakitra_testkit::log::init();
        let (dir, _listener, _acceptor) = world();
        write(dir.path(), "desired", "in the way", 0o600);

        assert!(run_in(dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn an_agent_keeps_dialing_with_what_it_has_when_the_files_turn_bad() {
        rakitra_testkit::log::init();
        let (dir, listener, acceptor) = world();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let state = dir.path().to_owned();
        let agent = tokio::spawn(async move {
            run(
                &state,
                me(),
                None,
                Box::new(|| {}),
                Box::pin(async {
                    let _ = stopped.await;
                }),
            )
            .await
        });
        let (tcp, _) = listener.accept().await.unwrap();
        let first = acceptor.accept(tcp).await.unwrap();
        // The key is opened to others: the next reading is refused.
        fs::set_permissions(
            dir.path().join("worker.key"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        drop(first);

        let (tcp, _) = listener.accept().await.unwrap();
        let mut second = acceptor.accept(tcp).await.unwrap();

        assert!(rakitra_link::accept_hello(&mut second, 1).await.is_ok());
        stop.send(()).unwrap();
        agent.await.unwrap().unwrap();
    }

    #[test]
    fn a_file_that_is_not_text_or_not_a_file_is_refused() {
        rakitra_testkit::log::init();
        let dir = state();
        fs::write(dir.path().join("ca.pem"), [0xff_u8, 0xfe, 0x00]).unwrap();

        let error = Credentials::load(dir.path(), me()).err().unwrap();

        assert!(format!("{error:#}").contains("ca.pem"), "{error:#}");
        fs::remove_file(dir.path().join("ca.pem")).unwrap();
        fs::create_dir(dir.path().join("ca.pem")).unwrap();
        assert!(Credentials::load(dir.path(), me()).is_err());
    }

    #[test]
    fn a_renewal_that_cannot_be_written_leaves_the_old_certificate() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, ca, request) = enrolled(issued_at);
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let csr = WorkerRequest::renewal(&request.key_pem).unwrap();
        let renewed = ca.sign_worker(&csr, &name, issued_at + 340 * DAY).unwrap();
        let before = fs::read_to_string(dir.path().join("worker.pem")).unwrap();
        let renewing = due(dir.path(), issued_at + rakitra_pki::WORKER_VALIDITY_SECS).unwrap();

        // A directory where the scratch file goes: it cannot be cleared.
        fs::create_dir_all(dir.path().join("worker.pem.new/inner")).unwrap();
        let error = install_certificate(&renewing, &renewed.certificate_pem).unwrap_err();
        assert!(format!("{error:#}").contains("clearing"), "{error:#}");
        fs::remove_dir_all(dir.path().join("worker.pem.new")).unwrap();

        // A directory where the certificate goes: it cannot be replaced.
        fs::remove_file(dir.path().join("worker.pem")).unwrap();
        fs::create_dir_all(dir.path().join("worker.pem/inner")).unwrap();
        let error = install_certificate(&renewing, &renewed.certificate_pem).unwrap_err();
        assert!(format!("{error:#}").contains("replacing"), "{error:#}");
        assert_ne!(before, "");

        // A directory that is no longer there: the file cannot be made.
        let gone = Renewing {
            dir: dir.path().join("gone"),
            csr_pem: String::new(),
            ca_pem: renewing.ca_pem.clone(),
            key_pem: renewing.key_pem.clone(),
        };
        let error = install_certificate(&gone, &renewed.certificate_pem).unwrap_err();
        assert!(format!("{error:#}").contains("creating"), "{error:#}");
    }

    #[test]
    fn a_certificate_that_does_not_fit_the_key_is_refused() {
        rakitra_testkit::log::init();
        let issued_at = crate::now_unix_ms() / 1000;
        let (dir, ca, _request) = enrolled(issued_at);
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let other = WorkerRequest::generate(&name).unwrap();
        let strange = ca.sign_worker(&other.csr_pem, &name, issued_at).unwrap();
        let renewing = due(dir.path(), issued_at + rakitra_pki::WORKER_VALIDITY_SECS).unwrap();

        let error = install_certificate(&renewing, &strange.certificate_pem).unwrap_err();

        assert!(format!("{error:#}").contains("does not fit"), "{error:#}");
    }
}
