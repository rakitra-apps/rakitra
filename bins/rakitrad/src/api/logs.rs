//! An app's log (step 3.7c, ADR 0015): read a page of it, or follow it as
//! an event stream. Each handler knows its caller and checks its permit
//! before it reads a path id, a query or a header.
//!
//! A stream reads the log through the helper every [`LogTiming::poll`],
//! sends the new entries as events, and keeps itself alive with a comment
//! when it has sent nothing for [`LogTiming::keep_alive`]. Before each
//! read it reads its session again, without recording a use: it ends with
//! the session, and an open stream does not keep an idle session alive.
//! It looks its app up again too, and ends with the app, so a stream never
//! goes on to the log of a new app that took a deleted one's name. It ends
//! after [`LogTiming::max_age`], or when its client has not taken what it
//! sent for a [`LogTiming::keep_alive`], and at most [`MAX_LOG_STREAMS`]
//! are open at once.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use hyper::body::{Bytes, Frame};
use rakitra_api::{
    EVENT_STREAM, ErrorCode, LogEntryInfo, Logs, MAX_LOG_STREAM_SECS, MAX_LOG_STREAMS,
};
use rakitra_core::{AppId, AppName, LogCursor, LogLines};
use rakitra_ipc::helper::{HelperFailure, LogEntry};
use rakitra_runtime::{AppLog, RuntimeError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::Instant;
use tracing::{debug, error, warn};

use super::{App, answer, failure};
use crate::access::{Authorized, Caller, Peer, Resource, ops};
use crate::server::Leases;
use crate::session::AuthError;
use crate::workloads::{self, WorkloadError};

/// How far each read of a stream pushes its connection's deadline back:
/// past the next read, with room for a slow helper.
const STREAM_LEASE: Duration = Duration::from_secs(30);

/// How many chunks a stream holds for a client that reads slowly. A
/// client that takes none of them for a keep-alive ends the stream.
const STREAM_BUFFER: usize = 4;

/// The comment that keeps a quiet stream alive.
const KEEP_ALIVE: &[u8] = b": keep-alive\n\n";

/// The pace of log streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LogTiming {
    /// How often a stream reads the log.
    pub(crate) poll: Duration,
    /// How long a stream may send nothing before it sends a comment.
    pub(crate) keep_alive: Duration,
    /// How long a stream stays open.
    pub(crate) max_age: Duration,
}

impl Default for LogTiming {
    /// ADR 0015's: a read a second, a comment every 15 seconds, an hour.
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            keep_alive: Duration::from_secs(15),
            max_age: Duration::from_secs(MAX_LOG_STREAM_SECS),
        }
    }
}

/// The log streams of a server: their pace and their slots.
#[derive(Debug)]
pub(crate) struct LogStreams {
    timing: LogTiming,
    slots: Arc<Semaphore>,
}

impl LogStreams {
    /// [`MAX_LOG_STREAMS`] slots, for streams at `timing`'s pace.
    pub(crate) fn new(timing: LogTiming) -> Self {
        Self {
            timing,
            slots: Arc::new(Semaphore::new(MAX_LOG_STREAMS)),
        }
    }

    /// How many more streams may open now.
    #[cfg(test)]
    pub(crate) fn free(&self) -> usize {
        self.slots.available_permits()
    }

    /// Waits until no stream is open.
    #[cfg(test)]
    pub(crate) async fn all_closed(&self) {
        let all = u32::try_from(MAX_LOG_STREAMS).unwrap_or(u32::MAX);
        drop(self.slots.acquire_many(all).await);
    }
}

/// What a request asks of the log: where to go on from and how much.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LogQuery {
    after: Option<LogCursor>,
    lines: LogLines,
}

/// What a query asks for: `after` (a cursor, percent escapes allowed) and,
/// when `with_lines`, `lines` (1 to 200, plain digits), each at most
/// once, and nothing else. `None` for anything else.
fn log_query(query: Option<&str>, with_lines: bool) -> Option<LogQuery> {
    let (mut after, mut lines) = (None, None);
    let pairs = query
        .filter(|query| !query.is_empty())
        .map(|query| query.split('&'));
    for pair in pairs.into_iter().flatten() {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "after" => &mut after,
            "lines" if with_lines => &mut lines,
            _ => return None,
        };
        if slot.is_some() || value.is_empty() {
            return None;
        }
        *slot = Some(value);
    }
    let after = match after {
        None => None,
        Some(text) => Some(unescape(text)?.parse().ok()?),
    };
    let lines = match lines {
        None => LogLines::DEFAULT,
        Some(text) => text.parse().ok()?,
    };
    Some(LogQuery { after, lines })
}

/// `text` with its percent escapes decoded, as a client's URL encoding
/// writes a cursor's `=` and `;`. `None` for a broken escape or a result
/// that is not UTF-8.
fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let (hex, rest) = (part.get(..2)?, part.get(2..)?);
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
        bytes.extend_from_slice(rest.as_bytes());
    }
    String::from_utf8(bytes).ok()
}

/// The cursor a reconnecting stream sends in `Last-Event-ID`: `Ok(None)`
/// without one, `Err(())` for more than one or one that is no cursor.
fn last_event_id(headers: &HeaderMap) -> Result<Option<LogCursor>, ()> {
    let mut sent = headers.get_all("last-event-id").iter();
    match (sent.next(), sent.next()) {
        (None, _) => Ok(None),
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(|text| text.parse().ok())
            .map(Some)
            .ok_or(()),
        (Some(_), Some(_)) => Err(()),
    }
}

/// Why the log could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFailure {
    /// There is no runtime to read it through.
    NoRuntime,
    /// The helper is reading two logs already.
    Busy,
    /// The helper turned down the cursor the read went on from.
    BadCursor,
    /// Reading it failed otherwise (logged).
    Failed,
}

impl LogFailure {
    /// The error code of an answer that could not read the log.
    const fn code(self) -> ErrorCode {
        match self {
            Self::BadCursor => ErrorCode::BadRequest,
            Self::NoRuntime | Self::Busy | Self::Failed => ErrorCode::Unavailable,
        }
    }
}

/// At most `max` entries of `name`'s log after `after`, or its last ones.
async fn read(
    app: &App,
    name: &AppName,
    after: Option<LogCursor>,
    max: LogLines,
) -> Result<AppLog, LogFailure> {
    let resumed = after.is_some();
    match app.deploys.logs(name, after, max).await {
        None => Err(LogFailure::NoRuntime),
        Some(Ok(log)) => Ok(log),
        Some(Err(RuntimeError::Refused(HelperFailure::InUse))) => Err(LogFailure::Busy),
        // journalctl fails on a cursor it cannot place, and only on that:
        // every other argument is rakitrad's own.
        Some(Err(RuntimeError::Refused(HelperFailure::CommandFailed))) if resumed => {
            // At debug only: any caller may send a cursor the journal does
            // not know.
            debug!(app = %name, "the helper could not read an app's log on from a cursor");
            Err(LogFailure::BadCursor)
        }
        Some(Err(error)) => {
            error!(%error, app = %name, "reading an app's log failed");
            Err(LogFailure::Failed)
        }
    }
}

/// The name of the app `id`, or the answer when there is none.
async fn app_name(
    app: &App,
    permit: Authorized<'_, ops::Read>,
    id: AppId,
) -> Result<AppName, Response> {
    match workloads::app(&app.database, permit, id).await {
        Ok(found) => Ok(found.name),
        Err(WorkloadError::NotFound) => Err(failure(ErrorCode::NotFound)),
        Err(error) => {
            error!(%error, "looking an app up for its log failed");
            Err(failure(ErrorCode::Internal))
        }
    }
}

/// An entry, as the API shows it.
fn entry_info(entry: &LogEntry) -> LogEntryInfo {
    LogEntryInfo {
        time_unix_us: entry.time,
        port: entry.port.get(),
        priority: entry.priority,
        message: entry.message.clone(),
    }
}

/// `GET /v1/apps/{id}/logs`.
pub(super) async fn logs(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let Some(query) = log_query(uri.query(), true) else {
        return failure(ErrorCode::BadRequest);
    };
    let name = match app_name(&app, permit, id).await {
        Ok(name) => name,
        Err(refused) => return refused,
    };
    match read(&app, &name, query.after, query.lines).await {
        Ok(log) => answer(
            StatusCode::OK,
            &Logs {
                entries: log.entries.iter().map(entry_info).collect(),
                cursor: log.cursor.map(|cursor| cursor.as_str().to_owned()),
            },
        ),
        Err(failed) => failure(failed.code()),
    }
}

/// `GET /v1/apps/{id}/logs/stream`.
pub(super) async fn stream(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let Some(query) = log_query(request.uri().query(), false) else {
        return failure(ErrorCode::BadRequest);
    };
    let after = match last_event_id(request.headers()) {
        Ok(Some(resumed)) => Some(resumed),
        Ok(None) => query.after,
        Err(()) => return failure(ErrorCode::BadRequest),
    };
    let name = match app_name(&app, permit, id).await {
        Ok(name) => name,
        Err(refused) => return refused,
    };
    let Ok(slot) = Arc::clone(&app.log_streams.slots).try_acquire_owned() else {
        return failure(ErrorCode::TooManyLogStreams);
    };
    let first = match read(&app, &name, after.clone(), LogLines::DEFAULT).await {
        Ok(first) => first,
        Err(failed) => return failure(failed.code()),
    };
    let (sender, receiver) = mpsc::channel(STREAM_BUFFER);
    let follower = Follower {
        timing: app.log_streams.timing,
        leases: request.extensions().get::<Leases>().cloned(),
        after: first.cursor.clone().or(after),
        id,
        app,
        caller,
        name,
        sender,
        _slot: slot,
    };
    tokio::spawn(follower.follow(events(&first.entries, first.cursor.as_ref())));
    (
        StatusCode::OK,
        [(CONTENT_TYPE, HeaderValue::from_static(EVENT_STREAM))],
        axum::body::Body::new(EventStream(receiver)),
    )
        .into_response()
}

/// `entries` as events `log`, the last one with `cursor` as its id;
/// `None` without entries.
fn events(entries: &[LogEntry], cursor: Option<&LogCursor>) -> Option<Bytes> {
    let (last, before) = entries.split_last()?;
    let mut text = String::new();
    for entry in before {
        event(&mut text, entry, None);
    }
    event(&mut text, last, cursor);
    Some(Bytes::from(text))
}

/// Writes `entry` into `text` as an event `log`, with `id` if any. Its
/// data is one line of JSON, which escapes every line break, and a cursor
/// holds none: an entry cannot add a field or an event of its own.
fn event(text: &mut String, entry: &LogEntry, id: Option<&LogCursor>) {
    // A struct of numbers and a string always serializes.
    let data = serde_json::to_string(&entry_info(entry)).unwrap_or_default();
    text.push_str("event: log\ndata: ");
    text.push_str(&data);
    text.push('\n');
    if let Some(id) = id {
        text.push_str("id: ");
        text.push_str(id.as_str());
        text.push('\n');
    }
    text.push('\n');
}

/// Reads a log request's `query` (with `lines` when `with_lines`) and
/// `Last-Event-ID` values, and writes the event of an entry with `message`
/// and the header's cursor as its id, for the fuzz target.
#[cfg(feature = "fuzzing")]
pub(crate) fn read_request(
    query: &str,
    with_lines: bool,
    headers: &HeaderMap,
    message: &str,
) -> crate::fuzzing::LogRequest {
    let query = log_query(Some(query), with_lines).map(|query| {
        (
            query.after.map(|after| after.to_string()),
            query.lines.get(),
        )
    });
    let cursor = last_event_id(headers).ok();
    let entry = LogEntry {
        time: 0,
        port: rakitra_core::AppPort::MIN,
        priority: None,
        message: message.to_owned(),
    };
    let mut text = String::new();
    event(&mut text, &entry, cursor.as_ref().and_then(Option::as_ref));
    crate::fuzzing::LogRequest {
        query,
        last_event_id: cursor.map(|cursor| cursor.map(|cursor| cursor.to_string())),
        event: text,
    }
}

/// The body of a stream: the chunks its follower sends, until the
/// follower is gone.
struct EventStream(mpsc::Receiver<Bytes>);

impl hyper::body::Body for EventStream {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0
            .poll_recv(cx)
            .map(|chunk| chunk.map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// What follows a stream's log after its first read.
struct Follower {
    app: App,
    /// The app whose log it follows, looked up again on each read.
    id: AppId,
    caller: Caller,
    name: AppName,
    timing: LogTiming,
    /// The connection's deadline, pushed back on each read.
    leases: Option<Leases>,
    /// Where the next read goes on from.
    after: Option<LogCursor>,
    sender: mpsc::Sender<Bytes>,
    /// Held until the stream ends.
    _slot: OwnedSemaphorePermit,
}

impl Follower {
    /// Sends `first`, then the log as it is written, until the client is
    /// gone or stopped reading, the stream is old, the session or the app
    /// ended, or a read failed.
    async fn follow(mut self, first: Option<Bytes>) {
        let started = Instant::now();
        let ends = started.checked_add(self.timing.max_age).unwrap_or(started);
        let mut sent = started;
        if let Some(first) = first
            && !self.deliver(first, ends).await
        {
            return;
        }
        loop {
            tokio::select! {
                () = self.sender.closed() => return,
                () = tokio::time::sleep_until(ends) => return,
                () = tokio::time::sleep(self.timing.poll) => {}
            }
            if !self.still_open().await {
                return;
            }
            if let Some(leases) = &self.leases {
                leases.extend(STREAM_LEASE);
            }
            match read(&self.app, &self.name, self.after.clone(), LogLines::MAX).await {
                Ok(log) => {
                    if let Some(chunk) = events(&log.entries, log.cursor.as_ref()) {
                        if !self.deliver(chunk, ends).await {
                            return;
                        }
                        sent = Instant::now();
                    }
                    if log.cursor.is_some() {
                        self.after = log.cursor;
                    }
                }
                // Another read is running; the next one catches up.
                Err(LogFailure::Busy) => {}
                Err(_) => return,
            }
            if sent.elapsed() >= self.timing.keep_alive {
                if !self.deliver(Bytes::from_static(KEEP_ALIVE), ends).await {
                    return;
                }
                sent = Instant::now();
            }
        }
    }

    /// Sends `chunk`: `false` when the client is gone, or has not taken
    /// what was sent before within a keep-alive or before `ends`.
    async fn deliver(&self, chunk: Bytes, ends: Instant) -> bool {
        let waited = Instant::now()
            .checked_add(self.timing.keep_alive)
            .map_or(ends, |at| at.min(ends));
        tokio::select! {
            // Room in the buffer wins over a deadline that passed already.
            biased;
            sent = self.sender.send(chunk) => sent.is_ok(),
            () = tokio::time::sleep_until(waited) => false,
        }
    }

    /// Whether the caller's session is still good and may still read, and
    /// the app is still there. Its id is never used again, and an app is
    /// never renamed, so the id alone tells.
    async fn still_open(&mut self) -> bool {
        let now = self.app.now();
        match self.caller.refresh(&self.app.database, now).await {
            Ok(()) => {}
            Err(AuthError::Database(cause)) => {
                warn!(error = %cause, "reading a log stream's session failed; ending it");
                return false;
            }
            Err(_) => return false,
        }
        let Ok(permit) = self
            .caller
            .authorize_on::<ops::Read>(&self.app.database, Resource::App(self.id), now)
            .await
        else {
            return false;
        };
        // A database that fails here failed the session read just before,
        // which logged it.
        workloads::app(&self.app.database, permit, self.id)
            .await
            .is_ok()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
