//! Hands the connections of workers to rakitrad (ADR 0027).
//!
//! Port 443 is the proxy's. A worker's connection is told apart from a
//! visitor's by the ALPN of its `ClientHello`: `rakitra-agent/1`. The proxy
//! only looks at the hello (it is not consumed) and, for a worker, connects
//! the raw bytes to `agent.sock`. It never terminates that TLS, holds no
//! key for it and reads no message of it: rakitrad checks the certificate.

use std::path::Path;
use std::time::Duration;

use rustls::server::Acceptor;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{debug, warn};

/// The ALPN of the worker channel, the same as `rakitra-link`'s.
pub(crate) const ALPN: &[u8] = b"rakitra-agent/1";

/// How much of a hello is looked at. A hello larger than this is not a
/// worker's: workers offer one protocol and no extras.
const PEEK_LIMIT: usize = 4096;

/// How long to wait for a whole hello.
const PEEK_DEADLINE: Duration = Duration::from_secs(10);

/// How long to wait before looking again at a hello that is not whole yet.
const PEEK_PAUSE: Duration = Duration::from_millis(20);

/// How long rakitrad has to accept the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether the connection in `stream` opens with a `ClientHello` that offers
/// the worker ALPN. Nothing is read from the stream.
pub(crate) async fn is_worker(stream: &TcpStream) -> bool {
    let Some(deadline) = Instant::now().checked_add(PEEK_DEADLINE) else {
        return false;
    };
    let mut buffer = [0_u8; PEEK_LIMIT];
    let mut seen = 0;
    loop {
        let Ok(Ok(len)) = tokio::time::timeout_at(deadline, stream.peek(&mut buffer)).await else {
            return false;
        };
        match offers_worker_alpn(buffer.get(..len).unwrap_or_default()) {
            Some(answer) => return answer,
            // Not whole yet: only a longer peek can tell. A full buffer
            // that is still not a whole hello is not a worker's.
            None if len == PEEK_LIMIT => return false,
            None => {}
        }
        if len == seen {
            if Instant::now()
                .checked_add(PEEK_PAUSE)
                .is_none_or(|next| next >= deadline)
            {
                return false;
            }
            tokio::time::sleep(PEEK_PAUSE).await;
        }
        seen = len;
    }
}

/// `Some(true)` when `bytes` hold a whole hello that offers the worker
/// ALPN, `Some(false)` when they hold one that does not or something that
/// is not a hello, and `None` when more bytes are needed.
fn offers_worker_alpn(bytes: &[u8]) -> Option<bool> {
    let mut acceptor = Acceptor::default();
    let mut reader = bytes;
    if acceptor.read_tls(&mut reader).is_err() {
        return Some(false);
    }
    match acceptor.accept() {
        Ok(Some(accepted)) => Some(
            accepted
                .client_hello()
                .alpn()
                .is_some_and(|mut offered| offered.any(|protocol| protocol == ALPN)),
        ),
        Ok(None) => None,
        Err(_) => Some(false),
    }
}

/// Connects `stream` to rakitrad's agent socket at `socket` and copies
/// both ways until either ends or shutdown starts.
pub(crate) async fn bridge(
    mut stream: TcpStream,
    socket: Option<&Path>,
    mut stopping: watch::Receiver<bool>,
) {
    let Some(socket) = socket else {
        debug!("a worker connected but no agent socket is configured");
        return;
    };
    let mut onward = match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(socket)).await
    {
        Ok(Ok(onward)) => onward,
        Ok(Err(error)) => {
            warn!(%error, "connecting to rakitrad's agent socket failed");
            return;
        }
        Err(_) => {
            warn!("connecting to rakitrad's agent socket timed out");
            return;
        }
    };
    tokio::select! {
        copied = copy_bidirectional(&mut stream, &mut onward) => {
            if let Err(error) = copied {
                debug!(%error, "a worker connection ended with an error");
            }
        }
        _ = stopping.wait_for(|stop| *stop) => {}
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rustls::{ClientConfig, RootCertStore};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UnixListener};

    use super::*;

    /// The bytes of a `ClientHello` that offers `alpn`.
    fn hello(alpn: &[&[u8]]) -> Vec<u8> {
        let mut config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(RootCertStore::empty())
        .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
        let name = rustls::pki_types::ServerName::try_from("main.rakitra.internal").unwrap();
        let mut connection = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut out = Vec::new();
        connection.write_tls(&mut out).unwrap();
        out
    }

    #[test]
    fn a_hello_with_the_worker_alpn_is_a_worker() {
        assert_eq!(offers_worker_alpn(&hello(&[ALPN])), Some(true));
    }

    #[test]
    fn a_hello_among_other_protocols_is_a_worker_too() {
        assert_eq!(offers_worker_alpn(&hello(&[b"h2", ALPN])), Some(true));
    }

    #[test]
    fn a_visitors_hello_is_not() {
        assert_eq!(
            offers_worker_alpn(&hello(&[b"h2", b"http/1.1"])),
            Some(false)
        );
        assert_eq!(offers_worker_alpn(&hello(&[])), Some(false));
    }

    #[test]
    fn half_a_hello_needs_more_bytes() {
        let whole = hello(&[ALPN]);

        assert_eq!(offers_worker_alpn(&whole[..whole.len() / 2]), None);
        assert_eq!(offers_worker_alpn(&[]), None);
    }

    #[test]
    fn something_that_is_not_tls_is_not_a_worker() {
        assert_eq!(
            offers_worker_alpn(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"),
            Some(false)
        );
    }

    async fn connected(bytes: Vec<u8>) -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        client.write_all(&bytes).await.unwrap();
        (server, client)
    }

    #[tokio::test]
    async fn peeking_leaves_the_bytes_in_the_stream() {
        let bytes = hello(&[ALPN]);
        let (mut server, _client) = connected(bytes.clone()).await;

        assert!(is_worker(&server).await);

        let mut read = vec![0; bytes.len()];
        server.read_exact(&mut read).await.unwrap();
        assert_eq!(read, bytes);
    }

    #[tokio::test]
    async fn a_hello_that_arrives_in_pieces_is_waited_for() {
        let bytes = hello(&[ALPN]);
        let (server, mut client) = connected(bytes[..10].to_vec()).await;
        let rest = bytes[10..].to_vec();
        let late = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            client.write_all(&rest).await.unwrap();
            client
        });

        assert!(is_worker(&server).await);
        let _ = late.await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_buffer_of_half_a_hello_is_refused_at_once() {
        let mut bytes = vec![0x16, 0x03, 0x01, 0x7f, 0xff, 0x01];
        bytes.resize(PEEK_LIMIT + 100, 0);
        let (server, _client) = connected(bytes).await;
        let began = Instant::now();

        assert!(!is_worker(&server).await);
        assert!(began.elapsed() < PEEK_PAUSE);
    }

    #[tokio::test(start_paused = true)]
    async fn half_a_hello_that_never_finishes_is_waited_for_until_the_deadline() {
        let bytes = hello(&[ALPN]);
        let (server, _client) = connected(bytes[..10].to_vec()).await;
        let began = Instant::now();

        assert!(!is_worker(&server).await);
        assert!(began.elapsed() >= PEEK_DEADLINE.saturating_sub(PEEK_PAUSE));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_connection_is_not_a_worker_after_the_deadline() {
        let (server, _client) = connected(Vec::new()).await;

        assert!(!is_worker(&server).await);
    }

    #[tokio::test]
    async fn the_bridge_copies_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (server, mut client) = connected(Vec::new()).await;
        let (_halt, stopping) = watch::channel(false);
        let bridged = tokio::spawn(async move { bridge(server, Some(&path), stopping).await });
        let (mut inner, _) = listener.accept().await.unwrap();

        client.write_all(b"to rakitrad").await.unwrap();
        let mut got = [0; 11];
        inner.read_exact(&mut got).await.unwrap();
        inner.write_all(b"to worker").await.unwrap();
        let mut back = [0; 9];
        client.read_exact(&mut back).await.unwrap();

        assert_eq!((&got, &back), (b"to rakitrad", b"to worker"));
        // Each side ends the copy only once the other has closed too.
        drop(client);
        drop(inner);
        tokio::time::timeout(Duration::from_secs(10), bridged)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn without_a_socket_the_connection_is_closed() {
        let (server, mut client) = connected(Vec::new()).await;
        let (_halt, stopping) = watch::channel(false);

        bridge(server, None, stopping).await;

        let mut rest = Vec::new();
        assert_eq!(client.read_to_end(&mut rest).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_missing_socket_closes_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (server, mut client) = connected(Vec::new()).await;
        let (_halt, stopping) = watch::channel(false);

        bridge(server, Some(&dir.path().join("none.sock")), stopping).await;

        let mut rest = Vec::new();
        assert_eq!(client.read_to_end(&mut rest).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn shutdown_ends_a_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        let (server, _client) = connected(Vec::new()).await;
        let (halt, stopping) = watch::channel(false);
        let bridged = tokio::spawn(async move { bridge(server, Some(&path), stopping).await });

        halt.send(true).unwrap();

        bridged.await.unwrap();
    }
}
