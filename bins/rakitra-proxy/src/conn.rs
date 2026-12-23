//! Visitors' connections: accepting them, bounding how many there are, and
//! closing the ones that stall (ADR 0017, "Batas dasar").
//!
//! hyper's own header timeout also runs while a keep-alive connection waits
//! for its next request, so it cannot tell "sending headers slowly" from
//! "idle between requests". The proxy keeps its own clock instead: a
//! connection is reading a head, busy with a request, waiting for the
//! app's response head, or idle. Each phase but waiting has a deadline;
//! the pool times the wait for the app. Whatever the app does, a visitor
//! that takes the answer in too slowly has one too.
//!
//! A connection whose request switched to WebSocket ends its HTTP part
//! and becomes a tunnel, which closes once no byte passed either way for
//! the tunnel time.
//!
//! On a TLS connection (ADR 0018) the clock sits below the encryption, so
//! it sees the bytes that really pass. The handshake has the same time as a
//! request head. A connection that agreed on HTTP/2 goes on in [`http2`].

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::Request;
use hyper::body::{Body as _, Incoming};
use hyper::header::{CONNECTION, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::address::Addresses;
use crate::certs::Certificates;
use crate::forward::{Forwarder, Slot, Visitor};
use crate::http2::{self, Sending, Stream};
use crate::pace::{Allowance, MIN_DOWNLOAD};
use crate::tls;
use crate::upstream::IDLE_TIME;

/// How long to wait before accepting again after `accept` failed (for
/// example, out of file descriptors), so the loop does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// How often a listener may warn that a connection limit is reached, so
/// a flood of connections does not become a flood of log lines.
const LIMIT_WARNING_EVERY: Duration = Duration::from_secs(60);

/// The longest head (first line and headers) of a request or of an app's
/// answer, and the most hyper buffers on one connection: enough for long
/// cookies. A longer request head is a 431, a longer answer head a 502.
pub(crate) const MAX_HEAD: usize = 32 * 1024;

/// The limits on visitors' connections and on the calls to upstreams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// How long a client may take to send a request head.
    pub(crate) header: Duration,
    /// How long a keep-alive connection may wait for its next request.
    pub(crate) idle: Duration,
    /// How long connecting to an upstream may take.
    pub(crate) connect: Duration,
    /// How long an upstream may take to send its response head, once the
    /// request body is sent.
    pub(crate) response: Duration,
    /// How long a request in progress may go without a byte read from or
    /// written to the visitor, outside the wait for the response head.
    pub(crate) stall: Duration,
    /// How many bytes a request body may have.
    pub(crate) body: u64,
    /// How long the proxy waits for each next [`MIN_UPLOAD`] bytes of a
    /// request body.
    ///
    /// [`MIN_UPLOAD`]: crate::pace::MIN_UPLOAD
    pub(crate) upload: Duration,
    /// How long the proxy waits for the visitor to take each next
    /// [`MIN_DOWNLOAD`] bytes of the answers.
    ///
    /// [`MIN_DOWNLOAD`]: crate::pace::MIN_DOWNLOAD
    pub(crate) download: Duration,
    /// How long a WebSocket may go without a byte passing either way.
    pub(crate) tunnel: Duration,
    /// How many visitors' connections may be open at once.
    pub(crate) connections: usize,
    /// How many of those connections may come from one address.
    pub(crate) per_address: usize,
    /// How many requests may run at once, over HTTP/1.1 and HTTP/2
    /// together. One address may have `per_address` of them.
    pub(crate) requests: usize,
    /// How many bytes of answers over HTTP/2 may wait for their visitors,
    /// over all connections together, before each has to do with less.
    pub(crate) held: usize,
    /// How many cancelled requests an HTTP/2 connection may have to its name
    /// until it is told goodbye. At twice as many it is closed.
    ///
    /// Each one costs the proxy and the app work, and leaves its place to
    /// the next at once, so the number of streams alone does not bound that
    /// work. The standard is what a visitor needs to leave two full pages in
    /// a row. A goodbye does such a visitor no harm: what still runs is
    /// answered, and the next request goes out on a new connection. One who
    /// sends on regardless is closed.
    pub(crate) cancels: u32,
    /// How many of those connections may be tunnels at once, so plain
    /// requests always keep the rest.
    pub(crate) tunnels: usize,
    /// How long open connections may still run once shutdown starts.
    pub(crate) drain: Duration,
}

impl Limits {
    /// The limits ADR 0017 and ADR 0018 set.
    pub(crate) const STANDARD: Self = Self {
        header: Duration::from_secs(10),
        idle: Duration::from_secs(60),
        connect: Duration::from_secs(5),
        response: Duration::from_secs(60),
        stall: Duration::from_secs(60),
        body: 1024 * 1024 * 1024,
        upload: Duration::from_secs(30),
        download: Duration::from_secs(60),
        tunnel: Duration::from_secs(3600),
        connections: 1024,
        per_address: 256,
        requests: 1024,
        held: 2 * 1024 * 1024,
        cancels: 200,
        tunnels: 512,
        drain: Duration::from_secs(10),
    };
}

/// Where a connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reading a request head, which must be complete by then.
    Head(Instant),
    /// Serving a request, which must make progress.
    Busy,
    /// The request is sent and the app has not answered yet: the pool's
    /// response time applies.
    Waiting,
    /// Waiting for the next request, until then.
    Idle(Instant),
}

/// The moment `lasting` from now; now itself should that overflow the
/// clock, so a deadline is never lost by being too far off.
fn deadline_in(lasting: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(lasting).unwrap_or(now)
}

/// What passed over a connection so far.
#[derive(Debug)]
struct Traffic {
    /// When a byte last passed.
    last: Instant,
    /// The bytes written to the visitor.
    written: u64,
    /// The time the visitor has to take in what the proxy writes.
    download: Allowance,
}

/// A connection's phase, shared by the stream that sees bytes pass, the
/// requests that make it busy, and the task that closes it on time.
#[derive(Debug, Clone)]
pub(crate) struct Clock {
    phase: Arc<watch::Sender<Phase>>,
    /// A busy connection's deadline follows it without waking the task
    /// that watches the phase.
    traffic: Arc<Mutex<Traffic>>,
    /// The tunnel of a request that switched to WebSocket, which runs once
    /// the connection hands itself over.
    tunnels: Arc<Mutex<JoinSet<()>>>,
    /// The number of the newest request on the connection.
    newest: Arc<AtomicU64>,
    limits: Limits,
}

impl Clock {
    /// A new connection: its first head is due `header` from now.
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            phase: Arc::new(watch::Sender::new(Phase::Head(deadline_in(limits.header)))),
            traffic: Arc::new(Mutex::new(Traffic {
                last: Instant::now(),
                written: 0,
                download: Allowance::new(MIN_DOWNLOAD, limits.download),
            })),
            tunnels: Arc::default(),
            newest: Arc::default(),
            limits,
        }
    }

    /// The handshake is done: the first head is due `header` from now.
    fn shaken(&self) {
        self.phase
            .send_replace(Phase::Head(deadline_in(self.limits.header)));
    }

    /// Requests run on an HTTP/2 connection: each keeps its own time, and
    /// only the bytes the visitor must take in are still timed here.
    pub(crate) fn streaming(&self) {
        self.phase.send_replace(Phase::Waiting);
    }

    /// No request runs on an HTTP/2 connection: the next is due `lasting`
    /// from now, whatever other bytes arrive until then.
    pub(crate) fn resting(&self, lasting: Duration) {
        self.phase.send_replace(Phase::Head(deadline_in(lasting)));
    }

    /// Follows the phase.
    pub(crate) fn phases(&self) -> watch::Receiver<impl Copy + use<>> {
        self.phase.subscribe()
    }

    /// A clock and `stream`, whose bytes it watches.
    pub(crate) fn watch<S>(stream: S, limits: Limits) -> (Watched<S>, Self) {
        let clock = Self::new(limits);
        let stream = Watched {
            stream,
            clock: clock.clone(),
        };
        (stream, clock)
    }

    fn traffic(&self) -> MutexGuard<'_, Traffic> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests what is inside is still whole.
        self.traffic.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn progressed(&self) {
        self.traffic().last = Instant::now();
    }

    /// The moment `lasting` after a byte last passed.
    fn quiet_for(&self, lasting: Duration) -> Instant {
        let last = self.traffic().last;
        last.checked_add(lasting).unwrap_or(last)
    }

    /// When the connection is due to close, if it is.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let phase = match *self.phase.borrow() {
            Phase::Head(until) | Phase::Idle(until) => Some(until),
            Phase::Waiting => None,
            Phase::Busy => Some(self.quiet_for(self.limits.stall)),
        };
        // In any phase: the end of an answer may still wait for the visitor
        // once the connection counts as idle.
        let download = self.traffic().download.due();
        phase.into_iter().chain(download).min()
    }

    /// The bytes written to the visitor so far.
    pub(crate) fn written(&self) -> u64 {
        self.traffic().written
    }

    /// A write to the visitor did this.
    pub(crate) fn wrote(&self, written: &Poll<io::Result<usize>>) {
        match *written {
            Poll::Ready(Ok(bytes @ 1..)) => {
                let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
                let mut traffic = self.traffic();
                traffic.last = Instant::now();
                traffic.written = traffic.written.saturating_add(bytes);
                traffic.download.passed(bytes);
            }
            Poll::Pending => {
                let begins = self.traffic().download.wait();
                // This deadline may come sooner than the one the task that
                // closes the connection waits for: wake it.
                self.phase.send_if_modified(|_| begins);
            }
            Poll::Ready(_) => {}
        }
    }

    /// Bytes arrived: on an idle connection they start a new head.
    fn bytes_read(&self) {
        self.progressed();
        let header = self.limits.header;
        self.phase.send_if_modified(|phase| {
            let idle = matches!(phase, Phase::Idle(_));
            if idle {
                *phase = Phase::Head(deadline_in(header));
            }
            idle
        });
    }

    /// A request is being served; the connection idles again once every
    /// clone of the returned guard is dropped: with the response body, and
    /// with the request body should the app answer before reading it all.
    /// A later request may start before that body is dropped: from then on
    /// only the later one counts.
    pub(crate) fn working(&self) -> Working {
        self.progressed();
        self.phase.send_replace(Phase::Busy);
        // All on one task at a time: only the counting must be atomic.
        let number = self.newest.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        Working::new(Timed::Connection {
            clock: self.clone(),
            number,
        })
    }
}

/// Keeps a connection, or a stream of one, busy while any clone of it
/// lives.
#[derive(Debug, Clone)]
pub(crate) struct Working(Arc<Guard>);

impl Working {
    fn new(timed: Timed) -> Self {
        Self(Arc::new(Guard {
            timed,
            body_ended: AtomicBool::new(false),
            slot: OnceLock::new(),
        }))
    }

    /// A request served on an HTTP/2 stream.
    pub(crate) fn on(stream: Arc<Stream>) -> Self {
        Self::new(Timed::Stream(stream))
    }

    /// Whether the request came on an HTTP/2 stream.
    pub(crate) fn is_stream(&self) -> bool {
        matches!(self.0.timed, Timed::Stream(_))
    }

    /// Holds the request's place among those that may run at once, until
    /// every clone is dropped.
    pub(crate) fn hold(&self, slot: Slot) {
        // A request takes one place, at its start.
        let _ = self.0.slot.set(slot);
    }

    /// The app is awaited: for the response head once the request is
    /// sent, or for more of the response body.
    pub(crate) fn waiting(&self) {
        let clock = match &self.0.timed {
            Timed::Connection { clock, .. } => clock,
            Timed::Stream(stream) => return stream.waiting(),
        };
        // No deadline comes sooner, so the task that closes the connection
        // need not wake: it finds out when its current deadline passes.
        clock.phase.send_if_modified(|phase| {
            *phase = Phase::Waiting;
            false
        });
    }

    /// The app answered, or failed to: the request is busy again.
    pub(crate) fn answered(&self) {
        let clock = match &self.0.timed {
            Timed::Connection { clock, .. } => clock,
            Timed::Stream(stream) => return stream.answered(),
        };
        clock.progressed();
        clock.phase.send_if_modified(|phase| {
            let changed = *phase != Phase::Busy;
            *phase = Phase::Busy;
            changed
        });
    }

    /// Some of the request's body arrived. On HTTP/1.1 the connection sees
    /// the bytes itself.
    pub(crate) fn received(&self) {
        if let Timed::Stream(stream) = &self.0.timed {
            stream.progressed();
            stream.sending(Sending::Held);
        }
    }

    /// The app took all that arrived of the request's body, and awaits more.
    pub(crate) fn awaits_body(&self) {
        if let Timed::Stream(stream) = &self.0.timed {
            stream.sending(Sending::Awaited);
        }
    }

    /// Nobody takes the request's body any more.
    pub(crate) fn body_dropped(&self) {
        if let Timed::Stream(stream) = &self.0.timed {
            stream.sending(Sending::Nothing);
        }
    }

    /// The visitor broke the request's body off. Over HTTP/1.1 that ends
    /// the connection as well.
    pub(crate) fn broke_off(&self) {
        if let Timed::Stream(stream) = &self.0.timed {
            stream.broke_off();
        }
    }

    /// Whether the bodies of other requests on the connection may have kept
    /// this one from arriving within the last `time`. An HTTP/1.1
    /// connection carries one at a time.
    pub(crate) fn was_crowded_out(&self, time: Duration) -> bool {
        match &self.0.timed {
            Timed::Connection { .. } => false,
            Timed::Stream(stream) => stream.was_crowded_out(time),
        }
    }

    /// The request has no body, or it was read to its end.
    pub(crate) fn body_ended(&self) {
        self.0.body_ended.store(true, Ordering::Relaxed);
    }

    fn has_body_ended(&self) -> bool {
        self.0.body_ended.load(Ordering::Relaxed)
    }

    /// The request switched to WebSocket: `tunnel` starts now and carries
    /// the connection once hyper hands it over. An HTTP/2 stream never
    /// switches.
    pub(crate) fn tunnel<F>(&self, tunnel: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if let Timed::Connection { clock, .. } = &self.0.timed {
            clock
                .tunnels
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .spawn(tunnel);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
impl Working {
    /// A request on a connection of its own, for tests elsewhere.
    pub(crate) fn alone() -> Self {
        Clock::new(Limits::STANDARD).working()
    }

    /// Whether the connection waits for the app's answer.
    pub(crate) fn is_waiting(&self) -> bool {
        let Timed::Connection { clock, .. } = &self.0.timed else {
            return false;
        };
        *clock.phase.borrow() == Phase::Waiting
    }
}

/// What times a request.
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "one per request, already in an `Arc`: a box would cost each HTTP/1.1 request an allocation"
)]
enum Timed {
    /// The clock of its HTTP/1.1 connection, where it is request `number`.
    Connection { clock: Clock, number: u64 },
    /// Its own HTTP/2 stream.
    Stream(Arc<Stream>),
}

#[derive(Debug)]
struct Guard {
    timed: Timed,
    /// The request's body, if it has one, was read to its end.
    body_ended: AtomicBool,
    slot: OnceLock<Slot>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // A stream tells its connection itself.
        if let Timed::Connection { clock, number } = &self.timed
            && clock.newest.load(Ordering::Relaxed) == *number
        {
            clock
                .phase
                .send_replace(Phase::Idle(deadline_in(clock.limits.idle)));
        }
    }
}

/// A stream that tells its connection's clock when bytes pass.
#[derive(Debug)]
pub(crate) struct Watched<S> {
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
        let written = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.clock.wrote(&written);
        written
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
        let written = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.clock.wrote(&written);
        written
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

/// Serves one visitor's connection without TLS until it ends, stalls past
/// its deadline, or shutdown lets its request finish.
pub(crate) async fn connection<S>(
    stream: S,
    peer: IpAddr,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (stream, clock) = Clock::watch(stream, limits);
    let visitor = Visitor { peer, secure: None };
    converse(stream, clock, visitor, forwarder, stopping).await;
}

/// Like [`connection`], after a TLS handshake with one of `certificates`.
/// A handshake has no request to finish: shutdown ends it.
pub(crate) async fn tls_connection<S>(
    stream: S,
    peer: IpAddr,
    certificates: Arc<Certificates>,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    mut stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (stream, clock) = Clock::watch(stream, limits);
    let shaken = tokio::select! {
        shaken = tokio::time::timeout(limits.header, tls::shake_hands(stream, &certificates)) => shaken,
        _ = stopping.wait_for(|stop| *stop) => return,
    };
    let (stream, host) = match shaken {
        Ok(Ok(Some(shaken))) => shaken,
        // An ACME validation: answered, and nothing more to say.
        Ok(Ok(None)) => return,
        Ok(Err(error)) => {
            debug!(%error, "a TLS handshake failed");
            return;
        }
        Err(_) => {
            debug!("closing a connection whose TLS handshake took too long");
            return;
        }
    };
    drop(certificates);
    clock.shaken();
    let visitor = Visitor {
        peer,
        secure: Some(Arc::new(host)),
    };
    if stream.get_ref().1.alpn_protocol() == Some(b"h2") {
        // Boxed, so the HTTP/1.1 connections do not take its room too.
        Box::pin(http2::converse(
            stream, clock, visitor, forwarder, limits, stopping,
        ))
        .await;
    } else {
        converse(stream, clock, visitor, forwarder, stopping).await;
    }
}

/// Answers the HTTP/1.1 requests of `visitor` on `stream`, whose bytes `clock`
/// watches.
async fn converse<S>(
    stream: S,
    clock: Clock,
    visitor: Visitor,
    forwarder: Arc<Forwarder>,
    mut stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut phases = clock.phase.subscribe();
    let service = {
        let clock = clock.clone();
        service_fn(move |request: Request<Incoming>| {
            let working = clock.working();
            let (forwarder, visitor) = (Arc::clone(&forwarder), visitor.clone());
            async move {
                if request.body().is_end_stream() {
                    working.body_ended();
                }
                let mut response = forwarder.handle(request, &visitor, working.clone()).await;
                // No request may follow an answer that overtook its
                // request's body: hyper (1.13.1 too) can put its own 400
                // for it before the rest of that answer.
                if !working.has_body_ended() {
                    let close = HeaderValue::from_static("close");
                    response.headers_mut().insert(CONNECTION, close);
                }
                Ok::<_, Infallible>(response)
            }
        })
    };
    let served = http1::Builder::new()
        // The clock above replaces it; see the module comment.
        .header_read_timeout(None)
        .keep_alive(true)
        .max_buf_size(MAX_HEAD)
        // The buffer alone is no exact limit: hyper reads in blocks.
        .max_header_size(MAX_HEAD)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(served);
    let mut draining = false;
    loop {
        phases.borrow_and_update();
        let deadline = clock.deadline();
        tokio::select! {
            result = served.as_mut() => {
                if let Err(error) = result {
                    debug!(%error, "a connection ended with an error");
                    return;
                }
                break;
            }
            // Without a deadline the timer stays out: nothing to wait for.
            () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                if deadline.is_some() => {
                // A busy connection's deadline moves with its progress.
                if clock.deadline().is_some_and(|due| due <= Instant::now()) {
                    debug!("closing a connection that went quiet or took its answer in too slowly");
                    return;
                }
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
    tunnel(&clock, stopping).await;
}

/// Runs the tunnel of a connection that switched to WebSocket, if it did,
/// until both sides are done, no byte passed either way for the tunnel
/// time, or shutdown starts.
async fn tunnel(clock: &Clock, mut stopping: watch::Receiver<bool>) {
    // Dropping the set aborts a tunnel still running.
    let mut tunnels =
        std::mem::take(&mut *clock.tunnels.lock().unwrap_or_else(PoisonError::into_inner));
    let limit = clock.limits.tunnel;
    loop {
        let due = clock.quiet_for(limit);
        tokio::select! {
            // Without a tunnel, the connection simply ended.
            _ = tunnels.join_next() => return,
            () = tokio::time::sleep_until(due) => {
                if clock.quiet_for(limit) <= Instant::now() {
                    debug!("closing a WebSocket that went quiet");
                    return;
                }
            }
            // A tunnel has no request to finish: shutdown closes it.
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    }
}

/// An address visitors connect to.
#[derive(Debug)]
pub(crate) struct Listener {
    socket: TcpListener,
    /// The certificates for TLS; without them, visitors speak plain HTTP.
    certificates: Option<Arc<Certificates>>,
}

impl Listener {
    pub(crate) const fn plain(socket: TcpListener) -> Self {
        Self {
            socket,
            certificates: None,
        }
    }

    pub(crate) const fn tls(socket: TcpListener, certificates: Arc<Certificates>) -> Self {
        Self {
            socket,
            certificates: Some(certificates),
        }
    }
}

/// Accepts visitors on `listeners` until `shutdown` completes, then lets
/// the open connections finish their request, waiting at most the drain
/// time.
pub(crate) async fn serve(
    listeners: Vec<Listener>,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    shutdown: impl Future<Output = ()>,
) {
    let permits = Arc::new(Semaphore::new(limits.connections));
    let addresses = Arc::new(Addresses::new(limits.per_address));
    let (stop, stopping) = watch::channel(false);
    let mut accepting = JoinSet::new();
    for listener in listeners {
        let (forwarder, permits, addresses, stopping) = (
            Arc::clone(&forwarder),
            Arc::clone(&permits),
            Arc::clone(&addresses),
            stopping.clone(),
        );
        accepting.spawn(accept(
            listener, forwarder, limits, permits, addresses, stopping,
        ));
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

/// Whether a listener that last warned at `warned` may warn again; if so,
/// it does so now.
fn may_warn(warned: &mut Option<Instant>) -> bool {
    let may = warned.is_none_or(|at| at.elapsed() >= LIMIT_WARNING_EVERY);
    if may {
        *warned = Some(Instant::now());
    }
    may
}

/// One listener's loop: accepts until told to stop, then drains its own
/// connections.
async fn accept(
    listener: Listener,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    permits: Arc<Semaphore>,
    addresses: Arc<Addresses>,
    mut stopping: watch::Receiver<bool>,
) {
    let Listener {
        socket,
        certificates,
    } = listener;
    let mut connections = JoinSet::new();
    let (mut warned_full, mut warned_address) = (None, None);
    loop {
        // Connection tasks return nothing and the release build aborts on
        // panic, so a finished task carries nothing worth looking at.
        while connections.try_join_next().is_some() {}
        // At the limit, new connections wait in the listen backlog until
        // one closes (ADR 0017).
        if permits.available_permits() == 0 && may_warn(&mut warned_full) {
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
            accepted = socket.accept() => match accepted {
                Ok((stream, peer)) => {
                    let peer = peer.ip().to_canonical();
                    // Closed rather than left waiting: the backlog is
                    // shared with every other visitor.
                    let Some(place) = addresses.enter(peer) else {
                        if may_warn(&mut warned_address) {
                            warn!(
                                max_connections = limits.per_address,
                                "too many connections from one address; closing new ones"
                            );
                        }
                        continue;
                    };
                    // Small writes (heads, WebSocket frames) go out at once.
                    // Failing only costs latency.
                    let _ = stream.set_nodelay(true);
                    let (forwarder, stopping) = (Arc::clone(&forwarder), stopping.clone());
                    // Two tasks rather than one with a choice inside, which
                    // would make every plain one as large as a TLS one.
                    match certificates.clone() {
                        Some(certificates) => connections.spawn(async move {
                            // Workers share the port; rakitrad checks them.
                            if crate::agent::is_worker(&stream).await {
                                crate::agent::bridge(stream, forwarder.agent_socket(), stopping)
                                    .await;
                                drop((place, permit));
                                return;
                            }
                            tls_connection(
                                stream, peer, certificates, forwarder, limits, stopping,
                            )
                            .await;
                            drop((place, permit));
                        }),
                        None => connections.spawn(async move {
                            connection(stream, peer, forwarder, limits, stopping).await;
                            drop((place, permit));
                        }),
                    };
                }
                Err(error) => {
                    warn!(%error, "accepting a connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    drop(socket);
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
    use crate::forward::tests::{App, OK, Proxy, app, eventually, proxy_with, read_answer, soon};
    use crate::route::tests::table_of;
    use crate::table::Routes;

    const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";

    fn forwarder(table: Option<rakitra_ipc::proxy::RouteTable>) -> Arc<Forwarder> {
        Arc::new(Forwarder::new(
            Arc::new(Routes::new(table)),
            None,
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
        eventually(client.read_to_end(&mut rest)).await.unwrap();
        start.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_sends_nothing_is_closed_after_the_header_time() {
        let (_stop, stopping) = watch::channel(false);
        let (mut client, task) = open(stopping).await;

        assert_eq!(closed_after(&mut client).await, Limits::STANDARD.header);
        eventually(task).await.unwrap();
    }

    /// A request head of exactly `size` bytes.
    fn head_of(size: usize) -> String {
        let (start, end) = ("GET / HTTP/1.1\r\nHost: example.com\r\nX-Pad: ", "\r\n\r\n");
        let pad = size.checked_sub(start.len().strict_add(end.len())).unwrap();
        format!("{start}{}{end}", "a".repeat(pad))
    }

    #[tokio::test(start_paused = true)]
    async fn a_head_up_to_the_limit_passes_and_one_byte_more_is_refused() {
        // In one piece, in pieces smaller than hyper's reads, and cut
        // right at the limit.
        for piece in [MAX_HEAD * 2, 1000, MAX_HEAD] {
            for (size, status) in [
                (MAX_HEAD - 1, 503),
                (MAX_HEAD, 503),
                (MAX_HEAD + 1, 431),
                (MAX_HEAD * 2, 431),
            ] {
                let (_stop, stopping) = watch::channel(false);
                let (client, _task) = open(stopping).await;
                let (reading, mut writing) = tokio::io::split(client.into_inner());
                let head = head_of(size);
                // The proxy may answer before it has read everything.
                let _writer = tokio::spawn(async move {
                    for piece in head.as_bytes().chunks(piece) {
                        let _ = writing.write_all(piece).await;
                    }
                });

                let answer = read_answer(&mut BufReader::new(reading)).await;

                assert_eq!(answer.status, status, "{size} in pieces of {piece}");
            }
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
            // Waiting for the app is no stall.
            stall: Duration::from_millis(20),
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

    /// A proxy with a short stall limit in front of an app that answers
    /// `reply`; a connection to it on which `request` was sent.
    async fn stalling(reply: &'static str, request: &[u8]) -> (Proxy, App, BufReader<TcpStream>) {
        let limits = Limits {
            stall: Duration::from_millis(100),
            ..Limits::STANDARD
        };
        asked(reply, request, limits).await
    }

    /// A proxy in front of an app that answers `reply`; a connection to it
    /// on which `request` was sent.
    async fn asked(
        reply: &'static str,
        request: &[u8],
        limits: Limits,
    ) -> (Proxy, App, BufReader<TcpStream>) {
        let app = app(reply).await;
        let proxy = proxy_with(
            Some(table_of(&[("example.com", "/", false, &[app.port])])),
            limits,
        )
        .await;
        let mut client = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        client.get_mut().write_all(request).await.unwrap();
        (proxy, app, client)
    }

    #[tokio::test]
    async fn a_visitor_that_stops_sending_its_body_is_cut_off() {
        let (proxy, _app, mut client) = stalling(
            OK,
            b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 10\r\n\r\nabc",
        )
        .await;
        let start = Instant::now();

        let mut answer = Vec::new();
        let _ = soon(client.read_to_end(&mut answer)).await;

        // Long before the header, idle and response times.
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(answer.is_empty(), "{}", String::from_utf8_lossy(&answer));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_visitor_that_stops_reading_the_answer_is_cut_off() {
        // More than the socket buffers on both sides take in.
        const SIZE: usize = 64 * 1024 * 1024;
        let reply: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\n\r\n{}",
                "a".repeat(SIZE)
            )
            .into_boxed_str(),
        );
        // Each limit does so by itself.
        for (stall, download) in [(100, 60_000), (60_000, 100)] {
            let limits = Limits {
                stall: Duration::from_millis(stall),
                download: Duration::from_millis(download),
                ..Limits::STANDARD
            };
            let (proxy, mut app, mut client) = asked(reply, REQUEST, limits).await;
            app.request().await;
            tokio::time::sleep(Duration::from_millis(500)).await;

            let mut answer = Vec::new();
            let _ = soon(client.read_to_end(&mut answer)).await;

            assert!(answer.len() < SIZE, "{}", answer.len());
            proxy.stop().await;
        }
    }

    #[tokio::test]
    async fn an_app_that_goes_quiet_mid_answer_keeps_the_connection_open() {
        // Like a stream of events between two of them.
        let (proxy, mut app, mut client) = stalling(
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort",
            REQUEST,
        )
        .await;
        app.request().await;
        let mut head = Vec::new();
        soon(async {
            while !head.ends_with(b"short") {
                head.push(client.read_u8().await.unwrap());
            }
        })
        .await;

        let more = tokio::time::timeout(Duration::from_millis(500), client.read_u8()).await;

        assert!(more.is_err(), "{more:?}");
        drop(client);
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
        eventually(task).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_closed_by_the_client_ends() {
        let (_stop, stopping) = watch::channel(false);
        let (client, task) = open(stopping).await;

        drop(client);

        eventually(task).await.unwrap();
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
        eventually(client.read_to_end(&mut rest)).await.unwrap();

        eventually(task).await.unwrap();
        assert!(String::from_utf8_lossy(&rest).starts_with("HTTP/1.1 400"));
        assert!(
            log.text().contains("a connection ended with an error"),
            "{}",
            log.text()
        );
    }

    #[tokio::test]
    async fn only_an_answer_after_waiting_wakes_the_watcher() {
        let clock = Clock::new(Limits::STANDARD);
        let working = clock.working();
        let mut watcher = clock.phase.subscribe();
        watcher.borrow_and_update();

        // Waiting moves no deadline sooner: nobody needs waking.
        working.waiting();
        assert!(!watcher.has_changed().unwrap());

        // The answer brings the stall deadline back.
        working.answered();
        assert!(watcher.has_changed().unwrap());
        watcher.borrow_and_update();

        // Already busy: nothing new to see.
        working.answered();
        assert!(!watcher.has_changed().unwrap());
    }

    #[test]
    fn a_clock_moves_from_head_to_busy_to_idle_and_back() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let clock = Clock::new(Limits::STANDARD);
            let now = Instant::now();
            let phase = || *clock.phase.borrow();
            assert_eq!(phase(), Phase::Head(now + Duration::from_secs(10)));
            assert_eq!(clock.deadline(), Some(now + Duration::from_secs(10)));

            // Bytes of a head being read change nothing.
            tokio::time::advance(Duration::from_secs(1)).await;
            clock.bytes_read();
            assert_eq!(phase(), Phase::Head(now + Duration::from_secs(10)));

            let working = clock.working();
            let body = working.clone();
            assert_eq!(phase(), Phase::Busy);
            let busy_from = Instant::now();
            assert_eq!(clock.deadline(), Some(busy_from + Duration::from_secs(60)));
            // Progress moves a busy deadline.
            tokio::time::advance(Duration::from_secs(7)).await;
            clock.bytes_read();
            assert_eq!(phase(), Phase::Busy);
            assert_eq!(clock.deadline(), Some(busy_from + Duration::from_secs(67)));

            working.waiting();
            assert_eq!(phase(), Phase::Waiting);
            assert_eq!(clock.deadline(), None);
            tokio::time::advance(Duration::from_secs(90)).await;
            working.answered();
            assert_eq!(phase(), Phase::Busy);
            assert_eq!(
                clock.deadline(),
                Some(Instant::now() + Duration::from_secs(60))
            );

            // Busy until the last clone goes.
            drop(working);
            assert_eq!(phase(), Phase::Busy);
            drop(body);
            let idle_from = Instant::now();
            assert_eq!(phase(), Phase::Idle(idle_from + Duration::from_secs(60)));

            tokio::time::advance(Duration::from_secs(5)).await;
            clock.bytes_read();
            assert_eq!(phase(), Phase::Head(idle_from + Duration::from_secs(15)));
        });
    }

    #[tokio::test(start_paused = true)]
    async fn writes_pass_through_and_count_as_progress_only() {
        let (ours, mut theirs) = duplex(64);
        let clock = Clock::new(Limits::STANDARD);
        let working = clock.working();
        let mut watched = Watched {
            stream: ours,
            clock: clock.clone(),
        };
        tokio::time::advance(Duration::from_secs(30)).await;

        watched.write_all(b"ab").await.unwrap();
        let written = Instant::now();
        assert_eq!(clock.deadline(), Some(written + Duration::from_secs(60)));
        tokio::time::advance(Duration::from_secs(5)).await;
        let written_now = watched
            .write_vectored(&[io::IoSlice::new(b"c")])
            .await
            .unwrap();
        assert_eq!(written_now, 1);
        assert_eq!(*clock.phase.borrow(), Phase::Busy);
        assert_eq!(clock.deadline(), Some(written + Duration::from_secs(65)));
        drop(working);
        let idle = *clock.phase.borrow();
        watched.write_all(b"d").await.unwrap();
        watched.flush().await.unwrap();
        watched.shutdown().await.unwrap();

        let mut got = Vec::new();
        eventually(theirs.read_to_end(&mut got)).await.unwrap();
        assert_eq!(got, b"abcd");
        // Writing does not start a head.
        assert_eq!(*clock.phase.borrow(), idle);
    }

    /// A busy connection whose visitor takes in `room` bytes at most before
    /// it reads them.
    fn writing(room: usize) -> (Watched<DuplexStream>, DuplexStream, Working) {
        let (ours, theirs) = duplex(room);
        let clock = Clock::new(Limits::STANDARD);
        let working = clock.working();
        let watched = Watched {
            stream: ours,
            clock,
        };
        (watched, theirs, working)
    }

    /// Writes until the visitor takes no more, which is soon.
    async fn fill(watched: &mut Watched<DuplexStream>) {
        let full = tokio::time::timeout(Duration::ZERO, async {
            for _ in 0..64 {
                watched.write_all(&[0; 1024]).await.unwrap();
            }
        });
        assert!(full.await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn taking_the_answer_in_drops_holds_the_connection_for_the_download_time() {
        let (mut watched, mut theirs, _working) = writing(4096);
        fill(&mut watched).await;
        let blocked = Instant::now();

        for _ in 0..5 {
            tokio::time::advance(Duration::from_secs(10)).await;
            theirs.read_exact(&mut [0; 2048]).await.unwrap();
            // Sending something does not help either.
            theirs.write_all(b"a").await.unwrap();
            watched.read_exact(&mut [0]).await.unwrap();
            fill(&mut watched).await;
        }

        let due = blocked + Duration::from_secs(60);
        assert_eq!(watched.clock.deadline(), Some(due));
    }

    #[tokio::test(start_paused = true)]
    async fn taking_the_answer_at_the_minimum_starts_the_download_time_again() {
        let (mut watched, mut theirs, _working) = writing(16 * 1024);
        fill(&mut watched).await;

        for _ in 0..3 {
            tokio::time::advance(Duration::from_secs(59)).await;
            theirs.read_exact(&mut [0; 16 * 1024]).await.unwrap();
            fill(&mut watched).await;
            let due = Instant::now() + Duration::from_secs(60);
            assert_eq!(watched.clock.deadline(), Some(due));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_goes_quiet_does_not_excuse_a_visitor_that_stopped_reading() {
        let (mut watched, mut theirs, working) = writing(4096);
        fill(&mut watched).await;
        let due = Instant::now() + Duration::from_secs(60);
        working.waiting();
        assert_eq!(watched.clock.deadline(), Some(due));

        // Once the visitor took it all, only the app is awaited.
        theirs.read_exact(&mut [0; 4096]).await.unwrap();
        watched.write_all(b"a").await.unwrap();
        assert_eq!(watched.clock.deadline(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_an_answer_buys_a_visitor_that_stopped_reading_no_time() {
        let (mut watched, _theirs, working) = writing(4096);
        fill(&mut watched).await;
        let due = Instant::now() + Duration::from_secs(60);
        tokio::time::advance(Duration::from_secs(50)).await;

        // The rest of the answer waits in hyper's buffer.
        drop(working);
        assert!(matches!(*watched.clock.phase.borrow(), Phase::Idle(_)));
        assert_eq!(watched.clock.deadline(), Some(due));

        // Nor does the start of another request.
        watched.clock.bytes_read();
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(matches!(*watched.clock.phase.borrow(), Phase::Head(_)));
        assert_eq!(watched.clock.deadline(), Some(due));
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_stops_reading_wakes_the_watcher_once() {
        let (mut watched, _theirs, working) = writing(4096);
        // No deadline so far: the watcher would sleep on.
        working.waiting();
        let mut phases = watched.clock.phase.subscribe();
        phases.borrow_and_update();

        fill(&mut watched).await;
        assert!(phases.has_changed().unwrap());
        assert_eq!(*phases.borrow_and_update(), Phase::Waiting);

        fill(&mut watched).await;
        assert!(!phases.has_changed().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn reading_nothing_is_no_progress() {
        let (ours, theirs) = duplex(64);
        let clock = Clock::new(Limits::STANDARD);
        drop(clock.working());
        let idle = *clock.phase.borrow();
        let mut watched = Watched {
            stream: ours,
            clock: clock.clone(),
        };
        let mut buffer = [0; 8];

        // Nothing to read yet, then the end of the stream.
        assert!(
            tokio::time::timeout(Duration::ZERO, watched.read(&mut buffer))
                .await
                .is_err()
        );
        assert_eq!(*clock.phase.borrow(), idle);
        drop(theirs);
        assert_eq!(watched.read(&mut buffer).await.unwrap(), 0);

        assert_eq!(*clock.phase.borrow(), idle);
    }

    /// A writer that keeps the default: no vectored writes.
    struct Plain;

    impl AsyncWrite for Plain {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn flushing_and_vectored_writes_follow_the_stream() {
        let (ours, mut theirs) = duplex(64);
        let clock = Clock::new(Limits::STANDARD);
        let mut buffered = Watched {
            stream: tokio::io::BufWriter::new(ours),
            clock: clock.clone(),
        };
        let plain = Watched {
            stream: Plain,
            clock,
        };
        assert!(buffered.is_write_vectored());
        assert!(!plain.is_write_vectored());

        buffered.write_all(b"ab").await.unwrap();
        buffered.flush().await.unwrap();

        let mut got = [0; 2];
        tokio::time::timeout(Duration::from_secs(1), theirs.read_exact(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&got, b"ab");
    }

    #[tokio::test]
    async fn a_connection_under_the_limit_brings_no_limit_warning() {
        let log = rakitra_testkit::log::capture();
        let proxy = proxy_with(None, Limits::STANDARD).await;

        assert_eq!(proxy.ask(REQUEST).await.status, 503);
        proxy.stop().await;

        assert!(
            !log.text().contains("connection limit reached"),
            "{}",
            log.text()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_newest_request_makes_the_connection_idle() {
        let clock = Clock::new(Limits::STANDARD);
        // Its body may outlive its answer, and the next request follow.
        let first = clock.working();
        let second = clock.working();

        drop(first);
        assert_eq!(*clock.phase.borrow(), Phase::Busy);

        drop(second);
        assert_eq!(
            *clock.phase.borrow(),
            Phase::Idle(Instant::now() + Duration::from_secs(60))
        );
    }

    /// A connection to `address` from the loopback address `from`.
    async fn from_address(from: Ipv4Addr, address: std::net::SocketAddr) -> BufReader<TcpStream> {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind((from, 0).into()).unwrap();
        BufReader::new(socket.connect(address).await.unwrap())
    }

    #[tokio::test]
    async fn one_address_has_so_many_connections_at_once_over_all_listeners() {
        const OTHER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
        let log = rakitra_testkit::log::capture();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let mut listeners = Vec::new();
        for _ in 0..2 {
            listeners.push(Listener::plain(
                TcpListener::bind("127.0.0.1:0").await.unwrap(),
            ));
        }
        let first = listeners[0].socket.local_addr().unwrap();
        let second = listeners[1].socket.local_addr().unwrap();
        let limits = Limits {
            per_address: 2,
            ..Limits::STANDARD
        };
        let served = tokio::spawn(serve(listeners, forwarder(None), limits, async {
            let _ = stopped.await;
        }));
        let mut open = Vec::new();
        for address in [first, second] {
            let mut client = from_address(Ipv4Addr::LOCALHOST, address).await;
            client.get_mut().write_all(REQUEST).await.unwrap();
            assert_eq!(read_answer(&mut client).await.status, 503);
            open.push(client);
        }

        // Closed unanswered, on either listener.
        for address in [first, first, second] {
            let mut third = from_address(Ipv4Addr::LOCALHOST, address).await;
            let mut answer = Vec::new();
            let _ = soon(third.read_to_end(&mut answer)).await;
            assert!(answer.is_empty(), "{}", String::from_utf8_lossy(&answer));
        }
        // Once per listener, however many are closed.
        let warning = "too many connections from one address";
        assert_eq!(log.text().matches(warning).count(), 2, "{}", log.text());

        // Another address has places of its own.
        let mut other = from_address(OTHER, first).await;
        other.get_mut().write_all(REQUEST).await.unwrap();
        assert_eq!(read_answer(&mut other).await.status, 503);

        // A closed connection gives its place back.
        open.clear();
        soon(async {
            loop {
                let mut again = from_address(Ipv4Addr::LOCALHOST, first).await;
                // Fails while the closed ones are still being noticed.
                let _ = again.get_mut().write_all(REQUEST).await;
                if again.read_u8().await.is_ok() {
                    break;
                }
            }
        })
        .await;
        drop(other);
        stop.send(()).unwrap();
        soon(served).await.unwrap();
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
            vec![Listener::plain(listener)],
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
        soon(served).await.unwrap();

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
            listeners.push(Listener::plain(listener));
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
        soon(served).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn idle_upstream_connections_are_pruned_on_the_idle_time() {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let forwarder = forwarder(None);
        let served = tokio::spawn(serve(
            vec![Listener::plain(listener)],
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
        eventually(served).await.unwrap();
    }

    /// A connection that switched to WebSocket: its clock, and the
    /// visitor's and the app's ends of a tunnel that copies between them.
    fn switched() -> (Clock, DuplexStream, DuplexStream) {
        let clock = Clock::new(Limits::STANDARD);
        let (visitor, visitor_side) = duplex(1024);
        let (app, mut app_side) = duplex(1024);
        let watched = clock.clone();
        clock.working().tunnel(async move {
            let mut visitor_side = Watched {
                stream: visitor_side,
                clock: watched,
            };
            let _ = tokio::io::copy_bidirectional(&mut visitor_side, &mut app_side).await;
        });
        (clock, visitor, app)
    }

    /// Waits for a tunnel in paused time, failing the test if it hangs:
    /// the tunnel time is longer than `eventually` waits.
    async fn within_a_day<F: Future>(work: F) -> F::Output {
        tokio::time::timeout(Duration::from_hours(24), work)
            .await
            .expect("done within a day")
    }

    /// Runs the tunnel of `clock`; how long it ran.
    fn run_tunnel(clock: Clock, stopping: watch::Receiver<bool>) -> JoinHandle<Duration> {
        tokio::spawn(async move {
            let start = Instant::now();
            tunnel(&clock, stopping).await;
            start.elapsed()
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_websocket_is_closed_after_the_tunnel_time() {
        let (_stop, stopping) = watch::channel(false);
        let (clock, _visitor, mut app) = switched();

        let ran = within_a_day(run_tunnel(clock, stopping)).await.unwrap();

        assert_eq!(ran, Limits::STANDARD.tunnel);
        // The tunnel itself was stopped: the app sees the end.
        let mut rest = Vec::new();
        soon(app.read_to_end(&mut rest)).await.unwrap();
        assert_eq!(rest, b"");
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_either_way_keep_a_websocket_open() {
        let (_stop, stopping) = watch::channel(false);
        let (clock, mut visitor, mut app) = switched();
        let task = run_tunnel(clock, stopping);
        // The tunnel's time starts now, before the clock moves.
        tokio::task::yield_now().await;
        let while_open = Duration::from_mins(40);
        let mut byte = [0; 1];

        tokio::time::advance(while_open).await;
        app.write_all(b"x").await.unwrap();
        soon(visitor.read_exact(&mut byte)).await.unwrap();
        tokio::time::advance(while_open).await;
        visitor.write_all(b"y").await.unwrap();
        soon(app.read_exact(&mut byte)).await.unwrap();

        assert_eq!(&byte, b"y");
        assert_eq!(
            within_a_day(task).await.unwrap(),
            while_open * 2 + Limits::STANDARD.tunnel
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_websocket_both_sides_closed_ends_at_once() {
        let (_stop, stopping) = watch::channel(false);
        let (clock, visitor, app) = switched();
        let task = run_tunnel(clock, stopping);

        drop((visitor, app));

        assert_eq!(soon(task).await.unwrap(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_closes_a_websocket_at_once() {
        for already in [true, false] {
            let (stop, stopping) = watch::channel(already);
            let (clock, _visitor, mut app) = switched();
            let task = run_tunnel(clock, stopping);
            tokio::task::yield_now().await;

            stop.send_replace(true);

            assert_eq!(soon(task).await.unwrap(), Duration::ZERO, "{already}");
            let mut rest = Vec::new();
            soon(app.read_to_end(&mut rest)).await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_without_a_websocket_has_no_tunnel_to_run() {
        let (_stop, stopping) = watch::channel(false);
        let clock = Clock::new(Limits::STANDARD);

        assert_eq!(
            soon(run_tunnel(clock, stopping)).await.unwrap(),
            Duration::ZERO
        );
    }
}
