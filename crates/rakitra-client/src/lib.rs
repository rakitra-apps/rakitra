//! Typed client for rakitrad's HTTP API ([ADR 0016]).
//!
//! A [`Client`] speaks HTTP/1.1 over one connection: the local socket, or
//! any byte stream that reaches it, such as the pipes of `ssh host rakitra
//! bridge`. It knows nothing of terminals: the CLI and the TUI decide what
//! to show.
//!
//! - Every request has a deadline ([`ANSWER_TIMEOUT`]) and every answer a
//!   size cap ([`MAX_ANSWER`]), so a stuck or hostile peer cannot hold the
//!   client or fill its memory.
//! - Answers are parsed with the same `rakitra-api` types the server
//!   writes. An error answer becomes [`Error::Api`] with the server's code,
//!   or with `unknown` when its body is not an error body.
//! - The session token is a [`SessionToken`], whose `Debug` hides it.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::fmt;
use std::io;
use std::path::Path;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
pub use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use rakitra_api::{ErrorBody, ErrorCode, ErrorDetail};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;

/// Where rakitrad serves its API on the server.
pub const SOCKET_PATH: &str = "/run/rakitra/rakitrad/api.sock";

/// How long connecting to the socket may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one request may take, from sending it to the end of the answer.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest answer body the client reads: far above any page the API
/// serves (an audit page of 1000 events, a log page of 48 KiB).
pub const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// The `Host` header of every request. rakitrad does not route by host,
/// and HTTP/1.1 requires one.
const HOST: &str = "rakitra";

/// The prefix of a session token.
const TOKEN_PREFIX: &str = "rks1_";

/// The hex digits after [`TOKEN_PREFIX`].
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
    /// The path is not one this client can send: a bug in the caller.
    #[error("the request path is not valid")]
    InvalidPath,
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
        let valid = text
            .expose_secret()
            .strip_prefix(TOKEN_PREFIX)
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

/// One HTTP/1.1 connection to rakitrad.
#[derive(Debug)]
pub struct Client {
    sender: SendRequest<Full<Bytes>>,
    /// Drives the connection; aborted when the client is dropped.
    connection: JoinHandle<()>,
    token: Option<SessionToken>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

impl Client {
    /// Connects to the socket at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when the socket cannot be reached,
    /// [`Error::Timeout`] after [`CONNECT_TIMEOUT`], and
    /// [`Error::Connection`] when the HTTP handshake fails.
    pub async fn connect(path: &Path) -> Result<Self, Error> {
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(path))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(Error::Connect)?;
        Self::over(stream).await
    }

    /// Speaks HTTP/1.1 over `io`, a byte stream that reaches rakitrad.
    ///
    /// # Errors
    ///
    /// [`Error::Connection`] when the HTTP handshake fails.
    pub async fn over<T>(io: T) -> Result<Self, Error>
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (sender, connection) = http1::handshake(TokioIo::new(io))
            .await
            .map_err(Error::Connection)?;
        // A broken connection shows up in the next request's result, so
        // the driver's own error has nothing more to say.
        let connection = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self {
            sender,
            connection,
            token: None,
        })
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

    /// Sends one request, with `body` as JSON when there is one, and reads
    /// the whole answer within the deadline.
    async fn send(
        &mut self,
        method: Method,
        path: &str,
        body: Option<Bytes>,
    ) -> Result<Bytes, Error> {
        if !path.starts_with('/') {
            return Err(Error::InvalidPath);
        }
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ACCEPT, "application/json");
        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let mut request = builder
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|_| Error::InvalidPath)?;
        if let Some(token) = &self.token {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, token.header.clone());
        }
        tokio::time::timeout(ANSWER_TIMEOUT, self.exchange(request))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn exchange(&mut self, request: Request<Full<Bytes>>) -> Result<Bytes, Error> {
        let answer = self
            .sender
            .send_request(request)
            .await
            .map_err(Error::Connection)?;
        let status = answer.status();
        let body = Limited::new(answer.into_body(), MAX_ANSWER)
            .collect()
            .await
            .map_err(|error| match error.downcast::<hyper::Error>() {
                Ok(error) => Error::Connection(*error),
                Err(error) => {
                    debug_assert!(error.is::<LengthLimitError>(), "{error}");
                    Error::TooLarge
                }
            })?
            .to_bytes();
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
