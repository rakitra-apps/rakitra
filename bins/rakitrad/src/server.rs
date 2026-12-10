//! Accepts connections on the API socket and serves HTTP/1.1 on each.
//!
//! Before a connection gets a slot or a byte is read, its peer must run as
//! one of the allowed uids (`SO_PEERCRED`). Each connection then carries
//! one request (no keep-alive), must send its headers within a deadline,
//! and is closed when it stays open too long. Header size is bounded.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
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

/// Who may connect, how many at once, and the deadlines.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    /// The uids accepted on the socket: rakitrad's own and root.
    pub(crate) allowed_uids: Vec<u32>,
    /// Connections beyond this are closed at once, which bounds memory.
    pub(crate) max_connections: usize,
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
                    if let Err(refusal) = check_peer(&stream, &settings.allowed_uids) {
                        warn!(%refusal, "refused a connection");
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
                        connection(stream, router, deadlines, stopping).await;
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

/// Why a peer was refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The kernel did not report the peer's credentials.
    Unknown(std::io::ErrorKind),
    /// The peer runs as a uid that is not allowed.
    Uid(u32),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(kind) => write!(f, "the peer's credentials are unknown ({kind})"),
            Self::Uid(uid) => write!(f, "the peer runs as uid {uid}, which may not use this API"),
        }
    }
}

/// Accepts the peer only if it runs as one of `allowed`.
///
/// The kernel records the credentials when the connection is made, so the
/// peer cannot change them afterwards.
fn check_peer(stream: &UnixStream, allowed: &[u32]) -> Result<(), Refusal> {
    let uid = stream
        .peer_cred()
        .map_err(|error| Refusal::Unknown(error.kind()))?
        .uid();
    if allowed.contains(&uid) {
        Ok(())
    } else {
        Err(Refusal::Uid(uid))
    }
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
    deadlines: Deadlines,
    mut stopping: watch::Receiver<bool>,
) {
    let served = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(deadlines.header)
        .keep_alive(false)
        // A client may close its side once the request is sent; it still
        // gets the answer. The deadlines bound the wait either way.
        .half_close(true)
        .max_buf_size(MAX_HEAD)
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router));
    tokio::pin!(served);
    let deadline = tokio::time::sleep(deadlines.connection);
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
                warn!(timeout_ms = deadlines.connection.as_millis(), "a connection stayed open too long; closing it");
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
        let request = format!("GET {target} HTTP/1.1\r\nHost: rakitrad\r\n\r\n");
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

    pub(crate) fn settings(allowed_uids: Vec<u32>) -> Settings {
        Settings {
            allowed_uids,
            max_connections: 4,
            header_timeout: Duration::from_secs(5),
            connection_timeout: Duration::from_secs(30),
            drain_timeout: Duration::from_secs(5),
        }
    }

    /// The real routes, behind `settings`.
    pub(crate) fn start(settings: Settings, request_timeout: Duration) -> Running {
        start_with(settings, |database| {
            crate::api::router(database, request_timeout)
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

    #[test]
    fn refusals_say_why() {
        assert_eq!(
            Refusal::Uid(1000).to_string(),
            "the peer runs as uid 1000, which may not use this API"
        );
        assert_eq!(
            Refusal::Unknown(std::io::ErrorKind::NotConnected).to_string(),
            "the peer's credentials are unknown (not connected)"
        );
    }

    #[tokio::test]
    async fn peers_are_checked_against_the_allowed_uids() {
        let (_client, server) = UnixStream::pair().unwrap();
        let uid = own_uid();

        assert_eq!(check_peer(&server, &[uid]), Ok(()));
        assert_eq!(check_peer(&server, &[0, uid]), Ok(()));
        assert_eq!(
            check_peer(&server, &[uid.wrapping_add(1)]),
            Err(Refusal::Uid(uid))
        );
        assert_eq!(check_peer(&server, &[]), Err(Refusal::Uid(uid)));
    }

    #[tokio::test]
    async fn a_peer_that_is_not_allowed_gets_no_answer() {
        let log = rakitra_testkit::log::capture();
        let running = start(
            settings(vec![own_uid().wrapping_add(1)]),
            Duration::from_secs(5),
        );

        let answer = exchange(
            &running.path,
            b"GET /v1/version HTTP/1.1\r\nHost: x\r\n\r\n",
        )
        .await;

        assert!(answer.is_none(), "{answer:?}");
        let text = log.text();
        assert!(
            text.contains(&format!(
                "refused a connection refusal=the peer runs as uid {}, which may not use this API",
                own_uid()
            )),
            "{text}"
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn an_allowed_peer_is_answered_once_per_connection() {
        let running = start(settings(vec![0, own_uid()]), Duration::from_secs(5));

        // Two requests on one connection: only the first is answered.
        let answer = exchange(
            &running.path,
            b"GET /v1/version HTTP/1.1\r\nHost: x\r\n\r\nGET /v1/health HTTP/1.1\r\nHost: x\r\n\r\n",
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
            .write_all(b"GET /v1/version HTTP/1.1\r\nHost: x\r\n\r\n")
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

        let serving = tokio::spawn(connection(
            server,
            crate::api::router(database, PATIENCE),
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
            .write_all(b"GET /v1/version HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        let (_stop, stopping) = watch::channel(false);
        // Only the end of the client's input can end it in time.
        let deadlines = Deadlines {
            header: Duration::from_secs(3600),
            connection: Duration::from_secs(3600),
        };

        let serving = tokio::spawn(connection(server, Router::new(), deadlines, stopping));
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
        let mut limited = settings(vec![own_uid()]);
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
                    b"GET /v1/version HTTP/1.1\r\nHost: x\r\n\r\n",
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
    async fn a_client_too_slow_with_its_headers_is_dropped() {
        let mut quick = settings(vec![own_uid()]);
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
        let mut short = settings(vec![own_uid()]);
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
            text.contains("a connection stayed open too long; closing it timeout_ms=50"),
            "{text}"
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn oversized_request_heads_are_refused() {
        let running = start(settings(vec![own_uid()]), Duration::from_secs(5));
        let long = "a".repeat(MAX_HEAD);
        let request = format!("GET /v1/version HTTP/1.1\r\nHost: x\r\nX-Long: {long}\r\n\r\n");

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
        let running = start_with(settings(vec![own_uid()]), move |_| {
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
        let mut short = settings(vec![own_uid()]);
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
            exchange(&path, b"GET /stuck HTTP/1.1\r\nHost: x\r\n\r\n").await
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
