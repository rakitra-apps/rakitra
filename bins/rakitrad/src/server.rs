//! Accepts connections on the API socket and serves HTTP/1.1 on each.
//!
//! Who may connect is up to the socket's file mode (ADR 0009). Before a
//! connection gets a slot or a byte is read, its peer's uid is read
//! (`SO_PEERCRED`) and handed to every request as a [`Peer`]: it names the
//! request's source and lets root take the emergency path. Each connection
//! then carries
//! one request (no keep-alive), must send its headers within a deadline,
//! and is closed when it stays open too long. Header size is bounded.
//!
//! A connection's deadline is a [`Lease`] its request may push back, once
//! it knows its caller may: an upload takes longer than any other request.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use axum::Router;
use hyper::server::conn::http1;
use hyper::service::Service as _;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

/// How long to pause after a failed `accept`, so a persistent error (such as
/// running out of file descriptors) does not turn into a busy loop.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// The most bytes hyper buffers for one request's head. hyper's minimum is
/// 8 KiB; nothing in this API needs more than a few hundred bytes.
const MAX_HEAD: usize = 16 * 1024;

/// How many may connect at once, and the deadlines.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    /// Connections beyond this are closed at once, which bounds memory.
    pub(crate) max_connections: usize,
    /// The only uid whose connections are served, or `None` for any that
    /// the socket's permissions let in.
    pub(crate) only_uid: Option<u32>,
    /// How long a client may take to send its request headers.
    pub(crate) header_timeout: Duration,
    /// How long one connection may stay open in all.
    pub(crate) connection_timeout: Duration,
    /// How long open connections may still run once shutdown starts.
    pub(crate) drain_timeout: Duration,
}

/// Serves connections until `shutdown` completes, then lets the open ones
/// finish their request, waiting at most the drain timeout.
pub(crate) async fn serve(
    listener: &UnixListener,
    router: Router,
    settings: Settings,
    shutdown: Pin<Box<dyn Future<Output = ()> + Send>>,
) {
    let permits = Arc::new(Semaphore::new(settings.max_connections));
    let (stop, stopping) = watch::channel(false);
    let mut connections = JoinSet::new();
    let mut shutdown = shutdown;
    loop {
        // Connection tasks return nothing and the release build aborts on
        // panic, so a finished task carries nothing worth looking at.
        while connections.try_join_next().is_some() {}
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let Some(peer) = admitted(Peer::of(&stream)) else {
                        continue;
                    };
                    if settings.only_uid.is_some_and(|uid| uid != peer.uid) {
                        warn!(uid = peer.uid, "refused a connection: only rakitra-proxy uses this socket");
                        continue;
                    }
                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        warn!(max_connections = settings.max_connections, "too many connections, closing a new one");
                        continue;
                    };
                    let (router, stopping) = (router.clone(), stopping.clone());
                    let deadlines = Deadlines {
                        header: settings.header_timeout,
                        connection: settings.connection_timeout,
                    };
                    connections.spawn(async move {
                        connection(stream, router, peer, deadlines, stopping).await;
                        drop(permit);
                    });
                }
                Err(error) => {
                    warn!(%error, "accepting a connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    // Nobody may be listening any more when every connection is done.
    let _ = stop.send(true);
    while connections.try_join_next().is_some() {}
    info!(
        open = connections.len(),
        "stopping; waiting for open connections"
    );
    if tokio::time::timeout(settings.drain_timeout, async {
        while connections.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        warn!(
            open = connections.len(),
            "connections still open after the drain timeout; dropping them"
        );
    }
}

/// The process at the other end of a connection, as the kernel recorded
/// it when the connection was made, so the peer cannot change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    uid: u32,
    /// The client rakitra-proxy named, for a request on `panel.sock`
    /// (ADR 0022).
    client: Option<IpAddr>,
}

/// The peer the kernel reported, or `None` (logged) when it reported
/// none: such a connection is closed unanswered, never served under some
/// uid it might not have.
fn admitted(peer: std::io::Result<Peer>) -> Option<Peer> {
    match peer {
        Ok(peer) => Some(peer),
        Err(error) => {
            warn!(%error, "refused a connection: the peer's credentials are unknown");
            None
        }
    }
}

impl Peer {
    /// A peer running as `uid`, for tests and the fuzz harness: otherwise
    /// a peer comes only from the kernel.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) const fn new(uid: u32) -> Self {
        Self { uid, client: None }
    }

    /// The peer of `stream`.
    pub(crate) fn of(stream: &UnixStream) -> std::io::Result<Self> {
        Ok(Self {
            uid: stream.peer_cred()?.uid(),
            client: None,
        })
    }

    /// The source its requests are audited and throttled under.
    #[must_use]
    pub fn source(self) -> String {
        match self.client {
            Some(client) => client.to_string(),
            None => format!("socket:uid={}", self.uid),
        }
    }

    /// This peer, passing on a request of `client` on `panel.sock`.
    pub(crate) const fn on_panel(self, client: IpAddr) -> Self {
        Self {
            uid: self.uid,
            client: Some(client),
        }
    }

    /// Whether the request came over `panel.sock`, and so from the
    /// network.
    #[must_use]
    pub const fn on_panel_socket(self) -> bool {
        self.client.is_some()
    }

    /// The client's address, for a request on `panel.sock`.
    pub(crate) const fn client(self) -> Option<IpAddr> {
        self.client
    }

    /// Whether it runs as root. A request from the network never does.
    #[must_use]
    pub fn is_root(self) -> bool {
        self.client.is_none() && self.uid == crate::socket::ROOT_UID
    }
}

/// A deadline that only ever moves later. A connection has one, and so
/// does each request ([`Leases`]).
#[derive(Debug, Clone)]
pub(crate) struct Lease(Arc<watch::Sender<Instant>>);

/// The moment `lasting` from now; now itself should that overflow the
/// clock, so a deadline is never lost by being too far off.
pub(crate) fn deadline_in(lasting: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(lasting).unwrap_or(now)
}

impl Lease {
    /// A deadline `lasting` from now.
    pub(crate) fn new(lasting: Duration) -> Self {
        Self(Arc::new(watch::Sender::new(deadline_in(lasting))))
    }

    /// Moves the deadline to `lasting` from now, unless it is later
    /// already.
    pub(crate) fn extend(&self, lasting: Duration) {
        let until = deadline_in(lasting);
        self.0.send_if_modified(|current| {
            let later = until > *current;
            if later {
                *current = until;
            }
            later
        });
    }

    /// Completes once the deadline, as it stands then, has passed.
    pub(crate) async fn expired(&self) {
        let mut seen = self.0.subscribe();
        loop {
            let until = *seen.borrow_and_update();
            tokio::select! {
                () = tokio::time::sleep_until(until) => return,
                // Never fails: `self` holds the sender.
                _ = seen.changed() => {}
            }
        }
    }
}

/// The deadlines a request may push back: its own and, when it came over
/// a connection [`connection`] serves, its connection's.
#[derive(Debug, Clone)]
pub(crate) struct Leases {
    /// The connection's.
    pub(crate) connection: Option<Lease>,
    /// The request's own.
    pub(crate) request: Lease,
}

impl Leases {
    /// Moves both deadlines to `lasting` from now, unless they are later
    /// already.
    pub(crate) fn extend(&self, lasting: Duration) {
        self.request.extend(lasting);
        if let Some(connection) = &self.connection {
            connection.extend(lasting);
        }
    }
}

/// `router`, handing each request `peer` and the connection's `lease` as
/// extensions, without building a new router for every connection.
fn with_peer(
    router: Router,
    peer: Peer,
    lease: Lease,
) -> impl hyper::service::Service<
    hyper::Request<hyper::body::Incoming>,
    Response = axum::response::Response,
    Error = std::convert::Infallible,
    Future = impl Future<Output = Result<axum::response::Response, std::convert::Infallible>> + Send,
> {
    let router = TowerToHyperService::new(router);
    hyper::service::service_fn(move |mut request: hyper::Request<hyper::body::Incoming>| {
        request.extensions_mut().insert(peer);
        request.extensions_mut().insert(lease.clone());
        router.call(request)
    })
}

/// The deadlines of one connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadlines {
    /// For the request headers.
    pub(crate) header: Duration,
    /// For the whole connection.
    pub(crate) connection: Duration,
}

/// Serves one connection until it ends, its deadline passes, or shutdown
/// lets its request finish.
pub(crate) async fn connection(
    stream: UnixStream,
    router: Router,
    peer: Peer,
    deadlines: Deadlines,
    mut stopping: watch::Receiver<bool>,
) {
    let opened = Instant::now();
    let lease = Lease::new(deadlines.connection);
    let served = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(deadlines.header)
        .keep_alive(false)
        // A client may close its side once the request is sent; it still
        // gets the answer. The deadlines bound the wait either way.
        .half_close(true)
        .max_buf_size(MAX_HEAD)
        .serve_connection(TokioIo::new(stream), with_peer(router, peer, lease.clone()))
        // A terminal switches to a WebSocket; its session has its own limits.
        .with_upgrades();
    tokio::pin!(served);
    let deadline = lease.expired();
    tokio::pin!(deadline);
    let mut draining = false;
    loop {
        tokio::select! {
            result = served.as_mut() => {
                if let Err(error) = result {
                    debug!(%error, "a connection ended with an error");
                }
                return;
            }
            () = &mut deadline => {
                // A request may have moved the deadline: say how long it was.
                warn!(lasted_ms = opened.elapsed().as_millis(), "a connection stayed open too long; closing it");
                return;
            }
            // Fires once: after that `draining` keeps it out.
            _ = stopping.changed(), if !draining => {
                draining = true;
                served.as_mut().graceful_shutdown();
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;

    use super::*;

    /// The test process's uid.
    pub(crate) fn own_uid() -> u32 {
        rakitra_testkit::own_uid().unwrap()
    }

    /// A parsed HTTP/1.1 answer.
    #[derive(Debug)]
    pub(crate) struct Answer {
        pub(crate) status: u16,
        pub(crate) headers: Vec<(String, String)>,
        pub(crate) body: String,
    }

    impl Answer {
        pub(crate) fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }

        pub(crate) fn json(&self) -> serde_json::Value {
            serde_json::from_str(&self.body).unwrap()
        }
    }

    pub(crate) use rakitra_testkit::PATIENCE;

    /// Sends `raw` on a new connection and reads until the server closes.
    pub(crate) async fn exchange(path: &Path, raw: &[u8]) -> Option<Answer> {
        let mut stream = UnixStream::connect(path).await.unwrap();
        // The server may close before reading everything; that is an answer too.
        let _ = stream.write_all(raw).await;
        let mut bytes = Vec::new();
        let read = tokio::time::timeout(PATIENCE, stream.read_to_end(&mut bytes)).await;
        assert!(read.is_ok(), "the server neither answered nor closed");
        parse(&bytes)
    }

    /// A `GET` of `target`.
    pub(crate) async fn get(path: &Path, target: &str) -> Answer {
        let request = format!("GET {target} HTTP/1.1\r\nHost: rakitra\r\n\r\n");
        exchange(path, request.as_bytes()).await.unwrap()
    }

    fn parse(bytes: &[u8]) -> Option<Answer> {
        let text = std::str::from_utf8(bytes).ok()?;
        let (head, body) = text.split_once("\r\n\r\n")?;
        let mut lines = head.split("\r\n");
        let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
        let headers = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        Some(Answer {
            status,
            headers,
            body: body.to_owned(),
        })
    }

    /// A server on a temporary socket, with a database for its routes.
    pub(crate) struct Running {
        /// Holds the socket and the database until the server has stopped.
        dir: tempfile::TempDir,
        pub(crate) path: PathBuf,
        pub(crate) database: rakitra_db::Database,
        stop: oneshot::Sender<()>,
        observed: oneshot::Receiver<()>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Running {
        /// Stops the server and waits until it has finished.
        pub(crate) async fn stop(self) {
            self.begin_stop().await.finish().await;
        }

        /// Asks the server to stop and returns once it has seen the request.
        ///
        /// `serve` tells the open connections to drain right after the
        /// shutdown future completes, without awaiting in between, and the
        /// test runtime has one thread: so by the time this returns, every
        /// open connection has been told.
        pub(crate) async fn begin_stop(self) -> Stopping {
            self.stop.send(()).unwrap();
            tokio::time::timeout(PATIENCE, self.observed)
                .await
                .unwrap()
                .unwrap();
            Stopping {
                dir: self.dir,
                task: self.task,
            }
        }
    }

    /// A server that was asked to stop.
    pub(crate) struct Stopping {
        /// Removed only once the server has finished.
        dir: tempfile::TempDir,
        task: tokio::task::JoinHandle<()>,
    }

    impl Stopping {
        /// Waits until the server has finished.
        pub(crate) async fn finish(self) {
            tokio::time::timeout(PATIENCE, self.task)
                .await
                .unwrap()
                .unwrap();
            drop(self.dir);
        }
    }

    pub(crate) fn settings() -> Settings {
        Settings {
            only_uid: None,
            max_connections: 4,
            header_timeout: Duration::from_secs(5),
            connection_timeout: Duration::from_secs(30),
            drain_timeout: Duration::from_secs(5),
        }
    }

    /// The real routes, behind `settings`.
    pub(crate) fn start(settings: Settings, request_timeout: Duration) -> Running {
        start_with(settings, |database| {
            crate::api::router(
                crate::api::App::with_test_key(database).unwrap(),
                request_timeout,
            )
        })
    }

    /// The routes `routes` builds, behind `settings`.
    pub(crate) fn start_with(
        settings: Settings,
        routes: impl FnOnce(rakitra_db::Database) -> Router,
    ) -> Running {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.sock");
        let database = rakitra_db::Database::open(&dir.path().join("data")).unwrap();
        let app = routes(database.clone());
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, stopped) = oneshot::channel();
        let (seen, observed) = oneshot::channel();
        let task = tokio::spawn(async move {
            serve(
                &listener,
                app,
                settings,
                Box::pin(async {
                    // A dropped sender also means stop.
                    let _ = stopped.await;
                    // Nobody waits when the test dropped its `Running`.
                    let _ = seen.send(());
                }),
            )
            .await;
        });
        Running {
            dir,
            path,
            database,
            stop,
            observed,
            task,
        }
    }

    #[tokio::test]
    async fn a_peer_is_known_by_its_uid() {
        let (_client, server) = UnixStream::pair().unwrap();

        let peer = Peer::of(&server).unwrap();

        assert_eq!(peer, Peer::new(own_uid()));
        assert_eq!(peer.source(), format!("socket:uid={}", own_uid()));
        assert!(Peer::new(0).is_root());
        assert_eq!(Peer::new(0).source(), "socket:uid=0");
        assert!(!Peer::new(1000).is_root());
    }

    #[test]
    fn a_peer_the_kernel_did_not_report_is_refused_and_logged() {
        let log = rakitra_testkit::log::capture();

        let unknown = admitted(Err(std::io::Error::from(std::io::ErrorKind::NotConnected)));
        let known = admitted(Ok(Peer::new(1000)));

        assert_eq!(unknown, None);
        assert_eq!(known, Some(Peer::new(1000)));
        assert!(
            log.text().contains(
                "refused a connection: the peer's credentials are unknown error=not connected"
            ),
            "{}",
            log.text()
        );
    }

    #[tokio::test]
    async fn each_request_carries_its_peer() {
        let running = start_with(settings(), |_| {
            Router::new().route(
                "/peer",
                axum::routing::get(|axum::Extension(peer): axum::Extension<Peer>| async move {
                    peer.source()
                }),
            )
        });

        let answer = get(&running.path, "/peer").await;

        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, format!("socket:uid={}", own_uid()));
        running.stop().await;
    }

    #[tokio::test]
    async fn a_peer_is_answered_once_per_connection() {
        let running = start(settings(), Duration::from_secs(5));

        // Two requests on one connection: only the first is answered.
        let answer = exchange(
            &running.path,
            b"GET /v1/version HTTP/1.1\r\nHost: rakitra\r\n\r\nGET /v1/health HTTP/1.1\r\nHost: rakitra\r\n\r\n",
        )
        .await
        .unwrap();

        assert_eq!(answer.status, 200);
        assert_eq!(answer.header("connection"), Some("close"));
        assert_eq!(answer.body.matches("HTTP/1.1").count(), 0);
        assert!(answer.json()["version"].is_string());
        running.stop().await;
    }

    #[tokio::test]
    async fn a_client_that_closes_its_write_side_is_still_answered() {
        rakitra_testkit::log::init();
        let (mut client, server) = UnixStream::pair().unwrap();
        // The request and the end of the client's writes are both waiting
        // before the server reads anything, so it sees them in one read.
        client
            .write_all(b"GET /v1/version HTTP/1.1\r\nHost: rakitra\r\n\r\n")
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        let dir = rakitra_testkit::private_dir().unwrap();
        let database = rakitra_db::Database::open(&dir.path().join("data")).unwrap();
        let (_stop, stopping) = watch::channel(false);
        let deadlines = Deadlines {
            header: PATIENCE,
            connection: PATIENCE,
        };

        let peer = Peer::of(&server).unwrap();
        let serving = tokio::spawn(connection(
            server,
            crate::api::router(crate::api::App::with_test_key(database).unwrap(), PATIENCE),
            peer,
            deadlines,
            stopping,
        ));
        let mut bytes = Vec::new();
        let read = tokio::time::timeout(PATIENCE, client.read_to_end(&mut bytes)).await;

        assert!(read.is_ok(), "the server neither answered nor closed");
        assert_eq!(parse(&bytes).map(|answer| answer.status), Some(200));
        serving.await.unwrap();
    }

    #[tokio::test]
    async fn a_head_cut_short_by_the_clients_eof_ends_the_connection() {
        rakitra_testkit::log::init();
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .write_all(b"GET /v1/version HTTP/1.1\r\nHost: rakitra\r\n")
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        let (_stop, stopping) = watch::channel(false);
        // Only the end of the client's input can end it in time.
        let deadlines = Deadlines {
            header: Duration::from_secs(3600),
            connection: Duration::from_secs(3600),
        };

        let peer = Peer::of(&server).unwrap();
        let serving = tokio::spawn(connection(server, Router::new(), peer, deadlines, stopping));
        let mut bytes = Vec::new();
        let read = tokio::time::timeout(PATIENCE, client.read_to_end(&mut bytes)).await;

        assert!(read.is_ok(), "the connection waited for a deadline");
        assert!(
            parse(&bytes).is_none_or(|answer| answer.status == 400),
            "{bytes:?}"
        );
        tokio::time::timeout(PATIENCE, serving)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn connections_beyond_the_limit_are_closed_unanswered() {
        let log = rakitra_testkit::log::capture();
        let mut limited = settings();
        limited.max_connections = 1;
        let running = start(limited, Duration::from_secs(5));
        // Holds the only slot: connected but silent.
        let _holder = UnixStream::connect(&running.path).await.unwrap();
        tokio::task::yield_now().await;

        let mut answers = Vec::new();
        for _ in 0..3 {
            answers.push(
                exchange(
                    &running.path,
                    b"GET /v1/version HTTP/1.1\r\nHost: rakitra\r\n\r\n",
                )
                .await,
            );
        }

        // The holder may or may not have been accepted first; at least the
        // later connections find the slot taken.
        assert!(answers.iter().skip(1).all(Option::is_none), "{answers:?}");
        let text = log.text();
        assert!(
            text.contains("too many connections, closing a new one max_connections=1"),
            "{text}"
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn only_the_uid_a_socket_is_for_is_served() {
        let log = rakitra_testkit::log::capture();
        let mut other = settings();
        other.only_uid = Some(own_uid() + 1);
        let mut own = settings();
        own.only_uid = Some(own_uid());
        let refused = start(other, Duration::from_secs(5));
        let served = start(own, Duration::from_secs(5));
        let request = b"GET /v1/version HTTP/1.1\r\nHost: rakitra\r\n\r\n";

        let no = exchange(&refused.path, request).await;
        let yes = exchange(&served.path, request).await;

        assert!(no.is_none(), "{no:?}");
        assert_eq!(yes.unwrap().status, 200);
        assert!(
            log.text()
                .contains("refused a connection: only rakitra-proxy uses this socket"),
            "{}",
            log.text()
        );
        refused.stop().await;
        served.stop().await;
    }

    #[tokio::test]
    async fn a_request_on_the_panel_has_no_root_peer() {
        let peer = Peer::new(0).on_panel("203.0.113.7".parse().unwrap());

        assert!(!peer.is_root());
        assert!(peer.on_panel_socket());
        assert_eq!(peer.source(), "203.0.113.7");
        assert!(!Peer::new(0).on_panel_socket());
    }

    #[tokio::test]
    async fn a_client_too_slow_with_its_headers_is_dropped() {
        let mut quick = settings();
        quick.header_timeout = Duration::from_millis(50);
        let running = start(quick, Duration::from_secs(5));
        let mut stream = UnixStream::connect(&running.path).await.unwrap();
        stream
            .write_all(b"GET /v1/version HTTP/1.1\r\n")
            .await
            .unwrap();

        // The server closes the connection without waiting for the rest.
        let mut bytes = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut bytes)).await;

        assert!(read.is_ok(), "the connection was not closed");
        running.stop().await;
    }

    #[tokio::test]
    async fn a_connection_open_too_long_is_closed() {
        let log = rakitra_testkit::log::capture();
        let mut short = settings();
        // Only the connection deadline can close it.
        short.header_timeout = Duration::from_secs(60);
        short.connection_timeout = Duration::from_millis(50);
        let running = start(short, Duration::from_secs(5));
        let mut stream = UnixStream::connect(&running.path).await.unwrap();

        let mut bytes = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut bytes)).await;

        assert!(read.is_ok(), "the connection was not closed");
        assert_eq!(bytes, b"");
        let text = log.text();
        assert!(
            text.contains("a connection stayed open too long; closing it lasted_ms="),
            "{text}"
        );
        running.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_later_deadline_wakes_those_waiting_on_a_lease() {
        let lease = Lease::new(Duration::from_secs(10));
        let mut deadline = lease.0.subscribe();
        deadline.mark_unchanged();

        lease.extend(Duration::from_secs(10));
        lease.extend(Duration::from_secs(1));
        assert!(!deadline.has_changed().unwrap());

        lease.extend(Duration::from_secs(11));
        assert!(deadline.has_changed().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_only_ever_moves_later() {
        let start = Instant::now();
        let lease = Lease::new(Duration::from_secs(10));
        lease.extend(Duration::from_secs(5));
        lease.expired().await;
        assert_eq!(start.elapsed(), Duration::from_secs(10));

        let lease = Lease::new(Duration::from_secs(10));
        let waiting = tokio::spawn({
            let lease = lease.clone();
            async move { lease.expired().await }
        });
        tokio::time::sleep(Duration::from_secs(4)).await;
        // Moved while someone waits on it: they wait for the new deadline.
        lease.extend(Duration::from_secs(20));
        lease.extend(Duration::from_secs(1));
        waiting.await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(34));
    }

    #[tokio::test(start_paused = true)]
    async fn leases_move_the_request_and_its_connection_together() {
        let start = Instant::now();
        let leases = Leases {
            connection: Some(Lease::new(Duration::from_secs(1))),
            request: Lease::new(Duration::from_secs(2)),
        };
        leases.extend(Duration::from_secs(60));
        leases.request.expired().await;
        assert_eq!(start.elapsed(), Duration::from_secs(60));
        leases.connection.as_ref().unwrap().expired().await;
        assert_eq!(start.elapsed(), Duration::from_secs(60));

        let alone = Leases {
            connection: None,
            request: Lease::new(Duration::from_secs(1)),
        };
        alone.extend(Duration::from_secs(5));
        alone.request.expired().await;
        assert_eq!(start.elapsed(), Duration::from_secs(65));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_may_keep_its_connection_open_longer() {
        let mut short = settings();
        short.connection_timeout = Duration::from_millis(50);
        let running = start_with(short, |_| {
            Router::new().route(
                "/long",
                axum::routing::get(
                    |axum::Extension(lease): axum::Extension<Lease>| async move {
                        lease.extend(Duration::from_secs(5));
                        // Paused time: this outlasts the first deadline at once.
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        "done"
                    },
                ),
            )
        });

        let answer = get(&running.path, "/long").await;

        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, "done");
        running.stop().await;
    }

    #[tokio::test]
    async fn oversized_request_heads_are_refused() {
        let running = start(settings(), Duration::from_secs(5));
        let long = "a".repeat(MAX_HEAD);
        let request =
            format!("GET /v1/version HTTP/1.1\r\nHost: rakitra\r\nX-Long: {long}\r\n\r\n");

        let answer = exchange(&running.path, request.as_bytes()).await;

        // hyper answers 431 or just closes; either way no 200.
        assert!(
            answer.as_ref().is_none_or(|answer| answer.status == 431),
            "{answer:?}"
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn shutdown_lets_a_request_in_progress_finish() {
        let (entered, entered_now) = oneshot::channel::<()>();
        let (release, released) = oneshot::channel::<()>();
        // The route tells the test it started, then waits for its release.
        let gates = Arc::new(std::sync::Mutex::new(Some((entered, released))));
        let running = start_with(settings(), move |_| {
            Router::new().route(
                "/slow",
                axum::routing::get(move || {
                    let gates = gates.lock().unwrap().take();
                    async move {
                        if let Some((entered, released)) = gates {
                            entered.send(()).unwrap();
                            released.await.unwrap();
                        }
                        "done"
                    }
                }),
            )
        });
        let path = running.path.clone();
        let client = tokio::spawn(async move { get(&path, "/slow").await });
        tokio::time::timeout(PATIENCE, entered_now)
            .await
            .unwrap()
            .unwrap();

        // Shutdown has reached the connection before the route may finish.
        let stopping = running.begin_stop().await;
        release.send(()).unwrap();
        let answer = tokio::time::timeout(PATIENCE, client)
            .await
            .unwrap()
            .unwrap();
        stopping.finish().await;

        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, "done");
    }

    #[tokio::test]
    async fn shutdown_drops_connections_after_the_drain_timeout() {
        let log = rakitra_testkit::log::capture();
        let mut short = settings();
        // Only the drain timeout can end the stuck request.
        short.header_timeout = Duration::from_secs(60);
        short.connection_timeout = Duration::from_secs(60);
        short.drain_timeout = Duration::from_millis(20);
        let (entered, entered_now) = oneshot::channel::<()>();
        let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
        // The route tells the test it started, then never finishes.
        let running = start_with(short, move |_| {
            Router::new().route(
                "/stuck",
                axum::routing::get(move || {
                    let entered = entered.lock().unwrap().take();
                    async move {
                        if let Some(entered) = entered {
                            entered.send(()).unwrap();
                        }
                        std::future::pending::<&'static str>().await
                    }
                }),
            )
        });
        let path = running.path.clone();
        let client = tokio::spawn(async move {
            exchange(&path, b"GET /stuck HTTP/1.1\r\nHost: rakitra\r\n\r\n").await
        });
        tokio::time::timeout(PATIENCE, entered_now)
            .await
            .unwrap()
            .unwrap();

        running.stop().await;
        let answer = tokio::time::timeout(PATIENCE, client)
            .await
            .unwrap()
            .unwrap();

        // The connection was dropped unanswered.
        assert!(answer.is_none(), "{answer:?}");
        let text = log.text();
        assert!(
            text.contains("stopping; waiting for open connections open=1")
                && text.contains(
                    "connections still open after the drain timeout; dropping them open=1"
                ),
            "{text}"
        );
    }
}
