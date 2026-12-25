//! The HTTPS calls that provider APIs need, behind a trait so that the
//! providers are tested against recorded exchanges (ADR 0042).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::{BoxFuture, DnsError};

/// The largest response body read, in bytes.
pub const BODY_MAX: usize = 1 << 20;

/// How long one call may take, from connecting to the last byte.
pub const CALL_WAIT: Duration = Duration::from_secs(20);

/// The methods provider APIs use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// GET.
    Get,
    /// POST.
    Post,
    /// PUT.
    Put,
    /// PATCH.
    Patch,
    /// DELETE.
    Delete,
}

impl Method {
    /// The method as it is written in a request line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

/// One request to `https://{host}{target}`.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    /// The method.
    pub method: Method,
    /// The host name, without scheme or port.
    pub host: String,
    /// The path and query, starting with `/`.
    pub target: String,
    /// The headers, apart from `Host`, `Content-Length` and `Connection`.
    /// Their values can be credentials, so `Debug` leaves them out.
    pub headers: Vec<(String, String)>,
    /// The body; empty for none.
    pub body: Vec<u8>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("host", &self.host)
            .field("target", &self.target)
            .field("headers", &self.headers.len())
            .field("body", &self.body.len())
            .finish()
    }
}

impl Request {
    /// A request without headers or body.
    #[must_use]
    pub fn new(method: Method, host: &str, target: &str) -> Self {
        Self {
            method,
            host: host.to_owned(),
            target: target.to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Sets a JSON body.
    #[must_use]
    pub fn json(mut self, body: &serde_json::Value) -> Self {
        self.headers
            .push(("Content-Type".to_owned(), "application/json".to_owned()));
        self.body = body.to_string().into_bytes();
        self
    }
}

/// What came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The body, at most [`BODY_MAX`] bytes.
    pub body: Vec<u8>,
}

impl Response {
    /// The body as JSON.
    #[must_use]
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Why a call produced no response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    /// The server could not be reached, the certificate was refused, or the
    /// connection broke.
    #[error("the server could not be reached")]
    Connect,
    /// No answer in time.
    #[error("the server did not answer in time")]
    Timeout,
    /// The body is larger than [`BODY_MAX`].
    #[error("the response is too large")]
    TooLarge,
    /// The request cannot be written (a header or target that is not valid).
    #[error("the request is not valid")]
    Invalid,
}

/// What a failed status means for a provider call. Every provider API
/// answers in these terms, give or take the odd code.
#[must_use]
pub(crate) const fn error_for(status: u16) -> DnsError {
    match status {
        401 | 403 => DnsError::Auth,
        404 => DnsError::ZoneNotFound,
        429 => DnsError::RateLimited,
        400 | 409 | 422 => DnsError::Rejected,
        _ => DnsError::Unavailable,
    }
}

/// [`error_for`] of a call that produced no response.
#[must_use]
pub(crate) const fn transport_error(_error: HttpError) -> DnsError {
    DnsError::Unavailable
}

/// Makes calls. Providers hold one as `Arc<dyn Http>`.
pub trait Http: Send + Sync {
    /// Sends `request` and reads the whole response.
    fn call(&self, request: Request) -> BoxFuture<'_, Result<Response, HttpError>>;
}

/// The real thing: HTTPS to port 443, certificates checked against the
/// system's trust roots, one connection per call.
#[derive(Clone)]
pub struct Https {
    config: Arc<rustls::ClientConfig>,
    /// A port other than 443, and no TLS: for tests of the framing.
    #[cfg(test)]
    plain: Option<u16>,
}

impl fmt::Debug for Https {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Https").finish_non_exhaustive()
    }
}

/// A store trusting those of `certs` that can be read, refused when that is
/// none of them.
fn root_store(
    certs: &[rustls::pki_types::CertificateDer<'static>],
) -> Result<rustls::RootCertStore, HttpError> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(certs.iter().cloned());
    if roots.is_empty() {
        return Err(HttpError::Connect);
    }
    Ok(roots)
}

impl Https {
    /// A client that trusts the system's roots.
    ///
    /// # Errors
    ///
    /// [`HttpError::Connect`] when the machine trusts no certificate
    /// authority or TLS cannot be set up.
    pub fn new() -> Result<Self, HttpError> {
        // Read once per process: the store is a few hundred certificates
        // read from disk, and a provider is built on every order. An empty
        // read is not kept, so a store being rewritten is read again.
        static NATIVE: std::sync::OnceLock<Vec<rustls::pki_types::CertificateDer<'static>>> =
            std::sync::OnceLock::new();
        let native = if let Some(certs) = NATIVE.get() {
            certs
        } else {
            let certs = rustls_native_certs::load_native_certs().certs;
            // A store that would trust nothing is not worth keeping.
            root_store(&certs)?;
            NATIVE.get_or_init(|| certs)
        };
        Self::with_roots(root_store(native)?)
    }

    /// A client that trusts exactly `roots`.
    ///
    /// # Errors
    ///
    /// [`HttpError::Connect`] when TLS cannot be set up.
    pub fn with_roots(roots: rustls::RootCertStore) -> Result<Self, HttpError> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| HttpError::Connect)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            config: Arc::new(config),
            #[cfg(test)]
            plain: None,
        })
    }

    #[cfg(test)]
    fn plain(port: u16) -> Result<Self, HttpError> {
        let mut this = Self::with_roots(rustls::RootCertStore::empty())?;
        this.plain = Some(port);
        Ok(this)
    }

    async fn exchange(&self, request: Request) -> Result<Response, HttpError> {
        use http_body_util::{BodyExt, Full, Limited};
        use hyper::client::conn::http1;
        use hyper_util::rt::TokioIo;

        let built = hyper::Request::builder()
            .method(request.method.as_str())
            .uri(request.target.as_str())
            .header(hyper::header::HOST, request.host.as_str())
            .header(hyper::header::CONNECTION, "close")
            .header(hyper::header::USER_AGENT, "rakitra")
            .header(hyper::header::ACCEPT, "application/json");
        let built = request
            .headers
            .iter()
            .fold(built, |built, (name, value)| built.header(name, value));
        let body = bytes::Bytes::from(request.body);
        let built = built
            .body(Full::new(body))
            .map_err(|_| HttpError::Invalid)?;
        if !request.target.starts_with('/') {
            return Err(HttpError::Invalid);
        }

        #[cfg(test)]
        let port = self.plain.unwrap_or(443);
        #[cfg(not(test))]
        let port = 443_u16;
        let tcp = tokio::net::TcpStream::connect((request.host.as_str(), port))
            .await
            .map_err(|_| HttpError::Connect)?;
        let io: Box<dyn Io> = {
            #[cfg(test)]
            match self.plain {
                Some(_) => Box::new(tcp),
                None => self.tls(&request.host, tcp).await?,
            }
            #[cfg(not(test))]
            self.tls(&request.host, tcp).await?
        };
        let (mut sender, connection) = http1::handshake(TokioIo::new(io))
            .await
            .map_err(|_| HttpError::Connect)?;
        let driver = tokio::spawn(connection);
        let answer = sender
            .send_request(built)
            .await
            .map_err(|_| HttpError::Connect);
        let outcome = match answer {
            Ok(answer) => {
                let status = answer.status().as_u16();
                match Limited::new(answer.into_body(), BODY_MAX).collect().await {
                    Ok(collected) => Ok(Response {
                        status,
                        body: collected.to_bytes().to_vec(),
                    }),
                    Err(error)
                        if error
                            .downcast_ref::<http_body_util::LengthLimitError>()
                            .is_some() =>
                    {
                        Err(HttpError::TooLarge)
                    }
                    Err(_) => Err(HttpError::Connect),
                }
            }
            Err(error) => Err(error),
        };
        driver.abort();
        outcome
    }

    async fn tls(&self, host: &str, tcp: tokio::net::TcpStream) -> Result<Box<dyn Io>, HttpError> {
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| HttpError::Invalid)?;
        let tls = tokio_rustls::TlsConnector::from(Arc::clone(&self.config))
            .connect(name, tcp)
            .await
            .map_err(|_| HttpError::Connect)?;
        Ok(Box::new(tls))
    }
}

/// What a connection is made of.
trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}

impl Http for Https {
    fn call(&self, request: Request) -> BoxFuture<'_, Result<Response, HttpError>> {
        Box::pin(async move {
            tokio::time::timeout(CALL_WAIT, self.exchange(request))
                .await
                .unwrap_or(Err(HttpError::Timeout))
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
