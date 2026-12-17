//! Connections to apps: HTTP/1.1 over TCP to `127.0.0.1`, with a few idle
//! ones kept per upstream for the next request (ADR 0017, "Penerusan").

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyper::Request;
use hyper::Response;
use hyper::body::Incoming;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tracing::debug;

/// The idle connections kept per upstream.
const IDLE_PER_UPSTREAM: usize = 8;

/// How long an idle connection is kept.
pub(crate) const IDLE_TIME: Duration = Duration::from_secs(30);

/// Why an upstream gave no response.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Connecting failed: nothing listens on the port, most likely.
    Connect(io::Error),
    /// Connecting or the response head took too long.
    Timeout(&'static str),
    /// The connection broke, or the app did not speak HTTP/1.1.
    Exchange(hyper::Error),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(error) => write!(f, "connecting failed: {error}"),
            Self::Timeout(what) => write!(f, "{what} took too long"),
            Self::Exchange(error) => write!(f, "the exchange failed: {error}"),
        }
    }
}

/// An idle connection, and since when.
#[derive(Debug)]
struct Idle {
    sender: SendRequest<Incoming>,
    since: Instant,
}

#[derive(Debug, Default)]
struct Kept {
    idle: Mutex<HashMap<u16, Vec<Idle>>>,
}

impl Kept {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u16, Vec<Idle>>> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests the map inside is still whole.
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The newest idle connection to `port`, if any.
    fn take(&self, port: u16) -> Option<Idle> {
        self.lock().get_mut(&port)?.pop()
    }

    /// Keeps `sender` for the next request to `port`, unless that port
    /// has enough already.
    fn put(&self, port: u16, sender: SendRequest<Incoming>) {
        let mut idle = self.lock();
        let kept = idle.entry(port).or_default();
        if kept.len() < IDLE_PER_UPSTREAM {
            kept.push(Idle {
                sender,
                since: Instant::now(),
            });
        }
    }
}

/// The connections to apps that wait for a request.
#[derive(Debug)]
pub(crate) struct Pool {
    kept: Arc<Kept>,
    connect: Duration,
    response: Duration,
}

impl Pool {
    pub(crate) fn new(connect: Duration, response: Duration) -> Self {
        Self {
            kept: Arc::default(),
            connect,
            response,
        }
    }

    /// Sends `request` to the app on `port`, over a kept connection when
    /// one is ready, and waits for the response head.
    ///
    /// # Errors
    ///
    /// When connecting fails, the app does not answer in time, or the
    /// exchange breaks.
    pub(crate) async fn send(
        &self,
        port: u16,
        request: Request<Incoming>,
    ) -> Result<(Response<Incoming>, Lease), Failure> {
        let mut sender = match self.reuse(port).await {
            Some(sender) => sender,
            None => self.connect(port).await?,
        };
        let response = timeout(self.response, sender.send_request(request))
            .await
            .map_err(|_| Failure::Timeout("the response head"))?
            .map_err(Failure::Exchange)?;
        Ok((
            response,
            Lease {
                port,
                sender: Some(sender),
                done: false,
                kept: Arc::clone(&self.kept),
            },
        ))
    }

    /// A kept connection to `port` that is ready for a request.
    async fn reuse(&self, port: u16) -> Option<SendRequest<Incoming>> {
        loop {
            let Idle { mut sender, since } = self.kept.take(port)?;
            if since.elapsed() >= IDLE_TIME || sender.is_closed() {
                continue;
            }
            if matches!(timeout(self.connect, sender.ready()).await, Ok(Ok(()))) {
                return Some(sender);
            }
        }
    }

    async fn connect(&self, port: u16) -> Result<SendRequest<Incoming>, Failure> {
        let stream = timeout(
            self.connect,
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
        )
        .await
        .map_err(|_| Failure::Timeout("connecting"))?
        .map_err(Failure::Connect)?;
        // Failing only costs latency.
        let _ = stream.set_nodelay(true);
        // The HTTP/1.1 handshake sends nothing, so it cannot stall.
        let (sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(Failure::Exchange)?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                debug!(%error, "an upstream connection ended with an error");
            }
        });
        Ok(sender)
    }

    /// Drops the idle connections kept too long or closed by the app.
    pub(crate) fn prune(&self) {
        self.kept.lock().retain(|_, kept| {
            kept.retain(|idle| idle.since.elapsed() < IDLE_TIME && !idle.sender.is_closed());
            !kept.is_empty()
        });
    }

    /// How many idle connections are kept, for tests.
    #[cfg(test)]
    pub(crate) fn idle(&self) -> usize {
        self.kept.lock().values().map(Vec::len).sum()
    }
}

/// An upstream connection in use by one response. Once the response body
/// has ended, dropping the lease keeps the connection for the next request;
/// before that, dropping it closes the connection, since the rest of the
/// body is still on the way.
#[derive(Debug)]
pub(crate) struct Lease {
    port: u16,
    sender: Option<SendRequest<Incoming>>,
    done: bool,
    kept: Arc<Kept>,
}

impl Lease {
    /// The response body has ended.
    pub(crate) const fn done(&mut self) {
        self.done = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.done
            && let Some(sender) = self.sender.take()
            && !sender.is_closed()
        {
            self.kept.put(self.port, sender);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use http_body_util::Full;
    use hyper::body::Bytes;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};

    use super::*;

    /// A connection over an in-memory stream, driven by a task; the app's
    /// end comes back so the test decides when it closes.
    async fn sender() -> (SendRequest<Incoming>, DuplexStream) {
        let (ours, theirs) = duplex(1024);
        let (sender, connection) = http1::handshake(TokioIo::new(ours)).await.unwrap();
        tokio::spawn(connection);
        (sender, theirs)
    }

    /// Keeps one fresh connection to `port` in `pool`.
    pub(crate) async fn keep_one(pool: &Pool, port: u16) -> DuplexStream {
        let (sender, theirs) = sender().await;
        pool.kept.put(port, sender);
        theirs
    }

    fn pool() -> Pool {
        Pool::new(Duration::from_secs(5), Duration::from_secs(60))
    }

    fn lease(pool: &Pool, port: u16, sender: SendRequest<Incoming>) -> Lease {
        Lease {
            port,
            sender: Some(sender),
            done: false,
            kept: Arc::clone(&pool.kept),
        }
    }

    /// Lets the connection tasks notice what happened to their streams.
    async fn settle() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_dropped_after_the_body_keeps_its_connection() {
        let pool = pool();
        let (sender, _theirs) = sender().await;
        let mut lease = lease(&pool, 20_000, sender);

        lease.done();
        drop(lease);

        assert_eq!(pool.idle(), 1);
        assert!(pool.reuse(20_000).await.is_some());
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_dropped_mid_body_closes_its_connection() {
        let pool = pool();
        let (sender, _theirs) = sender().await;

        drop(lease(&pool, 20_000, sender));

        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_the_app_closed_is_not_kept() {
        let pool = pool();
        let (sender, theirs) = sender().await;
        let mut lease = lease(&pool, 20_000, sender);
        drop(theirs);
        settle().await;

        lease.done();
        drop(lease);

        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn at_most_eight_connections_are_kept_per_upstream() {
        let pool = pool();
        let mut ends = Vec::new();
        for _ in 0..IDLE_PER_UPSTREAM + 2 {
            ends.push(keep_one(&pool, 20_000).await);
        }
        ends.push(keep_one(&pool, 20_001).await);

        assert_eq!(pool.idle(), IDLE_PER_UPSTREAM + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_kept_for_the_idle_time_is_not_reused() {
        let pool = pool();
        let _young = keep_one(&pool, 20_000).await;
        tokio::time::advance(IDLE_TIME.checked_sub(Duration::from_nanos(1)).unwrap()).await;
        assert!(pool.reuse(20_000).await.is_some());

        let _old = keep_one(&pool, 20_000).await;
        tokio::time::advance(IDLE_TIME).await;

        assert!(pool.reuse(20_000).await.is_none());
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_the_app_closed_while_kept_is_skipped() {
        let pool = pool();
        let _open = keep_one(&pool, 20_000).await;
        drop(keep_one(&pool, 20_000).await);
        settle().await;

        // The newest (closed) one is skipped for the older open one.
        assert!(pool.reuse(20_000).await.is_some());
        assert_eq!(pool.idle(), 0);
    }

    /// A request body as the proxy gets one: from a response here, since
    /// only hyper makes them.
    async fn incoming() -> Incoming {
        let (ours, mut theirs) = duplex(1024);
        let (mut sender, connection) = http1::handshake::<_, Full<Bytes>>(TokioIo::new(ours))
            .await
            .unwrap();
        tokio::spawn(connection);
        let response = sender.send_request(Request::new(Full::default()));
        let mut head = [0; 64];
        let _ = theirs.read(&mut head).await.unwrap();
        theirs
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
            .await
            .unwrap();
        let response = response.await.unwrap();
        response.into_body()
    }

    #[tokio::test(start_paused = true)]
    async fn a_kept_connection_that_never_gets_ready_is_dropped() {
        let pool = pool();
        let (mut sender, _theirs) = sender().await;
        // The app never answers this one, so the connection stays busy.
        let _in_flight = sender.send_request(Request::new(incoming().await));
        settle().await;
        pool.kept.put(20_000, sender);
        let start = tokio::time::Instant::now();

        assert!(pool.reuse(20_000).await.is_none());
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn pruning_drops_old_and_closed_connections_and_empty_upstreams() {
        let pool = pool();
        let _old = keep_one(&pool, 20_000).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        let _young = keep_one(&pool, 20_001).await;
        drop(keep_one(&pool, 20_001).await);
        settle().await;
        tokio::time::advance(IDLE_TIME.checked_sub(Duration::from_secs(1)).unwrap()).await;

        pool.prune();

        assert_eq!(pool.idle(), 1);
        assert_eq!(pool.kept.lock().len(), 1);
        assert!(pool.kept.take(20_001).is_some());
    }

    #[test]
    fn failures_say_what_failed() {
        assert_eq!(
            Failure::Connect(io::Error::from(io::ErrorKind::ConnectionRefused)).to_string(),
            "connecting failed: connection refused"
        );
        assert_eq!(
            Failure::Timeout("connecting").to_string(),
            "connecting took too long"
        );
    }
}
