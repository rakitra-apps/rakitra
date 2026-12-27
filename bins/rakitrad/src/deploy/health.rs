//! The health check of a new instance (ADR 0021): a TCP connection to its
//! port, or a `GET` when the release names a path.

use std::net::SocketAddr;
use std::time::Duration;

use hyper::Request;
use hyper::client::conn::http1;
use hyper::header::HOST;
use hyper_util::rt::TokioIo;
use rakitra_core::HealthPath;
use tokio::net::TcpStream;
use tokio::task::JoinSet;

/// How long one attempt may take.
const ATTEMPT: Duration = Duration::from_secs(5);

/// How long a connection to a published container port must stay open:
/// Podman's forwarder accepts it, then closes it at once when nothing
/// listens inside the container.
const STAYS_OPEN: Duration = Duration::from_millis(500);

/// One attempt at `address`. The failure, for the log, never repeats what
/// the app answered.
pub(crate) async fn check(address: SocketAddr, path: Option<&HealthPath>) -> Result<(), String> {
    within(ATTEMPT, attempt(address, path)).await
}

/// One attempt at the published port of a container that names no health
/// path: the connection must not be closed at once. A server that waits for
/// the client, or speaks first, passes.
pub(crate) async fn check_published(address: SocketAddr) -> Result<(), String> {
    within(ATTEMPT, async {
        let stream = TcpStream::connect(address)
            .await
            .map_err(|e| format!("connecting to {address}: {e}"))?;
        let closed = || Err(format!("nothing listens behind {address}"));
        match tokio::time::timeout(STAYS_OPEN, stream.peek(&mut [0])).await {
            Err(_) => Ok(()),
            Ok(Ok(0) | Err(_)) => closed(),
            Ok(Ok(_)) => Ok(()),
        }
    })
    .await
}

async fn within<F>(limit: Duration, attempt: F) -> Result<(), String>
where
    F: Future<Output = Result<(), String>>,
{
    tokio::time::timeout(limit, attempt)
        .await
        .unwrap_or_else(|_| Err("the health check got no answer in time".to_owned()))
}

async fn attempt(address: SocketAddr, path: Option<&HealthPath>) -> Result<(), String> {
    let stream = TcpStream::connect(address)
        .await
        .map_err(|e| format!("connecting to {address}: {e}"))?;
    let Some(path) = path else {
        return Ok(());
    };
    let failed = |e: hyper::Error| format!("asking {path} of {address}: {e}");
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(failed)?;
    // Dropped with this attempt, and the connection with it: the body is
    // not read.
    let mut io = JoinSet::new();
    io.spawn(connection);
    let request = Request::get(path.as_str())
        .header(HOST, address.to_string())
        .body(String::new())
        .map_err(|e| format!("asking {path} of {address}: {e}"))?;
    let status = sender.send_request(request).await.map_err(failed)?.status();
    if status.is_success() || status.is_redirection() {
        Ok(())
    } else {
        Err(format!("{path} answered {status}"))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
