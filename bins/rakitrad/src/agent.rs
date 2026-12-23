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
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rakitra_link::{Backoff, LinkError, Message, receive, send};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::desired::Store;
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
            meta.mode() & 0o077 == 0 && meta.uid() == owner,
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
pub(crate) async fn run(dir: &Path, owner: u32, ready: Ready, shutdown: Shutdown) -> Result<()> {
    let (dir, store_dir): (PathBuf, PathBuf) = (dir.to_owned(), dir.join("desired"));
    let (credentials, store) = tokio::task::spawn_blocking(move || {
        let credentials = Credentials::load(&dir, owner)?;
        let store = Store::open(&store_dir)?;
        Ok::<_, anyhow::Error>((credentials, store))
    })
    .await
    .context("reading the agent's state")??;
    let config = rakitra_link::client_config(
        &credentials.ca_pem,
        &credentials.certificate_pem,
        credentials.key_pem.expose_secret(),
    )
    .context("the agent's credentials do not fit together")?;
    let kept = store.latest()?.map(|desired| desired.version);
    info!(main = %credentials.main, desired = ?kept, "rakitrad agent started");
    ready();
    let agent = format!("rakitrad/{}", env!("CARGO_PKG_VERSION"));
    let mut backoff = Backoff::new();
    let mut shutdown = shutdown;
    loop {
        let attempt = async {
            let opened = rakitra_link::connect(
                &credentials.main,
                Arc::clone(&config),
                &agent,
                CONNECT_TIMEOUT,
            )
            .await;
            match opened {
                Ok(mut channel) => {
                    backoff.reset();
                    info!("connected to main");
                    let ended = answer(&mut channel).await;
                    warn!(reason = %ended, "the channel to main ended");
                }
                Err(error) => warn!(%error, "connecting to main failed"),
            }
            sleep(backoff.next()).await;
        };
        tokio::select! {
            () = &mut shutdown => break,
            () = attempt => {}
        }
    }
    info!("rakitrad agent stopping");
    Ok(())
}

/// Answers main on an open channel until it ends; why it ended.
async fn answer<S>(channel: &mut S) -> LinkError
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        match receive(channel).await {
            Ok(Message::Ping { seq }) => {
                if let Err(error) = send(channel, &Message::Pong { seq }).await {
                    return error;
                }
            }
            Ok(Message::Pong { .. }) => {}
            Ok(_) => return LinkError::Unexpected,
            Err(error) => return error,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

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
        let dir = state();

        let credentials = Credentials::load(dir.path(), me()).unwrap();

        assert_eq!(credentials.main, "main.example.com:443");
        assert_eq!(credentials.ca_pem, "ca");
        assert_eq!(credentials.certificate_pem, "cert");
        assert_eq!(credentials.key_pem.expose_secret(), "key");
    }

    #[test]
    fn a_key_open_to_others_is_refused() {
        let dir = state();
        write(dir.path(), "worker.key", "key", 0o640);

        let error = Credentials::load(dir.path(), me()).err().unwrap();

        assert!(format!("{error:#}").contains("0600"), "{error:#}");
    }

    #[test]
    fn a_key_of_another_user_is_refused() {
        let dir = state();

        assert!(Credentials::load(dir.path(), me() + 1).is_err());
    }

    #[test]
    fn a_missing_file_is_named() {
        let dir = state();
        fs::remove_file(dir.path().join("ca.pem")).unwrap();

        let error = Credentials::load(dir.path(), me()).err().unwrap();

        assert!(format!("{error:#}").contains("ca.pem"), "{error:#}");
    }

    #[test]
    fn a_link_is_not_a_credential() {
        let dir = state();
        fs::remove_file(dir.path().join("ca.pem")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("worker.pem"), dir.path().join("ca.pem"))
            .unwrap();

        assert!(Credentials::load(dir.path(), me()).is_err());
    }

    #[test]
    fn an_oversized_file_is_refused() {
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
        let (dir, listener, acceptor) = world();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let state = dir.path().to_owned();
        let agent = tokio::spawn(async move {
            run(
                &state,
                me(),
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
        let (dir, listener, acceptor) = world();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let state = dir.path().to_owned();
        let agent = tokio::spawn(async move {
            run(
                &state,
                me(),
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
}
