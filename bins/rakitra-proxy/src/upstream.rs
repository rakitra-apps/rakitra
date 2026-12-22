//! Connections to apps: HTTP/1.1 over TCP to `127.0.0.1`, with a few idle
//! ones kept per upstream for the next request (ADR 0017, "Penerusan").

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, timeout};
use tracing::debug;

use crate::conn::{Limits, MAX_HEAD, Working};
use crate::pace::Pace;
use crate::sips::Sips;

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
    /// The visitor's request body stopped before its end: not the app's
    /// doing.
    Visitor(Cut),
}

/// Why a request body stopped before its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cut {
    /// The visitor broke it off, or framed it wrong.
    BrokenOff,
    /// It went past the size limit.
    TooLarge,
    /// The visitor sent it too slowly.
    TooSlow,
}

impl fmt::Display for Cut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BrokenOff => "the request body broke off",
            Self::TooLarge => "the request body is too large",
            Self::TooSlow => "the request body came too slowly",
        })
    }
}

impl std::error::Error for Cut {}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(error) => write!(f, "connecting failed: {error}"),
            Self::Timeout(what) => write!(f, "{what} took too long"),
            Self::Exchange(error) => write!(f, "the exchange failed: {error}"),
            Self::Visitor(cut) => cut.fmt(f),
        }
    }
}

/// How far a request body has gone to the app.
#[derive(Debug, Default)]
pub(crate) struct Upload {
    /// Every byte of it was sent.
    ended: AtomicBool,
    /// Why it stopped before that, if it did.
    cut: OnceLock<Cut>,
    /// The app's answer is on its way: meanwhile the visitor may pause, as
    /// in a stream that goes both ways.
    answering: AtomicBool,
    /// It will not be read any more: ended, failed, or dropped.
    over: AtomicBool,
    over_now: Notify,
    /// How many pieces of it hyper took to send. It takes none while the
    /// app does not read.
    taken: AtomicU64,
}

impl Upload {
    fn finish(&self) {
        if !self.over.swap(true, Ordering::AcqRel) {
            // Stores a permit should nobody wait yet.
            self.over_now.notify_one();
        }
    }

    fn end(&self) {
        self.ended.store(true, Ordering::Release);
        self.finish();
    }

    fn cut(&self, cut: Cut) {
        // Only the first reason counts; nothing is read after it.
        let _ = self.cut.set(cut);
        self.finish();
    }

    fn is_over(&self) -> bool {
        self.over.load(Ordering::Acquire)
    }

    /// Completes once the body will not be read any more.
    async fn finished(&self) {
        if !self.is_over() {
            self.over_now.notified().await;
        }
    }

    fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

/// A visitor's request body on its way to the app. It keeps the visitor's
/// connection busy while the app still reads it, should the app answer
/// first.
#[derive(Debug)]
pub(crate) struct Outgoing {
    body: Incoming,
    upload: Arc<Upload>,
    /// How many more bytes it may have.
    room: u64,
    pace: Pace,
    /// The time of that pace.
    time: Duration,
    /// How long the visitor may be silent while the app answers, or while
    /// other bodies leave this one no room.
    silence: Duration,
    working: Working,
}

impl Outgoing {
    /// In a box of its own: hyper sets aside room for 32 requests, each
    /// with its body, for every connection.
    pub(crate) fn new(
        body: Incoming,
        limits: Limits,
        working: Working,
    ) -> (Box<Self>, Arc<Upload>) {
        let upload = Arc::new(Upload::default());
        // An empty body (GET) may never be polled.
        if body.is_end_stream() {
            upload.end();
        }
        let outgoing = Box::new(Self {
            body,
            upload: Arc::clone(&upload),
            room: limits.body,
            pace: Pace::new(limits.upload),
            time: limits.upload,
            silence: limits.tunnel,
            working,
        });
        (outgoing, upload)
    }

    fn end(&self) {
        self.upload.end();
        self.working.body_ended();
    }

    /// The next frame, held to the size limit and the pace.
    fn poll_within(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Cut>>> {
        // While the app does not take what was sent so far, hyper does not
        // ask for more: pending here means the visitor sent nothing.
        let Poll::Ready(frame) = Pin::new(&mut self.body).poll_frame(cx) else {
            self.working.awaits_body();
            let excused = self.upload.answering.load(Ordering::Acquire)
                || self.working.was_crowded_out(self.time);
            ready!(self.pace.poll_late(cx, excused.then_some(self.silence)));
            return Poll::Ready(Some(Err(Cut::TooSlow)));
        };
        Poll::Ready(match frame {
            Some(Ok(frame)) => {
                let length = frame.data_ref().map_or(0, Bytes::len);
                let length = u64::try_from(length).unwrap_or(u64::MAX);
                self.upload.taken.fetch_add(1, Ordering::Relaxed);
                self.pace.received(length);
                self.working.received();
                Some(match self.room.checked_sub(length) {
                    Some(room) => {
                        self.room = room;
                        Ok(frame)
                    }
                    None => Err(Cut::TooLarge),
                })
            }
            Some(Err(error)) => {
                debug!(%error, "reading a request body failed");
                self.working.broke_off();
                Some(Err(Cut::BrokenOff))
            }
            // hyper also ends the body of a stream the visitor reset with
            // "no error". It is not whole, and must not seem so to the app.
            None if self.working.is_stream() && !self.body.is_end_stream() => {
                debug!("a visitor reset a stream before its request body was whole");
                self.working.broke_off();
                Some(Err(Cut::BrokenOff))
            }
            None => None,
        })
    }
}

impl Body for Outgoing {
    type Data = Bytes;
    type Error = Cut;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Cut>>> {
        let frame = self.poll_within(cx);
        match &frame {
            Poll::Ready(Some(Err(cut))) => self.upload.cut(*cut),
            // hyper stops polling after trailers, or once the body says it
            // has ended, so the end is noticed there as well as at `None`.
            Poll::Ready(None) => self.end(),
            Poll::Ready(Some(Ok(frame))) if frame.is_trailers() || self.body.is_end_stream() => {
                self.end();
            }
            Poll::Ready(Some(Ok(_))) | Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        self.upload.finish();
        self.working.body_dropped();
    }
}

/// A connection to an app.
#[derive(Debug)]
struct Link {
    sender: SendRequest<Box<Outgoing>>,
    /// The task that drives it, and holds the body of its request.
    task: AbortHandle,
}

/// Sees that the request body sent over a connection does not outlive the
/// request for good. hyper stops polling a body, and so stops its clock,
/// while the app does not read: an app that answered, or was given up on,
/// may never read again, and the request would keep its place.
#[derive(Debug)]
struct Leftover {
    upload: Arc<Upload>,
    task: AbortHandle,
    stall: Duration,
}

impl Drop for Leftover {
    fn drop(&mut self) {
        if self.upload.is_over() {
            return;
        }
        let (upload, task, stall) = (Arc::clone(&self.upload), self.task.clone(), self.stall);
        tokio::spawn(async move {
            let mut before = upload.taken.load(Ordering::Relaxed);
            loop {
                sleep(stall).await;
                let taken = upload.taken.load(Ordering::Relaxed);
                if upload.is_over() || task.is_finished() {
                    return;
                }
                if taken == before {
                    debug!("closing an upstream connection whose app left a request body unread");
                    task.abort();
                    return;
                }
                before = taken;
            }
        });
    }
}

/// An idle connection, and since when.
#[derive(Debug)]
struct Idle {
    link: Link,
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

    /// Keeps `link` for the next request to `port`, unless that port
    /// has enough already.
    fn put(&self, port: u16, link: Link) {
        let mut idle = self.lock();
        let kept = idle.entry(port).or_default();
        if kept.len() < IDLE_PER_UPSTREAM {
            kept.push(Idle {
                link,
                since: Instant::now(),
            });
        }
    }
}

/// Where a request goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// An app, on this loopback port.
    App(u16),
    /// The panel, on `rakitrad`'s `panel.sock` (ADR 0022).
    Panel,
}

impl Target {
    /// The port, for the log: 0 for the panel.
    pub(crate) const fn port(self) -> u16 {
        match self {
            Self::App(port) => port,
            Self::Panel => 0,
        }
    }
}

/// The connections to apps that wait for a request.
#[derive(Debug)]
pub(crate) struct Pool {
    kept: Arc<Kept>,
    limits: Limits,
    /// The panel's socket. `rakitrad` answers one request on a connection,
    /// so a panel connection is never kept.
    panel: Option<PathBuf>,
}

impl Pool {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            kept: Arc::default(),
            limits,
            panel: None,
        }
    }

    /// Sends the panel's requests to the socket at `path`.
    pub(crate) fn with_panel(mut self, path: PathBuf) -> Self {
        self.panel = Some(path);
        self
    }

    /// Sends `request` to the app on `port`, over a kept connection when
    /// one is ready, and waits for the response head: as long as the
    /// visitor keeps sending the body, then at most the response time.
    /// `working` follows the request: waiting for the app, then busy
    /// again.
    ///
    /// # Errors
    ///
    /// When connecting fails, the app does not answer in time, the
    /// exchange breaks, or the visitor's body breaks off, is too large, or
    /// comes too slowly.
    pub(crate) async fn send(
        &self,
        target: Target,
        request: Request<Incoming>,
        working: &Working,
    ) -> Result<(Response<Incoming>, Lease), Failure> {
        let (parts, body) = request.into_parts();
        let reusable =
            target != Target::Panel && (body.is_end_stream() || expects_body(&parts.method));
        let (body, upload) = Outgoing::new(body, self.limits, working.clone());
        let mut request = Request::from_parts(parts, body);
        let (link, leftover, answer) = loop {
            let reused = match target {
                Target::App(port) => self.reuse(port).await,
                Target::Panel => None,
            };
            let (mut link, kept) = match reused {
                Some(link) => (link, true),
                None => (self.connect(target).await?, false),
            };
            // From here on: the visitor may leave before there is an answer.
            let leftover = Leftover {
                upload: Arc::clone(&upload),
                task: link.task.clone(),
                stall: self.limits.stall,
            };
            match self
                .exchange(&mut link.sender, request, &upload, working, kept)
                .await
            {
                Ok(answer) => break (link, leftover, answer),
                // The app closed the kept connection before the request went
                // out on it: the next kept one, or a new one, takes it.
                Err(Unsent::Again(unsent)) => request = *unsent,
                Err(Unsent::Failed(failure)) => return Err(failure),
            }
        };
        upload.answering.store(true, Ordering::Release);
        Ok((
            answer,
            Lease {
                port: target.port(),
                link: Some(link),
                reusable,
                done: false,
                upload,
                kept: Arc::clone(&self.kept),
                _leftover: leftover,
            },
        ))
    }

    /// One try of `request` on `sender`: the response head, or why there is
    /// none. With `retry` (a kept connection), a request the connection
    /// never took comes back; a new connection that fails is a failure.
    async fn exchange(
        &self,
        sender: &mut SendRequest<Box<Outgoing>>,
        request: Request<Box<Outgoing>>,
        upload: &Upload,
        working: &Working,
        retry: bool,
    ) -> Result<Response<Incoming>, Unsent> {
        let answer = sender.try_send_request(request);
        tokio::pin!(answer);
        let early = tokio::select! {
            biased;
            answer = &mut answer => Some(answer),
            () = upload.finished() => None,
        };
        let answer = if let Some(answer) = early {
            answer
        } else {
            working.waiting();
            let answer = timeout(self.limits.response, answer).await;
            working.answered();
            answer.map_err(|_| Unsent::Failed(Failure::Timeout("the response head")))?
        };
        answer.map_err(|mut error| match (error.take_message(), upload.cut.get()) {
            (Some(request), _) if retry => Unsent::Again(Box::new(request)),
            (_, Some(cut)) => Unsent::Failed(Failure::Visitor(*cut)),
            (_, None) => Unsent::Failed(Failure::Exchange(error.into_error())),
        })
    }

    /// A kept connection to `port` that is ready for a request.
    async fn reuse(&self, port: u16) -> Option<Link> {
        loop {
            let Idle { mut link, since } = self.kept.take(port)?;
            if since.elapsed() >= IDLE_TIME || link.sender.is_closed() {
                continue;
            }
            if matches!(
                timeout(self.limits.connect, link.sender.ready()).await,
                Ok(Ok(()))
            ) {
                return Some(link);
            }
        }
    }

    async fn connect(&self, target: Target) -> Result<Link, Failure> {
        match target {
            Target::App(port) => {
                let stream = timeout(
                    self.limits.connect,
                    TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
                )
                .await
                .map_err(|_| Failure::Timeout("connecting"))?
                .map_err(Failure::Connect)?;
                // Failing only costs latency.
                let _ = stream.set_nodelay(true);
                handshake(stream).await
            }
            Target::Panel => {
                let path = self.panel.as_deref().ok_or_else(|| {
                    Failure::Connect(io::Error::new(
                        io::ErrorKind::NotFound,
                        "the panel has no socket",
                    ))
                })?;
                let stream = timeout(self.limits.connect, UnixStream::connect(path))
                    .await
                    .map_err(|_| Failure::Timeout("connecting"))?
                    .map_err(Failure::Connect)?;
                handshake(stream).await
            }
        }
    }

    /// Drops the idle connections kept too long or closed by the app.
    pub(crate) fn prune(&self) {
        self.kept.lock().retain(|_, kept| {
            kept.retain(|idle| idle.since.elapsed() < IDLE_TIME && !idle.link.sender.is_closed());
            !kept.is_empty()
        });
    }

    /// How many idle connections are kept, for tests.
    #[cfg(test)]
    pub(crate) fn idle(&self) -> usize {
        self.kept.lock().values().map(Vec::len).sum()
    }
}

/// The HTTP/1.1 exchange over `stream`, run by a task.
async fn handshake<S>(stream: S) -> Result<Link, Failure>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    // The HTTP/1.1 handshake sends nothing, so it cannot stall.
    let (sender, connection) = http1::Builder::new()
        .max_buf_size(MAX_HEAD)
        .max_header_size(MAX_HEAD)
        .handshake(TokioIo::new(Sips::new(stream)))
        .await
        .map_err(Failure::Exchange)?;
    let task = tokio::spawn(async move {
        // A WebSocket takes the connection over once the app switches.
        if let Err(error) = connection.with_upgrades().await {
            debug!(%error, "an upstream connection ended with an error");
        }
    });
    Ok(Link {
        sender,
        task: task.abort_handle(),
    })
}

/// Why one try gave no response head.
enum Unsent {
    /// The connection never took the request: here it is back.
    Again(Box<Request<Box<Outgoing>>>),
    Failed(Failure),
}

/// Whether apps expect a body with `method`. With any other method an app
/// may answer without reading the body, and would then read it as the next
/// request on the connection: another visitor's.
fn expects_body(method: &Method) -> bool {
    [Method::POST, Method::PUT, Method::PATCH].contains(method)
}

/// An upstream connection in use by one response. Once the response body
/// and the request body have both ended, dropping the lease keeps the
/// connection for the next request; before that, dropping it closes the
/// connection, since the rest of a body is still on the way.
#[derive(Debug)]
pub(crate) struct Lease {
    port: u16,
    link: Option<Link>,
    /// Whether the app can be trusted to have read the request to its end.
    reusable: bool,
    done: bool,
    upload: Arc<Upload>,
    kept: Arc<Kept>,
    _leftover: Leftover,
}

impl Lease {
    /// The response body has ended.
    pub(crate) const fn done(&mut self) {
        self.done = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Whatever is left of the request has to come at the pace again.
        self.upload.answering.store(false, Ordering::Release);
        if self.reusable
            && self.done
            && self.upload.ended()
            && let Some(link) = self.link.take()
            && !link.sender.is_closed()
        {
            self.kept.put(self.port, link);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use http_body_util::Full;
    use hyper::StatusCode;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};

    use super::*;
    use crate::forward::tests::{eventually, soon};

    const ANSWER: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";

    /// A connection over an in-memory stream, driven by a task; the app's
    /// end comes back so the test decides when it closes.
    async fn link() -> (Link, DuplexStream) {
        let (ours, theirs) = duplex(1024);
        let (sender, connection) = http1::handshake(TokioIo::new(ours)).await.unwrap();
        let task = tokio::spawn(connection).abort_handle();
        (Link { sender, task }, theirs)
    }

    /// Keeps one fresh connection to `port` in `pool`.
    pub(crate) async fn keep_one(pool: &Pool, port: u16) -> DuplexStream {
        let (link, theirs) = link().await;
        pool.kept.put(port, link);
        theirs
    }

    fn pool() -> Pool {
        Pool::new(Limits::STANDARD)
    }

    fn ended() -> Arc<Upload> {
        let upload = Arc::new(Upload::default());
        upload.end();
        upload
    }

    fn lease(pool: &Pool, port: u16, link: Link, upload: Arc<Upload>) -> Lease {
        let leftover = Leftover {
            upload: Arc::clone(&upload),
            task: link.task.clone(),
            stall: pool.limits.stall,
        };
        Lease {
            port,
            link: Some(link),
            reusable: true,
            done: false,
            upload,
            kept: Arc::clone(&pool.kept),
            _leftover: leftover,
        }
    }

    /// Lets the connection tasks notice what happened to their streams.
    async fn settle() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    /// A request body of `length` bytes as the proxy gets one: from a
    /// response here, since only hyper makes them. Its bytes are written
    /// to the stream that comes back with it.
    async fn body(length: usize) -> (Incoming, DuplexStream) {
        let (ours, mut theirs) = duplex(1024);
        let (mut sender, connection) = http1::handshake::<_, Full<Bytes>>(TokioIo::new(ours))
            .await
            .unwrap();
        tokio::spawn(connection);
        let response = sender.send_request(Request::new(Full::default()));
        read_head(&mut theirs).await;
        theirs
            .write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        (response.await.unwrap().into_body(), theirs)
    }

    /// A request with a body of `length` bytes, still to be written to the
    /// stream that comes back with it.
    async fn request(length: usize) -> (Request<Incoming>, DuplexStream) {
        let (body, visitor) = body(length).await;
        let request = Request::post("/")
            .header("content-length", length)
            .body(body)
            .unwrap();
        (request, visitor)
    }

    /// Reads a head up to its blank line.
    async fn read_head(stream: &mut DuplexStream) -> String {
        let mut head = Vec::new();
        soon(async {
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
        })
        .await;
        String::from_utf8(head).unwrap()
    }

    #[tokio::test]
    async fn a_body_hyper_drops_unread_ends_the_wait_for_the_upload() {
        let (incoming, _visitor) = body(4).await;
        let (outgoing, upload) = Outgoing::new(incoming, Limits::STANDARD, Working::alone());
        drop(outgoing);
        tokio::time::timeout(Duration::from_secs(1), upload.finished())
            .await
            .unwrap();
        assert!(!upload.ended());
    }

    /// The bytes of `outgoing` up to its end, or to where it was cut.
    async fn drain(mut outgoing: Box<Outgoing>) -> (usize, Option<Cut>) {
        let mut length: usize = 0;
        let mut polls = 0;
        loop {
            let frame = std::future::poll_fn(|cx| {
                polls = u32::strict_add(polls, 1);
                // Those would keep paused time from passing.
                assert!(polls < 10_000, "polled without end");
                Pin::new(&mut outgoing).poll_frame(cx)
            });
            match frame.await {
                Some(Ok(frame)) => length = length.strict_add(frame.into_data().unwrap().len()),
                Some(Err(cut)) => return (length, Some(cut)),
                None => return (length, None),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_slower_than_the_pace_is_cut_and_one_at_the_pace_is_not() {
        // 8 KiB a piece: one byte short of it, the same pauses are too long.
        for (piece, whole) in [(8 * 1024, true), (8 * 1024 - 1, false)] {
            let length = usize::strict_mul(piece, 4);
            let (incoming, mut visitor) = body(length).await;
            let (outgoing, upload) = Outgoing::new(incoming, Limits::STANDARD, Working::alone());
            let _writer = tokio::spawn(async move {
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_secs(29)).await;
                    if visitor.write_all(&vec![b'a'; piece]).await.is_err() {
                        break;
                    }
                }
                // Open until the proxy is done with it.
                std::future::pending::<()>().await;
            });

            let (read, cut) = eventually(drain(outgoing)).await;

            if whole {
                assert_eq!((read, cut), (length, None));
            } else {
                assert_eq!((read, cut), (piece, Some(Cut::TooSlow)));
            }
            assert_eq!(upload.ended(), whole);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_visitor_is_cut_an_hour_into_the_answer_or_soon_after_it() {
        // The answer lasts on, or ends at 45 s: in the second round.
        for (lasts, cut_after) in [(7200, 3600), (45, 60)] {
            let pool = pool();
            let (link, _app) = link().await;
            let (incoming, _visitor) = body(4).await;
            let (outgoing, upload) = Outgoing::new(incoming, Limits::STANDARD, Working::alone());
            upload.answering.store(true, Ordering::Release);
            let lease = lease(&pool, 20_000, link, upload);
            let _answer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(lasts)).await;
                drop(lease);
            });
            let start = Instant::now();

            let (_, cut) = drain(outgoing).await;

            assert_eq!(cut, Some(Cut::TooSlow));
            assert_eq!(start.elapsed(), Duration::from_secs(cut_after));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cut_upload_is_over_and_says_why() {
        let (incoming, mut visitor) = body(4).await;
        visitor.write_all(b"data").await.unwrap();
        let limits = Limits {
            body: 3,
            ..Limits::STANDARD
        };
        let (mut outgoing, upload) = Outgoing::new(incoming, limits, Working::alone());

        let frame = std::future::poll_fn(|cx| Pin::new(&mut outgoing).poll_frame(cx)).await;

        assert_eq!(frame.unwrap().unwrap_err(), Cut::TooLarge);
        assert_eq!(upload.cut.get(), Some(&Cut::TooLarge));
        soon(upload.finished()).await;
        assert!(!upload.ended());
    }

    type Answering = tokio::task::JoinHandle<Result<(Response<Incoming>, Lease), Failure>>;

    /// Sends `request` to the connection kept for port 20 000 in a task of
    /// its own.
    fn send(pool: Arc<Pool>, request: Request<Incoming>, working: Working) -> Answering {
        tokio::spawn(async move { pool.send(Target::App(20_000), request, &working).await })
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_dropped_after_both_bodies_keeps_its_connection() {
        let pool = pool();
        let (link, _theirs) = link().await;
        let mut lease = lease(&pool, 20_000, link, ended());

        lease.done();
        drop(lease);

        assert_eq!(pool.idle(), 1);
        assert!(pool.reuse(20_000).await.is_some());
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_dropped_mid_body_closes_its_connection() {
        let pool = pool();
        let (link, _theirs) = link().await;

        drop(lease(&pool, 20_000, link, ended()));

        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_whose_request_body_is_still_on_the_way_closes_its_connection() {
        let pool = pool();
        let (link, _theirs) = link().await;
        let mut lease = lease(&pool, 20_000, link, Arc::default());

        lease.done();
        drop(lease);

        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_the_app_closed_is_not_kept() {
        let pool = pool();
        let (link, theirs) = link().await;
        let mut lease = lease(&pool, 20_000, link, ended());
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

    #[tokio::test(start_paused = true)]
    async fn a_kept_connection_that_never_gets_ready_is_dropped() {
        let pool = pool();
        let (mut link, _theirs) = link().await;
        let (body, _visitor) = body(0).await;
        // The app never answers this one, so the connection stays busy.
        let (outgoing, _upload) = Outgoing::new(body, Limits::STANDARD, Working::alone());
        let _in_flight = link.sender.send_request(Request::new(outgoing));
        settle().await;
        pool.kept.put(20_000, link);
        let start = Instant::now();

        assert!(pool.reuse(20_000).await.is_none());
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_a_closing_kept_connection_never_took_goes_to_the_next() {
        let pool = pool();
        let mut open = keep_one(&pool, 20_000).await;
        let (request, _visitor) = request(0).await;
        let working = Working::alone();
        // Closed, and sent to before its connection task can notice.
        drop(keep_one(&pool, 20_000).await);

        let (sent, ()) = tokio::join!(pool.send(Target::App(20_000), request, &working), async {
            read_head(&mut open).await;
            open.write_all(ANSWER).await.unwrap();
        });

        let (response, _lease) = sent.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_upload_does_not_count_toward_the_response_time() {
        let pool = Arc::new(Pool::new(Limits {
            upload: Duration::from_secs(200),
            ..Limits::STANDARD
        }));
        let mut app = keep_one(&pool, 20_000).await;
        let (request, mut visitor) = request(4).await;
        let working = Working::alone();

        let sending = send(Arc::clone(&pool), request, working.clone());
        read_head(&mut app).await;
        tokio::time::advance(Duration::from_secs(100)).await;
        assert!(!working.is_waiting());
        visitor.write_all(b"data").await.unwrap();
        let mut data = [0; 4];
        app.read_exact(&mut data).await.unwrap();
        settle().await;
        assert!(working.is_waiting());
        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(!sending.is_finished());
        app.write_all(ANSWER).await.unwrap();

        let (response, _lease) = eventually(sending).await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(&data, b"data");
        assert!(!working.is_waiting());
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_within_the_response_time_after_the_upload_is_a_timeout() {
        let pool = Arc::new(pool());
        let mut app = keep_one(&pool, 20_000).await;
        let (request, _visitor) = request(0).await;
        let working = Working::alone();
        let start = Instant::now();

        let sending = send(Arc::clone(&pool), request, working.clone());
        read_head(&mut app).await;

        let failure = eventually(sending).await.unwrap().unwrap_err();
        assert!(matches!(failure, Failure::Timeout("the response head")));
        assert_eq!(start.elapsed(), Duration::from_secs(60));
        assert!(!working.is_waiting());
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_the_visitor_breaks_off_is_the_visitors_failure() {
        let pool = Arc::new(pool());
        let mut app = keep_one(&pool, 20_000).await;
        let (request, mut visitor) = request(10).await;

        let sending = send(Arc::clone(&pool), request, Working::alone());
        read_head(&mut app).await;
        visitor.write_all(b"abc").await.unwrap();
        drop(visitor);

        let failure = eventually(sending).await.unwrap().unwrap_err();
        assert!(
            matches!(failure, Failure::Visitor(Cut::BrokenOff)),
            "{failure}"
        );
        assert_eq!(pool.idle(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_before_the_upload_ends_leaves_the_connection_out_of_the_pool() {
        let pool = Arc::new(pool());
        let mut app = keep_one(&pool, 20_000).await;
        let (request, _visitor) = request(4).await;
        let working = Working::alone();

        let sending = send(Arc::clone(&pool), request, working.clone());
        read_head(&mut app).await;
        app.write_all(ANSWER).await.unwrap();
        let (response, mut lease) = eventually(sending).await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // The answer came early: no response time was waited for.
        assert!(!working.is_waiting());

        lease.done();
        drop(lease);

        assert_eq!(pool.idle(), 0);
    }

    /// Sends a request with a body far larger than every buffer on the way
    /// to an app that reads its head alone. The visitor keeps sending.
    async fn unread(pool: &Arc<Pool>, working: Working) -> (Answering, DuplexStream) {
        let mut app = keep_one(pool, 20_000).await;
        let (request, mut visitor) = request(1024 * 1024).await;
        tokio::spawn(async move {
            let _ = visitor.write_all(&vec![b'a'; 1024 * 1024]).await;
            std::future::pending::<()>().await;
        });
        let sending = send(Arc::clone(pool), request, working);
        read_head(&mut app).await;
        settle().await;
        (sending, app)
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_leaves_the_body_unread_loses_the_connection() {
        let pool = Arc::new(pool());
        // After its answer, and when the visitor left without one.
        for answers in [true, false] {
            let (sending, mut app) = unread(&pool, Working::alone()).await;
            let lease = if answers {
                app.write_all(ANSWER).await.unwrap();
                Some(eventually(sending).await.unwrap().unwrap())
            } else {
                sending.abort();
                None
            };
            settle().await;
            let start = Instant::now();

            drop(lease);

            // What was sent is still there; then the stream is closed.
            tokio::time::sleep(Limits::STANDARD.stall).await;
            settle().await;
            let mut rest = Vec::new();
            eventually(app.read_to_end(&mut rest)).await.unwrap();
            assert_eq!(start.elapsed(), Limits::STANDARD.stall);
            assert!(rest.len() < 1024 * 1024, "{}", rest.len());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_reads_the_body_slowly_after_its_answer_gets_all_of_it() {
        let pool = Arc::new(pool());
        let (sending, mut app) = unread(&pool, Working::alone()).await;
        app.write_all(ANSWER).await.unwrap();
        drop(eventually(sending).await.unwrap().unwrap());

        let mut rest = vec![0; 1024 * 1024];
        let (others, last) = rest.split_last_chunk_mut::<{ 4 * 1024 }>().unwrap();
        for piece in others.chunks_mut(64 * 1024) {
            tokio::time::sleep(Limits::STANDARD.stall * 3 / 4).await;
            app.read_exact(piece).await.unwrap();
        }
        // All of it left the visitor by now: for what is still on its way,
        // the app may take its time.
        tokio::time::sleep(Limits::STANDARD.stall * 3).await;
        app.read_exact(last).await.unwrap();

        assert!(rest.iter().all(|&byte| byte == b'a'));
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_closes_a_new_connection_is_an_exchange_failure() {
        let pool = pool();
        let (mut link, theirs) = link().await;
        let (request, _visitor) = request(0).await;
        let (parts, body) = request.into_parts();
        let (body, upload) = Outgoing::new(body, Limits::STANDARD, Working::alone());
        drop(theirs);

        let failure = pool
            .exchange(
                &mut link.sender,
                Request::from_parts(parts, body),
                &upload,
                &Working::alone(),
                false,
            )
            .await;

        assert!(matches!(failure, Err(Unsent::Failed(Failure::Exchange(_)))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_for_the_upload_ends_when_the_upload_does() {
        let upload = Arc::new(Upload::default());
        let waiting = tokio::spawn({
            let upload = Arc::clone(&upload);
            async move { upload.finished().await }
        });
        settle().await;
        assert!(!waiting.is_finished());

        upload.end();

        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(upload.ended());
        // Once over, a new wait ends at once.
        tokio::time::timeout(Duration::ZERO, upload.finished())
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_carried_a_body_both_ways_is_kept() {
        let pool = Arc::new(pool());
        let mut app = keep_one(&pool, 20_000).await;
        let (request, mut visitor) = request(4).await;

        let sending = send(Arc::clone(&pool), request, Working::alone());
        read_head(&mut app).await;
        visitor.write_all(b"data").await.unwrap();
        let mut data = [0; 4];
        app.read_exact(&mut data).await.unwrap();
        app.write_all(ANSWER).await.unwrap();
        let (_response, mut lease) = eventually(sending).await.unwrap().unwrap();
        lease.done();
        drop(lease);

        assert_eq!(pool.idle(), 1);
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
        assert!(!pool.kept.take(20_001).unwrap().link.sender.is_closed());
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
        for (cut, text) in [
            (Cut::BrokenOff, "the request body broke off"),
            (Cut::TooLarge, "the request body is too large"),
            (Cut::TooSlow, "the request body came too slowly"),
        ] {
            assert_eq!(Failure::Visitor(cut).to_string(), text);
        }
    }
}
