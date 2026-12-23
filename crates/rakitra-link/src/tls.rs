//! The TLS of the channel, and opening it from the worker.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use rakitra_ipc::IpcError;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::message::{ALPN, Message, PROTOCOL_VERSION, Refusal, receive, send};

/// The name main's certificate is made for, and the only name a worker
/// accepts. A worker trusts the internal CA alone, so it needs no real
/// host name to tell main from anything else.
pub const SERVER_NAME: &str = "main.rakitra.internal";

/// Why the channel could not be opened or went on.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LinkError {
    /// A certificate or key does not parse, or do not belong together.
    #[error("the channel's certificate or key is not usable")]
    Credentials,
    /// The connection or the handshake failed.
    #[error("the channel could not be opened")]
    Connect(#[source] io::Error),
    /// The connection took too long to open.
    #[error("the channel was not opened within {0:?}")]
    TimedOut(Duration),
    /// The other side did not choose the channel's ALPN protocol: it is not
    /// main's agent endpoint.
    #[error("the other side does not speak the channel's protocol")]
    WrongProtocol,
    /// A frame failed.
    #[error("the channel failed")]
    Ipc(#[source] IpcError),
    /// A message that is not one of this version.
    #[error("the channel carried a message that is not understood")]
    Malformed,
    /// Main refused the worker.
    #[error("main refused the worker: {0:?}")]
    Refused(Refusal),
    /// Main answered the first message with something else than a welcome.
    #[error("main answered the hello with something unexpected")]
    Unexpected,
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn roots(ca_pem: &str) -> Result<RootCertStore, LinkError> {
    let mut roots = RootCertStore::empty();
    let mut any = false;
    for der in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        let der = der.map_err(|_| LinkError::Credentials)?;
        roots.add(der).map_err(|_| LinkError::Credentials)?;
        any = true;
    }
    if any {
        Ok(roots)
    } else {
        Err(LinkError::Credentials)
    }
}

fn chain(pem: &str) -> Result<Vec<CertificateDer<'static>>, LinkError> {
    let chain: Vec<_> = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|_| LinkError::Credentials)?;
    if chain.is_empty() {
        return Err(LinkError::Credentials);
    }
    Ok(chain)
}

fn key(pem: &str) -> Result<PrivateKeyDer<'static>, LinkError> {
    PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|_| LinkError::Credentials)
}

/// What main's side of the channel uses: TLS 1.3, `certificate_pem` and its
/// key to prove itself, and a client certificate required and checked
/// against the CA `ca_pem` alone.
///
/// # Errors
///
/// [`LinkError::Credentials`] for anything that does not parse or fit.
pub fn server_config(
    ca_pem: &str,
    certificate_pem: &str,
    key_pem: &str,
) -> Result<Arc<ServerConfig>, LinkError> {
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots(ca_pem)?), provider())
            .build()
            .map_err(|_| LinkError::Credentials)?;
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| LinkError::Credentials)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain(certificate_pem)?, key(key_pem)?)
        .map_err(|_| LinkError::Credentials)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(Arc::new(config))
}

/// What a worker uses: TLS 1.3, main trusted only if the CA `ca_pem` signed
/// its certificate, and the worker's own certificate and key to prove
/// itself.
///
/// # Errors
///
/// [`LinkError::Credentials`] for anything that does not parse or fit.
pub fn client_config(
    ca_pem: &str,
    certificate_pem: &str,
    key_pem: &str,
) -> Result<Arc<ClientConfig>, LinkError> {
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| LinkError::Credentials)?
        .with_root_certificates(roots(ca_pem)?)
        .with_client_auth_cert(chain(certificate_pem)?, key(key_pem)?)
        .map_err(|_| LinkError::Credentials)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(Arc::new(config))
}

/// Opens the channel to main at `address` (`host:port`) and greets it as
/// the software `agent`. The whole opening takes at most `timeout`.
///
/// # Errors
///
/// [`LinkError::TimedOut`], [`LinkError::Connect`] (including a certificate
/// main cannot show, or one it does not accept),
/// [`LinkError::WrongProtocol`], [`LinkError::Refused`] and the errors of
/// the messages.
pub async fn connect(
    address: &str,
    config: Arc<ClientConfig>,
    agent: &str,
    timeout: Duration,
) -> Result<TlsStream<TcpStream>, LinkError> {
    tokio::time::timeout(timeout, open(address, config, agent))
        .await
        .map_err(|_| LinkError::TimedOut(timeout))?
}

async fn open(
    address: &str,
    config: Arc<ClientConfig>,
    agent: &str,
) -> Result<TlsStream<TcpStream>, LinkError> {
    let tcp = TcpStream::connect(address)
        .await
        .map_err(LinkError::Connect)?;
    // Small messages should not wait for more.
    let _ = tcp.set_nodelay(true);
    let name = ServerName::try_from(SERVER_NAME).map_err(|_| LinkError::Credentials)?;
    let mut stream = TlsConnector::from(config)
        .connect(name, tcp)
        .await
        .map_err(LinkError::Connect)?;
    if stream.get_ref().1.alpn_protocol() != Some(ALPN) {
        return Err(LinkError::WrongProtocol);
    }
    send(
        &mut stream,
        &Message::Hello {
            version: PROTOCOL_VERSION,
            agent: agent.to_owned(),
        },
    )
    .await?;
    match receive(&mut stream).await? {
        Message::Welcome { .. } => Ok(stream),
        Message::Refused { reason } => Err(LinkError::Refused(reason)),
        _ => Err(LinkError::Unexpected),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_pki::{Ca, WorkerRequest};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::message::accept_hello;

    /// The handshake checks certificates against the real clock, so the
    /// ones made here start at the real time.
    fn now() -> i64 {
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap()
    }

    struct Pki {
        ca: Ca,
        server: (String, String),
    }

    fn pki() -> Pki {
        let (ca, _) = Ca::generate(now()).unwrap();
        let (cert, key) = ca.issue_endpoint(SERVER_NAME, now()).unwrap();
        Pki {
            ca,
            server: (cert, key.to_string()),
        }
    }

    fn worker(ca: &Ca, name: &str) -> (String, String) {
        let name = name.parse().unwrap();
        let request = WorkerRequest::generate(&name).unwrap();
        let issued = ca.sign_worker(&request.csr_pem, &name, now()).unwrap();
        (issued.certificate_pem, request.key_pem.to_string())
    }

    /// A main that welcomes whoever the handshake lets in, on a free port.
    async fn main_of(pki: &Pki) -> String {
        let config = server_config(pki.ca.certificate_pem(), &pki.server.0, &pki.server.1).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = TlsAcceptor::from(Arc::clone(&config));
                tokio::spawn(async move {
                    if let Ok(mut stream) = acceptor.accept(tcp).await {
                        let _ = accept_hello(&mut stream, 1).await;
                    }
                });
            }
        });
        address
    }

    #[tokio::test]
    async fn a_worker_with_a_certificate_of_the_ca_gets_in() {
        let pki = pki();
        let address = main_of(&pki).await;
        let (cert, key) = worker(&pki.ca, "edge-1");
        let config = client_config(pki.ca.certificate_pem(), &cert, &key).unwrap();

        let outcome = connect(&address, config, "0.1.0", Duration::from_secs(5)).await;

        assert!(outcome.is_ok(), "{outcome:?}");
    }

    #[tokio::test]
    async fn a_certificate_of_another_ca_is_turned_away() {
        let pki = pki();
        let address = main_of(&pki).await;
        let (other, _) = Ca::generate(now()).unwrap();
        let (cert, key) = worker(&other, "edge-1");
        let config = client_config(pki.ca.certificate_pem(), &cert, &key).unwrap();

        let outcome = connect(&address, config, "0.1.0", Duration::from_secs(5)).await;

        assert!(outcome.is_err());
    }

    #[tokio::test]
    async fn a_main_that_another_ca_vouches_for_is_not_trusted() {
        let pki = pki();
        let address = main_of(&pki).await;
        let (other, _) = Ca::generate(now()).unwrap();
        let (cert, key) = worker(&pki.ca, "edge-1");
        // The worker trusts `other`, not the CA that made main's certificate.
        let config = client_config(other.certificate_pem(), &cert, &key).unwrap();

        let outcome = connect(&address, config, "0.1.0", Duration::from_secs(5)).await;

        assert!(outcome.is_err());
    }

    #[tokio::test]
    async fn no_client_certificate_means_no_channel() {
        let pki = pki();
        let address = main_of(&pki).await;
        let mut roots = RootCertStore::empty();
        for der in CertificateDer::pem_slice_iter(pki.ca.certificate_pem().as_bytes()) {
            roots.add(der.unwrap()).unwrap();
        }
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![ALPN.to_vec()];

        let outcome = connect(&address, Arc::new(config), "0.1.0", Duration::from_secs(5)).await;

        // TLS 1.3 reports a missing client certificate when the first read
        // fails, so the failure is the hello's answer, not the handshake.
        assert!(outcome.is_err());
    }

    #[tokio::test]
    async fn nothing_listening_is_a_connect_error() {
        let pki = pki();
        let (cert, key) = worker(&pki.ca, "edge-1");
        let config = client_config(pki.ca.certificate_pem(), &cert, &key).unwrap();

        let outcome = connect("127.0.0.1:1", config, "0.1.0", Duration::from_secs(5)).await;

        assert!(matches!(outcome, Err(LinkError::Connect(_))));
    }

    #[test]
    fn credentials_that_do_not_parse_are_refused() {
        assert!(matches!(
            client_config("", "", ""),
            Err(LinkError::Credentials)
        ));
        let pki = pki();
        assert!(matches!(
            server_config(pki.ca.certificate_pem(), "junk", &pki.server.1),
            Err(LinkError::Credentials)
        ));
    }
}
