//! Accepts connections and answers one allowlisted request on each.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rakitra_ipc::helper::{HelperRequest, HelperResponse, helper_limits};
use rakitra_ipc::{
    Envelope, PROTOCOL_VERSION, Rejection, receive, require_peer_uid, send, send_rejection,
};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{info, warn};

/// How long the helper waits for open connections when it stops.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to pause after a failed `accept`, so a persistent error (such as
/// running out of file descriptors) does not turn into a busy loop.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Who may connect and how many connections are served at once.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// The only uid accepted on the socket: `rakitrad`'s.
    pub allowed_uid: u32,
    /// Connections beyond this are closed at once, which bounds memory.
    pub max_connections: usize,
}

/// Serves connections until `shutdown` completes, then waits briefly for
/// the connections still open.
pub async fn serve(
    listener: &UnixListener,
    settings: Settings,
    shutdown: impl Future<Output = ()>,
) {
    let permits = Arc::new(Semaphore::new(settings.max_connections));
    let mut connections = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        while connections.try_join_next().is_some() {}
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        warn!(max_connections = settings.max_connections, "too many connections, closing a new one");
                        continue;
                    };
                    connections.spawn(async move {
                        handle(stream, settings.allowed_uid).await;
                        drop(permit);
                    });
                }
                Err(error) => {
                    warn!(%error, "accepting a connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    info!(
        open = connections.len(),
        "stopping; waiting for open connections"
    );
    if tokio::time::timeout(DRAIN_TIMEOUT, async {
        while connections.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        warn!(
            open = connections.len(),
            "connections still open after the drain timeout; dropping them"
        );
    }
}

/// Handles one connection: check the peer, read one request, answer it.
async fn handle(mut stream: UnixStream, allowed_uid: u32) {
    if let Err(error) = require_peer_uid(&stream, allowed_uid) {
        warn!(%error, "refused a connection");
        return;
    }
    let limits = helper_limits();
    match receive::<_, HelperRequest>(&mut stream, limits).await {
        Ok(request) => {
            let response = respond(request.body());
            info!(request_id = %request.id(), request = ?request.body(), "handled a request");
            if let Err(error) =
                send(&mut stream, &Envelope::new(request.id(), response), limits).await
            {
                warn!(request_id = %request.id(), %error, "sending the response failed");
            }
        }
        Err(error) => {
            warn!(%error, "receiving a request failed");
            if let Some(reason) = Rejection::for_error(&error)
                && let Err(error) = send_rejection(&mut stream, reason, limits).await
            {
                warn!(%error, "sending the refusal failed");
            }
        }
    }
}

/// The answer to an allowlisted request.
fn respond(request: &HelperRequest) -> HelperResponse {
    match request {
        HelperRequest::Ping => HelperResponse::Pong,
        HelperRequest::Version => HelperResponse::Version {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: PROTOCOL_VERSION,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use rakitra_core::RequestId;
    use rakitra_ipc::{IpcError, Limits, write_frame};
    use tokio::sync::oneshot;

    use super::*;

    /// A running helper on a temporary socket.
    struct Running {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        stop: oneshot::Sender<()>,
        task: tokio::task::JoinHandle<()>,
    }

    fn own_uid() -> u32 {
        std::fs::metadata("/proc/self").unwrap().uid()
    }

    fn start(allowed_uid: u32, max_connections: usize) -> Running {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("helper.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, stopped) = oneshot::channel();
        let settings = Settings {
            allowed_uid,
            max_connections,
        };
        let task = tokio::spawn(async move {
            serve(&listener, settings, async {
                // A dropped sender also means stop.
                let _ = stopped.await;
            })
            .await;
        });
        Running {
            _dir: dir,
            path,
            stop,
            task,
        }
    }

    async fn ask(
        path: &Path,
        request: HelperRequest,
    ) -> Result<Envelope<HelperResponse>, IpcError> {
        let mut stream = UnixStream::connect(path).await.unwrap();
        send(
            &mut stream,
            &Envelope::new(RequestId::generate(), request),
            helper_limits(),
        )
        .await?;
        receive(&mut stream, helper_limits()).await
    }

    async fn send_raw(path: &Path, payload: &[u8]) -> Result<Envelope<HelperResponse>, IpcError> {
        let mut stream = UnixStream::connect(path).await.unwrap();
        let roomy = Limits::new(rakitra_ipc::MAX_FRAME_LEN, Duration::from_secs(5)).unwrap();
        write_frame(&mut stream, payload, roomy).await?;
        receive(&mut stream, helper_limits()).await
    }

    #[test]
    fn ping_is_answered_with_pong() {
        assert_eq!(respond(&HelperRequest::Ping), HelperResponse::Pong);
    }

    #[test]
    fn version_reports_the_package_and_protocol_versions() {
        assert_eq!(
            respond(&HelperRequest::Version),
            HelperResponse::Version {
                version: "0.0.0".to_owned(),
                protocol: 1
            }
        );
    }

    #[tokio::test]
    async fn allowed_peer_gets_an_answer_with_its_request_id() {
        let helper = start(own_uid(), 4);
        let id = RequestId::generate();
        let mut stream = UnixStream::connect(&helper.path).await.unwrap();

        send(
            &mut stream,
            &Envelope::new(id, HelperRequest::Ping),
            helper_limits(),
        )
        .await
        .unwrap();
        let answer: Envelope<HelperResponse> = receive(&mut stream, helper_limits()).await.unwrap();

        assert_eq!(answer, Envelope::new(id, HelperResponse::Pong));
        assert!(matches!(
            receive::<_, HelperResponse>(&mut stream, helper_limits()).await,
            Err(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn version_request_is_answered() {
        let helper = start(own_uid(), 4);

        let answer = ask(&helper.path, HelperRequest::Version).await.unwrap();

        assert_eq!(
            answer.into_body(),
            HelperResponse::Version {
                version: "0.0.0".to_owned(),
                protocol: 1
            }
        );
    }

    #[tokio::test]
    async fn other_users_are_disconnected_without_an_answer() {
        let helper = start(own_uid().wrapping_add(1), 4);

        let result = ask(&helper.path, HelperRequest::Ping).await;

        assert!(
            matches!(&result, Err(IpcError::Closed | IpcError::Io(_))),
            "an unknown uid must get nothing back: {result:?}"
        );
    }

    #[tokio::test]
    async fn requests_outside_the_allowlist_are_refused() {
        let helper = start(own_uid(), 4);
        let id = RequestId::generate();

        let result = send_raw(
            &helper.path,
            format!(r#"{{"v":1,"id":"{id}","body":"reboot"}}"#).as_bytes(),
        )
        .await;

        assert!(
            matches!(
                result,
                Err(IpcError::Rejected {
                    reason: Rejection::InvalidMessage
                })
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn other_protocol_versions_are_refused_as_such() {
        let helper = start(own_uid(), 4);

        let result = send_raw(&helper.path, br#"{"v":2,"id":"x","body":"ping"}"#).await;

        assert!(
            matches!(
                result,
                Err(IpcError::Rejected {
                    reason: Rejection::VersionMismatch
                })
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn frames_above_the_helper_limit_are_refused() {
        let helper = start(own_uid(), 4);

        let result = send_raw(&helper.path, &vec![b' '; 64 * 1024 + 1]).await;

        assert!(
            matches!(
                &result,
                Err(IpcError::Rejected {
                    reason: Rejection::InvalidFrame
                } | IpcError::Io(_))
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn connections_beyond_the_limit_are_closed() {
        let helper = start(own_uid(), 1);
        let busy = UnixStream::connect(&helper.path).await.unwrap();
        // Make sure the first connection holds the only permit.
        tokio::time::sleep(Duration::from_millis(50)).await;

        let result = ask(&helper.path, HelperRequest::Ping).await;

        assert!(
            matches!(&result, Err(IpcError::Closed | IpcError::Io(_))),
            "{result:?}"
        );
        drop(busy);
    }

    #[tokio::test]
    async fn a_freed_connection_slot_is_reused() {
        let helper = start(own_uid(), 1);

        for _ in 0..3 {
            assert_eq!(
                ask(&helper.path, HelperRequest::Ping)
                    .await
                    .unwrap()
                    .into_body(),
                HelperResponse::Pong
            );
        }
    }

    #[tokio::test]
    async fn shutdown_stops_accepting_and_returns() {
        let helper = start(own_uid(), 4);
        assert!(ask(&helper.path, HelperRequest::Ping).await.is_ok());

        helper.stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), helper.task)
            .await
            .unwrap()
            .unwrap();

        assert!(UnixStream::connect(&helper.path).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_gives_up_on_a_connection_that_never_finishes() {
        let helper = start(own_uid(), 4);
        let _silent = UnixStream::connect(&helper.path).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        helper.stop.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(30), helper.task)
            .await
            .unwrap()
            .unwrap();
    }
}
