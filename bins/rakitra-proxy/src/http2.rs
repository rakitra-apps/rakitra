//! HTTP/2 connections (ADR 0018, "HTTP/2"): many requests at once, each on
//! a stream of its own.
//!
//! One stalled request must not end the others, so a request is timed by
//! its stream rather than by the connection: a stream has the same phases
//! and the same times as an HTTP/1.1 connection. hyper runs each stream as
//! a future it hands to an executor. The one here ends that future once the
//! stream's time is up, which resets that stream alone.
//!
//! The connection itself is only timed while no request runs, and while the
//! visitor takes in no bytes at all.

use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::mem;
use std::ops::ControlFlow;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{CONNECTION, CONTENT_LENGTH, HeaderValue};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};
use tracing::debug;

use crate::conn::{Clock, Limits, MAX_HEAD, Working};
use crate::forward::{Forwarder, Reply, Visitor};
use crate::pace::{Allowance, MIN_DOWNLOAD};
use crate::screen;

/// How many requests one connection may have running.
const MAX_STREAMS: u32 = 100;

/// The bytes of a request body that may arrive before the app takes them,
/// on one stream and on the whole connection.
const STREAM_WINDOW: u32 = 64 * 1024;
const CONNECTION_WINDOW: u32 = 256 * 1024;

/// How many bodies that no app takes fill the window of the connection.
const CROWD: u32 = CONNECTION_WINDOW / STREAM_WINDOW;

/// How long they have to fill it before it matters to the others: a body
/// that passes fills it for moments, and is not to excuse itself with them.
const CROWDED_FOR: Duration = Duration::from_secs(1);

/// How often a stream gets its time again in a row because others are
/// taken in before it. At the slowest pace allowed for, a hundred streams
/// that share a connection evenly each have their turn within that.
const RENEWALS: u8 = 5;

/// The bytes of an answer kept per stream until the visitor has room.
const SEND_BUFFER: usize = 64 * 1024;

/// What a piece of an answer takes beside its bytes, about: an app that
/// sends a few bytes at a time must not make them free.
const PIECE_COST: usize = 256;

/// The streams a visitor may reset before they are accepted, and the ones
/// the proxy may reset for the visitor's errors, until the connection
/// closes ("rapid reset"). These are h2's own defaults, set here so an
/// update cannot loosen them.
const MAX_PENDING_RESETS: usize = 20;
const MAX_ERROR_RESETS: usize = 1024;

/// How long it takes until a request the visitor cancelled is forgotten.
/// They are forgotten one after the other.
const FORGET: Duration = Duration::from_secs(1);

tokio::task_local! {
    /// The stream the running task serves.
    static CURRENT: Arc<Stream>;
}

/// The bytes of answers that wait for their visitors, over every HTTP/2
/// connection together.
///
/// A stream alone keeps no more than [`SEND_BUFFER`], but a thousand that
/// nobody reads would keep far more than the proxy may use. Once the limit
/// is reached, each stream has one piece at a time: slower for those that
/// are read, but none of them ever waits for another.
#[derive(Debug)]
pub(crate) struct Held {
    bytes: AtomicUsize,
    limit: usize,
}

impl Held {
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            bytes: AtomicUsize::new(0),
            limit,
        }
    }

    // Only a count: nothing else is read because of it.
    fn add(&self, length: usize) {
        self.bytes
            .fetch_add(length.saturating_add(PIECE_COST), Ordering::Relaxed);
    }

    fn remove(&self, length: usize) {
        self.bytes
            .fetch_sub(length.saturating_add(PIECE_COST), Ordering::Relaxed);
    }

    fn is_full(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) >= self.limit
    }
}

/// The streams open on one connection.
#[derive(Debug)]
struct Open {
    held: Arc<Held>,
    clock: Clock,
    count: AtomicUsize,
    idle: Duration,
    crowd: Mutex<Crowd>,
}

/// The request bodies that no app takes at the moment. Enough of them fill
/// the window of the connection, and the visitor can send no other.
#[derive(Debug, Default)]
struct Crowd {
    count: u32,
    /// When there last were enough of them.
    filled: Option<Instant>,
    /// When there was room again, if there ever was none.
    cleared: Option<Instant>,
}

impl Open {
    fn new(held: Arc<Held>, clock: Clock, idle: Duration) -> Self {
        Self {
            held,
            clock,
            count: AtomicUsize::new(0),
            idle,
            crowd: Mutex::default(),
        }
    }

    fn crowd(&self) -> MutexGuard<'_, Crowd> {
        // Whole after a panic as well, see `Stream::state`.
        self.crowd.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One body more that no app takes, or one less.
    fn held(&self, more: bool) {
        let mut crowd = self.crowd();
        if more {
            crowd.count = crowd.count.saturating_add(1);
            if crowd.count == CROWD {
                crowd.filled = Some(Instant::now());
            }
            return;
        }
        let was_crowded = crowd
            .filled
            .is_some_and(|since| since.elapsed() >= CROWDED_FOR);
        if crowd.count == CROWD && was_crowded {
            crowd.cleared = Some(Instant::now());
        }
        crowd.count = crowd.count.saturating_sub(1);
    }

    /// Whether the window may have been full within the last `time`.
    fn was_full(&self, time: Duration) -> bool {
        let crowd = self.crowd();
        crowd.count >= CROWD || crowd.cleared.is_some_and(|since| since.elapsed() < time)
    }
}

/// Where the body of a request is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sending {
    /// There is none, or nobody takes it any more.
    Nothing,
    /// The visitor is to send more of it.
    Awaited,
    /// Some of it waits for the app.
    Held,
}

/// The time a request on one stream has.
#[derive(Debug)]
pub(crate) struct Stream {
    open: Arc<Open>,
    stall: Duration,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// The app is awaited, which has times of its own.
    waiting: bool,
    /// When anything last moved, either way.
    last: Instant,
    /// The time the visitor has to take in what it was given.
    download: Allowance,
    /// The pieces of the answer not written to the connection yet.
    unsent: usize,
    /// Who waits for them all to be written.
    drained: Option<Waker>,
    sending: Sending,
    /// What was written to the whole connection when this stream last had
    /// its share, or last got its time again.
    renewed: u64,
    /// How often it got its time again since it had its share, because
    /// others were taken in.
    renewals: u8,
    outcome: Outcome,
}

/// Whose doing the end of a stream is, should it end now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The visitor's: the answer is not complete.
    Open,
    /// The answer is complete, or the app broke it off.
    Settled,
    /// The visitor's, whatever it is answered: its body broke off.
    BrokenOff,
}

impl Stream {
    fn new(open: Arc<Open>, limits: Limits) -> Self {
        // All on one task at a time: only the counting must be atomic.
        open.count.fetch_add(1, Ordering::Relaxed);
        open.clock.streaming();
        let written = open.clock.written();
        Self {
            open,
            stall: limits.stall,
            state: Mutex::new(State {
                waiting: false,
                last: Instant::now(),
                download: Allowance::new(MIN_DOWNLOAD, limits.download),
                unsent: 0,
                drained: None,
                sending: Sending::Nothing,
                renewed: written,
                renewals: 0,
                outcome: Outcome::Open,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests what is inside is still whole.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The app is awaited.
    pub(crate) fn waiting(&self) {
        self.state().waiting = true;
    }

    /// The app answered, or failed to.
    pub(crate) fn answered(&self) {
        let mut state = self.state();
        state.waiting = false;
        state.last = Instant::now();
        if state.unsent == 0 {
            // There was nothing to take in meanwhile.
            state.has_share(self.open.clock.written());
        }
    }

    /// Something moved.
    pub(crate) fn progressed(&self) {
        self.state().last = Instant::now();
    }

    /// Where the request's body is now.
    pub(crate) fn sending(&self, now: Sending) {
        let before = mem::replace(&mut self.state().sending, now);
        let is_held = now == Sending::Held;
        if is_held != (before == Sending::Held) {
            self.open.held(is_held);
        }
    }

    /// The answer is complete, or the app broke it off.
    fn settle(&self) {
        let mut state = self.state();
        if state.outcome == Outcome::Open {
            state.outcome = Outcome::Settled;
        }
    }

    /// The visitor broke the request's body off.
    pub(crate) fn broke_off(&self) {
        self.state().outcome = Outcome::BrokenOff;
    }

    /// Whether it is the visitor that ended the stream, now that hyper is
    /// done with it.
    fn was_cancelled(&self) -> bool {
        self.state().outcome != Outcome::Settled
    }

    /// Whether the visitor may have had no room for the request's body,
    /// within the last `time`, because of others that no app takes.
    pub(crate) fn was_crowded_out(&self, time: Duration) -> bool {
        self.state().sending == Sending::Awaited && self.open.was_full(time)
    }

    /// The time is up: goes on with the whole time again if it was the
    /// other streams that kept this one from moving.
    ///
    /// On a slow link many answers share what one alone would get, so each
    /// may wait its turn, as long as the connection as a whole keeps the
    /// pace. After [`RENEWALS`] times it is this one the visitor leaves.
    fn renew(&self) -> ControlFlow<()> {
        let written = self.open.clock.written();
        let crowded_out = self.was_crowded_out(self.stall);
        let mut state = self.state();
        let is_queued =
            written.saturating_sub(state.renewed) >= MIN_DOWNLOAD && state.renewals < RENEWALS;
        if !(is_queued || crowded_out && state.unsent == 0) {
            return ControlFlow::Break(());
        }
        if is_queued {
            state.renewals = state.renewals.saturating_add(1);
        }
        state.renewed = written;
        state.last = Instant::now();
        state.download.renew();
        ControlFlow::Continue(())
    }

    /// When the stream is due to be reset, if it is.
    fn deadline(&self) -> Option<Instant> {
        let state = self.state();
        let stalled =
            (!state.waiting).then(|| state.last.checked_add(self.stall).unwrap_or(state.last));
        stalled.into_iter().chain(state.download.due()).min()
    }

    /// `bytes` to send, timed until they are written to the connection.
    fn lend(self: &Arc<Self>, bytes: Bytes) -> Bytes {
        let mut state = self.state();
        state.unsent = state.unsent.saturating_add(1);
        state.download.wait();
        drop(state);
        self.open.held.add(bytes.len());
        Bytes::from_owner(Piece {
            bytes,
            stream: Arc::clone(self),
        })
    }

    /// Ready once the stream may have another piece.
    fn poll_room(&self, cx: &Context<'_>) -> Poll<()> {
        if self.open.held.is_full() {
            return self.poll_drained(cx);
        }
        Poll::Ready(())
    }

    /// Ready once every piece is written.
    fn poll_drained(&self, cx: &Context<'_>) -> Poll<()> {
        let mut state = self.state();
        if state.unsent == 0 {
            return Poll::Ready(());
        }
        state.drained = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl State {
    /// The visitor took in as much of this stream as its pace asks for, or
    /// had nothing to take, when `written` went out on the connection.
    fn has_share(&mut self, written: u64) {
        self.renewed = written;
        self.renewals = 0;
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.open.count.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.open.clock.resting(self.open.idle);
        }
    }
}

/// A piece of an answer, which h2 drops once it is written, or once its
/// stream is reset.
struct Piece {
    bytes: Bytes,
    stream: Arc<Stream>,
}

impl AsRef<[u8]> for Piece {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        self.stream.open.held.remove(self.bytes.len());
        let length = u64::try_from(self.bytes.len()).unwrap_or(u64::MAX);
        let written = self.stream.open.clock.written();
        let mut state = self.stream.state();
        state.unsent = state.unsent.saturating_sub(1);
        state.last = Instant::now();
        if state.download.passed(length) {
            state.has_share(written);
        }
        let drained = if state.unsent == 0 {
            state.drained.take()
        } else {
            state.download.wait();
            None
        };
        drop(state);
        if let Some(waker) = drained {
            waker.wake();
        }
    }
}

/// An answer's body on its way to a stream: in pieces whose writing is
/// timed, and ended only when all are written, since the stream's time
/// stops with it. Without trailers, which are not passed on.
#[derive(Debug)]
struct Answer {
    reply: Reply,
    /// What is left of the app's last frame.
    rest: Bytes,
    /// The app's body is over, or not asked for.
    over: bool,
    stream: Arc<Stream>,
}

impl Body for Answer {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        // First, so nothing more is read from the app meanwhile.
        ready!(self.stream.poll_room(cx));
        while self.rest.is_empty() {
            if self.over {
                ready!(self.stream.poll_drained(cx));
                self.stream.settle();
                return Poll::Ready(None);
            }
            let frame = ready!(Pin::new(&mut self.reply).poll_frame(cx));
            match frame.transpose().inspect_err(|_| self.stream.settle())? {
                Some(frame) => {
                    // Trailers come last: the next poll finds the end.
                    self.rest = frame.into_data().unwrap_or_default();
                }
                None => self.over = true,
            }
        }
        // The time to take a piece in starts again when the visitor took one
        // whole, so a piece is no larger than what that time is for.
        let largest = usize::try_from(MIN_DOWNLOAD).unwrap_or(usize::MAX);
        let length = self.rest.len().min(largest);
        let piece = self.rest.split_to(length);
        Poll::Ready(Some(Ok(Frame::data(self.stream.lend(piece)))))
    }

    fn is_end_stream(&self) -> bool {
        // Asked before the first frame, for an answer without a body, and
        // after each one, which is then still to be written.
        self.rest.is_empty()
            && (self.over || self.reply.is_end_stream())
            && self.stream.state().unsent == 0
    }

    fn size_hint(&self) -> SizeHint {
        self.reply.size_hint()
    }
}

/// The requests the visitor of one connection cancelled lately.
#[derive(Debug)]
struct Cancels {
    /// When the last of them is forgotten.
    forgotten: Instant,
}

impl Cancels {
    fn new() -> Self {
        Self {
            forgotten: Instant::now(),
        }
    }

    /// One more.
    fn add(&mut self) {
        let from = self.forgotten.max(Instant::now());
        self.forgotten = from.checked_add(FORGET).unwrap_or(from);
    }

    /// Whether there are `count` of them not forgotten yet.
    fn reach(&self, count: u32) -> bool {
        // The oldest one counts until its time is over.
        let left = self.forgotten.saturating_duration_since(Instant::now());
        left.saturating_add(FORGET) > FORGET.saturating_mul(count)
    }
}

/// Runs the streams of one connection.
#[derive(Debug, Clone)]
struct Streams {
    /// Owned by the connection, which ends them with itself. Each stream
    /// holds this executor, so owning them here would be a cycle.
    tasks: Weak<Mutex<JoinSet<bool>>>,
    open: Arc<Open>,
    limits: Limits,
}

impl<F> hyper::rt::Executor<F> for Streams
where
    F: Future<Output = ()> + Send + 'static,
{
    fn execute(&self, future: F) {
        let Some(tasks) = self.tasks.upgrade() else {
            return;
        };
        let stream = Arc::new(Stream::new(Arc::clone(&self.open), self.limits));
        // Boxed: a future passed on by value takes its room once more in
        // every future it passes through.
        let future = Box::pin(future);
        lock(&tasks).spawn(CURRENT.scope(Arc::clone(&stream), in_time(future, stream)));
    }
}

fn lock(tasks: &Mutex<JoinSet<bool>>) -> MutexGuard<'_, JoinSet<bool>> {
    // Whole after a panic as well, see `Stream::state`.
    tasks.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lets go of every stream as it ends, for as long as it is polled: a
/// finished task keeps its memory until then. Polled after each new stream,
/// since an empty set wakes nobody. Done once the visitor has cancelled
/// `allowed` of them.
async fn clear(tasks: &Mutex<JoinSet<bool>>, cancels: &mut Cancels, allowed: u32) {
    poll_fn(|cx| {
        let mut tasks = lock(tasks);
        while let Poll::Ready(Some(ended)) = tasks.poll_join_next(cx) {
            if matches!(ended, Ok(true)) {
                cancels.add();
            }
        }
        if cancels.reach(allowed) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Runs `future` until it is done or the time of `stream` is up. Says
/// whether it is done because the visitor cancelled the request.
async fn in_time(future: impl Future<Output = ()>, stream: Arc<Stream>) -> bool {
    let mut future = pin!(future);
    let mut alarm = pin!(sleep_until(Instant::now()));
    poll_fn(|cx| {
        if future.as_mut().poll(cx).is_ready() {
            return Poll::Ready(stream.was_cancelled());
        }
        // Only what the future does can bring the deadline nearer, so it
        // is enough to look here and when the alarm goes off.
        while let Some(due) = stream.deadline() {
            alarm.as_mut().reset(due);
            ready!(alarm.as_mut().poll(cx));
            if stream.renew().is_break() {
                debug!("resetting a stream that went quiet or took its answer in too slowly");
                return Poll::Ready(false);
            }
        }
        Poll::Pending
    })
    .await
}

/// Names the length of a body that is not sent, because the request was a
/// `HEAD`: hyper does so only for one it sends. The app's own answer to a
/// `HEAD` comes without a body, and keeps what the app said.
fn name_length(response: &mut Response<Reply>) {
    let body = response.body();
    if body.is_end_stream() {
        return;
    }
    if let Some(length) = body.size_hint().exact() {
        response
            .headers_mut()
            .entry(CONTENT_LENGTH)
            .or_insert_with(|| HeaderValue::from(length));
    }
}

/// Answers the HTTP/2 requests of `visitor` on `stream`, whose bytes
/// `clock` watches.
pub(crate) async fn converse<S>(
    stream: S,
    clock: Clock,
    visitor: Visitor,
    forwarder: Arc<Forwarder>,
    limits: Limits,
    mut stopping: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut phases = clock.phases();
    let tasks = Arc::new(Mutex::new(JoinSet::new()));
    let streams = Streams {
        tasks: Arc::downgrade(&tasks),
        open: Arc::new(Open::new(
            Arc::clone(forwarder.held()),
            clock.clone(),
            limits.idle,
        )),
        limits,
    };
    let service = service_fn(move |request: Request<Incoming>| {
        let (forwarder, visitor) = (Arc::clone(&forwarder), visitor.clone());
        async move {
            let stream = CURRENT.with(Arc::clone);
            let (mut parts, body) = request.into_parts();
            let without_body = parts.method == Method::HEAD;
            screen::name_host(&parts.uri, &mut parts.headers);
            let request = Request::from_parts(parts, body);
            let working = Working::on(Arc::clone(&stream));
            // Boxed, so that its room is free again while the answer is sent.
            let mut response = Box::pin(forwarder.handle(request, &visitor, working)).await;
            // It is about the connection, which HTTP/2 does not let a
            // request end.
            response.headers_mut().remove(CONNECTION);
            if without_body {
                name_length(&mut response);
            }
            let response = response.map(|reply| Answer {
                reply,
                rest: Bytes::new(),
                over: without_body,
                stream,
            });
            if response.body().is_end_stream() {
                // Its head is all there is to it: no frame is asked for.
                response.body().stream.settle();
            }
            Ok::<_, Infallible>(response)
        }
    });
    let served = http2::Builder::new(streams)
        .max_concurrent_streams(MAX_STREAMS)
        .initial_stream_window_size(STREAM_WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .max_send_buf_size(SEND_BUFFER)
        .max_header_list_size(u32::try_from(MAX_HEAD).unwrap_or(u32::MAX))
        .max_pending_accept_reset_streams(MAX_PENDING_RESETS)
        .max_local_error_reset_streams(MAX_ERROR_RESETS)
        .serve_connection(TokioIo::new(stream), service);
    let mut served = pin!(served);
    let mut closing = false;
    let mut cancels = Cancels::new();
    let mut allowed = limits.cancels;
    let last = limits.cancels.saturating_mul(2);
    loop {
        phases.borrow_and_update();
        let deadline = clock.deadline();
        tokio::select! {
            // The streams are looked after once the connection has started
            // its new ones.
            biased;
            result = served.as_mut() => {
                if let Err(error) = result {
                    debug!(%error, "an HTTP/2 connection ended with an error");
                }
                return;
            }
            () = clear(&tasks, &mut cancels, allowed) => {
                if allowed == last {
                    debug!("closing an HTTP/2 connection that keeps cancelling requests");
                    return;
                }
                allowed = last;
                if !closing {
                    closing = true;
                    served.as_mut().graceful_shutdown();
                }
            }
            // Without a deadline the timer stays out: nothing to wait for.
            () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                if deadline.is_some() => {
                if clock.deadline().is_none_or(|due| due > Instant::now()) {
                    continue;
                }
                if closing {
                    debug!("closing an HTTP/2 connection that went quiet or took its answers in too slowly");
                    return;
                }
                // Nobody asked for anything: a goodbye lets the visitor
                // send a request that crosses it on another connection. A
                // visitor who takes its answers in too slowly is still due,
                // so the next turn closes its connection.
                closing = true;
                clock.resting(limits.header);
                served.as_mut().graceful_shutdown();
            }
            // Never fails: `clock` holds the sender.
            _ = phases.changed() => {}
            // Fires once: after that `closing` keeps it out.
            _ = stopping.changed(), if !closing => {
                closing = true;
                served.as_mut().graceful_shutdown();
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use http_body_util::BodyExt;
    use hyper::StatusCode;
    use hyper::client::conn::http2::{Builder, SendRequest};
    use hyper_util::rt::TokioExecutor;
    use rakitra_ipc::proxy::RouteTable;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio::net::TcpStream;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::forward::tests::{
        App, OK, app, eventually, headers, read_head, serve_app, soon, until_closed, values,
    };
    use crate::route::tests::table_of;
    use crate::table::Routes;
    use crate::upstream::Outgoing;

    const SHORT: Duration = Duration::from_millis(100);

    /// The largest piece of an answer handed over at once.
    const PIECE: usize = 16 * 1024;

    /// A request body the test sends piece by piece; it ends with its
    /// sender.
    struct Upload(mpsc::Receiver<Bytes>);

    impl Body for Upload {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            self.0
                .poll_recv(cx)
                .map(|piece| piece.map(|piece| Ok(Frame::data(piece))))
        }

        fn is_end_stream(&self) -> bool {
            self.0.is_closed() && self.0.is_empty()
        }
    }

    fn upload() -> (mpsc::Sender<Bytes>, Upload) {
        let (sender, receiver) = mpsc::channel(64);
        (sender, Upload(receiver))
    }

    fn get(target: &str) -> Request<Upload> {
        Request::get(target).body(upload().1).unwrap()
    }

    /// One served connection.
    struct Served {
        task: JoinHandle<()>,
        stop: watch::Sender<bool>,
    }

    /// Serves one connection; returns the visitor's end of it.
    fn serve(table: Option<RouteTable>, limits: Limits, room: usize) -> (DuplexStream, Served) {
        let forwarder = Forwarder::new(Arc::new(Routes::new(table)), None, limits);
        serve_by(Arc::new(forwarder), limits, room)
    }

    /// Serves one of the connections that share `forwarder`.
    fn serve_by(forwarder: Arc<Forwarder>, limits: Limits, room: usize) -> (DuplexStream, Served) {
        let (client, server) = duplex(room);
        let (stop, stopping) = watch::channel(false);
        // Watched and timed from its start, as after a TLS handshake.
        let (stream, clock) = Clock::watch(server, limits);
        let visitor = Visitor {
            peer: IpAddr::V4(Ipv4Addr::LOCALHOST),
            secure: None,
        };
        let task = tokio::spawn(converse(
            stream, clock, visitor, forwarder, limits, stopping,
        ));
        (client, Served { task, stop })
    }

    /// A visitor of `app` at `example.com`.
    async fn visit(app: &App, limits: Limits) -> (SendRequest<Upload>, Served) {
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, served) = serve(Some(table), limits, 1024 * 1024);
        (greet(client).await, served)
    }

    async fn greet(client: DuplexStream) -> SendRequest<Upload> {
        let (sender, connection) = Builder::new(TokioExecutor::new())
            // Room for less than a large answer, as a visitor who does not
            // read it has.
            .initial_stream_window_size(64 * 1024)
            .handshake(TokioIo::new(client))
            .await
            .unwrap();
        tokio::spawn(connection);
        sender
    }

    async fn body_of(answer: Response<Incoming>) -> Bytes {
        soon(answer.into_body().collect()).await.unwrap().to_bytes()
    }

    /// An app that answers every request with what `answer` makes of it,
    /// on a connection each.
    async fn each<F, R>(answer: F) -> App
    where
        F: Fn(BufReader<TcpStream>, String) -> R + Clone + Send + Sync + 'static,
        R: Future<Output = ()> + Send + 'static,
    {
        serve_app(move |stream, requests| {
            let answer = answer.clone();
            async move {
                let mut stream = BufReader::new(stream);
                if let Some(head) = read_head(&mut stream).await {
                    let _ = requests.send(head.clone()).await;
                    answer(stream, head).await;
                }
            }
        })
        .await
    }

    /// An app that answers `/big` with a mebibyte and anything else with
    /// "ok".
    async fn big() -> App {
        each(|mut stream, head| async move {
            let (length, body) = if head.starts_with("GET /big ") {
                (1024 * 1024, vec![b'a'; 1024 * 1024])
            } else {
                (2, b"ok".to_vec())
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
            let _ = stream.get_mut().write_all(head.as_bytes()).await;
            let _ = stream.get_mut().write_all(&body).await;
        })
        .await
    }

    #[tokio::test]
    async fn a_request_reaches_its_app_as_http_1() {
        let mut app = app(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: X-Internal\r\n\
             X-Internal: 1\r\nKeep-Alive: timeout=5\r\nX-Kept: 1\r\n\r\nok",
        )
        .await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        let mut request = get("http://example.com/a/b?c=1");
        for (name, value) in [
            ("cookie", "a=1"),
            ("cookie", "b=2"),
            ("x-forwarded-for", "6.6.6.6"),
            ("te", "trailers"),
        ] {
            request.headers_mut().append(name, value.parse().unwrap());
        }

        let answer = soon(visitor.send_request(request)).await.unwrap();

        assert_eq!(answer.status(), StatusCode::OK);
        let names: Vec<_> = answer
            .headers()
            .keys()
            .map(hyper::header::HeaderName::as_str)
            .collect();
        assert_eq!(
            names,
            [
                "content-length",
                "x-kept",
                "x-content-type-options",
                "referrer-policy",
                "date"
            ]
        );
        assert_eq!(body_of(answer).await, "ok");
        let request = app.request().await;
        assert!(
            request.starts_with("GET /a/b?c=1 HTTP/1.1\r\n"),
            "{request}"
        );
        assert_eq!(values(&request, "host"), ["example.com"]);
        assert_eq!(values(&request, "cookie"), ["a=1; b=2"]);
        assert_eq!(values(&request, "x-forwarded-for"), ["127.0.0.1"]);
        assert_eq!(values(&request, "te"), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_proxy_page_does_not_mention_the_connection() {
        let app = app(OK).await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;

        let answer = soon(visitor.send_request(get("http://other.example/")))
            .await
            .unwrap();

        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        assert!(!answer.headers().contains_key(CONNECTION));
        let length = answer.headers()[CONTENT_LENGTH].clone();
        let body = body_of(answer).await;
        assert!(!body.is_empty());
        assert_eq!(length, body.len().to_string());
    }

    #[tokio::test]
    async fn a_proxy_page_for_a_head_request_has_a_length_and_no_body() {
        let app = app(OK).await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        let page = soon(visitor.send_request(get("http://other.example/")))
            .await
            .unwrap();
        let mut request = get("http://other.example/");
        *request.method_mut() = Method::HEAD;

        let answer = soon(visitor.send_request(request)).await.unwrap();

        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            answer.headers()[CONTENT_LENGTH],
            page.headers()[CONTENT_LENGTH]
        );
        assert!(answer.body().is_end_stream());
    }

    #[tokio::test]
    async fn a_host_must_agree_with_the_authority() {
        let mut app = app(OK).await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        for (host, status) in [("example.com", 200), ("other.example", 400)] {
            let mut request = get("http://example.com/");
            request.headers_mut().insert("host", host.parse().unwrap());

            let answer = soon(visitor.send_request(request)).await.unwrap();

            assert_eq!(answer.status(), status, "{host}");
        }
        assert_eq!(values(&app.request().await, "host"), ["example.com"]);
    }

    #[tokio::test]
    async fn a_tunnel_is_refused() {
        let app = app(OK).await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        let request = Request::builder()
            .method(Method::CONNECT)
            .uri("example.com:443")
            .body(upload().1)
            .unwrap();

        let answer = soon(visitor.send_request(request)).await.unwrap();

        assert_eq!(answer.status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(app.connections(), 0);
    }

    #[tokio::test]
    async fn a_slow_request_does_not_hold_up_the_others() {
        let mut app = each(|mut stream, head| async move {
            if head.starts_with("GET /slow ") {
                std::future::pending::<()>().await;
            }
            let _ = stream.get_mut().write_all(OK.as_bytes()).await;
        })
        .await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        let slow = tokio::spawn(visitor.send_request(get("http://example.com/slow")));
        app.request().await;

        for _ in 0..3 {
            let answer = soon(visitor.send_request(get("http://example.com/")))
                .await
                .unwrap();
            assert_eq!(body_of(answer).await, "ok");
        }
        assert!(!slow.is_finished());
    }

    #[tokio::test]
    async fn large_bodies_pass_whole_both_ways() {
        // Echoes a body of known length.
        let app = each(|mut stream, head| async move {
            let length = headers(&head)
                .into_iter()
                .find(|(name, _)| name == "content-length")
                .map_or(0, |(_, value)| value.parse().unwrap());
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
            let _ = stream.get_mut().write_all(head.as_bytes()).await;
            let _ = stream.get_mut().write_all(&body).await;
        })
        .await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        // Around a piece, and past every window and buffer.
        for size in [1, PIECE - 1, PIECE, PIECE + 1, 1_000_003] {
            let sent: Bytes = (0_u8..=250).cycle().take(size).collect();
            let (pieces, body) = upload();
            let request = Request::post("http://example.com/")
                .header("content-length", size)
                .body(body)
                .unwrap();
            pieces.send(sent.clone()).await.unwrap();
            drop(pieces);

            let answer = soon(visitor.send_request(request)).await.unwrap();

            assert_eq!(answer.headers()["content-length"], size.to_string());
            assert!(body_of(answer).await == sent, "{size}");
        }
    }

    #[tokio::test]
    async fn an_answer_without_a_body_ends_with_its_head() {
        for (method, reply, status, length) in [
            (
                Method::HEAD,
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n",
                200,
                Some("5"),
            ),
            (Method::GET, "HTTP/1.1 204 No Content\r\n\r\n", 204, None),
            (Method::GET, "HTTP/1.1 304 Not Modified\r\n\r\n", 304, None),
            (
                Method::GET,
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
                200,
                Some("0"),
            ),
        ] {
            let app = app(reply).await;
            let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
            let mut request = get("http://example.com/");
            *request.method_mut() = method;

            let answer = soon(visitor.send_request(request)).await.unwrap();

            assert_eq!(answer.status(), status);
            let sent = answer.headers().get("content-length");
            assert_eq!(sent.map(|value| value.to_str().unwrap()), length);
            assert!(answer.body().is_end_stream(), "{status}");
        }
    }

    #[tokio::test]
    async fn trailers_stop_at_the_proxy() {
        let app = app(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X-T\r\n\r\n\
             2\r\nok\r\n0\r\nX-T: 1\r\n\r\n",
        )
        .await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;

        let answer = soon(visitor.send_request(get("http://example.com/")))
            .await
            .unwrap();

        let body = soon(answer.into_body().collect()).await.unwrap();
        assert!(body.trailers().is_none());
        assert_eq!(body.to_bytes(), "ok");
    }

    #[tokio::test]
    async fn an_answer_the_app_cuts_short_is_not_taken_for_a_whole_one() {
        let app = each(|mut stream, _| async move {
            let cut = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n";
            stream.get_mut().write_all(cut).await.unwrap();
        })
        .await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;

        let answer = soon(visitor.send_request(get("http://example.com/")))
            .await
            .unwrap();

        soon(answer.into_body().collect()).await.unwrap_err();
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused() {
        let app = app(OK).await;
        let limits = Limits {
            body: 4,
            ..Limits::STANDARD
        };
        let (mut visitor, _served) = visit(&app, limits).await;
        for declared in [true, false] {
            let (pieces, body) = upload();
            let mut request = Request::post("http://example.com/").body(body).unwrap();
            if declared {
                request
                    .headers_mut()
                    .insert("content-length", "5".parse().unwrap());
            }
            pieces.send(Bytes::from_static(b"12345")).await.unwrap();
            drop(pieces);

            let answer = soon(visitor.send_request(request)).await.unwrap();

            assert_eq!(answer.status(), StatusCode::PAYLOAD_TOO_LARGE, "{declared}");
        }
    }

    #[tokio::test]
    async fn headers_over_the_limit_are_refused() {
        let app = app(OK).await;
        let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
        for (size, status) in [(MAX_HEAD - 1024, 200), (MAX_HEAD, 431)] {
            let mut request = get("http://example.com/");
            request
                .headers_mut()
                .insert("x-pad", "a".repeat(size).parse().unwrap());

            let answer = soon(visitor.send_request(request)).await.unwrap();

            assert_eq!(answer.status(), status, "{size}");
        }
    }

    /// Short times for a stream that stalls, and room for one request, so
    /// the next is answered only once the stalled one is gone.
    const STALLING: Limits = Limits {
        stall: SHORT,
        requests: 1,
        ..Limits::STANDARD
    };

    #[tokio::test]
    async fn a_visitor_that_stops_reading_one_answer_loses_only_that_stream() {
        let app = big().await;
        let (mut visitor, served) = visit(&app, STALLING).await;
        let start = Instant::now();
        let unread = soon(visitor.send_request(get("http://example.com/big")))
            .await
            .unwrap();

        // Refused while the stalled one holds the only place.
        let next = soon(async {
            loop {
                let answer = visitor
                    .send_request(get("http://example.com/"))
                    .await
                    .unwrap();
                if answer.status() != StatusCode::SERVICE_UNAVAILABLE {
                    break answer;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;

        assert!(start.elapsed() >= SHORT, "{:?}", start.elapsed());
        assert_eq!(body_of(next).await, "ok");
        soon(unread.into_body().collect()).await.unwrap_err();
        assert!(!served.task.is_finished());
    }

    #[tokio::test]
    async fn a_visitor_that_stops_sending_one_body_loses_only_that_stream() {
        let app = app(OK).await;
        let (mut visitor, served) = visit(&app, STALLING).await;
        let (pieces, body) = upload();
        pieces.send(Bytes::from_static(b"abc")).await.unwrap();
        let request = Request::post("http://example.com/")
            .header("content-length", 10)
            .body(body)
            .unwrap();
        let start = Instant::now();

        soon(visitor.send_request(request)).await.unwrap_err();

        assert!(start.elapsed() >= SHORT, "{:?}", start.elapsed());
        let next = soon(visitor.send_request(get("http://example.com/")))
            .await
            .unwrap();
        assert_eq!(body_of(next).await, "ok");
        assert!(!served.task.is_finished());
    }

    #[tokio::test]
    async fn a_body_that_keeps_coming_is_no_stall() {
        let mut app = app(OK).await;
        let (mut visitor, _served) = visit(&app, STALLING).await;
        let (pieces, body) = upload();
        let request = Request::post("http://example.com/")
            .header("content-length", 6)
            .body(body)
            .unwrap();
        let answer = tokio::spawn(visitor.send_request(request));

        for _ in 0..6 {
            tokio::time::sleep(SHORT / 3).await;
            pieces.send(Bytes::from_static(b"a")).await.unwrap();
        }
        drop(pieces);

        assert_eq!(soon(answer).await.unwrap().unwrap().status(), 200);
        assert!(app.request().await.ends_with("\r\n\r\naaaaaa"));
    }

    #[tokio::test]
    async fn a_body_kept_out_by_others_that_no_app_takes_is_not_late() {
        let (go, gone) = watch::channel(false);
        let app = each(move |mut stream, head| {
            let mut gone = gone.clone();
            async move {
                if head.starts_with("POST /held ") {
                    gone.wait_for(|gone| *gone).await.unwrap();
                    return;
                }
                let _ = stream.read_exact(&mut [0; 3]).await;
                let _ = stream.get_mut().write_all(OK.as_bytes()).await;
            }
        })
        .await;
        let limits = Limits {
            upload: SHORT,
            ..Limits::STANDARD
        };
        let (mut visitor, _served) = visit(&app, limits).await;
        // Each one held takes its time here.
        assert_eq!(CROWD, 4);
        let mut held = Vec::new();
        // Twice as many as fill the window if each takes all it may: what
        // was passed on to the app already leaves room for a little more.
        for _ in 0..CROWD * 2 {
            let (pieces, body) = upload();
            let request = Request::post("http://example.com/held").body(body).unwrap();
            held.push(tokio::spawn(visitor.send_request(request)));
            // Until the buffers on the way are full as well.
            let piece = Bytes::from(vec![b'a'; PIECE]);
            soon(async {
                while let Ok(sent) = tokio::time::timeout(SHORT, pieces.send(piece.clone())).await {
                    sent.unwrap();
                }
            })
            .await;
        }
        let (pieces, body) = upload();
        pieces.send(Bytes::from_static(b"abc")).await.unwrap();
        drop(pieces);
        let request = Request::post("http://example.com/")
            .header("content-length", 3)
            .body(body)
            .unwrap();
        let answer = tokio::spawn(visitor.send_request(request));

        // Only a window that was full for this long excuses the body when
        // the others make room again.
        tokio::time::sleep(CROWDED_FOR).await;
        assert!(!answer.is_finished());
        go.send(true).unwrap();

        assert_eq!(soon(answer).await.unwrap().unwrap().status(), 200);
    }

    #[tokio::test]
    async fn an_app_that_is_slow_or_goes_quiet_is_no_stall() {
        let app = each(|mut stream, _| async move {
            for part in ["HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n", "ab", "cd"] {
                tokio::time::sleep(SHORT * 2).await;
                stream.get_mut().write_all(part.as_bytes()).await.unwrap();
            }
        })
        .await;
        let (mut visitor, _served) = visit(&app, STALLING).await;

        let answer = soon(visitor.send_request(get("http://example.com/")))
            .await
            .unwrap();

        assert_eq!(body_of(answer).await, "abcd");
    }

    #[tokio::test]
    async fn requests_past_the_limit_are_refused_until_one_ends() {
        for limits in [
            Limits {
                requests: 2,
                ..Limits::STANDARD
            },
            Limits {
                per_address: 2,
                ..Limits::STANDARD
            },
        ] {
            let logs = rakitra_testkit::log::capture();
            let mut app = each(|mut stream, head| async move {
                if head.starts_with("GET /slow ") {
                    // Answers once the visitor goes away.
                    let _ = stream.read_u8().await;
                }
                let _ = stream.get_mut().write_all(OK.as_bytes()).await;
            })
            .await;
            let (mut visitor, _served) = visit(&app, limits).await;
            let slow = [(); 2]
                .map(|()| tokio::spawn(visitor.send_request(get("http://example.com/slow"))));
            app.request().await;
            app.request().await;

            for _ in 0..2 {
                let answer = soon(visitor.send_request(get("http://example.com/")))
                    .await
                    .unwrap();
                assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
            }
            assert_eq!(logs.text().matches("WARN").count(), 1, "{}", logs.text());

            // The visitor gives one up, which resets its stream.
            slow[0].abort();
            soon(async {
                while visitor
                    .send_request(get("http://example.com/"))
                    .await
                    .unwrap()
                    .status()
                    != StatusCode::OK
                {
                    tokio::task::yield_now().await;
                }
            })
            .await;
        }
    }

    #[tokio::test]
    async fn a_request_past_the_limit_is_answered_though_the_visitor_takes_no_body() {
        let mut app = app("").await;
        let limits = Limits {
            requests: 1,
            ..Limits::STANDARD
        };
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, _served) = serve(Some(table), limits, 1024 * 1024);
        // No room for any body.
        let mut visitor = Frames::greet(client, b"\x00\x04\x00\x00\x00\x00").await;
        visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;
        app.request().await;

        visitor.send(&frame(HEADERS, WHOLE, 3, ASK)).await;

        let (flags, head) = loop {
            let (kind, flags, stream, head) = soon(visitor.read()).await.unwrap();
            if kind == HEADERS && stream == 3 {
                break (flags, head);
            }
        };
        // "503" in HPACK's Huffman code, and nothing is to follow.
        let status = [0x6c, 0x0c, 0xff];
        assert!(head.windows(3).any(|part| part == status), "{head:?}");
        assert_eq!(flags, WHOLE);
    }

    #[tokio::test]
    async fn a_body_reset_without_an_error_does_not_reach_the_app_as_whole() {
        let (tell, mut told) = mpsc::channel(1);
        let app = serve_app(move |stream, _| {
            let tell = tell.clone();
            async move {
                let mut stream = BufReader::new(stream);
                read_head(&mut stream).await.unwrap();
                tell.send(Vec::new()).await.unwrap();
                let mut body = Vec::new();
                let _ = stream.read_to_end(&mut body).await;
                tell.send(body).await.unwrap();
            }
        })
        .await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, _served) = serve(Some(table), Limits::STANDARD, 1024 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;
        let post = b"\x83\x86\x84\x01\x0bexample.com";
        visitor.send(&frame(HEADERS, 4, 1, post)).await;
        soon(told.recv()).await.unwrap();

        let mut end = frame(DATA, 0, 1, b"a");
        end.extend(frame(RESET, 0, 1, &[0; 4]));
        visitor.send(&end).await;

        let body = soon(told.recv()).await.unwrap();
        let body = String::from_utf8(body).unwrap();
        assert!(!body.contains("0\r\n\r\n"), "{body:?}");
    }

    #[tokio::test]
    async fn a_body_its_app_never_reads_keeps_no_place_for_good() {
        let limits = Limits {
            requests: 1,
            stall: Duration::from_millis(200),
            ..Limits::STANDARD
        };
        let app = each(|mut stream, head| async move {
            let _ = stream.get_mut().write_all(OK.as_bytes()).await;
            if head.starts_with("POST ") {
                // Reads no more, and keeps the connection open.
                std::future::pending::<()>().await;
            }
        })
        .await;
        let (mut visitor, _served) = visit(&app, limits).await;
        let (body, reading) = upload();
        // More than the sockets between the proxy and the app hold.
        for _ in 0..64 {
            body.try_send(vec![b'a'; 256 * 1024].into()).unwrap();
        }
        let request = Request::post("http://example.com/").body(reading).unwrap();

        let answer = soon(visitor.send_request(request)).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        body_of(answer).await;

        soon(async {
            while visitor
                .send_request(get("http://example.com/"))
                .await
                .unwrap()
                .status()
                != StatusCode::OK
            {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    #[tokio::test]
    async fn shutdown_lets_running_requests_finish_and_takes_no_new_ones() {
        let (go, gone) = watch::channel(false);
        let mut app = each(move |mut stream, _| {
            let mut gone = gone.clone();
            async move {
                gone.wait_for(|gone| *gone).await.unwrap();
                let _ = stream.get_mut().write_all(OK.as_bytes()).await;
            }
        })
        .await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, served) = serve(Some(table), Limits::STANDARD, 64 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;
        visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;
        app.request().await;

        served.stop.send(true).unwrap();
        // A goodbye, and a ping to learn when the visitor has read it; then
        // the last goodbye, which names the last request still taken.
        soon(visitor.next(GOAWAY)).await.unwrap();
        let (_, ping) = soon(visitor.next(PING)).await.unwrap();
        visitor.send(&frame(PING, 1, 0, &ping)).await;
        let (_, last) = soon(visitor.next(GOAWAY)).await.unwrap();
        assert_eq!((&last[..4], farewell(&last)), (&[0, 0, 0, 1][..], 0));
        visitor.send(&frame(HEADERS, WHOLE, 3, ASK)).await;
        go.send(true).unwrap();

        let (stream, head) = soon(visitor.next(HEADERS)).await.unwrap();
        // The known entry for status 200.
        assert_eq!((stream, head[0]), (1, 0x88));
        assert!(soon(visitor.next(HEADERS)).await.is_none());
        soon(served.task).await.unwrap();
        assert_eq!(app.connections(), 1);
    }

    /// A frame as it is sent.
    fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
        let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
        let mut bytes = length[1..].to_vec();
        bytes.extend([kind, flags]);
        bytes.extend(stream.to_be_bytes());
        bytes.extend(payload);
        bytes
    }

    const DATA: u8 = 0;
    const HEADERS: u8 = 1;
    const RESET: u8 = 3;
    const SETTINGS: u8 = 4;
    const PING: u8 = 6;
    const GOAWAY: u8 = 7;
    const WINDOW_UPDATE: u8 = 8;
    /// The flags of a head without a body: all of it, and nothing after.
    const WHOLE: u8 = 5;
    /// `GET http://example.com/`, compressed: three entries of the table
    /// every HTTP/2 peer knows, then the authority in plain.
    const ASK: &[u8] = b"\x82\x86\x84\x01\x0bexample.com";

    /// A visitor that speaks frames, past its greeting.
    struct Frames(DuplexStream);

    impl Frames {
        async fn greet(mut stream: DuplexStream, settings: &[u8]) -> Self {
            let mut hello = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
            hello.extend(frame(SETTINGS, 0, 0, settings));
            stream.write_all(&hello).await.unwrap();
            Self(stream)
        }

        async fn send(&mut self, frame: &[u8]) {
            self.0.write_all(frame).await.unwrap();
        }

        /// The next frame: its kind, flags, stream and payload. `None`
        /// once the connection is closed.
        async fn read(&mut self) -> Option<(u8, u8, u32, Vec<u8>)> {
            let mut head = [0; 9];
            self.0.read_exact(&mut head).await.ok()?;
            let length = u32::from_be_bytes([0, head[0], head[1], head[2]]);
            let mut payload = vec![0; usize::try_from(length).unwrap()];
            self.0.read_exact(&mut payload).await.ok()?;
            let stream = u32::from_be_bytes(head[5..].try_into().unwrap());
            Some((head[3], head[4], stream, payload))
        }

        /// The next frame of `kind`: its stream and payload. `None` once
        /// the connection is closed.
        async fn next(&mut self, kind: u8) -> Option<(u32, Vec<u8>)> {
            loop {
                let (found, _, stream, payload) = self.read().await?;
                if found == kind {
                    return Some((stream, payload));
                }
            }
        }

        /// Whether the proxy says goodbye before it answers a ping.
        async fn is_told_goodbye(&mut self) -> bool {
            self.send(&frame(PING, 0, 0, &[7; 8])).await;
            loop {
                let (kind, _, _, payload) = soon(self.read()).await.unwrap();
                if kind == GOAWAY {
                    assert_eq!(farewell(&payload), 0, "no error");
                    return true;
                }
                if kind == PING && payload == [7; 8] {
                    return false;
                }
            }
        }

        /// Sends the request `head` on `stream`, and cancels it with `code`
        /// once `app` has it, after a byte of the body if one is to come.
        /// `None` once the connection is closed.
        async fn cancel(
            &mut self,
            stream: u32,
            (flags, head, code): (u8, &[u8], u8),
            app: &mut App,
            served: &mut Served,
        ) -> Option<()> {
            let ask = frame(HEADERS, flags, stream, head);
            self.0.write_all(&ask).await.ok()?;
            tokio::select! {
                _ = app.request() => {}
                _ = &mut served.task => return None,
            }
            let mut end = Vec::new();
            if flags != WHOLE {
                end.extend(frame(DATA, 0, stream, b"a"));
            }
            end.extend(frame(RESET, 0, stream, &[0, 0, 0, code]));
            self.0.write_all(&end).await.ok()
        }
    }

    /// Few enough to reach again and again: each request takes a connection
    /// to the app, and its port stays taken for a minute after.
    const FEW_CANCELS: Limits = Limits {
        cancels: 20,
        ..Limits::STANDARD
    };

    /// Asserts that the proxy acted after `count` cancelled requests when
    /// `allowed` are: one is forgotten each second since `start`, and the
    /// proxy may notice one a moment late.
    fn assert_acted_at(count: u32, allowed: u32, start: Instant) {
        let forgotten = u32::try_from(start.elapsed().as_secs()).unwrap();
        let latest = allowed.saturating_add(forgotten).saturating_add(3);
        assert!(
            (allowed..=latest).contains(&count),
            "{count} instead of {allowed}"
        );
    }

    /// The error code a `GOAWAY` carries.
    fn farewell(payload: &[u8]) -> u32 {
        u32::from_be_bytes(payload[4..8].try_into().unwrap())
    }

    #[tokio::test]
    async fn a_request_that_names_no_host_is_refused() {
        let (client, _served) = serve(None, Limits::STANDARD, 64 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;

        visitor
            .send(&frame(HEADERS, WHOLE, 1, b"\x82\x86\x84"))
            .await;

        let (stream, head) = soon(visitor.next(HEADERS)).await.unwrap();
        // The known entry for status 400.
        assert_eq!((stream, head[0]), (1, 0x8c));
    }

    #[tokio::test]
    async fn the_proxy_announces_its_limits() {
        let (client, _served) = serve(None, Limits::STANDARD, 64 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;

        let (_, settings) = soon(visitor.next(SETTINGS)).await.unwrap();

        let settings: Vec<_> = settings
            .chunks(6)
            .map(|one| (one[1], u32::from_be_bytes(one[2..].try_into().unwrap())))
            .collect();
        // Streams at once, the window of each, and the size of a head.
        for setting in [(3, 100), (4, 65_536), (6, 32_768)] {
            assert!(settings.contains(&setting), "{setting:?} in {settings:?}");
        }
        // The window of the connection is announced as what it has more
        // than the 65,535 bytes every connection starts with.
        let (stream, more) = soon(visitor.next(WINDOW_UPDATE)).await.unwrap();
        assert_eq!((stream, more), (0, 196_609_u32.to_be_bytes().to_vec()));
    }

    #[tokio::test]
    async fn an_answer_that_fits_the_send_buffer_is_taken_from_the_app_at_once() {
        let (done, mut released) = mpsc::channel(1);
        let app = each(move |mut stream, _| {
            let done = done.clone();
            async move {
                let head = "HTTP/1.1 200 OK\r\nContent-Length: 65536\r\n\
                            Connection: close\r\n\r\n";
                stream.get_mut().write_all(head.as_bytes()).await.unwrap();
                let body = vec![b'a'; 65_536];
                stream.get_mut().write_all(&body).await.unwrap();
                // The proxy hangs up once it has the whole answer.
                let _ = stream.read_u8().await;
                let _ = done.send(()).await;
            }
        })
        .await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, served) = serve(Some(table), Limits::STANDARD, 1024);
        // Says it has room for the whole answer, and reads none of it.
        let mut visitor = Frames::greet(client, b"\x00\x04\x7f\xff\xff\xff").await;

        visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;

        soon(released.recv()).await.unwrap();
        assert!(!served.task.is_finished());
    }

    #[tokio::test]
    async fn a_stream_too_many_is_refused() {
        let mut app = app("").await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, _served) = serve(Some(table), Limits::STANDARD, 64 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;

        for number in 0..=MAX_STREAMS {
            visitor
                .send(&frame(HEADERS, WHOLE, number * 2 + 1, ASK))
                .await;
        }

        let (stream, code) = soon(visitor.next(RESET)).await.unwrap();
        assert_eq!((stream, code), (201, vec![0, 0, 0, 7]), "refused");
        for _ in 0..MAX_STREAMS {
            app.request().await;
        }
    }

    #[tokio::test]
    async fn a_visitor_that_keeps_resetting_its_requests_is_cut_off() {
        let app = app("").await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let (client, served) = serve(Some(table), Limits::STANDARD, 1024 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;
        let mut flood = Vec::new();
        for number in 0..1000 {
            flood.extend(frame(HEADERS, WHOLE, number * 2 + 1, ASK));
            flood.extend(frame(RESET, 0, number * 2 + 1, &[0, 0, 0, 8]));
        }

        visitor.send(&flood).await;

        let (_, payload) = soon(visitor.next(GOAWAY)).await.unwrap();
        assert_eq!(farewell(&payload), 11, "enhance your calm");
        soon(served.task).await.unwrap();
        assert!(app.connections() < 1000, "{}", app.connections());
    }

    #[tokio::test]
    async fn a_visitor_that_cancels_request_after_request_is_closed() {
        // Whether it was told goodbye for another reason before.
        for (is_stopping, limits, allowed) in
            [(false, Limits::STANDARD, 400), (true, FEW_CANCELS, 40)]
        {
            let mut app = app("").await;
            let table = table_of(&[("example.com", "/", false, &[app.port])]);
            let (client, mut served) = serve(Some(table), limits, 1024 * 1024);
            let mut visitor = Frames::greet(client, &[]).await;
            let start = Instant::now();
            if is_stopping {
                // One that runs on keeps the connection.
                visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;
                app.request().await;
                served.stop.send(true).unwrap();
                soon(visitor.next(GOAWAY)).await.unwrap();
            }

            let mut count = 0;
            // Too many end it as well, so a proxy that never acts fails.
            while count < 2 * allowed
                && visitor
                    .cancel(count * 2 + 3, (WHOLE, ASK, 8), &mut app, &mut served)
                    .await
                    .is_some()
            {
                count += 1;
            }

            assert_acted_at(count, allowed, start);
        }
    }

    #[tokio::test]
    async fn a_visitor_that_cancels_many_requests_is_told_goodbye_and_keeps_the_rest() {
        let big = b"\x82\x86\x04\x04/big\x01\x0bexample.com";
        // Two bytes of a body are to come, and one does. The proxy's answer
        // to it has no body of its own to break off.
        let head = b"\x02\x04HEAD\x86\x84\x01\x0bexample.com\x0f\x0d\x012";
        // Code 8 is "cancel", and 0 "no error".
        for (request, limits, allowed) in [
            ((WHOLE, ASK, 8), Limits::STANDARD, 200_u32),
            ((WHOLE, big, 8), FEW_CANCELS, 20),
            ((4, head, 8), FEW_CANCELS, 20),
            ((4, head, 0), FEW_CANCELS, 20),
        ] {
            let (go, gone) = watch::channel(false);
            let mut app = each(move |mut stream, head| {
                let mut gone = gone.clone();
                async move {
                    if head.starts_with("GET /big ") {
                        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\n\r\n";
                        let _ = stream.get_mut().write_all(head).await;
                        let _ = stream.get_mut().write_all(&vec![b'a'; 65_536]).await;
                    }
                    tokio::select! {
                        () = until_closed(&mut stream) => return,
                        gone = gone.wait_for(|gone| *gone) => drop(gone.unwrap()),
                    }
                    let _ = stream.get_mut().write_all(OK.as_bytes()).await;
                }
            })
            .await;
            let table = table_of(&[("example.com", "/", false, &[app.port])]);
            let (client, mut served) = serve(Some(table), limits, 1024 * 1024);
            // No room for any body yet.
            let mut visitor = Frames::greet(client, b"\x00\x04\x00\x00\x00\x00").await;
            let start = Instant::now();
            visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;
            app.request().await;

            let mut count = 0_u32;
            // Too many end it as well, so a proxy that never acts fails.
            while count < allowed.saturating_mul(2) && !visitor.is_told_goodbye().await {
                let stream = count.saturating_mul(2).saturating_add(3);
                visitor
                    .cancel(stream, request, &mut app, &mut served)
                    .await
                    .unwrap();
                count = count.saturating_add(1);
            }

            assert_acted_at(count, allowed, start);
            go.send(true).unwrap();
            let stream_1 = async {
                loop {
                    let (stream, head) = visitor.next(HEADERS).await.unwrap();
                    if stream == 1 {
                        break head;
                    }
                }
            };
            // The known entry for status 200.
            assert_eq!(soon(stream_1).await[0], 0x88);
        }
    }

    #[tokio::test]
    async fn requests_that_run_their_course_are_not_cancelled() {
        let head = b"\x02\x04HEAD\x86\x84\x01\x0bexample.com";
        let elsewhere = b"\x82\x86\x84\x01\x0bexample.org";
        let cut = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n";
        for (reply, ask) in [
            (OK, ASK),
            (OK, head),
            (OK, elsewhere),
            ("HTTP/1.1 204 No Content\r\n\r\n", ASK),
            // The app breaks it off.
            (cut, ASK),
        ] {
            let app = serve_app(move |stream, _| async move {
                let mut stream = BufReader::new(stream);
                if read_head(&mut stream).await.is_some() {
                    let _ = stream.get_mut().write_all(reply.as_bytes()).await;
                }
            })
            .await;
            let table = table_of(&[("example.com", "/", false, &[app.port])]);
            let (client, _served) = serve(Some(table), FEW_CANCELS, 1024 * 1024);
            let mut visitor = Frames::greet(client, &[]).await;
            // Room for all the bodies together.
            visitor
                .send(&frame(WINDOW_UPDATE, 0, 0, &[0x40, 0, 0, 0]))
                .await;

            // Enough to tell, however many are forgotten meanwhile.
            for number in 0..2 * FEW_CANCELS.cancels {
                visitor
                    .send(&frame(HEADERS, WHOLE, number * 2 + 1, ask))
                    .await;
                loop {
                    let (kind, flags, stream, _) = soon(visitor.read()).await.unwrap();
                    assert_ne!(kind, GOAWAY, "{reply}");
                    // Its last frame, or its reset.
                    if stream > 0 && (kind == RESET || flags & 1 == 1) {
                        break;
                    }
                }
            }

            assert!(!visitor.is_told_goodbye().await, "{reply}");
        }
    }

    #[tokio::test]
    async fn a_body_that_breaks_off_cancels_its_request_whatever_the_answer() {
        let cut = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n";
        for (reply, breaks_off) in [(OK, false), (cut, true)] {
            // An answer's body serves as a request's: hyper makes no others.
            let app = each(move |mut stream, _| async move {
                let _ = stream.get_mut().write_all(reply.as_bytes()).await;
            })
            .await;
            let (mut visitor, _served) = visit(&app, Limits::STANDARD).await;
            let answer = soon(visitor.send_request(get("http://example.com/")))
                .await
                .unwrap();
            let (stream, _) = stream();
            let working = Working::on(Arc::clone(&stream));
            let (body, _upload) = Outgoing::new(answer.into_body(), Limits::STANDARD, working);

            let read = soon(body.collect()).await;
            stream.settle();

            assert_eq!(read.is_err(), breaks_off);
            assert_eq!(stream.was_cancelled(), breaks_off);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_requests_are_forgotten_one_after_the_other() {
        let mut cancels = Cancels::new();
        assert!(!cancels.reach(1));
        cancels.add();
        cancels.add();
        assert!(cancels.reach(2));
        assert!(!cancels.reach(3));

        tokio::time::advance(FORGET.checked_sub(Duration::from_millis(1)).unwrap()).await;
        assert!(cancels.reach(2));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(cancels.reach(1));
        assert!(!cancels.reach(2));
        tokio::time::advance(FORGET).await;
        assert!(!cancels.reach(1));

        // A quiet time is no credit for later.
        tokio::time::advance(FORGET * 10).await;
        cancels.add();
        assert!(cancels.reach(1));
        assert!(!cancels.reach(2));
    }

    #[test]
    fn two_mebibytes_of_answers_may_wait_by_default() {
        let held = Held::new(Limits::STANDARD.held);
        held.add(2_097_151 - PIECE_COST);
        assert!(!held.is_full());
        held.add(0);
        assert!(held.is_full());
    }

    #[test]
    fn what_waits_for_visitors_is_counted_with_its_cost() {
        let held = Held::new(2 * PIECE_COST + 10);
        held.add(4);
        held.add(5);
        assert!(!held.is_full());
        held.add(0);
        assert!(held.is_full());
        held.remove(5);
        assert!(!held.is_full());
        held.add(6);
        assert!(held.is_full());
        for length in [0, 4, 6] {
            held.remove(length);
        }
        assert_eq!(held.bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn answers_past_the_limit_come_whole_one_piece_at_a_time() {
        let app = big().await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let limits = Limits {
            held: 1,
            ..Limits::STANDARD
        };
        let routes = Arc::new(Routes::new(Some(table)));
        let forwarder = Arc::new(Forwarder::new(routes, None, limits));
        let held = Arc::clone(forwarder.held());
        let waits = || held.bytes.load(Ordering::Relaxed);
        // Two connections share the limit, with an answer nobody reads each.
        let (mut connections, mut unread, mut answers) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..2 {
            let (client, served) = serve_by(Arc::clone(&forwarder), limits, 1024 * 1024);
            let mut visitor = greet(client).await;
            for number in 0..4 {
                let answer = soon(visitor.send_request(get("http://example.com/big")))
                    .await
                    .unwrap();
                if number == 0 {
                    unread.push(answer);
                } else {
                    answers.push((answer.into_body(), 0));
                }
            }
            connections.push((visitor, served));
        }

        let mut most = 0;
        for _ in 0..1024 * 1024 {
            // In turns, so that all of them have something waiting.
            for (body, length) in &mut answers {
                if let Some(frame) = soon(body.frame()).await {
                    *length += frame.unwrap().into_data().unwrap().len();
                }
                most = most.max(waits());
            }
            if answers.iter().all(|(body, _)| body.is_end_stream()) {
                break;
            }
        }

        assert!(answers.iter().all(|(_, length)| *length == 1024 * 1024));
        assert!(most > 0);
        assert!(most <= 8 * (PIECE + PIECE_COST), "{most}");
        assert!(waits() > 0, "what nobody reads");

        // Leaving gives back what was never read.
        drop((unread, connections));
        soon(async {
            while waits() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    #[tokio::test]
    async fn a_visitor_that_takes_no_bytes_in_is_closed() {
        let app = big().await;
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let limits = Limits {
            download: SHORT,
            ..Limits::STANDARD
        };
        let (client, served) = serve(Some(table), limits, 1024);
        // Says it has room for the whole answer, and reads none of it.
        let mut visitor = Frames::greet(client, b"\x00\x04\x7f\xff\xff\xff").await;
        let start = Instant::now();

        let ask = b"\x82\x86\x04\x04/big\x01\x0bexample.com";
        visitor.send(&frame(HEADERS, WHOLE, 1, ask)).await;
        soon(served.task).await.unwrap();

        assert!(start.elapsed() >= SHORT, "{:?}", start.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_without_requests_is_told_goodbye_and_closed() {
        let (header, idle) = (Limits::STANDARD.header, Limits::STANDARD.idle);
        // Before the first request, and after one.
        for (asks, quiet) in [(false, header), (true, idle)] {
            let (client, served) = serve(None, Limits::STANDARD, 64 * 1024);
            let mut visitor = Frames::greet(client, &[]).await;
            if asks {
                visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;
                soon(visitor.next(HEADERS)).await.unwrap();
            }
            let start = Instant::now();
            // A ping is no request: it buys no time.
            tokio::time::advance(quiet / 2).await;
            visitor.send(&frame(PING, 0, 0, &[7; 8])).await;
            eventually(visitor.next(PING)).await.unwrap();

            let (_, payload) = eventually(visitor.next(GOAWAY)).await.unwrap();
            assert_eq!(farewell(&payload), 0, "no error");
            assert_eq!(start.elapsed().as_secs(), quiet.as_secs());

            // It never answers the goodbye.
            eventually(served.task).await.unwrap();
            assert_eq!(start.elapsed().as_secs(), (quiet + header).as_secs());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_crosses_the_goodbye_is_answered() {
        let (client, served) = serve(None, Limits::STANDARD, 64 * 1024);
        let mut visitor = Frames::greet(client, &[]).await;
        eventually(visitor.next(GOAWAY)).await.unwrap();

        visitor.send(&frame(HEADERS, WHOLE, 1, ASK)).await;

        // The known entry for a status, 503 spelled out.
        let (_, head) = eventually(visitor.next(HEADERS)).await.unwrap();
        assert_eq!(head[0] & 0x0f, 8, "{head:?}");
        eventually(served.task).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_closes_a_connection_without_requests_at_once() {
        let (client, served) = serve(None, Limits::STANDARD, 64 * 1024);
        let mut visitor = greet(client).await;
        soon(visitor.send_request(get("http://example.com/")))
            .await
            .unwrap();
        let start = Instant::now();

        served.stop.send(true).unwrap();
        eventually(served.task).await.unwrap();

        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    /// A stream of a connection whose only one it is.
    fn stream() -> (Arc<Stream>, Clock) {
        let clock = Clock::new(Limits::STANDARD);
        let held = Arc::new(Held::new(Limits::STANDARD.held));
        let open = Open::new(held, clock.clone(), Limits::STANDARD.idle);
        let stream = Stream::new(Arc::new(open), Limits::STANDARD);
        (Arc::new(stream), clock)
    }

    /// Another stream of the same connection.
    fn beside(stream: &Stream) -> Arc<Stream> {
        Arc::new(Stream::new(Arc::clone(&stream.open), Limits::STANDARD))
    }

    /// The visitor takes `size` bytes of `stream` in.
    fn take(stream: &Arc<Stream>, size: usize) {
        let piece = stream.lend(vec![0; size].into());
        stream.open.clock.wrote(&Poll::Ready(Ok(size)));
        drop(piece);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_gets_its_time_again_while_others_are_taken_in() {
        let (stream, _) = stream();
        let other = beside(&stream);
        let _unsent = stream.lend(Bytes::from_static(b"a"));
        let whole = left(&stream);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(stream.renew().is_break(), "nothing is taken in");
        take(&other, PIECE - 1);
        assert!(stream.renew().is_break(), "the connection is too slow");
        take(&other, 1);

        assert!(stream.renew().is_continue());

        assert_eq!(left(&stream), whole);
        assert!(stream.renew().is_break(), "nothing more is taken in");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_left_after_its_turn_gets_no_more_time() {
        let (stream, _) = stream();
        let other = beside(&stream);
        let unsent = stream.lend(vec![0; PIECE].into());
        let _more = stream.lend(Bytes::from_static(b"a"));
        for _ in 0..5 {
            take(&other, PIECE);
            assert!(stream.renew().is_continue());
        }
        take(&other, PIECE);
        assert!(stream.renew().is_break());

        // Its share, after which its turn is still to come.
        drop(unsent);
        assert!(stream.renew().is_break(), "nothing is taken in since");
        for _ in 0..5 {
            take(&other, PIECE);
            assert!(stream.renew().is_continue());
        }
        take(&other, PIECE);
        assert!(stream.renew().is_break());
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_nobody_took_give_others_no_time() {
        let (stream, _) = stream();
        let other = beside(&stream);
        let _unsent = stream.lend(Bytes::from_static(b"a"));

        // As when the other stream is reset.
        drop(other.lend(vec![0; 8 * PIECE].into()));

        assert!(stream.renew().is_break());
    }

    #[tokio::test(start_paused = true)]
    async fn streams_left_one_after_the_other_give_each_other_no_time() {
        let stall = Limits::STANDARD.stall;
        let (first, _) = stream();
        let start = Instant::now();
        let mut left = Vec::new();
        for number in 0..4 {
            let stream = if number == 0 {
                Arc::clone(&first)
            } else {
                beside(&first)
            };
            // What its reset drops.
            let pieces = [(); 4].map(|()| stream.lend(vec![0; PIECE].into()));
            left.push(tokio::spawn(in_time(
                async move {
                    let _pieces = pieces;
                    std::future::pending::<()>().await;
                },
                stream,
            )));
            tokio::time::sleep(Duration::from_secs(10)).await;
        }

        for stream in left {
            eventually(stream).await.unwrap();
        }

        assert_eq!(start.elapsed(), stall + Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_starts_with_the_answer() {
        let (stream, _) = stream();
        let other = beside(&stream);
        stream.waiting();
        for _ in 0..5 {
            take(&other, PIECE);
            assert!(stream.renew().is_continue());
        }

        stream.answered();

        let _unsent = stream.lend(Bytes::from_static(b"a"));
        for _ in 0..5 {
            take(&other, PIECE);
            assert!(stream.renew().is_continue());
        }
        // The app had more, yet the visitor still leaves what it has.
        stream.answered();
        take(&other, PIECE);
        assert!(stream.renew().is_break());
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_has_no_room_while_enough_others_are_held() {
        let stall = Limits::STANDARD.stall;
        let (stream, _) = stream();
        stream.sending(Sending::Awaited);
        let others: Vec<_> = (0..CROWD).map(|_| beside(&stream)).collect();
        for other in &others {
            assert!(!stream.was_crowded_out(stall));
            // Held once, however often more of it arrives.
            other.sending(Sending::Held);
            other.sending(Sending::Held);
        }
        assert!(stream.was_crowded_out(stall));
        assert!(stream.renew().is_continue());
        assert!(!others[0].was_crowded_out(stall), "it has room");

        // An answer left unread is no matter of room for the body.
        let unsent = stream.lend(Bytes::from_static(b"a"));
        assert!(stream.renew().is_break());
        drop(unsent);

        tokio::time::advance(CROWDED_FOR).await;
        others[0].sending(Sending::Awaited);
        tokio::time::advance(stall.checked_sub(Duration::from_secs(1)).unwrap()).await;
        others[1].sending(Sending::Nothing);
        assert!(stream.was_crowded_out(stall), "until a moment ago");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!stream.was_crowded_out(stall));
        assert!(stream.renew().is_break());
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_that_fills_the_room_for_a_moment_is_no_excuse() {
        let stall = Limits::STANDARD.stall;
        let (stream, _) = stream();
        let others: Vec<_> = (1..CROWD).map(|_| beside(&stream)).collect();
        for other in &others {
            other.sending(Sending::Held);
        }
        tokio::time::advance(stall).await;

        // With this one's own body they are enough, until the app takes it.
        stream.sending(Sending::Held);
        tokio::time::advance(CROWDED_FOR.checked_sub(Duration::from_millis(1)).unwrap()).await;
        stream.sending(Sending::Awaited);
        assert!(!stream.was_crowded_out(stall));

        // Not added up over several times.
        stream.sending(Sending::Held);
        tokio::time::advance(Duration::from_millis(1)).await;
        stream.sending(Sending::Awaited);
        assert!(!stream.was_crowded_out(stall));
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_nobody_takes_any_more_fills_no_room() {
        let (stream, _) = stream();
        stream.sending(Sending::Awaited);
        let others: Vec<_> = (0..CROWD).map(|_| Working::on(beside(&stream))).collect();
        for other in &others {
            other.received();
        }
        assert!(stream.was_crowded_out(Duration::ZERO));

        others[0].body_dropped();

        assert!(!stream.was_crowded_out(Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_is_reset_once_nothing_keeps_it_from_moving() {
        let stall = Limits::STANDARD.stall;
        let (stream, _) = stream();
        stream.sending(Sending::Awaited);
        let others: Vec<_> = (0..CROWD).map(|_| beside(&stream)).collect();
        for other in &others {
            other.sending(Sending::Held);
        }
        let start = Instant::now();
        let served = tokio::spawn(in_time(std::future::pending(), stream));
        tokio::time::sleep(stall * 3 / 2).await;

        others[0].sending(Sending::Nothing);

        // Renewed after one time and after two, and not after three.
        let was_cancelled = eventually(served).await.unwrap();
        assert!(!was_cancelled, "it was the proxy that ended it");
        assert_eq!(start.elapsed(), stall * 3);
    }

    #[tokio::test]
    async fn an_answer_is_over_once_its_last_piece_is_written() {
        let (stream, _) = stream();
        let drained = || poll_fn(|cx| stream.poll_drained(cx));
        soon(drained()).await;
        let pieces = [1, 2].map(|size| stream.lend(vec![0; size].into()));
        let mut waiting = pin!(drained());

        for piece in pieces {
            assert!(
                tokio::time::timeout(Duration::ZERO, waiting.as_mut())
                    .await
                    .is_err()
            );
            drop(piece);
        }

        soon(waiting).await;
    }

    #[tokio::test]
    async fn a_stream_that_ended_is_let_go_at_once() {
        let tasks = Mutex::new(JoinSet::new());
        lock(&tasks).spawn(std::future::pending());
        lock(&tasks).spawn(async { true });

        let mut cancels = Cancels::new();
        let mut clearing = pin!(clear(&tasks, &mut cancels, 2));
        let cleared = poll_fn(|cx| {
            assert!(clearing.as_mut().poll(cx).is_pending());
            if lock(&tasks).len() == 1 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });

        soon(cleared).await;
    }

    /// How long `stream` has from now.
    fn left(stream: &Stream) -> Option<Duration> {
        stream
            .deadline()
            .map(|due| due.saturating_duration_since(Instant::now()))
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_is_timed_unless_the_app_is_awaited() {
        let (stall, (stream, _)) = (Limits::STANDARD.stall, stream());
        let second = Duration::from_secs(1);
        assert_eq!(left(&stream), Some(stall));
        tokio::time::advance(second).await;
        assert_eq!(left(&stream), stall.checked_sub(second));
        stream.progressed();
        assert_eq!(left(&stream), Some(stall));

        stream.waiting();
        assert_eq!(left(&stream), None);
        tokio::time::advance(stall * 2).await;

        stream.answered();
        assert_eq!(left(&stream), Some(stall));
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_is_taken_in_at_a_pace_even_in_drops() {
        let (stream, _) = stream();
        // The app is quiet, which excuses nobody from taking in the rest.
        stream.waiting();
        let download = Limits::STANDARD.download;
        let pieces = [1, 1, PIECE - 2, 1].map(|size| stream.lend(vec![0; size].into()));
        let [first, second, third, last] = pieces;
        let quarter = download / 4;
        assert_eq!(left(&stream), Some(download));

        tokio::time::advance(quarter).await;
        drop(first);
        assert_eq!(left(&stream), Some(quarter * 3));
        tokio::time::advance(quarter).await;
        drop(second);
        assert_eq!(left(&stream), Some(quarter * 2));
        // As much as the pace asks for: the time starts again.
        drop(third);
        assert_eq!(left(&stream), Some(download));
        drop(last);
        assert_eq!(left(&stream), None);
    }

    #[tokio::test(start_paused = true)]
    async fn taking_in_a_piece_is_progress() {
        let (stream, _) = stream();
        let pieces = [1, 2].map(|size| stream.lend(vec![0; size].into()));
        tokio::time::advance(Duration::from_secs(1)).await;

        for piece in pieces {
            drop(piece);
            assert_eq!(stream.state().last, Instant::now());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_rests_once_its_last_stream_is_gone() {
        let (first, clock) = stream();
        let second = Stream::new(Arc::clone(&first.open), Limits::STANDARD);
        assert_eq!(clock.deadline(), None);

        drop(first);
        assert_eq!(clock.deadline(), None);
        drop(second);

        let idle = Limits::STANDARD.idle;
        assert_eq!(clock.deadline(), Some(Instant::now() + idle));
    }
}
