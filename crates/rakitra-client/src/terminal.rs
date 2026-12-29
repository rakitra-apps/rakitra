//! A terminal inside a container of a server: the request that switches to
//! a WebSocket, and what goes over it (ADR 0050).

use futures_util::{SinkExt as _, StreamExt as _};
use hyper::header::{self, HeaderValue};
use hyper::upgrade::Upgraded;
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};

use crate::{ANSWER_TIMEOUT, Bytes, Client, Error, Full, RequestBody, collect, error_detail, io};

/// The largest message taken from rakitrad, far above what it sends.
const MAX_MESSAGE: usize = 64 * 1024;

/// What a terminal says.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// What the container printed.
    Output(Bytes),
    /// The terminal is over, with the reason rakitrad gave, which may be
    /// empty. It is text from the server: clean it before showing it.
    Ended(String),
}

/// An open terminal.
#[derive(Debug)]
pub struct Terminal {
    socket: WebSocketStream<TokioIo<Upgraded>>,
}

fn broken(error: tungstenite::Error) -> Error {
    Error::Terminal(io::Error::other(error))
}

impl Client {
    /// Opens the terminal at `path`. No other request goes over its
    /// connection; over a byte stream, the client is of no further use.
    ///
    /// # Errors
    ///
    /// [`Error::Api`] when rakitrad refuses, [`Error::Terminal`] when its
    /// switch is not a WebSocket, and the transport errors of [`Error`].
    pub async fn terminal(&mut self, path: &str) -> Result<Terminal, Error> {
        let mut request =
            self.request(Method::GET, path, None, RequestBody::Whole(Full::default()))?;
        let key = generate_key();
        let headers = request.headers_mut();
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(
            header::SEC_WEBSOCKET_VERSION,
            HeaderValue::from_static("13"),
        );
        headers.insert(
            header::SEC_WEBSOCKET_KEY,
            HeaderValue::try_from(key.as_str()).map_err(|_| Error::InvalidPath)?,
        );
        tokio::time::timeout(ANSWER_TIMEOUT, async {
            let (mut sender, driver) = self.open().await?;
            let answer = sender
                .send_request(request)
                .await
                .map_err(Error::Connection)?;
            drop(sender);
            let status = answer.status();
            if status != StatusCode::SWITCHING_PROTOCOLS {
                let body = collect(answer.into_body()).await?;
                self.answered(driver);
                return Err(Error::Api {
                    status: status.as_u16(),
                    detail: error_detail(status, &body),
                });
            }
            let accepted = answer
                .headers()
                .get(header::SEC_WEBSOCKET_ACCEPT)
                .is_some_and(|accept| {
                    accept.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes()
                });
            if !accepted {
                return Err(Error::Terminal(io::Error::other(
                    "the answer does not accept the WebSocket",
                )));
            }
            let upgraded = hyper::upgrade::on(answer)
                .await
                .map_err(Error::Connection)?;
            // The connection has handed over its stream and ends.
            let _ = driver.finish().await;
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_MESSAGE))
                .max_frame_size(Some(MAX_MESSAGE));
            let socket = WebSocketStream::from_raw_socket(
                TokioIo::new(upgraded),
                Role::Client,
                Some(config),
            )
            .await;
            Ok(Terminal { socket })
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
}

impl Terminal {
    /// Sends what was typed.
    ///
    /// # Errors
    ///
    /// [`Error::Terminal`] when the connection is gone.
    pub async fn type_bytes(&mut self, typed: Vec<u8>) -> Result<(), Error> {
        self.socket
            .send(Message::Binary(typed.into()))
            .await
            .map_err(broken)
    }

    /// Says that the window now has `rows` lines of `cols` columns.
    ///
    /// # Errors
    ///
    /// [`Error::Terminal`] when the connection is gone.
    pub async fn resize(&mut self, rows: u16, cols: u16) -> Result<(), Error> {
        let text = format!("{{\"rows\":{rows},\"cols\":{cols}}}");
        self.socket
            .send(Message::Text(text.into()))
            .await
            .map_err(broken)
    }

    /// What comes next. Safe to drop before it answers.
    ///
    /// # Errors
    ///
    /// [`Error::Terminal`] when the connection broke.
    pub async fn next(&mut self) -> Result<TerminalEvent, Error> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Binary(bytes))) => return Ok(TerminalEvent::Output(bytes)),
                Some(Ok(Message::Close(frame))) => {
                    let reason = frame.map_or_else(String::new, |frame| frame.reason.to_string());
                    return Ok(TerminalEvent::Ended(reason));
                }
                // Pings are answered by the library.
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(broken(error)),
                None => return Ok(TerminalEvent::Ended(String::new())),
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
