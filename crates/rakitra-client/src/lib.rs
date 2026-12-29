//! Typed client for rakitrad's HTTP API ([ADR 0016]).
//!
//! A [`Client`] speaks HTTP/1.1 to the local socket, or over any byte
//! stream that reaches it, such as the pipes of `ssh host rakitra bridge`.
//! It knows nothing of terminals: the CLI and the TUI decide what to show.
//!
//! - rakitrad answers one request per connection ([ADR 0004]), so every
//!   request has a connection of its own: a new one to the socket, or the
//!   next turn of the byte stream, which `rakitra bridge` joins to a new
//!   socket connection. A turn that did not end cleanly (a deadline, an
//!   answer not read to its end) may leave bytes in the stream, so the
//!   stream is not used again: later requests fail with
//!   [`Error::Unusable`].
//!
//! - Every request has a deadline ([`ANSWER_TIMEOUT`]) and every answer a
//!   size cap ([`MAX_ANSWER`]), so a stuck or hostile peer cannot hold the
//!   client or fill its memory.
//! - Answers are parsed with the same `rakitra-api` types the server
//!   writes. An error answer becomes [`Error::Api`] with the server's code,
//!   or with `unknown` when its body is not an error body.
//! - The session token is a [`SessionToken`], whose `Debug` hides it.
//! - An upload ([`Client::upload_raw`]) is written on a blocking thread
//!   and streamed through a bounded queue, so an archive of 512 MiB never
//!   sits in memory whole. A write that fails ends the body with an
//!   error, so rakitrad never takes a cut archive for a whole one.
//! - An event stream ([`Client::event_stream`]) has no deadline of its
//!   own, only one for silence ([`STREAM_IDLE`]), and is read through the
//!   bounded parser of [`sse`].
//!
//! [ADR 0004]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0004-local-api.md
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
pub use hyper::body::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use rakitra_api::{EVENT_STREAM, ErrorBody, ErrorCode, ErrorDetail, GZIP, MAX_UPLOAD_BYTES};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio::task::JoinHandle;

pub mod sse;
mod terminal;

pub use terminal::{Terminal, TerminalEvent};

/// Where rakitrad serves its API on the server.
pub const SOCKET_PATH: &str = "/run/rakitra/rakitrad/api.sock";

/// How long connecting to the socket may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one request may take, from sending it to the end of the answer.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an upload may take, from sending it to the end of the answer.
///
/// rakitrad gives an upload 15 minutes, then up to 30 seconds more to
/// record how it ended; this waits a little longer, so that its answer,
/// a queued deployment or a refusal, always arrives.
pub const UPLOAD_TIMEOUT: Duration = Duration::from_mins(16);

/// How long the next request over a byte stream waits for the connection
/// before it to end.
///
/// rakitrad closes its end right after the answer. Past this, that
/// connection is dropped and the stream is not used again, since the rest
/// of its request may still be in it (an upload refused before it was read
/// whole).
const FINISH_WAIT: Duration = Duration::from_secs(5);

/// How long an event stream may stay silent before the client takes the
/// connection as broken: rakitrad sends a comment every 15 seconds to keep
/// it alive (ADR 0016).
pub const STREAM_IDLE: Duration = Duration::from_secs(45);

/// The bytes an upload gathers before it queues them.
const CHUNK: usize = 64 * 1024;

/// How many chunks of an upload may wait to be sent.
const CHUNKS_QUEUED: usize = 4;

/// The largest answer body the client reads: far above any page the API
/// serves (an audit page of 1000 events, a log page of 48 KiB).
pub const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// The `Host` header of every request. rakitrad does not route by host,
/// and HTTP/1.1 requires one.
const HOST: &str = "rakitra";

/// The prefix of a session token.
const TOKEN_PREFIX: &str = "rks1_";

/// How an API token starts.
const API_TOKEN_PREFIX: &str = "rkt1_";

/// The hex digits after the prefix of a token.
const TOKEN_DIGITS: usize = 64;

/// Why a request got no answer the caller can use.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The socket could not be reached.
    #[error("cannot connect to rakitrad")]
    Connect(#[source] io::Error),
    /// Connecting or the request took longer than its deadline.
    #[error("rakitrad did not answer in time")]
    Timeout,
    /// The connection broke, or the peer does not speak HTTP/1.1.
    #[error("the connection to rakitrad failed")]
    Connection(#[source] hyper::Error),
    /// The answer body is larger than [`MAX_ANSWER`].
    #[error("the answer of rakitrad is larger than this client reads")]
    TooLarge,
    /// A successful answer that is not the JSON the request expects.
    #[error("the answer of rakitrad is not what this client expects")]
    Decode(#[source] serde_json::Error),
    /// The request body could not be written as JSON: a bug in the caller.
    #[error("the request body cannot be written as JSON")]
    Encode(#[source] serde_json::Error),
    /// What an upload sends could not be written in full.
    #[error("cannot send the upload")]
    Upload(#[source] io::Error),
    /// The path, or the event id to go on from, is not one this client can
    /// send: a bug in the caller.
    #[error("the request path is not valid")]
    InvalidPath,
    /// An earlier request over the same byte stream did not end cleanly,
    /// so what comes next on it may be the rest of that one.
    #[error("the connection to rakitrad was left in the middle of a request")]
    Unusable,
    /// The connection of a terminal broke, or is not a WebSocket.
    #[error("the terminal's connection failed")]
    Terminal(#[source] io::Error),
    /// An event stream that cannot be read on.
    #[error("the event stream of rakitrad cannot be read")]
    Stream(#[source] sse::StreamError),
    /// rakitrad answered with an error.
    #[error("{}", detail.message)]
    Api {
        /// The HTTP status.
        status: u16,
        /// The code and message from the answer, or `unknown` with a
        /// message naming the status when the body is not an error body.
        detail: ErrorDetail,
    },
}

/// A session token: `rks1_` and 64 lowercase hex digits. Its `Debug` hides
/// the digits.
#[derive(Clone)]
pub struct SessionToken {
    text: SecretString,
    /// `Bearer <token>`, marked sensitive so hyper never shows it.
    header: HeaderValue,
}

impl SessionToken {
    /// Checks `text` and keeps it as a token.
    ///
    /// # Errors
    ///
    /// [`InvalidToken`] when `text` is not `rks1_` and 64 lowercase hex
    /// digits.
    pub fn new(text: SecretString) -> Result<Self, InvalidToken> {
        Self::with_prefix(text, TOKEN_PREFIX)
    }

    fn with_prefix(text: SecretString, prefix: &str) -> Result<Self, InvalidToken> {
        let valid = text
            .expose_secret()
            .strip_prefix(prefix)
            .is_some_and(|digits| {
                digits.len() == TOKEN_DIGITS
                    && digits
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            });
        // Letters and digits always make a valid header value.
        let mut header = valid
            .then(|| HeaderValue::try_from(format!("Bearer {}", text.expose_secret())).ok())
            .flatten()
            .ok_or(InvalidToken)?;
        header.set_sensitive(true);
        Ok(Self { text, header })
    }

    /// Checks `text` as an API token (ADR 0059), which is sent the same
    /// way. A script brings one; it is never stored.
    ///
    /// # Errors
    ///
    /// [`InvalidToken`] when `text` is not `rkt1_` and 64 lowercase hex
    /// digits.
    pub fn api(text: SecretString) -> Result<Self, InvalidToken> {
        Self::with_prefix(text, API_TOKEN_PREFIX)
    }

    /// The token, to store it.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.text.expose_secret()
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken(..)")
    }
}

/// The text is not a session token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a session token is rks1_ and 64 lowercase hex digits")]
pub struct InvalidToken;

/// A client of rakitrad, with a connection of its own for every request.
#[derive(Debug)]
pub struct Client {
    peer: Peer,
    token: Option<SessionToken>,
    answer_timeout: Duration,
}

/// A byte stream a connection can go over.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The connection of one request, once it is open.
pub type Dial<'a> = Pin<Box<dyn Future<Output = io::Result<Box<dyn Io>>> + Send + 'a>>;

/// Opens the byte stream of each request, for a server that is not at a
/// Unix socket of this machine: a TLS connection to the panel's domain.
/// A connector does its own deadline for what it does after the dial; the
/// client bounds the whole of it by [`CONNECT_TIMEOUT`].
pub trait Connector: Send + Sync {
    /// The `Host` header of every request: the name the server is reached by.
    fn host(&self) -> String;

    /// A new connection to the server.
    fn connect(&self) -> Dial<'_>;
}

/// Where the connection of each request goes.
enum Peer {
    /// A new connection from the connector for every request.
    Dialed(Arc<dyn Connector>),
    /// The socket at `path`. `first` is the connection made by
    /// [`Client::connect`], for the first request.
    Socket {
        path: PathBuf,
        first: Option<UnixStream>,
    },
    /// One byte stream, lent to one request at a time.
    Stream {
        io: Arc<tokio::sync::Mutex<Box<dyn Io>>>,
        /// How the last turn left the stream.
        last: Turn,
    },
}

/// How the last turn over [`Peer::Stream`] left the stream.
#[derive(Debug)]
enum Turn {
    /// No request went over it yet.
    Fresh,
    /// Its answer was read whole; its connection may still be ending.
    Answered(Driver),
    /// It stopped before its answer was read whole.
    Broken,
}

impl fmt::Debug for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dialed(_) => f.write_str("Dialed"),
            Self::Socket { path, .. } => f.debug_tuple("Socket").field(path).finish(),
            Self::Stream { last, .. } => f.debug_tuple("Stream").field(last).finish(),
        }
    }
}

/// The byte stream of [`Peer::Stream`], lent to one connection. Its
/// shutdown leaves the stream open for the next request.
struct Lent(OwnedMutexGuard<Box<dyn Io>>);

impl AsyncRead for Lent {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut **self.get_mut().0).poll_read(context, buffer)
    }
}

impl AsyncWrite for Lent {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut **self.get_mut().0).poll_write(context, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut **self.get_mut().0).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(context)
    }
}

/// The task that drives one connection, and says whether it ended well;
/// aborted when dropped.
#[derive(Debug)]
struct Driver {
    task: JoinHandle<bool>,
}

impl Driver {
    /// Waits up to [`FINISH_WAIT`] for the connection to end, and says
    /// whether it ended well; past that it is aborted.
    async fn finish(mut self) -> bool {
        matches!(
            tokio::time::timeout(FINISH_WAIT, &mut self.task).await,
            Ok(Ok(true))
        )
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Client {
    /// Connects to the socket at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when the socket cannot be reached, and
    /// [`Error::Timeout`] after [`CONNECT_TIMEOUT`].
    pub async fn connect(path: &Path) -> Result<Self, Error> {
        let first = dial(path).await?;
        Ok(Self {
            peer: Peer::Socket {
                path: path.to_owned(),
                first: Some(first),
            },
            token: None,
            answer_timeout: ANSWER_TIMEOUT,
        })
    }

    /// A client that gets the connection of each request from `connector`.
    pub fn dialing(connector: impl Connector + 'static) -> Self {
        Self {
            peer: Peer::Dialed(Arc::new(connector)),
            token: None,
            answer_timeout: ANSWER_TIMEOUT,
        }
    }

    /// Speaks HTTP/1.1 over `io`, a byte stream that reaches rakitrad,
    /// one request after the other.
    pub fn over<T>(io: T) -> Self
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            peer: Peer::Stream {
                io: Arc::new(tokio::sync::Mutex::new(Box::new(io))),
                last: Turn::Fresh,
            },
            token: None,
            answer_timeout: ANSWER_TIMEOUT,
        }
    }

    /// A connection for one request, and the task that drives it.
    async fn open(&mut self) -> Result<(SendRequest<RequestBody>, Driver), Error> {
        let io: Box<dyn Io> = match &mut self.peer {
            Peer::Dialed(connector) => tokio::time::timeout(CONNECT_TIMEOUT, connector.connect())
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(Error::Connect)?,
            Peer::Socket { path, first } => {
                let stream = match first.take() {
                    Some(stream) => stream,
                    None => dial(path).await?,
                };
                Box::new(stream)
            }
            Peer::Stream { io, last } => {
                // Broken until this turn's answer is read whole.
                let clean = match std::mem::replace(last, Turn::Broken) {
                    Turn::Fresh => true,
                    // A connection that ended well, whose answer was read
                    // whole, wrote all of its request and left nothing of
                    // it in the stream.
                    Turn::Answered(driver) => driver.finish().await,
                    Turn::Broken => false,
                };
                if !clean {
                    return Err(Error::Unusable);
                }
                // Free once the connection of the last request is gone.
                Box::new(Lent(Arc::clone(io).lock_owned().await))
            }
        };
        let (sender, connection) = http1::handshake(TokioIo::new(io))
            .await
            .map_err(Error::Connection)?;
        // A broken connection shows up in the request's result, so the
        // driver's own error has nothing more to say.
        let task = tokio::spawn(async move { connection.with_upgrades().await.is_ok() });
        Ok((sender, Driver { task }))
    }

    /// How long the answer of a request without a stream or an upload is
    /// waited for, instead of [`ANSWER_TIMEOUT`]: for an operation that is
    /// known to take long, such as pulling or building an image.
    pub const fn set_answer_timeout(&mut self, timeout: Duration) {
        self.answer_timeout = timeout;
    }

    /// Sends `token` with every later request.
    pub fn set_token(&mut self, token: SessionToken) {
        self.token = Some(token);
    }

    /// `GET path`, with the answer parsed as `T`.
    ///
    /// # Errors
    ///
    /// [`Error::Api`] when rakitrad answers with an error, and the transport
    /// errors of [`Error`].
    pub async fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T, Error> {
        let body = self.send(Method::GET, path, None).await?;
        serde_json::from_slice(&body).map_err(Error::Decode)
    }

    /// `GET path`, with the answer kept as the bytes rakitrad sent, after
    /// checking that they are one JSON document. This is what `--json`
    /// prints: fields this client does not know survive, in their order.
    ///
    /// # Errors
    ///
    /// As [`Client::get`].
    pub async fn get_raw(&mut self, path: &str) -> Result<Bytes, Error> {
        let body = self.send(Method::GET, path, None).await?;
        json_document(body)
    }

    /// `POST path` with `body` as JSON, with the answer kept as in
    /// [`Client::get_raw`].
    ///
    /// # Errors
    ///
    /// [`Error::Encode`] when `body` cannot be written as JSON, and the
    /// errors of [`Client::get`].
    pub async fn post_raw<B: Serialize>(&mut self, path: &str, body: &B) -> Result<Bytes, Error> {
        let body = serde_json::to_vec(body).map_err(Error::Encode)?;
        let answer = self
            .send(Method::POST, path, Some(Bytes::from(body)))
            .await?;
        json_document(answer)
    }

    /// `POST path` without a body, with the answer kept as in
    /// [`Client::get_raw`]: an action that needs nothing more than its
    /// path, such as creating a webhook secret.
    ///
    /// # Errors
    ///
    /// As [`Client::get`].
    pub async fn post_empty_raw(&mut self, path: &str) -> Result<Bytes, Error> {
        let answer = self.send(Method::POST, path, None).await?;
        json_document(answer)
    }

    /// `POST path` with `body` as JSON, for an answer without a body that
    /// matters (`204`).
    ///
    /// # Errors
    ///
    /// As [`Client::post_raw`].
    pub async fn post_done<B: Serialize>(&mut self, path: &str, body: &B) -> Result<(), Error> {
        let body = serde_json::to_vec(body).map_err(Error::Encode)?;
        self.send(Method::POST, path, Some(Bytes::from(body)))
            .await
            .map(drop)
    }

    /// `POST path` without a body, for an answer without a body that
    /// matters (`204`).
    ///
    /// # Errors
    ///
    /// As [`Client::get`].
    pub async fn post_empty_done(&mut self, path: &str) -> Result<(), Error> {
        self.send(Method::POST, path, None).await.map(drop)
    }

    /// `PUT path` with `body` as JSON, with the answer kept as in
    /// [`Client::get_raw`].
    ///
    /// # Errors
    ///
    /// As [`Client::post_raw`].
    pub async fn put_raw<B: Serialize>(&mut self, path: &str, body: &B) -> Result<Bytes, Error> {
        let body = serde_json::to_vec(body).map_err(Error::Encode)?;
        let answer = self
            .send(Method::PUT, path, Some(Bytes::from(body)))
            .await?;
        json_document(answer)
    }

    /// `PUT path` with `body` as JSON, for an answer without a body that
    /// matters (`204`).
    ///
    /// # Errors
    ///
    /// As [`Client::post_raw`].
    pub async fn put<B: Serialize>(&mut self, path: &str, body: &B) -> Result<(), Error> {
        let body = serde_json::to_vec(body).map_err(Error::Encode)?;
        self.send(Method::PUT, path, Some(Bytes::from(body)))
            .await
            .map(drop)
    }

    /// `DELETE path`, for an answer without a body that matters.
    ///
    /// # Errors
    ///
    /// [`Error::Api`] when rakitrad answers with an error, and the transport
    /// errors of [`Error`].
    pub async fn delete(&mut self, path: &str) -> Result<(), Error> {
        self.send(Method::DELETE, path, None).await.map(drop)
    }

    /// `POST path` with an archive as [`GZIP`], with the answer kept as in
    /// [`Client::get_raw`]. `write` writes the archive on a blocking
    /// thread: `length` bytes, sent with that `Content-Length`, or when
    /// the length is not known, in chunks up to [`MAX_UPLOAD_BYTES`]. The
    /// answer may take [`UPLOAD_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// [`Error::Upload`] when `write` fails, or writes more or less than it
    /// said, or more than [`MAX_UPLOAD_BYTES`], and the errors of
    /// [`Client::get`].
    pub async fn upload_raw<W>(
        &mut self,
        path: &str,
        length: Option<u64>,
        write: W,
    ) -> Result<Bytes, Error>
    where
        W: FnOnce(&mut dyn io::Write) -> io::Result<()> + Send + 'static,
    {
        self.upload(path, length, MAX_UPLOAD_BYTES, write).await
    }

    /// [`Client::upload_raw`] with `cap` for an upload of unknown length.
    async fn upload<W>(
        &mut self,
        path: &str,
        length: Option<u64>,
        cap: u64,
        write: W,
    ) -> Result<Bytes, Error>
    where
        W: FnOnce(&mut dyn io::Write) -> io::Result<()> + Send + 'static,
    {
        let (sender, chunks) = mpsc::channel(CHUNKS_QUEUED);
        let request = self.request(
            Method::POST,
            path,
            Some(GZIP),
            RequestBody::Upload { chunks, length },
        )?;
        let failed = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&failed);
        // Not awaited: it ends once the archive is written, or once the
        // body it feeds is dropped.
        drop(tokio::task::spawn_blocking(move || {
            let mut out = Chunks {
                sender,
                buffer: Vec::with_capacity(CHUNK),
                written: 0,
                max: length.unwrap_or(cap),
            };
            let outcome = write(&mut out).and_then(|()| out.finish(length));
            out.end(outcome, &slot);
        }));
        let outcome = tokio::time::timeout(UPLOAD_TIMEOUT, self.exchange(request))
            .await
            .map_err(|_| Error::Timeout)?;
        match outcome {
            Ok(answer) => json_document(answer),
            // A failed write says more than the connection it broke.
            Err(error @ Error::Connection(_)) => Err(failed
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
                .map_or(error, Error::Upload)),
            Err(error) => Err(error),
        }
    }

    /// `GET path` as an event stream, going on after `last_event_id` when
    /// there is one. The answer's head, or an error answer whole, must come
    /// within [`ANSWER_TIMEOUT`]; after that the stream has no deadline,
    /// only [`STREAM_IDLE`] for silence. Over a byte stream, a request
    /// after it goes out only once rakitrad ends the stream: one dropped
    /// before its end leaves the byte stream [`Error::Unusable`].
    ///
    /// # Errors
    ///
    /// [`Error::Api`] when rakitrad answers with an error,
    /// [`Error::Stream`] when its answer is not an event stream,
    /// [`Error::InvalidPath`] when `path` or `last_event_id` cannot be
    /// sent, and the transport errors of [`Error`].
    pub async fn event_stream(
        &mut self,
        path: &str,
        last_event_id: Option<&str>,
    ) -> Result<EventStream<'_>, Error> {
        let mut request =
            self.request(Method::GET, path, None, RequestBody::Whole(Full::default()))?;
        let headers = request.headers_mut();
        headers.insert(header::ACCEPT, HeaderValue::from_static(EVENT_STREAM));
        if let Some(id) = last_event_id {
            let id = HeaderValue::try_from(id).map_err(|_| Error::InvalidPath)?;
            headers.insert("last-event-id", id);
        }
        let (body, driver) = tokio::time::timeout(ANSWER_TIMEOUT, async {
            let (mut sender, driver) = self.open().await?;
            let answer = sender
                .send_request(request)
                .await
                .map_err(Error::Connection)?;
            // No other request goes over this connection.
            drop(sender);
            let status = answer.status();
            if !status.is_success() {
                let body = collect(answer.into_body()).await?;
                self.answered(driver);
                return Err(Error::Api {
                    status: status.as_u16(),
                    detail: error_detail(status, &body),
                });
            }
            let kind = answer
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|kind| kind.to_str().ok())
                .and_then(|kind| kind.split(';').next())
                .map(str::trim);
            if !kind.is_some_and(|kind| kind.eq_ignore_ascii_case(EVENT_STREAM)) {
                return Err(Error::Stream(sse::StreamError::NotAStream));
            }
            Ok((answer.into_body(), driver))
        })
        .await
        .map_err(|_| Error::Timeout)??;
        Ok(EventStream {
            body,
            parser: sse::Parser::new(),
            events: VecDeque::new(),
            failed: None,
            ended: false,
            taken_id: None,
            client: self,
            driver: Some(driver),
        })
    }

    /// Records that the answer of the connection `driver` drives was read
    /// whole, so the next request over a byte stream may follow it.
    fn answered(&mut self, driver: Driver) {
        if let Peer::Stream { last, .. } = &mut self.peer {
            // Ends once rakitrad closes; the next request waits for it.
            *last = Turn::Answered(driver);
        }
    }

    /// Sends one request, with `body` as JSON when there is one, and reads
    /// the whole answer within the deadline.
    async fn send(
        &mut self,
        method: Method,
        path: &str,
        body: Option<Bytes>,
    ) -> Result<Bytes, Error> {
        let kind = body.is_some().then_some("application/json");
        let body = RequestBody::Whole(Full::new(body.unwrap_or_default()));
        let request = self.request(method, path, kind, body)?;
        tokio::time::timeout(self.answer_timeout, self.exchange(request))
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// A request with the headers every request carries, and `kind` as its
    /// `Content-Type` when there is one.
    fn request(
        &self,
        method: Method,
        path: &str,
        kind: Option<&'static str>,
        body: RequestBody,
    ) -> Result<Request<RequestBody>, Error> {
        if !path.starts_with('/') {
            return Err(Error::InvalidPath);
        }
        let host = match &self.peer {
            Peer::Dialed(connector) => connector.host(),
            Peer::Socket { .. } | Peer::Stream { .. } => HOST.to_owned(),
        };
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .header(header::ACCEPT, "application/json");
        if let Some(kind) = kind {
            builder = builder.header(header::CONTENT_TYPE, kind);
        }
        let mut request = builder.body(body).map_err(|_| Error::InvalidPath)?;
        if let Some(token) = &self.token {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, token.header.clone());
        }
        Ok(request)
    }

    async fn exchange(&mut self, request: Request<RequestBody>) -> Result<Bytes, Error> {
        let (mut sender, driver) = self.open().await?;
        let answer = sender
            .send_request(request)
            .await
            .map_err(Error::Connection)?;
        // No other request goes over this connection: it ends once the
        // answer is read.
        drop(sender);
        let status = answer.status();
        let body = collect(answer.into_body()).await?;
        self.answered(driver);
        if status.is_success() {
            Ok(body)
        } else {
            Err(Error::Api {
                status: status.as_u16(),
                detail: error_detail(status, &body),
            })
        }
    }
}

/// An answer body, up to [`MAX_ANSWER`] bytes.
async fn collect(body: Incoming) -> Result<Bytes, Error> {
    Ok(Limited::new(body, MAX_ANSWER)
        .collect()
        .await
        .map_err(|error| match error.downcast::<hyper::Error>() {
            Ok(error) => Error::Connection(*error),
            Err(error) => {
                debug_assert!(error.is::<LengthLimitError>(), "{error}");
                Error::TooLarge
            }
        })?
        .to_bytes())
}

/// The events of one stream, read as they come. It borrows its client,
/// whose connection carries it.
#[derive(Debug)]
pub struct EventStream<'a> {
    body: Incoming,
    parser: sse::Parser,
    /// Events read and not yet taken.
    events: VecDeque<Event>,
    /// What stopped the stream, given after the events read before it.
    failed: Option<sse::StreamError>,
    ended: bool,
    /// The `id` of the last event taken.
    taken_id: Option<String>,
    /// The client whose connection carries the stream.
    client: &'a mut Client,
    /// Drives the stream's connection until the stream ends.
    driver: Option<Driver>,
}

pub use sse::Event;

impl EventStream<'_> {
    /// The next event, or `None` once rakitrad ends the stream. An event
    /// the end cuts short is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Timeout`] after [`STREAM_IDLE`] without a byte,
    /// [`Error::Stream`] when the stream cannot be read on, and
    /// [`Error::Connection`] when the connection breaks.
    pub async fn next(&mut self) -> Result<Option<Event>, Error> {
        loop {
            if let Some(event) = self.events.pop_front() {
                self.taken_id.clone_from(&event.id);
                return Ok(Some(event));
            }
            if let Some(error) = self.failed.take() {
                self.ended = true;
                return Err(Error::Stream(error));
            }
            if self.ended {
                return Ok(None);
            }
            let frame = tokio::time::timeout(STREAM_IDLE, self.body.frame())
                .await
                .map_err(|_| Error::Timeout)?;
            let Some(frame) = frame else {
                self.ended = true;
                if let Some(driver) = self.driver.take() {
                    self.client.answered(driver);
                }
                continue;
            };
            let Ok(bytes) = frame.map_err(Error::Connection)?.into_data() else {
                continue;
            };
            let mut events = Vec::new();
            self.failed = self.parser.push(&bytes, &mut events).err();
            self.events.extend(events);
        }
    }

    /// The last `id` of the stream up to the last event taken, to go on
    /// from with [`Client::event_stream`]. Once every event read is taken,
    /// it is the last the stream gave, even one without an event.
    #[must_use]
    pub fn last_id(&self) -> Option<&str> {
        if self.events.is_empty() {
            self.parser.last_id()
        } else {
            self.taken_id.as_deref()
        }
    }
}

/// The body of a request: JSON held whole, or an upload streamed from the
/// thread that writes it.
#[derive(Debug)]
enum RequestBody {
    Whole(Full<Bytes>),
    Upload {
        chunks: mpsc::Receiver<io::Result<Bytes>>,
        length: Option<u64>,
    },
}

impl Body for RequestBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.get_mut() {
            Self::Whole(whole) => Pin::new(whole)
                .poll_frame(context)
                .map(|frame| frame.map(|frame| frame.map_err(|never| match never {}))),
            Self::Upload { chunks, .. } => chunks
                .poll_recv(context)
                .map(|chunk| chunk.map(|chunk| chunk.map(Frame::data))),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Whole(whole) => whole.is_end_stream(),
            Self::Upload { .. } => false,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Whole(whole) => whole.size_hint(),
            Self::Upload { length, .. } => {
                length.map_or_else(SizeHint::default, SizeHint::with_exact)
            }
        }
    }
}

/// Where an upload is written: it gathers [`CHUNK`] bytes at a time and
/// queues them for the connection, blocking while the queue is full.
struct Chunks {
    sender: mpsc::Sender<io::Result<Bytes>>,
    buffer: Vec<u8>,
    written: u64,
    /// The most bytes it takes.
    max: u64,
}

/// The error a write gets once the body it feeds is dropped.
#[derive(Debug, thiserror::Error)]
#[error("rakitrad stopped reading the upload")]
struct Dropped;

impl Chunks {
    /// Queues what is gathered.
    fn queue(&mut self) -> io::Result<()> {
        let chunk = std::mem::replace(&mut self.buffer, Vec::with_capacity(CHUNK));
        self.sender
            .blocking_send(Ok(Bytes::from(chunk)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, Dropped))
    }

    /// Ends the upload with `outcome`. A failure is kept in `failed` for
    /// the caller, and fails the body, so the connection fails on it
    /// instead of ending the body as if it were whole.
    fn end(self, outcome: io::Result<()>, failed: &Mutex<Option<io::Error>>) {
        let Err(error) = outcome else {
            return;
        };
        let kind = error.kind();
        // A write that failed because the body was dropped says nothing
        // the connection's own error does not.
        let dropped = error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Dropped>);
        if !dropped {
            *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
        }
        let _ = self
            .sender
            .blocking_send(Err(io::Error::new(kind, "the upload stopped")));
    }

    /// Queues the rest, after checking that `length` bytes were written
    /// when the length was given.
    fn finish(&mut self, length: Option<u64>) -> io::Result<()> {
        if let Some(length) = length
            && self.written < length
        {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("it ended after {} of its {length} bytes", self.written),
            ));
        }
        if self.buffer.is_empty() {
            Ok(())
        } else {
            self.queue()
        }
    }
}

impl io::Write for Chunks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = u64::try_from(bytes.len())
            .ok()
            .and_then(|count| self.written.checked_add(count))
            .filter(|&written| written <= self.max)
            .ok_or_else(|| io::Error::other(format!("it is larger than {} bytes", self.max)))?;
        self.written = written;
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= CHUNK {
            self.queue()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A new connection to the socket at `path`.
async fn dial(path: &Path) -> Result<UnixStream, Error> {
    tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(path))
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(Error::Connect)
}

/// `body`, after checking that it is one JSON document.
fn json_document(body: Bytes) -> Result<Bytes, Error> {
    serde_json::from_slice::<IgnoredAny>(&body).map_err(Error::Decode)?;
    Ok(body)
}

/// The detail of an error answer: its body, or `unknown` with the status
/// when the body is not an error body (hyper's own `400`, a proxy's page).
fn error_detail(status: StatusCode, body: &[u8]) -> ErrorDetail {
    serde_json::from_slice::<ErrorBody>(body).map_or_else(
        |_| ErrorDetail {
            code: ErrorCode::Unknown,
            message: format!("rakitrad answered with HTTP status {}", status.as_u16()),
        },
        |body| body.error,
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
