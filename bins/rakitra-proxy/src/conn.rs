//! Visitors' connections: accepting them, bounding how many there are, and
//! closing the ones that stall (ADR 0017, "Batas dasar").
//!
//! hyper's own header timeout also runs while a keep-alive connection waits
//! for its next request, so it cannot tell "sending headers slowly" from
//! "idle between requests". The proxy keeps its own clock instead: a
//! connection is reading a head, busy with a request, or idle, and only
//! the first and last have a deadline.

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::forward::Forwarder;
use crate::upstream::IDLE_TIME;

/// How long to wait before accepting again after `accept` failed (for
/// example, out of file descriptors), so the loop does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// How often a listener may warn that the connection limit is reached, so
/// a flood of connections does not become a flood of log lines.
const LIMIT_WARNING_EVERY: Duration = Duration::from_secs(60);

/// The most a connection buffers while reading a request head: enough for
/// long cookies, small enough that 1024 connections stay within the RAM
/// budget.
const MAX_HEAD: usize = 32 * 1024;

/// The limits on visitors' connections and on the calls to upstreams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// How long a client may take to send a request head.
    pub(crate) header: Duration,
    /// How long a keep-alive connection may wait for its next request.
    pub(crate) idle: Duration,
    /// How long connecting to an upstream may take.
    pub(crate) connect: Duration,
    /// How long an upstream may take to send its response head.
    pub(crate) response: Duration,
    /// How many visitors' connections may be open at once.
    pub(crate) connections: usize,
    /// How long open connections may still run once shutdown starts.
    pub(crate) drain: Duration,
}

impl Limits {
    /// The limits ADR 0017 sets.
    pub(crate) const STANDARD: Self = Self {
        header: Duration::from_secs(10),
        idle: Duration::from_secs(60),
        connect: Duration::from_secs(5),
        response: Duration::from_secs(60),
        connections: 1024,
        drain: Duration::from_secs(10),
    };
}

/// Where a connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reading a request head, which must be complete by then.
    Head(Instant),
    /// Serving a request: the upstream's own limits apply.
    Busy,
    /// Waiting for the next request, until then.
    Idle(Instant),
}

impl Phase {
    const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Head(until) | Self::Idle(until) => Some(until),
            Self::Busy => None,
        }
    }
}

/// The moment `lasting` from now; now itself should that overflow the
/// clock, so a deadline is never lost by being too far off.
fn deadline_in(lasting: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(lasting).unwrap_or(now)
}

/// A connection's phase, shared by the stream that sees bytes arrive, the
/// requests that make it busy, and the task that closes it on time.
#[derive(Debug, Clone)]
pub(crate) struct Clock {
    phase: Arc<watch::Sender<Phase>>,
    header: Duration,
    idle: Duration,
}

impl Clock {
    /// A new connection: its first head is due `header` from now.
    fn new(header: Duration, idle: Duration) -> Self {
        Self {
            phase: Arc::new(watch::Sender::new(Phase::Head(deadline_in(header)))),
            header,
            idle,
        }
    }

    /// Bytes arrived: on an idle connection they start a new head.
    fn bytes_read(&self) {
        let header = self.header;
        self.phase.send_if_modified(|phase| {
            let idle = matches!(phase, Phase::Idle(_));
            if idle {
                *phase = Phase::Head(deadline_in(header));
            }
            idle
        });
    }

    /// A request is being served; the connection idles again once the
    /// returned guard is dropped, which happens with the response body.
    pub(crate) fn working(&self) -> Working {
        self.phase.send_replace(Phase::Busy);
        Working(self.clone())
    }
}

/// Keeps a connection busy while it lives.
#[derive(Debug)]
pub(crate) struct Working(Clock);

impl Drop for Working {
    fn drop(&mut self) {
        self.0
            .phase
            .send_replace(Phase::Idle(deadline_in(self.0.idle)));
    }
}

/// A stream that tells its connection's clock when bytes arrive.
#[derive(Debug)]
struct Watched<S> {
    stream: S,
    clock: Clock,
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.stream).poll_read(cx, buf);
        if matches!(read, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.clock.bytes_read();
        }
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

/// Completes at `until`, or never.
async fn sleep_until(until: Option<Instant>) {
    match until {
        Some(until) => tokio::time::sleep_until(until).await,
        None => std::future::pending().await,
    }
}

/// Serves one visitor's connection until it ends, stalls past its
/// deadline, or shutdown lets its request finish.
pub(crate) async fn connection<S>(
    stream: S,
    peer: IpAddr,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    mut stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let clock = Clock::new(limits.header, limits.idle);
    let mut phases = clock.phase.subscribe();
    let service = {
        let clock = clock.clone();
        service_fn(move |request| {
            let working = clock.working();
            let forwarder = Arc::clone(&forwarder);
            async move { Ok::<_, Infallible>(forwarder.handle(request, peer, working).await) }
        })
    };
    let served = http1::Builder::new()
        // The clock above replaces it; see the module comment.
        .header_read_timeout(None)
        .keep_alive(true)
        .max_buf_size(MAX_HEAD)
        .serve_connection(
            TokioIo::new(Watched {
                stream,
                clock: clock.clone(),
            }),
            service,
        );
    tokio::pin!(served);
    let mut draining = false;
    loop {
        let deadline = phases.borrow_and_update().deadline();
        tokio::select! {
            result = served.as_mut() => {
                if let Err(error) = result {
                    debug!(%error, "a connection ended with an error");
                }
                return;
            }
            () = sleep_until(deadline) => {
                debug!("closing a connection that went quiet");
                return;
            }
            // Never fails: `clock` holds the sender.
            _ = phases.changed() => {}
            // Fires once: after that `draining` keeps it out.
            _ = stopping.changed(), if !draining => {
                draining = true;
                served.as_mut().graceful_shutdown();
            }
        }
    }
}

/// Accepts visitors on `listeners` until `shutdown` completes, then lets
/// the open connections finish their request, waiting at most the drain
/// time.
pub(crate) async fn serve(
    listeners: Vec<TcpListener>,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    shutdown: impl Future<Output = ()>,
) {
    let permits = Arc::new(Semaphore::new(limits.connections));
    let (stop, stopping) = watch::channel(false);
    let mut accepting = JoinSet::new();
    for listener in listeners {
        let (forwarder, permits, stopping) = (
            Arc::clone(&forwarder),
            Arc::clone(&permits),
            stopping.clone(),
        );
        accepting.spawn(accept(listener, forwarder, limits, permits, stopping));
    }
    let mut prune = tokio::time::interval(IDLE_TIME);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            _ = prune.tick() => forwarder.pool().prune(),
        }
    }
    // Nobody may be listening any more once every listener is done.
    let _ = stop.send(true);
    while accepting.join_next().await.is_some() {}
}

/// One listener's loop: accepts until told to stop, then drains its own
/// connections.
async fn accept(
    listener: TcpListener,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    permits: Arc<Semaphore>,
    mut stopping: watch::Receiver<bool>,
) {
    let mut connections = JoinSet::new();
    let mut warned: Option<Instant> = None;
    loop {
        // Connection tasks return nothing and the release build aborts on
        // panic, so a finished task carries nothing worth looking at.
        while connections.try_join_next().is_some() {}
        // At the limit, new connections wait in the listen backlog until
        // one closes (ADR 0017).
        if permits.available_permits() == 0
            && warned.is_none_or(|at| at.elapsed() >= LIMIT_WARNING_EVERY)
        {
            warned = Some(Instant::now());
            warn!(
                max_connections = limits.connections,
                "connection limit reached; new connections wait"
            );
        }
        let permit = tokio::select! {
            _ = stopping.changed() => break,
            permit = Arc::clone(&permits).acquire_owned() => permit,
        };
        // The semaphore is never closed.
        let Ok(permit) = permit else { break };
        tokio::select! {
            _ = stopping.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    // Small writes (heads, WebSocket frames) go out at once.
                    // Failing only costs latency.
                    let _ = stream.set_nodelay(true);
                    let (forwarder, stopping) = (Arc::clone(&forwarder), stopping.clone());
                    connections.spawn(async move {
                        connection(stream, peer.ip().to_canonical(), forwarder, limits, stopping).await;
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
    drop(listener);
    while connections.try_join_next().is_some() {}
    if !connections.is_empty() {
        info!(
            open = connections.len(),
            "stopping; waiting for open connections"
        );
    }
    if tokio::time::timeout(limits.drain, async {
        while connections.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        warn!(
            open = connections.len(),
            "connections still open after the drain time; dropping them"
        );
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio::net::TcpStream;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::forward::tests::{OK, app, proxy_with, read_answer};
    use crate::route::tests::table_of;
    use crate::table::Routes;

    const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";

    fn forwarder(table: Option<rakitra_ipc::proxy::RouteTable>) -> Arc<Forwarder> {
        Arc::new(Forwarder::new(
            Arc::new(Routes::new(table)),
            Limits::STANDARD,
        ))
    }

    /// Serves one connection over an in-memory stream without a table;
    /// returns the client's end.
    async fn open(stopping: watch::Receiver<bool>) -> (BufReader<DuplexStream>, JoinHandle<()>) {
        let (client, server) = duplex(64 * 1024);
        let task = tokio::spawn(connection(
            server,
            LOCAL,
            forwarder(None),
            Limits::STANDARD,
            stopping,
        ));
        // Let the connection start, so its clock starts now.
        tokio::task::yield_now().await;
        (BufReader::new(client), task)
    }

    /// Reads until the proxy closes the connection; how long that took.
    async fn closed_after(client: &mut BufReader<DuplexStream>) -> Duration {
        let start = Instant::now();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        start.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_sends_nothing_is_closed_after_the_header_time() {
        let (_stop, stopping) = watch::channel(false);
        let (mut client, task) = open(stopping).await;

        assert_eq!(closed_after(&mut client).await, Limits::STANDARD.header);
        task.await.unwrap();
    }

    /// hyper caps its read buffer, not the head itself: it reads in
    /// blocks, so a head somewhat over `MAX_HEAD` can still pass. 5.2 sets
    /// an exact limit; this pins the order of magnitude.
    #[tokio::test(start_paused = true)]
    async fn a_head_far_over_the_buffer_limit_is_refused() {
        for (size, status) in [(MAX_HEAD - 1024, 503), (MAX_HEAD * 2, 431)] {
            let (_stop, stopping) = watch::channel(false);
            let (client, _task) = open(stopping).await;
            let (reading, mut writing) = tokio::io::split(client.into_inner());
            let head = format!(
                "GET / HTTP/1.1\r\nHost: example.com\r\nX-Pad: {}\r\n\r\n",
                "a".repeat(size)
            );
            // The proxy may answer before it has read everything.
            let _writer = tokio::spawn(async move {
                let _ = writing.write_all(head.as_bytes()).await;
            });

            let answer = read_answer(&mut BufReader::new(reading)).await;

            assert_eq!(answer.status, status, "{size}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_head_sent_slowly_is_cut_off_at_the_header_time() {
        let (_stop, stopping) = watch::channel(false);
        let (mut client, _task) = open(stopping).await;
        let start = Instant::now();

        client
            .get_mut()
            .write_all(b"GET / HTTP/1.1\r\nHo")
            .await
            .unwrap();
        tokio::time::advance(Duration::from_secs(9)).await;
        client.get_mut().write_all(b"st: exa").await.unwrap();
        closed_after(&mut client).await;

        assert_eq!(start.elapsed(), Limits::STANDARD.header);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_keep_alive_connection_waits_the_idle_time() {
        let (_stop, stopping) = watch::channel(false);
        let (mut client, _task) = open(stopping).await;

        client.get_mut().write_all(REQUEST).await.unwrap();
        assert_eq!(read_answer(&mut client).await.status, 503);

        assert_eq!(closed_after(&mut client).await, Limits::STANDARD.idle);
    }

    #[tokio::test(start_paused = true)]
    async fn a_byte_after_idling_starts_the_header_time_again() {
        let (_stop, stopping) = watch::channel(false);
        let (mut client, _task) = open(stopping).await;
        client.get_mut().write_all(REQUEST).await.unwrap();
        read_answer(&mut client).await;

        tokio::time::advance(Duration::from_secs(30)).await;
        client.get_mut().write_all(b"G").await.unwrap();

        assert_eq!(closed_after(&mut client).await, Limits::STANDARD.header);
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_request_on_the_connection_is_answered() {
        let (_stop, stopping) = watch::channel(false);
        let (mut client, _task) = open(stopping).await;

        for _ in 0..2 {
            client.get_mut().write_all(REQUEST).await.unwrap();
            assert_eq!(read_answer(&mut client).await.status, 503);
            tokio::time::advance(Duration::from_secs(59)).await;
        }
    }

    #[tokio::test]
    async fn a_request_in_progress_outlasts_the_header_and_idle_times() {
        let mut app = app("").await;
        let limits = Limits {
            header: Duration::from_millis(20),
            idle: Duration::from_millis(20),
            response: Duration::from_millis(300),
            ..Limits::STANDARD
        };
        let proxy = proxy_with(
            Some(table_of(&[("example.com", "/", false, &[app.port])])),
            limits,
        )
        .await;

        // The app never answers: the answer is the proxy's 504, which comes
        // only after the response time, long past the other two.
        let answer = proxy.ask(REQUEST).await;

        assert_eq!(answer.status, 504);
        app.request().await;
        proxy.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_closes_an_idle_connection_at_once() {
        let (stop, stopping) = watch::channel(false);
        let (mut client, task) = open(stopping).await;
        client.get_mut().write_all(REQUEST).await.unwrap();
        read_answer(&mut client).await;

        stop.send(true).unwrap();

        assert_eq!(closed_after(&mut client).await, Duration::ZERO);
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_closed_by_the_client_ends() {
        let (_stop, stopping) = watch::channel(false);
        let (client, task) = open(stopping).await;

        drop(client);

        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_breaks_the_protocol_ends_with_an_error_logged() {
        let log = rakitra_testkit::log::capture();
        let (_stop, stopping) = watch::channel(false);
        let (mut client, task) = open(stopping).await;

        client
            .get_mut()
            .write_all(b"\x00\x01 nonsense\r\n\r\n")
            .await
            .unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();

        task.await.unwrap();
        assert!(String::from_utf8_lossy(&rest).starts_with("HTTP/1.1 400"));
        assert!(
            log.text().contains("a connection ended with an error"),
            "{}",
            log.text()
        );
    }

    #[test]
    fn a_clock_moves_from_head_to_busy_to_idle_and_back() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let clock = Clock::new(Duration::from_secs(10), Duration::from_secs(60));
            let now = Instant::now();
            let phase = || *clock.phase.borrow();
            assert_eq!(phase(), Phase::Head(now + Duration::from_secs(10)));

            // Bytes of a head being read change nothing.
            tokio::time::advance(Duration::from_secs(1)).await;
            clock.bytes_read();
            assert_eq!(phase(), Phase::Head(now + Duration::from_secs(10)));

            let working = clock.working();
            assert_eq!(phase(), Phase::Busy);
            assert_eq!(phase().deadline(), None);
            clock.bytes_read();
            assert_eq!(phase(), Phase::Busy);

            drop(working);
            let idle_from = Instant::now();
            assert_eq!(phase(), Phase::Idle(idle_from + Duration::from_secs(60)));

            tokio::time::advance(Duration::from_secs(5)).await;
            clock.bytes_read();
            assert_eq!(phase(), Phase::Head(idle_from + Duration::from_secs(15)));
        });
    }

    #[tokio::test(start_paused = true)]
    async fn writes_pass_through_and_do_not_count_as_reading() {
        let (ours, mut theirs) = duplex(64);
        let clock = Clock::new(Duration::from_secs(10), Duration::from_secs(60));
        let idle = clock.working();
        drop(idle);
        let before = *clock.phase.borrow();
        let mut watched = Watched {
            stream: ours,
            clock: clock.clone(),
        };

        watched.write_all(b"ab").await.unwrap();
        watched.flush().await.unwrap();
        watched.shutdown().await.unwrap();

        let mut got = Vec::new();
        theirs.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"ab");
        assert_eq!(*clock.phase.borrow(), before);
    }

    #[tokio::test(start_paused = true)]
    async fn a_deadline_too_far_off_is_now() {
        assert_eq!(deadline_in(Duration::MAX), Instant::now());
        assert_eq!(
            deadline_in(Duration::from_secs(1)),
            Instant::now() + Duration::from_secs(1)
        );
    }

    #[tokio::test]
    async fn a_connection_over_the_limit_waits_until_one_closes_with_one_warning() {
        let log = rakitra_testkit::log::capture();
        let limits = Limits {
            connections: 1,
            ..Limits::STANDARD
        };
        let proxy = proxy_with(None, limits).await;
        let mut first = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        // The first is accepted (and holds its permit) once it is answered.
        first.get_mut().write_all(REQUEST).await.unwrap();
        assert_eq!(read_answer(&mut first).await.status, 503);
        let mut second = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        second.get_mut().write_all(REQUEST).await.unwrap();

        let mut byte = [0; 1];
        let waiting =
            tokio::time::timeout(Duration::from_millis(200), second.get_mut().peek(&mut byte))
                .await;
        assert!(
            waiting.is_err(),
            "the second was served while the first was open"
        );
        assert!(
            log.text().contains("connection limit reached"),
            "{}",
            log.text()
        );

        drop(first);
        assert_eq!(read_answer(&mut second).await.status, 503);
        // Full again with the second, but it warned a moment ago.
        assert_eq!(log.text().matches("connection limit reached").count(), 1);
        drop(second);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn shutdown_waits_for_a_request_at_most_the_drain_time() {
        let log = rakitra_testkit::log::capture();
        let mut app = app("").await;
        let limits = Limits {
            drain: Duration::from_millis(20),
            ..Limits::STANDARD
        };
        let proxy = proxy_with(
            Some(table_of(&[("example.com", "/", false, &[app.port])])),
            limits,
        )
        .await;
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        client.write_all(REQUEST).await.unwrap();
        app.request().await;

        proxy.stop().await;

        let text = log.text();
        assert!(
            text.contains("stopping; waiting for open connections open=1"),
            "{text}"
        );
        assert!(
            text.contains("connections still open after the drain time; dropping them open=1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn shutdown_lets_a_request_in_progress_finish() {
        let log = rakitra_testkit::log::capture();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let mut app = app(OK).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served = tokio::spawn(serve(
            vec![listener],
            forwarder(Some(table_of(&[("example.com", "/", false, &[app.port])]))),
            Limits::STANDARD,
            async {
                let _ = stopped.await;
            },
        ));
        let mut client = BufReader::new(TcpStream::connect(address).await.unwrap());
        client.get_mut().write_all(REQUEST).await.unwrap();
        assert_eq!(read_answer(&mut client).await.status, 200);
        app.request().await;

        stop.send(()).unwrap();
        served.await.unwrap();

        assert!(!log.text().contains("drain time"), "{}", log.text());
        assert!(TcpStream::connect(address).await.is_err());
    }

    #[tokio::test]
    async fn every_listener_serves() {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let mut listeners = Vec::new();
        let mut addresses = Vec::new();
        for _ in 0..2 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            addresses.push(listener.local_addr().unwrap());
            listeners.push(listener);
        }
        let served = tokio::spawn(serve(listeners, forwarder(None), Limits::STANDARD, async {
            let _ = stopped.await;
        }));

        for address in addresses {
            let mut client = BufReader::new(TcpStream::connect(address).await.unwrap());
            client.get_mut().write_all(REQUEST).await.unwrap();
            assert_eq!(read_answer(&mut client).await.status, 503);
        }
        stop.send(()).unwrap();
        served.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn idle_upstream_connections_are_pruned_on_the_idle_time() {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let forwarder = forwarder(None);
        let served = tokio::spawn(serve(
            vec![listener],
            Arc::clone(&forwarder),
            Limits::STANDARD,
            async {
                let _ = stopped.await;
            },
        ));
        let _app_end = crate::upstream::tests::keep_one(forwarder.pool(), 20_000).await;
        assert_eq!(forwarder.pool().idle(), 1);

        tokio::time::advance(IDLE_TIME).await;
        tokio::task::yield_now().await;

        assert_eq!(forwarder.pool().idle(), 0);
        stop.send(()).unwrap();
        served.await.unwrap();
    }
}
