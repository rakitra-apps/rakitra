//! PUT, GET and DELETE of objects in S3 compatible storage, by path (ADR
//! 0063). One connection per request, HTTPS only, no redirects.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rakitra_db::BackupTarget;
use secrecy::SecretString;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use super::sigv4::{self, Canonical, Credentials};

/// The largest object one PUT takes.
pub(crate) const OBJECT_MAX: u64 = 5 << 30;

/// How long connecting, and each pause of an answer, may take.
const STEP_WAIT: Duration = Duration::from_secs(60);

/// The slowest upload waited for, in bytes a second.
const SLOWEST: u64 = 256 * 1024;

/// The bytes of a file read at once.
const CHUNK: usize = 64 * 1024;

/// Why a request to storage failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum S3Error {
    Connect,
    Timeout,
    Status(u16),
    File,
    TooLarge,
    Invalid,
}

impl std::fmt::Display for S3Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect => f.write_str("the storage could not be reached over HTTPS"),
            Self::Timeout => f.write_str("the storage did not answer in time"),
            Self::Status(status) => {
                write!(f, "the storage refused the request with status {status}")
            }
            Self::File => f.write_str("the backup file could not be read or written"),
            Self::TooLarge => f.write_str("the object is larger than 5 GiB"),
            Self::Invalid => f.write_str("the request could not be made"),
        }
    }
}

impl std::error::Error for S3Error {}

/// The configured storage.
pub(crate) struct S3 {
    target: BackupTarget,
    secret: SecretString,
    tls: Arc<rustls::ClientConfig>,
    /// No TLS: for tests of the requests.
    #[cfg(test)]
    plain: bool,
}

/// A body that is what comes out of a channel.
struct Chunks {
    from: mpsc::Receiver<std::io::Result<Bytes>>,
    left: u64,
}

impl Body for Chunks {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        self.from.poll_recv(context).map(|next| {
            next.map(|chunk| {
                chunk.map(|bytes| {
                    self.left = self
                        .left
                        .saturating_sub(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                    Frame::data(bytes)
                })
            })
        })
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// The body of `file`, read on a blocking thread as it is sent; no more than
/// `len` bytes.
fn read_body(file: File, len: u64) -> Chunks {
    let (to, from) = mpsc::channel(4);
    tokio::task::spawn_blocking(move || {
        let mut file = file.take(len);
        loop {
            let mut chunk = vec![0; CHUNK];
            let next = match file.read(&mut chunk) {
                Ok(0) => return,
                Ok(read) => {
                    chunk.truncate(read);
                    Ok(Bytes::from(chunk))
                }
                Err(error) => Err(error),
            };
            let failed = next.is_err();
            if to.blocking_send(next).is_err() || failed {
                return;
            }
        }
    });
    Chunks { from, left: len }
}

/// A body of no bytes.
fn no_body() -> Chunks {
    let (_, from) = mpsc::channel(1);
    Chunks { from, left: 0 }
}

/// What a connection is made of.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The next frame of data of `body`, within [`STEP_WAIT`].
async fn next_data(body: &mut Incoming) -> Result<Option<Bytes>, S3Error> {
    loop {
        let frame = std::future::poll_fn(|context| Pin::new(&mut *body).poll_frame(context));
        match tokio::time::timeout(STEP_WAIT, frame).await {
            Err(_) => return Err(S3Error::Timeout),
            Ok(None) => return Ok(None),
            Ok(Some(Err(_))) => return Err(S3Error::Connect),
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    return Ok(Some(data));
                }
            }
        }
    }
}

impl S3 {
    /// The storage at `target`, trusting the system's certificate roots.
    pub(crate) fn new(target: BackupTarget, secret: SecretString) -> Result<Self, S3Error> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            return Err(S3Error::Connect);
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| S3Error::Invalid)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            // A test's storage listens on the loopback without TLS.
            #[cfg(test)]
            plain: target.endpoint.host() == "127.0.0.1",
            target,
            secret,
            tls: Arc::new(config),
        })
    }

    /// Stores as `key` the `len` bytes of `file`, whose SHA-256 is
    /// `sha256` in hex.
    pub(crate) async fn put(
        &self,
        key: &str,
        file: File,
        len: u64,
        sha256: &str,
    ) -> Result<(), S3Error> {
        if len > OBJECT_MAX {
            return Err(S3Error::TooLarge);
        }
        let wait = STEP_WAIT.saturating_add(Duration::from_secs(len / SLOWEST));
        let sent = self.send("PUT", key, sha256, read_body(file, len));
        let (status, _) = tokio::time::timeout(wait, sent)
            .await
            .map_err(|_| S3Error::Timeout)??;
        match status {
            200 => Ok(()),
            other => Err(S3Error::Status(other)),
        }
    }

    /// Writes the object `key` to `to`, which must not exist.
    pub(crate) async fn get(&self, key: &str, to: &Path) -> Result<(), S3Error> {
        let empty = sigv4::sha256_hex(b"");
        let sent = self.send("GET", key, &empty, no_body());
        let (status, mut body) = tokio::time::timeout(STEP_WAIT, sent)
            .await
            .map_err(|_| S3Error::Timeout)??;
        if status != 200 {
            return Err(S3Error::Status(status));
        }
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(to)
            .map_err(|_| S3Error::File)?;
        let mut size = 0_u64;
        while let Some(data) = next_data(&mut body).await? {
            size = size.saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
            if size > OBJECT_MAX {
                return Err(S3Error::TooLarge);
            }
            // One frame, of at most hyper's read buffer, into the page cache.
            file.write_all(&data).map_err(|_| S3Error::File)?;
        }
        Ok(())
    }

    /// Removes the object `key`; one that is not there is removed.
    pub(crate) async fn delete(&self, key: &str) -> Result<(), S3Error> {
        let empty = sigv4::sha256_hex(b"");
        let sent = self.send("DELETE", key, &empty, no_body());
        let (status, _) = tokio::time::timeout(STEP_WAIT, sent)
            .await
            .map_err(|_| S3Error::Timeout)??;
        match status {
            200 | 204 | 404 => Ok(()),
            other => Err(S3Error::Status(other)),
        }
    }

    async fn send(
        &self,
        method: &str,
        key: &str,
        payload_hash: &str,
        body: Chunks,
    ) -> Result<(u16, Incoming), S3Error> {
        let endpoint = &self.target.endpoint;
        let host = endpoint.authority();
        let path = sigv4::encode_path(&format!("/{}/{key}", self.target.bucket));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| S3Error::Invalid)?;
        let date = sigv4::amz_date(now.as_secs());
        let credentials = Credentials {
            access_key: self.target.access_key.as_str(),
            secret: &self.secret,
            region: self.target.region.as_str(),
        };
        let signed = Canonical {
            method,
            path: &path,
            query: "",
            headers: &[
                ("host", &host),
                ("x-amz-content-sha256", payload_hash),
                ("x-amz-date", &date),
            ],
            payload_hash,
        };
        let authorization =
            sigv4::authorization(&credentials, &signed, &date).ok_or(S3Error::Invalid)?;
        let len = body.left;
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path.as_str())
            .header(hyper::header::HOST, host.as_str())
            .header(hyper::header::CONNECTION, "close")
            .header(hyper::header::USER_AGENT, "rakitra")
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", date.as_str())
            .header(hyper::header::AUTHORIZATION, authorization);
        if method == "PUT" {
            request = request.header(hyper::header::CONTENT_LENGTH, len);
        }
        let request = request.body(body).map_err(|_| S3Error::Invalid)?;
        let io = tokio::time::timeout(STEP_WAIT, self.connect())
            .await
            .map_err(|_| S3Error::Timeout)??;
        let (mut sender, connection) = http1::handshake(TokioIo::new(io))
            .await
            .map_err(|_| S3Error::Connect)?;
        // Ends when the sender and the answer's body are dropped.
        tokio::spawn(connection);
        let answer = sender
            .send_request(request)
            .await
            .map_err(|_| S3Error::Connect)?;
        Ok((answer.status().as_u16(), answer.into_body()))
    }

    async fn connect(&self) -> Result<Box<dyn Io>, S3Error> {
        let endpoint = &self.target.endpoint;
        let tcp = tokio::net::TcpStream::connect((endpoint.host(), endpoint.port()))
            .await
            .map_err(|_| S3Error::Connect)?;
        #[cfg(test)]
        if self.plain {
            return Ok(Box::new(tcp));
        }
        let name = rustls::pki_types::ServerName::try_from(endpoint.host().to_owned())
            .map_err(|_| S3Error::Invalid)?;
        let tls = tokio_rustls::TlsConnector::from(Arc::clone(&self.tls))
            .connect(name, tcp)
            .await
            .map_err(|_| S3Error::Connect)?;
        Ok(Box::new(tls))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
