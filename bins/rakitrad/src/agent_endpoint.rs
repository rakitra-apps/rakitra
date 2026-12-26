//! Where workers reach rakitrad (ADR 0027).
//!
//! `rakitra-proxy` owns port 443. When a connection's `ClientHello` offers the
//! ALPN `rakitra-agent/1`, the proxy hands the raw bytes to `agent.sock`
//! and does nothing else with them. The mutual TLS ends here, in rakitrad:
//! the client certificate must come from the internal CA, name a worker
//! that exists, and carry a serial that is neither revoked nor expired.
//! The proxy never sees a key or a message.
//!
//! The channel then carries heartbeats. A removed worker's channel is
//! closed within [`REVALIDATE_EVERY`]; a new one is refused at once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rakitra_core::ServerName;
use rakitra_crypto::Keyring;
use rakitra_db::Database;
use rakitra_ipc::IpcError;
use rakitra_link::{
    HEARTBEAT_EVERY, IDLE_LIMIT, LinkError, Message, SERVER_NAME, accept_hello, receive, send,
};
use rakitra_pki::{Ca, identity_of};
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf};
use tokio::net::UnixStream;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

use crate::fleet::{CallError, Fleet, OPEN_CALLS, Outgoing, Task};
use crate::servers;
use crate::socket::Bound;

/// The name of the socket inside the agent directory.
pub(crate) const SOCKET_NAME: &str = "agent.sock";

/// How many channels may be open or opening at once. The proxy is a plain
/// pipe, so the limit is global: it bounds memory, not abuse by one address.
const MAX_CHANNELS: usize = 256;

/// How long the TLS handshake and the hello may take together.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often an open channel's certificate is looked up again.
pub(crate) const REVALIDATE_EVERY: Duration = Duration::from_secs(5);

/// How long a built TLS configuration is reused before the CA is read again.
const CONFIG_TTL: Duration = Duration::from_secs(3600);

/// How long to pause after a failed `accept`.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// What the endpoint needs to know who a worker is.
pub(crate) struct Endpoint {
    database: Database,
    keyring: Arc<Keyring>,
    clock: fn() -> i64,
    fleet: Arc<Fleet>,
    config: Mutex<Option<(Instant, Arc<ServerConfig>)>>,
}

impl Endpoint {
    pub(crate) fn new(
        database: Database,
        keyring: Arc<Keyring>,
        clock: fn() -> i64,
        fleet: Arc<Fleet>,
    ) -> Self {
        Self {
            database,
            keyring,
            clock,
            fleet,
            config: Mutex::new(None),
        }
    }

    /// The TLS configuration, or `None` while there is no CA (no worker has
    /// been added yet). Main's certificate is made in memory and never
    /// stored.
    async fn tls(&self) -> anyhow::Result<Option<Arc<ServerConfig>>> {
        let cached = {
            let guard = self.config.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .as_ref()
                .filter(|(at, _)| is_fresh(at.elapsed()))
                .map(|(_, config)| Arc::clone(config))
        };
        if cached.is_some() {
            return Ok(cached);
        }
        let Some(stored) = self.database.ca(&self.keyring).await? else {
            return Ok(None);
        };
        let ca = Ca::from_pem(&stored.certificate_pem, &stored.key_pem)?;
        let now_secs = (self.clock)().div_euclid(1000);
        let (certificate, key) = ca.issue_endpoint(SERVER_NAME, now_secs)?;
        let config = rakitra_link::server_config(&stored.certificate_pem, &certificate, &key)?;
        let mut guard = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some((Instant::now(), Arc::clone(&config)));
        Ok(Some(config))
    }

    /// The worker the certificate with `serial` belongs to, if it is still
    /// valid, and only when it is the worker `name`.
    async fn still_valid(&self, name: &ServerName, serial: &str) -> bool {
        match self
            .database
            .worker_of_certificate(serial, (self.clock)())
            .await
        {
            Ok(Some(server)) => &server.name == name,
            Ok(None) => false,
            Err(error) => {
                // Not knowing is not a yes.
                warn!(%error, "looking up a worker's certificate failed");
                false
            }
        }
    }
}

/// Accepts the proxy's connections on `bound` until `stopped` says so, then
/// closes the socket.
pub(crate) async fn serve(
    endpoint: Arc<Endpoint>,
    bound: Bound,
    proxy_uid: u32,
    mut stopped: watch::Receiver<bool>,
) {
    let permits = Arc::new(Semaphore::new(MAX_CHANNELS));
    let mut channels = JoinSet::new();
    loop {
        while channels.try_join_next().is_some() {}
        tokio::select! {
            () = halted(&mut stopped) => break,
            accepted = bound.listener().accept() => match accepted {
                Ok((stream, _)) => {
                    match stream.peer_cred() {
                        Ok(peer) if peer.uid() == proxy_uid => {}
                        Ok(peer) => {
                            warn!(uid = peer.uid(), "refused a connection: only rakitra-proxy uses the agent socket");
                            continue;
                        }
                        Err(error) => {
                            warn!(%error, "reading the peer of the agent socket failed");
                            continue;
                        }
                    }
                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        warn!(max = MAX_CHANNELS, "too many worker channels, closing a new one");
                        continue;
                    };
                    let (endpoint, stopped) = (Arc::clone(&endpoint), stopped.clone());
                    channels.spawn(async move {
                        channel(&endpoint, stream, stopped).await;
                        drop(permit);
                    });
                }
                Err(error) => {
                    warn!(%error, "accepting a worker connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    // Dropping the set cancels every open channel.
    drop(channels);
    if let Err(error) = bound.close() {
        warn!(%error, "closing the agent socket failed");
    }
}

/// Completes once the stop signal is given. Not holding the watch's guard
/// keeps the futures that use it `Send`.
async fn halted(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stop| *stop).await;
}

/// Why a channel ended, for the log.
#[derive(Debug)]
enum Ended {
    Stopped,
    Revoked,
    Silent,
    Replaced,
    Failed(LinkError),
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped => f.write_str("rakitrad is stopping"),
            Self::Revoked => f.write_str("the certificate is no longer valid"),
            Self::Silent => f.write_str("the worker went quiet or closed"),
            Self::Replaced => f.write_str("a newer channel of the worker took its place"),
            Self::Failed(error) => write!(f, "{error}"),
        }
    }
}

async fn channel(endpoint: &Endpoint, stream: UnixStream, stopped: watch::Receiver<bool>) {
    match serve_stream(endpoint, stream, stopped).await {
        Ok(()) => {}
        Err(error) => debug!(%error, "a worker connection ended"),
    }
}

/// One connection, from the handshake to the end. Generic over the stream
/// so tests need no socket.
pub(crate) async fn serve_stream<S>(
    endpoint: &Endpoint,
    stream: S,
    stopped: watch::Receiver<bool>,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Some(config) = endpoint.tls().await? else {
        anyhow::bail!("a worker connected but there is no CA");
    };
    let opened = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mut tls = TlsAcceptor::from(config).accept(stream).await?;
        let (name, serial) = {
            let (_, connection) = tls.get_ref();
            let Some(der) = connection.peer_certificates().and_then(<[_]>::first) else {
                anyhow::bail!("no client certificate");
            };
            let identity = identity_of(der.as_ref())?;
            (identity.name, identity.serial)
        };
        if !endpoint.still_valid(&name, &serial).await {
            anyhow::bail!("the certificate of {name} is not valid");
        }
        let agent = accept_hello(&mut tls, (endpoint.clock)()).await?;
        Ok::<_, anyhow::Error>((tls, name, serial, agent))
    })
    .await
    .map_err(|_| anyhow::anyhow!("the handshake took too long"))??;
    let (tls, name, serial, agent) = opened;
    info!(server = %name, %agent, "a worker connected");
    let ended = session(endpoint, tls, &name, &serial, stopped).await;
    info!(server = %name, ended = %ended, "a worker disconnected");
    Ok(())
}

/// Hands a worker's answer to the call it belongs to. `finish` says whether
/// the answer is of the kind the call expects; an answer to no open call, or
/// of the wrong kind, ends the channel.
fn settle(
    open: &mut HashMap<u64, Outgoing>,
    name: &ServerName,
    id: u64,
    finish: impl FnOnce(Outgoing) -> bool,
) -> Result<(), Ended> {
    let Some(call) = open.remove(&id) else {
        warn!(server = %name, id, "a worker answered a call that is not open");
        return Err(Ended::Failed(LinkError::Unexpected));
    };
    if finish(call) {
        Ok(())
    } else {
        warn!(server = %name, id, "a worker answered with the wrong kind of reply");
        Err(Ended::Failed(LinkError::Unexpected))
    }
}

/// The open channel: answers pings, pings the worker, and closes when the
/// certificate stops being valid, the worker goes quiet, or rakitrad stops.
async fn session<S>(
    endpoint: &Endpoint,
    stream: S,
    name: &ServerName,
    serial: &str,
    mut stopped: watch::Receiver<bool>,
) -> Ended
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (reader, mut writer) = tokio::io::split(stream);
    // `receive` is not cancel-safe, so one task owns the reading.
    let (inbox, mut messages) = mpsc::channel(8);
    let reading = tokio::spawn(read_messages(reader, inbox));
    let mut heartbeat = tokio::time::interval(HEARTBEAT_EVERY);
    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    // The first tick of an interval is immediate: the certificate was
    // looked at a moment ago.
    heartbeat.tick().await;
    revalidate.tick().await;
    let (registration, mut outgoing) = endpoint.fleet.register(name);
    let mut open: HashMap<u64, Outgoing> = HashMap::new();
    let mut next_call = 0_u64;
    let mut seq = 0_u64;
    let ended = loop {
        tokio::select! {
            () = halted(&mut stopped) => break Ended::Stopped,
            _ = revalidate.tick() => {
                if !endpoint.still_valid(name, serial).await {
                    break Ended::Revoked;
                }
                // Askers that gave up leave no call behind.
                open.retain(|_, call| !call.answer.is_closed());
            }
            call = outgoing.recv() => {
                // The fleet lets go of a channel when a newer one of the
                // same worker takes its place. Ending here keeps one
                // certificate from holding more than one channel.
                let Some(call) = call else { break Ended::Replaced };
                if open.len() >= OPEN_CALLS {
                    call.fail(CallError::Busy);
                    continue;
                }
                next_call = next_call.wrapping_add(1);
                let message = match &call.task {
                    Task::Helper(request) => Message::Call { id: next_call, request: request.clone() },
                    Task::Disk(request) => Message::Work { id: next_call, request: request.clone() },
                    Task::Proxy(request) => Message::Proxy { id: next_call, request: request.clone() },
                };
                match carry(&mut writer, &message, call, name).await {
                    Carried::Sent(call) => {
                        open.insert(next_call, call);
                    }
                    Carried::Refused => {}
                    Carried::Failed(error) => break Ended::Failed(error),
                }
            }
            _ = heartbeat.tick() => {
                seq = seq.wrapping_add(1);
                if let Err(error) = write(&mut writer, &Message::Ping { seq }).await {
                    break Ended::Failed(error);
                }
            }
            received = messages.recv() => match received {
                None | Some(Err(LinkError::TimedOut(_))) => break Ended::Silent,
                Some(Err(error)) => break Ended::Failed(error),
                Some(Ok(Message::Ping { seq })) => {
                    if let Err(error) = write(&mut writer, &Message::Pong { seq }).await {
                        break Ended::Failed(error);
                    }
                }
                Some(Ok(Message::Pong { .. })) => {}
                Some(Ok(Message::Reply { id, outcome })) => {
                    if let Err(ended) = settle(&mut open, name, id, |call| call.finish(outcome)) {
                        break ended;
                    }
                }
                Some(Ok(Message::Worked { id, outcome })) => {
                    if let Err(ended) = settle(&mut open, name, id, |call| call.finish_disk(outcome)) {
                        break ended;
                    }
                }
                Some(Ok(Message::Proxied { id, outcome })) => {
                    if let Err(ended) = settle(&mut open, name, id, |call| call.finish_proxy(outcome)) {
                        break ended;
                    }
                }
                Some(Ok(Message::Renew { csr_pem })) => {
                    let certificate_pem = servers::renew(
                        &endpoint.database,
                        &endpoint.keyring,
                        name,
                        serial,
                        &csr_pem,
                        (endpoint.clock)(),
                    )
                    .await;
                    if let Err(error) = write(&mut writer, &Message::Renewed { certificate_pem }).await {
                        break Ended::Failed(error);
                    }
                }
                Some(Ok(other)) => {
                    warn!(server = %name, message = ?other, "a worker sent a message it should not");
                    break Ended::Failed(LinkError::Unexpected);
                }
            },
        }
    };
    reading.abort();
    // Calls still open fail with `Closed` as they are dropped.
    drop(open);
    drop(registration);
    ended
}

/// What became of a call that was to be written to the channel.
enum Carried {
    /// It is on its way; its answer is awaited.
    Sent(Outgoing),
    /// It does not fit the channel and was failed; the channel is whole.
    Refused,
    /// The channel broke.
    Failed(LinkError),
}

async fn carry<S>(
    writer: &mut WriteHalf<S>,
    message: &Message,
    call: Outgoing,
    name: &ServerName,
) -> Carried
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match write(writer, message).await {
        Ok(()) => Carried::Sent(call),
        // Refused before a byte was written.
        Err(LinkError::Ipc(IpcError::FrameTooLarge { .. })) => {
            warn!(server = %name, "a request is too large for the channel");
            call.fail(CallError::TooLarge);
            Carried::Refused
        }
        Err(error) => {
            call.fail(CallError::Closed);
            Carried::Failed(error)
        }
    }
}

async fn write<S>(writer: &mut WriteHalf<S>, message: &Message) -> Result<(), LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(IDLE_LIMIT, send(writer, message))
        .await
        .map_err(|_| LinkError::TimedOut(IDLE_LIMIT))?
}

/// Whether a configuration made `age` ago is still kept.
fn is_fresh(age: Duration) -> bool {
    age < CONFIG_TTL
}

/// Reads messages into `inbox` until the channel breaks, and delivers the
/// error that broke it as the last one.
pub(crate) async fn read_messages<S>(
    mut reader: ReadHalf<S>,
    inbox: mpsc::Sender<Result<Message, LinkError>>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let message = receive(&mut reader).await;
        let failed = message.is_err();
        if inbox.send(message).await.is_err() || failed {
            return;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rakitra_crypto::{KeyId, MasterKey};
    use rakitra_db::{Actor, ServerRole};
    use rakitra_ipc::helper::{HelperRequest, HelperResponse};
    use rakitra_pki::WorkerRequest;
    use tokio::io::duplex;
    use tokio_rustls::TlsConnector;

    #[test]
    fn a_configuration_is_kept_for_an_hour_not_a_moment_longer() {
        assert_eq!(CONFIG_TTL, Duration::from_secs(3600));
        assert!(is_fresh(Duration::from_secs(3599)));
        assert!(!is_fresh(CONFIG_TTL));
    }

    #[tokio::test]
    async fn reading_stops_after_the_error_that_broke_the_channel() {
        let (near, mut far) = duplex(1024);
        let (reader, _writer) = tokio::io::split(near);
        let (inbox, mut messages) = mpsc::channel(8);
        let reading = tokio::spawn(read_messages(reader, inbox));
        send(&mut far, &Message::Ping { seq: 1 }).await.unwrap();
        drop(far);

        assert_eq!(
            messages.recv().await.unwrap().unwrap(),
            Message::Ping { seq: 1 }
        );
        assert!(messages.recv().await.unwrap().is_err());
        // Nothing follows the error, and the reader is done.
        assert!(messages.recv().await.is_none());
        reading.await.unwrap();
    }

    #[tokio::test]
    async fn a_worker_that_connects_to_the_socket_is_welcomed() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let me = crate::socket::own_uid().unwrap();
        let (_parent, path, halt, served) = listening(&f, me);
        let stream = UnixStream::connect(&path).await.unwrap();
        let config = rakitra_link::client_config(&f.ca_pem, &cert, &key).unwrap();
        let name = rustls::pki_types::ServerName::try_from(SERVER_NAME).unwrap();

        let mut tls = TlsConnector::from(config)
            .connect(name, stream)
            .await
            .unwrap();
        send(
            &mut tls,
            &Message::Hello {
                version: rakitra_link::PROTOCOL_VERSION,
                agent: "test".to_owned(),
            },
        )
        .await
        .unwrap();

        assert!(matches!(
            receive(&mut tls).await.unwrap(),
            Message::Welcome { .. }
        ));
        halt.send(true).unwrap();
        served.await.unwrap();
    }

    fn clock() -> i64 {
        crate::now_unix_ms()
    }

    struct Fixture {
        endpoint: Arc<Endpoint>,
        database: Database,
        ca: Ca,
        ca_pem: String,
        keyring: Arc<Keyring>,
        _dir: tempfile::TempDir,
    }

    fn actor() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    async fn fixture() -> Fixture {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        let keyring = Arc::new(Keyring::new([key]).unwrap());
        let (ca, key) = Ca::generate(clock() / 1000).unwrap();
        database
            .store_ca(&actor(), &keyring, ca.certificate_pem(), &key)
            .await
            .unwrap();
        Fixture {
            endpoint: Arc::new(Endpoint::new(
                database.clone(),
                Arc::clone(&keyring),
                clock,
                Fleet::new(),
            )),
            ca_pem: ca.certificate_pem().to_owned(),
            database,
            ca,
            keyring,
            _dir: dir,
        }
    }

    /// A worker `name` with a valid certificate, as `(cert_pem, key_pem)`.
    async fn worker(f: &Fixture, name: &str) -> (String, String, rakitra_core::ServerId) {
        let name: ServerName = name.parse().unwrap();
        let server = f
            .database
            .add_server(&actor(), &name, ServerRole::Worker)
            .await
            .unwrap();
        let request = WorkerRequest::generate(&name).unwrap();
        let issued =
            f.ca.sign_worker(&request.csr_pem, &name, clock() / 1000)
                .unwrap();
        let hash = rakitra_pki::JoinToken::generate().unwrap().hash();
        f.database
            .set_join_token(&actor(), server.id, hash, clock().saturating_add(60_000))
            .await
            .unwrap();
        f.database
            .redeem_join_token(
                &actor(),
                hash,
                &issued.serial,
                issued.not_after.saturating_mul(1000),
                [7; 32],
            )
            .await
            .unwrap();
        (
            issued.certificate_pem,
            request.key_pem.to_string(),
            server.id,
        )
    }

    /// Opens a channel as the worker, over an in-memory pipe, and gives the
    /// worker's side once the hello went through.
    async fn open(
        f: &Fixture,
        cert: &str,
        key: &str,
    ) -> (
        Result<tokio_rustls::client::TlsStream<tokio::io::DuplexStream>, LinkError>,
        watch::Sender<bool>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (near, far) = duplex(16 * 1024);
        let (halt, stopped) = watch::channel(false);
        let endpoint = Arc::clone(&f.endpoint);
        let served = tokio::spawn(async move { serve_stream(&endpoint, far, stopped).await });
        let config = rakitra_link::client_config(&f.ca_pem, cert, key).unwrap();
        let name = rustls::pki_types::ServerName::try_from(SERVER_NAME).unwrap();
        let opened = async {
            let mut tls = TlsConnector::from(config)
                .connect(name, near)
                .await
                .map_err(LinkError::Connect)?;
            send(
                &mut tls,
                &Message::Hello {
                    version: rakitra_link::PROTOCOL_VERSION,
                    agent: "test".to_owned(),
                },
            )
            .await?;
            match receive(&mut tls).await? {
                Message::Welcome { .. } => Ok(tls),
                _ => Err(LinkError::Unexpected),
            }
        }
        .await;
        // The welcome goes out before the worker is registered in the
        // fleet: let the serving task get there, so a call made at once
        // does not find the worker away.
        if opened.is_ok() {
            for _ in 0..1000 {
                if !f.endpoint.fleet.connected().is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        (opened, halt, served)
    }

    #[tokio::test]
    async fn a_joined_worker_gets_a_channel_and_its_pings_are_answered() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;

        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        send(&mut tls, &Message::Ping { seq: 7 }).await.unwrap();

        assert_eq!(receive(&mut tls).await.unwrap(), Message::Pong { seq: 7 });
    }

    #[tokio::test]
    async fn a_call_from_main_reaches_the_worker_and_its_reply_comes_back() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let fleet = Arc::clone(&f.endpoint.fleet);
        let asked = tokio::spawn(async move {
            fleet
                .ask(
                    &name,
                    HelperRequest::Version,
                    std::time::Duration::from_secs(10),
                )
                .await
        });

        let Message::Call { id, request } = receive(&mut tls).await.unwrap() else {
            panic!("a call was expected");
        };
        send(
            &mut tls,
            &Message::Reply {
                id,
                outcome: rakitra_link::Outcome::Answered {
                    response: HelperResponse::Pong,
                },
            },
        )
        .await
        .unwrap();

        assert_eq!(request, HelperRequest::Version);
        assert_eq!(asked.await.unwrap(), Ok(HelperResponse::Pong));
    }

    #[tokio::test]
    async fn a_request_too_large_for_a_frame_fails_alone_and_the_channel_stays() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let fleet = Arc::clone(&f.endpoint.fleet);
        let limit = std::time::Duration::from_secs(10);
        let huge = rakitra_link::DiskRequest::RemoveSource {
            app: "a".repeat(rakitra_link::FRAME_LIMIT),
            deployment: "d".to_owned(),
        };

        let refused = fleet.work(&name, huge, limit).await;

        assert_eq!(refused, Err(CallError::TooLarge));
        let asked =
            tokio::spawn(async move { fleet.ask(&name, HelperRequest::Version, limit).await });
        let Message::Call { request, .. } = receive(&mut tls).await.unwrap() else {
            panic!("a call was expected");
        };
        assert_eq!(request, HelperRequest::Version);
        asked.abort();
    }

    #[tokio::test]
    async fn a_reply_to_a_call_nobody_made_ends_the_channel() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        send(
            &mut tls,
            &Message::Reply {
                id: 99,
                outcome: rakitra_link::Outcome::Unavailable,
            },
        )
        .await
        .unwrap();

        served.await.unwrap().unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        assert!(!f.endpoint.fleet.is_connected(&name));
    }

    #[tokio::test]
    async fn a_second_channel_of_a_worker_closes_the_first() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _first_halt, first_served) = open(&f, &cert, &key).await;
        let mut first = opened.unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let limit = std::time::Duration::from_secs(600);
        let fleet = Arc::clone(&f.endpoint.fleet);
        let asking = name.clone();
        let asked =
            tokio::spawn(async move { fleet.ask(&asking, HelperRequest::Ping, limit).await });
        let _call = receive(&mut first).await.unwrap();

        let (opened, _second_halt, _second_served) = open(&f, &cert, &key).await;
        let mut second = opened.unwrap();

        let bound = std::time::Duration::from_secs(10);
        tokio::time::timeout(bound, first_served)
            .await
            .expect("the first channel stayed open")
            .unwrap()
            .unwrap();
        assert_eq!(asked.await.unwrap(), Err(CallError::Closed));
        assert!(f.endpoint.fleet.is_connected(&name));
        send(&mut second, &Message::Ping { seq: 3 }).await.unwrap();
        assert_eq!(
            receive(&mut second).await.unwrap(),
            Message::Pong { seq: 3 }
        );
    }

    #[tokio::test]
    async fn a_worker_that_leaves_fails_the_calls_it_had_open() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let fleet = Arc::clone(&f.endpoint.fleet);
        let asked = tokio::spawn(async move {
            fleet
                .ask(
                    &name,
                    HelperRequest::Ping,
                    std::time::Duration::from_secs(10),
                )
                .await
        });
        let _call = receive(&mut tls).await.unwrap();

        drop(tls);

        assert_eq!(asked.await.unwrap(), Err(CallError::Closed));
    }

    #[tokio::test]
    async fn a_certificate_of_another_ca_is_refused() {
        let f = fixture().await;
        let (other, _) = Ca::generate(clock() / 1000).unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let request = WorkerRequest::generate(&name).unwrap();
        let issued = other
            .sign_worker(&request.csr_pem, &name, clock() / 1000)
            .unwrap();

        let (opened, _halt, served) = open(&f, &issued.certificate_pem, &request.key_pem).await;

        assert!(opened.is_err());
        assert!(served.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_certificate_the_database_does_not_know_is_refused() {
        let f = fixture().await;
        let name: ServerName = "edge-1".parse().unwrap();
        let request = WorkerRequest::generate(&name).unwrap();
        let issued =
            f.ca.sign_worker(&request.csr_pem, &name, clock() / 1000)
                .unwrap();

        let (opened, _halt, served) = open(&f, &issued.certificate_pem, &request.key_pem).await;

        assert!(opened.is_err());
        assert!(served.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_removed_worker_is_refused_at_once() {
        let f = fixture().await;
        let (cert, key, id) = worker(&f, "edge-1").await;
        f.database.remove_server(&actor(), id).await.unwrap();

        let (opened, _halt, served) = open(&f, &cert, &key).await;

        assert!(opened.is_err());
        assert!(served.await.unwrap().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_removed_while_connected_is_cut_off_within_the_recheck() {
        let f = fixture().await;
        let (cert, key, id) = worker(&f, "edge-1").await;
        let (opened, _halt, served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        f.database.remove_server(&actor(), id).await.unwrap();

        tokio::time::sleep(REVALIDATE_EVERY * 2).await;

        assert!(served.await.unwrap().is_ok());
        // A heartbeat sent before the cut may still be in flight; nothing
        // else may come, and the channel must then end.
        let mut ended = false;
        for _ in 0..4 {
            match receive(&mut tls).await {
                Err(_) => {
                    ended = true;
                    break;
                }
                Ok(Message::Ping { .. }) => {}
                Ok(other) => panic!("unexpected message {other:?}"),
            }
        }
        assert!(ended);
    }

    #[tokio::test]
    async fn a_hello_with_another_version_is_refused() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (near, far) = duplex(16 * 1024);
        let (_halt, stopped) = watch::channel(false);
        let endpoint = Arc::clone(&f.endpoint);
        let served = tokio::spawn(async move { serve_stream(&endpoint, far, stopped).await });
        let config = rakitra_link::client_config(&f.ca_pem, &cert, &key).unwrap();
        let name = rustls::pki_types::ServerName::try_from(SERVER_NAME).unwrap();
        let mut tls = TlsConnector::from(config)
            .connect(name, near)
            .await
            .unwrap();

        send(
            &mut tls,
            &Message::Hello {
                version: 99,
                agent: "test".to_owned(),
            },
        )
        .await
        .unwrap();

        assert!(matches!(
            receive(&mut tls).await.unwrap(),
            Message::Refused { .. }
        ));
        assert!(served.await.unwrap().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn main_pings_an_idle_worker() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        let message = receive(&mut tls).await.unwrap();

        assert_eq!(message, Message::Ping { seq: 1 });
    }

    #[tokio::test]
    async fn without_a_ca_a_connection_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        let endpoint = Endpoint::new(
            database,
            Arc::new(Keyring::new([key]).unwrap()),
            clock,
            Fleet::new(),
        );
        let (_halt, stopped) = watch::channel(false);
        let (_near, far) = duplex(1024);

        let result = serve_stream(&endpoint, far, stopped).await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn stopping_closes_open_channels() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, halt, served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        halt.send(true).unwrap();

        assert!(served.await.unwrap().is_ok());
        assert!(receive(&mut tls).await.is_err());
        let _ = &f.keyring;
    }

    const DAY_MS: i64 = 24 * 3600 * 1000;

    /// A worker whose certificate was issued `age_ms` ago, with its key and
    /// the serial of that certificate.
    async fn aged_worker(f: &Fixture, name: &str, age_ms: i64) -> (String, String, ServerName) {
        let name: ServerName = name.parse().unwrap();
        let server = f
            .database
            .add_server(&actor(), &name, ServerRole::Worker)
            .await
            .unwrap();
        let request = WorkerRequest::generate(&name).unwrap();
        let issued =
            f.ca.sign_worker(
                &request.csr_pem,
                &name,
                clock().saturating_sub(age_ms).saturating_div(1000),
            )
            .unwrap();
        let hash = rakitra_pki::JoinToken::generate().unwrap().hash();
        f.database
            .set_join_token(&actor(), server.id, hash, clock().saturating_add(60_000))
            .await
            .unwrap();
        f.database
            .redeem_join_token(
                &actor(),
                hash,
                &issued.serial,
                issued.not_after.saturating_mul(1000),
                [7; 32],
            )
            .await
            .unwrap();
        (issued.serial, request.key_pem.to_string(), name)
    }

    #[tokio::test]
    async fn a_worker_near_the_end_of_its_certificate_gets_a_new_one() {
        let f = fixture().await;
        let (serial, key, name) = aged_worker(&f, "edge-1", 340 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();

        let renewed = servers::renew(&f.database, &f.keyring, &name, &serial, &csr, clock()).await;

        let pem = renewed.unwrap();
        // A year from now, not from the old certificate's day.
        let ends = rakitra_pki::not_after_of(&pem).unwrap();
        assert!(ends > clock() / 1000 + 360 * DAY_MS / 1000);
        // The old certificate still works.
        let held = f
            .database
            .worker_of_certificate(&serial, clock())
            .await
            .unwrap();
        assert_eq!(held.unwrap().name, name);
    }

    #[tokio::test]
    async fn a_worker_far_from_the_end_is_turned_down() {
        let f = fixture().await;
        let (serial, key, name) = aged_worker(&f, "edge-1", 10 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();

        let renewed = servers::renew(&f.database, &f.keyring, &name, &serial, &csr, clock()).await;

        assert!(renewed.is_none());
    }

    #[tokio::test]
    async fn only_the_holder_of_a_certificate_renews_it() {
        let f = fixture().await;
        let (serial, key, _name) = aged_worker(&f, "edge-1", 340 * DAY_MS).await;
        let (_, _, other) = aged_worker(&f, "edge-2", 340 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();

        let stolen = servers::renew(&f.database, &f.keyring, &other, &serial, &csr, clock()).await;
        let unknown = servers::renew(
            &f.database,
            &f.keyring,
            &other,
            "00000000000000000000000000000000",
            &csr,
            clock(),
        )
        .await;
        let junk = servers::renew(&f.database, &f.keyring, &other, &serial, "junk", clock()).await;

        assert!(stolen.is_none());
        assert!(unknown.is_none());
        assert!(junk.is_none());
    }

    use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse};
    use rakitra_link::{DiskOutcome, DiskRequest};

    #[tokio::test]
    async fn disk_and_proxy_calls_reach_the_worker_and_their_replies_come_back() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let fleet = Arc::clone(&f.endpoint.fleet);
        let (disk_name, disk_fleet) = (name.clone(), Arc::clone(&fleet));
        let disk = tokio::spawn(async move {
            disk_fleet
                .work(
                    &disk_name,
                    DiskRequest::Apps,
                    std::time::Duration::from_secs(10),
                )
                .await
        });
        let Message::Work { id, request } = receive(&mut tls).await.unwrap() else {
            panic!("work was expected");
        };
        assert_eq!(request, DiskRequest::Apps);
        send(
            &mut tls,
            &Message::Worked {
                id,
                outcome: DiskOutcome::Done,
            },
        )
        .await
        .unwrap();
        assert_eq!(disk.await.unwrap(), Ok(DiskOutcome::Done));

        let proxy = tokio::spawn(async move {
            fleet
                .proxy(
                    &name,
                    ProxyRequest::Status,
                    std::time::Duration::from_secs(10),
                )
                .await
        });
        let Message::Proxy { id, request } = receive(&mut tls).await.unwrap() else {
            panic!("a proxy call was expected");
        };
        assert_eq!(request, ProxyRequest::Status);
        send(
            &mut tls,
            &Message::Proxied {
                id,
                outcome: rakitra_link::ProxyOutcome::Answered {
                    response: ProxyResponse::Stored,
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(proxy.await.unwrap(), Ok(ProxyResponse::Stored));
    }

    #[tokio::test]
    async fn an_answer_of_the_wrong_kind_ends_the_channel_and_fails_the_call() {
        for kind in 0..3 {
            let f = fixture().await;
            let (cert, key, _) = worker(&f, "edge-1").await;
            let (opened, _halt, served) = open(&f, &cert, &key).await;
            let mut tls = opened.unwrap();
            let name: ServerName = "edge-1".parse().unwrap();
            let fleet = Arc::clone(&f.endpoint.fleet);
            let asked = tokio::spawn(async move {
                fleet
                    .ask(
                        &name,
                        HelperRequest::Ping,
                        std::time::Duration::from_secs(10),
                    )
                    .await
            });
            let Message::Call { id, .. } = receive(&mut tls).await.unwrap() else {
                panic!("a call was expected");
            };
            // A helper call answered as disk work, as a proxy call, or by
            // a reply of the wrong kind in a message that is not an answer.
            let wrong = match kind {
                0 => Message::Worked {
                    id,
                    outcome: DiskOutcome::Done,
                },
                1 => Message::Proxied {
                    id,
                    outcome: rakitra_link::ProxyOutcome::Busy,
                },
                _ => Message::Welcome {
                    unix_ms: 0,
                    version: rakitra_link::PROTOCOL_VERSION,
                },
            };
            send(&mut tls, &wrong).await.unwrap();

            served.await.unwrap().unwrap();
            assert_eq!(asked.await.unwrap(), Err(CallError::Closed));
        }
    }

    #[tokio::test]
    async fn a_call_beyond_the_open_limit_is_turned_away_as_busy() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        let name: ServerName = "edge-1".parse().unwrap();
        let ask = |fleet: Arc<Fleet>, name: ServerName| {
            tokio::spawn(async move {
                fleet
                    .ask(
                        &name,
                        HelperRequest::Ping,
                        std::time::Duration::from_secs(10),
                    )
                    .await
            })
        };
        // Each call is seen by the worker before the next one is asked, so
        // exactly `OPEN_CALLS` are open when the last one arrives.
        let mut open_calls = Vec::new();
        for _ in 0..OPEN_CALLS {
            let task = ask(Arc::clone(&f.endpoint.fleet), name.clone());
            let Message::Call { id, .. } = receive(&mut tls).await.unwrap() else {
                panic!("a call was expected");
            };
            open_calls.push((id, task));
        }

        let over = ask(Arc::clone(&f.endpoint.fleet), name.clone());
        assert_eq!(over.await.unwrap(), Err(CallError::Busy));

        for (id, task) in open_calls {
            send(
                &mut tls,
                &Message::Reply {
                    id,
                    outcome: rakitra_link::Outcome::Answered {
                        response: HelperResponse::Pong,
                    },
                },
            )
            .await
            .unwrap();
            assert_eq!(task.await.unwrap(), Ok(HelperResponse::Pong));
        }
    }

    /// An endpoint over a database with no CA, as before any worker is added.
    fn endpoint_without_ca(dir: &std::path::Path) -> Arc<Endpoint> {
        let database = Database::open(&dir.join("data")).unwrap();
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        Arc::new(Endpoint::new(
            database,
            Arc::new(Keyring::new([key]).unwrap()),
            clock,
            Fleet::new(),
        ))
    }

    fn bound_in(dir: &std::path::Path) -> Bound {
        let sockets = dir.join("sockets");
        std::fs::create_dir(&sockets).unwrap();
        let dir = crate::socket::SocketDir::new(&sockets).unwrap();
        crate::socket::bind_as(&dir, "agent.sock").unwrap()
    }

    #[tokio::test]
    async fn only_the_proxys_user_is_served_on_the_agent_socket() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint_without_ca(dir.path());
        let bound = bound_in(dir.path());
        let path = bound.path().to_path_buf();
        let me = crate::socket::own_uid().unwrap();
        let (halt, stopped) = watch::channel(false);
        // Another uid is the proxy's: this process is refused.
        let served = tokio::spawn(serve(endpoint, bound, me.wrapping_add(1), stopped));

        let mut refused = UnixStream::connect(&path).await.unwrap();
        let mut byte = [0_u8; 1];
        let read = tokio::io::AsyncReadExt::read(&mut refused, &mut byte).await;

        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        halt.send(true).unwrap();
        served.await.unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_connection_from_the_proxy_without_a_ca_is_closed_and_stopping_closes_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint_without_ca(dir.path());
        let bound = bound_in(dir.path());
        let path = bound.path().to_path_buf();
        let me = crate::socket::own_uid().unwrap();
        let (halt, stopped) = watch::channel(false);
        let served = tokio::spawn(serve(endpoint, bound, me, stopped));

        let mut client = UnixStream::connect(&path).await.unwrap();
        let mut byte = [0_u8; 1];
        let read = tokio::io::AsyncReadExt::read(&mut client, &mut byte).await;

        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        halt.send(true).unwrap();
        served.await.unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn channels_that_ended_are_reaped_and_a_socket_that_is_gone_is_warned_about() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint_without_ca(dir.path());
        let bound = bound_in(dir.path());
        let path = bound.path().to_path_buf();
        let me = crate::socket::own_uid().unwrap();
        let (halt, stopped) = watch::channel(false);
        let log = rakitra_testkit::log::capture();
        let served = tokio::spawn(serve(endpoint, bound, me, stopped));

        // Each connection ends at once, and the next one finds it finished.
        for _ in 0..3 {
            let mut client = UnixStream::connect(&path).await.unwrap();
            let mut byte = [0_u8; 1];
            let read = tokio::io::AsyncReadExt::read(&mut client, &mut byte).await;
            assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        }
        std::fs::remove_file(&path).unwrap();
        halt.send(true).unwrap();
        served.await.unwrap();

        assert!(
            log.text().contains("closing the agent socket failed"),
            "{}",
            log.text()
        );
    }

    fn name_of(text: &str) -> ServerName {
        text.parse().unwrap()
    }

    #[tokio::test]
    async fn the_tls_configuration_is_made_once_while_it_is_fresh() {
        let f = fixture().await;

        let first = f.endpoint.tls().await.unwrap().unwrap();
        let second = f.endpoint.tls().await.unwrap().unwrap();

        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn a_database_call_that_fails_never_opens_a_channel_it_should_not() {
        let mut walked = false;
        for n in 0..40 {
            let f = fixture().await;
            let (cert, key, _) = worker(&f, "edge-1").await;
            f.database.fail_call(n);

            let (opened, _halt, served) = open(&f, &cert, &key).await;

            if f.database.calls_made() <= n {
                assert!(opened.is_ok(), "{n}");
                walked = true;
                break;
            }
            // Not knowing a certificate is not a yes: no worker is let in
            // on a failed call, and nothing panics.
            if opened.is_err() {
                assert!(served.await.unwrap().is_err(), "{n}");
            }
        }
        assert!(walked);
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_never_speaks_is_cut_off_at_the_handshake() {
        let f = fixture().await;
        let (_halt, stopped) = watch::channel(false);
        let (_near, far) = duplex(1024);

        let result = serve_stream(&f.endpoint, far, stopped).await;

        let error = result.unwrap_err().to_string();
        assert!(error.contains("took too long"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_channel_that_stays_valid_survives_the_recheck() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        tokio::time::sleep(REVALIDATE_EVERY + Duration::from_secs(1)).await;
        send(&mut tls, &Message::Ping { seq: 3 }).await.unwrap();

        assert_eq!(receive(&mut tls).await.unwrap(), Message::Pong { seq: 3 });
    }

    #[tokio::test]
    async fn a_pong_is_taken_without_an_answer() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        send(&mut tls, &Message::Pong { seq: 1 }).await.unwrap();
        send(&mut tls, &Message::Ping { seq: 2 }).await.unwrap();

        assert_eq!(receive(&mut tls).await.unwrap(), Message::Pong { seq: 2 });
    }

    #[tokio::test]
    async fn a_message_a_worker_may_not_send_ends_the_channel() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        send(
            &mut tls,
            &Message::Hello {
                version: rakitra_link::PROTOCOL_VERSION,
                agent: "again".to_owned(),
            },
        )
        .await
        .unwrap();

        served.await.unwrap().unwrap();
        assert!(!f.endpoint.fleet.is_connected(&name_of("edge-1")));
    }

    #[tokio::test]
    async fn an_answer_of_the_wrong_kind_ends_the_channel() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();
        let fleet = Arc::clone(&f.endpoint.fleet);
        let asked = tokio::spawn(async move {
            fleet
                .ask(
                    &name_of("edge-1"),
                    HelperRequest::Ping,
                    Duration::from_secs(10),
                )
                .await
        });
        let Message::Call { id, .. } = receive(&mut tls).await.unwrap() else {
            panic!("a call was expected");
        };

        send(
            &mut tls,
            &Message::Worked {
                id,
                outcome: rakitra_link::DiskOutcome::Done,
            },
        )
        .await
        .unwrap();

        served.await.unwrap().unwrap();
        assert_eq!(asked.await.unwrap(), Err(CallError::Closed));
    }

    #[tokio::test]
    async fn a_renewal_that_is_not_one_is_answered_with_nothing() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, _served) = open(&f, &cert, &key).await;
        let mut tls = opened.unwrap();

        send(
            &mut tls,
            &Message::Renew {
                csr_pem: "not a request".to_owned(),
            },
        )
        .await
        .unwrap();

        assert_eq!(
            receive(&mut tls).await.unwrap(),
            Message::Renewed {
                certificate_pem: None
            }
        );
    }

    /// A worker that never reads fills the pipe; main's write then waits
    /// for [`IDLE_LIMIT`] and the channel ends.
    #[tokio::test(start_paused = true)]
    async fn a_worker_that_stops_reading_ends_the_channel_and_fails_its_call() {
        let f = fixture().await;
        let (cert, key, _) = worker(&f, "edge-1").await;
        let (opened, _halt, served) = open(&f, &cert, &key).await;
        let _tls = opened.unwrap();
        let fleet = Arc::clone(&f.endpoint.fleet);
        let asked = tokio::spawn(async move {
            fleet
                .work(
                    &name_of("edge-1"),
                    rakitra_link::DiskRequest::UploadChunk {
                        app: "web".to_owned(),
                        deployment: "d".to_owned(),
                        data: "0".repeat(60_000),
                    },
                    Duration::from_secs(3600),
                )
                .await
        });

        assert_eq!(asked.await.unwrap(), Err(CallError::Closed));
        served.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn answers_a_worker_does_not_read_end_the_channel_too() {
        for message in [
            Message::Ping { seq: 1 },
            Message::Renew {
                csr_pem: "not a request".to_owned(),
            },
        ] {
            let f = fixture().await;
            let (cert, key, _) = worker(&f, "edge-1").await;
            let (opened, _halt, served) = open(&f, &cert, &key).await;
            let mut tls = opened.unwrap();

            // Never read: the answers pile up until main's write stalls.
            while send(&mut tls, &message).await.is_ok() {}

            served.await.unwrap().unwrap();
        }
    }

    /// Opens `serve` on a socket made for `uid`, with the endpoint of `f`.
    fn listening(
        f: &Fixture,
        uid: u32,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        watch::Sender<bool>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::os::unix::fs::PermissionsExt as _;
        let parent = tempfile::tempdir().unwrap();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = crate::socket::SocketDir::new(&parent.path().join("agent")).unwrap();
        let me = crate::socket::own_uid().unwrap();
        crate::socket::prepare_dir(&dir, me, || Ok(None)).unwrap();
        let bound = crate::socket::bind_as(&dir, SOCKET_NAME).unwrap();
        let path = bound.path().to_path_buf();
        let (halt, stopped) = watch::channel(false);
        let served = tokio::spawn(serve(Arc::clone(&f.endpoint), bound, uid, stopped));
        (parent, path, halt, served)
    }

    #[tokio::test]
    async fn a_connection_from_another_user_is_closed_unread() {
        let f = fixture().await;
        let me = crate::socket::own_uid().unwrap();
        let (_parent, path, halt, served) = listening(&f, me.wrapping_add(1));

        let mut client = UnixStream::connect(&path).await.unwrap();
        let mut byte = [0_u8; 1];
        let read = tokio::io::AsyncReadExt::read(&mut client, &mut byte).await;

        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        halt.send(true).unwrap();
        served.await.unwrap();
    }

    #[tokio::test]
    async fn no_more_channels_than_the_limit_are_taken() {
        let f = fixture().await;
        let me = crate::socket::own_uid().unwrap();
        let (_parent, path, halt, served) = listening(&f, me);
        let mut held = Vec::new();
        for _ in 0..MAX_CHANNELS {
            held.push(UnixStream::connect(&path).await.unwrap());
        }

        // Each held connection owns a permit until its handshake ends: the
        // next one is closed at once.
        let mut extra = UnixStream::connect(&path).await.unwrap();
        let mut byte = [0_u8; 1];
        let read = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::io::AsyncReadExt::read(&mut extra, &mut byte),
        )
        .await
        .unwrap();

        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        drop(held);
        halt.send(true).unwrap();
        served.await.unwrap();
    }

    #[test]
    fn a_channel_says_why_it_ended() {
        for (ended, text) in [
            (Ended::Stopped, "stopping"),
            (Ended::Revoked, "no longer valid"),
            (Ended::Silent, "quiet"),
            (Ended::Failed(LinkError::Unexpected), "unexpected"),
        ] {
            assert!(ended.to_string().contains(text), "{ended}");
        }
    }
}
