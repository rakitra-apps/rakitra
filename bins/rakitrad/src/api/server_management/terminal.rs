//! `GET /v1/servers/{id}/containers/{engine}/{name}/terminal`: a terminal
//! inside a container, over a WebSocket (ADR 0050).
//!
//! `rakitra-helper` holds the terminal. This end carries what the client
//! types and what the container prints, one request of the helper at a time
//! for each direction, so that a worker is reached the same way as main.
//! Binary messages are what is typed and printed; a text message
//! `{"rows":24,"cols":80}` says the window changed.

use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::http::header::{COOKIE, HOST, ORIGIN};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use rakitra_api::ErrorCode;
use rakitra_core::RequestId;
use rakitra_db::Server;
use rakitra_ipc::helper::{HelperRequest, HelperResponse};
use rakitra_ipc::{MAX_TERMINAL_CHUNK, TerminalData, TerminalSize};
use serde::Deserialize;
use tokio::sync::mpsc;
use tracing::{debug, error};

use super::{App, ask_within, ceiling, container_path, engine_word, failure, server};
use crate::access::{Caller, Peer, ops};

/// How long one request of a running terminal may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a client may take to accept one message before it is given up.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the session of an open terminal is read again.
const SESSION_CHECK: Duration = Duration::from_secs(5);

/// The largest message taken from a client.
const MAX_MESSAGE: usize = 64 * 1024;

/// How many writes wait for the helper before the client is no longer read.
const QUEUED_WRITES: usize = 4;

/// The size when the query does not say.
const DEFAULT_SIZE: (u16, u16) = (24, 80);

/// The text message of a client: its window changed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resize {
    rows: u16,
    cols: u16,
}

/// Whether the request may come from where it says. A browser sends
/// `Origin` with every WebSocket, and its cookie goes along whoever's page
/// opened it, so a request with a cookie, or from the network, must name
/// this host there. A client with neither sends a token no page has.
fn same_origin(headers: &HeaderMap, on_panel: bool) -> bool {
    let Some(origin) = headers.get(ORIGIN) else {
        return !headers.contains_key(COOKIE)
            && (!on_panel || headers.contains_key(axum::http::header::AUTHORIZATION));
    };
    // The panel is served over HTTPS; a tunnel to `api.sock` is not, and
    // there the router has already refused any name that is not local.
    let origin = origin.to_str().ok().and_then(|origin| {
        let secure = origin.strip_prefix("https://");
        secure.or_else(|| origin.strip_prefix("http://").filter(|_| !on_panel))
    });
    let host = headers.get(HOST).and_then(|host| host.to_str().ok());
    origin.is_some() && origin == host
}

/// `rows=R&cols=C`, the default when there is no query.
fn window(query: Option<&str>) -> Option<TerminalSize> {
    let (rows, cols) = match query {
        None => DEFAULT_SIZE,
        Some(query) => {
            let (rows, cols) = query.split_once('&')?;
            (
                rows.strip_prefix("rows=")?.parse().ok()?,
                cols.strip_prefix("cols=")?.parse().ok()?,
            )
        }
    };
    TerminalSize::new(rows, cols).ok()
}

/// What a client's message asks of the terminal: the writes of typed bytes,
/// or of a new size. `None`: the client closes, or sent what the terminal
/// does not take.
fn writes(session: RequestId, message: &Message) -> Option<Vec<HelperRequest>> {
    let write = |data: &[u8], size| {
        Some(HelperRequest::WriteTerminal {
            session,
            data: TerminalData::new(data.to_vec()).ok()?,
            size,
        })
    };
    match message {
        Message::Binary(typed) => typed
            .chunks(MAX_TERMINAL_CHUNK)
            .map(|chunk| write(chunk, None))
            .collect(),
        Message::Text(text) => {
            let resize: Resize = serde_json::from_str(text.as_str()).ok()?;
            let size = TerminalSize::new(resize.rows, resize.cols).ok()?;
            Some(vec![write(&[], Some(size))?])
        }
        Message::Ping(_) | Message::Pong(_) => Some(Vec::new()),
        Message::Close(_) => None,
    }
}

/// An open terminal and who it was opened for.
struct Session {
    app: App,
    caller: Caller,
    server: Server,
    id: RequestId,
}

impl Session {
    async fn close(self) {
        close(&self.app, &self.server, self.id).await;
    }
}

async fn close(app: &App, server: &Server, id: RequestId) {
    let request = HelperRequest::CloseTerminal { session: id };
    if ask_within(app, server, request, CALL_TIMEOUT)
        .await
        .is_err()
    {
        debug!("a terminal was gone before it was closed");
    }
}

/// Sends `message`, or says the client is gone.
async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

/// Carries bytes both ways until either side ends, and returns why, in words
/// the client is told.
async fn carry(socket: &mut WebSocket, session: &mut Session) -> &'static str {
    let (app, server, id) = (session.app.clone(), session.server.clone(), session.id);
    let (input, mut queued) = mpsc::channel::<HelperRequest>(QUEUED_WRITES);
    let writer = {
        let (app, server) = (app.clone(), server.clone());
        // Ends at the first write that fails: the helper has ended the
        // session then, and the next read says why.
        tokio::spawn(async move {
            while let Some(request) = queued.recv().await {
                if ask_within(&app, &server, request, CALL_TIMEOUT)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })
    };
    let read = || {
        let request = HelperRequest::ReadTerminal { session: id };
        ask_within(&app, &server, request, CALL_TIMEOUT)
    };
    let mut reading = std::pin::pin!(read());
    let mut check = tokio::time::interval(SESSION_CHECK);
    let ended = loop {
        tokio::select! {
            answered = &mut reading => {
                let (data, closed) = match answered {
                    Ok(HelperResponse::TerminalOutput { data, closed }) => (data, closed),
                    Ok(_) => break "the terminal failed",
                    Err(ErrorCode::Conflict) => break "the server no longer allows this terminal",
                    Err(ErrorCode::NotFound) => break "the terminal ended",
                    Err(_) => break "the server cannot be reached",
                };
                if !data.as_bytes().is_empty()
                    && !send(socket, Message::Binary(data.as_bytes().to_vec().into())).await
                {
                    break "the client is gone";
                }
                if closed {
                    break "the terminal ended";
                }
                reading.set(read());
            }
            // The client is read only while there is room for what it asks.
            // Both halves are safe to drop when another arm wins.
            received = async {
                let slot = input.reserve().await.ok()?;
                Some((slot, socket.recv().await))
            } => {
                let Some((slot, received)) = received else {
                    break "the terminal ended";
                };
                let Some(Ok(message)) = received else {
                    break "the client is gone";
                };
                let Some(requests) = writes(id, &message) else {
                    break "closed by the client";
                };
                let mut requests = requests.into_iter();
                if let Some(first) = requests.next() {
                    slot.send(first);
                }
                // A message of several chunks waits its turn chunk by chunk.
                for request in requests {
                    if input.send(request).await.is_err() {
                        break;
                    }
                }
            }
            _ = check.tick() => {
                let now = session.app.now();
                if let Err(cause) = session.caller.refresh(&session.app.database, now).await {
                    debug!(%cause, "a terminal's session ended");
                    break "your session ended";
                }
            }
        }
    };
    writer.abort();
    ended
}

async fn run(mut socket: WebSocket, mut session: Session) {
    let reason = carry(&mut socket, &mut session).await;
    session.close().await;
    let close = Message::Close(Some(CloseFrame {
        code: close_code::NORMAL,
        reason: reason.into(),
    }));
    send(&mut socket, close).await;
}

/// `GET /v1/servers/{id}/containers/{engine}/{name}/terminal`.
pub(in crate::api) async fn terminal(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    if !same_origin(&headers, caller.on_panel_socket()) {
        return failure(ErrorCode::Forbidden);
    }
    let (upgrade, server, id) = {
        let permit = permit!(caller, app, ops::ManageResources);
        let server = match server(&app, &uri).await {
            Ok(server) => server,
            Err(code) => return failure(code),
        };
        let Some((engine, name)) = container_path(&uri) else {
            return failure(ErrorCode::NotFound);
        };
        let (Some(size), Ok(upgrade)) = (window(uri.query()), upgrade) else {
            return failure(ErrorCode::BadRequest);
        };
        let request = HelperRequest::OpenTerminal {
            engine,
            name: name.clone(),
            size,
            ceiling: ceiling(caller.on_panel_socket()),
        };
        let opened = match ask_within(&app, &server, request, CALL_TIMEOUT).await {
            Ok(HelperResponse::Terminal { session }) => Ok(session),
            Ok(_) => Err(ErrorCode::Internal),
            Err(code) => Err(code),
        };
        let outcome = match &opened {
            Ok(_) => "done",
            Err(ErrorCode::Conflict | ErrorCode::NotFound) => "refused",
            Err(_) => "failed",
        };
        let target = format!("{} {} {name} {outcome}", server.name, engine_word(engine));
        let recorded = app
            .database
            .record_host_change(permit.actor(), "server.container.terminal", &target)
            .await;
        let id = match opened {
            Ok(id) => id,
            Err(code) => return failure(code),
        };
        // Nobody works in a terminal that is not on record.
        if let Err(cause) = recorded {
            error!(error = %cause, "recording a terminal failed");
            close(&app, &server, id).await;
            return failure(ErrorCode::Unavailable);
        }
        (upgrade, server, id)
    };
    let session = Session {
        app,
        caller,
        server,
        id,
    };
    // The helper closes a terminal nobody reads, should the switch never
    // happen.
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run(socket, session))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::http::HeaderValue;
    use axum::http::header::{AUTHORIZATION, HeaderName};

    use super::*;

    fn headers(pairs: &[(HeaderName, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| (name.clone(), HeaderValue::from_static(value)))
            .collect()
    }

    #[test]
    fn a_cookie_or_the_network_needs_an_origin_of_this_host() {
        let same = [(ORIGIN, "https://panel.example"), (HOST, "panel.example")];
        let token = [(AUTHORIZATION, "Bearer x")];

        assert!(same_origin(&headers(&same), true));
        assert!(same_origin(&headers(&[]), false));
        assert!(same_origin(&headers(&token), true));
        assert!(!same_origin(&headers(&[]), true));
        assert!(!same_origin(&headers(&[(COOKIE, "a=b")]), false));
        for origin in [
            "http://panel.example",
            "https://evil.example",
            "https://panel.example.evil.example",
            "null",
        ] {
            let other = [(ORIGIN, origin), (HOST, "panel.example")];
            assert!(!same_origin(&headers(&other), true), "{origin}");
        }
        // The end of an SSH tunnel to `api.sock` is not HTTPS.
        let tunnel = [(ORIGIN, "http://localhost:8080"), (HOST, "localhost:8080")];
        assert!(same_origin(&headers(&tunnel), false));
        assert!(!same_origin(&headers(&tunnel), true));
        assert!(!same_origin(&headers(&[(ORIGIN, "https://a")]), false));
    }

    #[test]
    fn the_window_is_two_sides_in_range() {
        assert_eq!(window(None), TerminalSize::new(24, 80).ok());
        assert_eq!(
            window(Some("rows=1&cols=1000")),
            TerminalSize::new(1, 1000).ok()
        );
        for query in [
            "",
            "rows=24",
            "cols=80&rows=24",
            "rows=0&cols=80",
            "rows=24&cols=1001",
            "rows=24&cols=80&x=1",
            "rows=-1&cols=80",
        ] {
            assert_eq!(window(Some(query)), None, "{query}");
        }
    }

    #[test]
    fn typed_bytes_are_split_and_a_resize_carries_none() {
        let session = RequestId::generate();
        let typed = Message::Binary(vec![b'a'; MAX_TERMINAL_CHUNK + 1].into());
        let resize = Message::Text(r#"{"rows":30,"cols":100}"#.into());
        let count = |message: &Message| writes(session, message).map(|writes| writes.len());

        assert_eq!(count(&typed), Some(2));
        assert_eq!(count(&resize), Some(1));
        assert_eq!(count(&Message::Ping(Vec::new().into())), Some(0));
        assert_eq!(count(&Message::Close(None)), None);
        for refused in [
            r#"{"rows":0,"cols":1}"#,
            r#"{"rows":1,"cols":1,"x":1}"#,
            "ls",
        ] {
            assert_eq!(count(&Message::Text(refused.into())), None, "{refused}");
        }
    }
}
