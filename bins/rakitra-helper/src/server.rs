//! Accepts connections and answers one allowlisted request on each.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rakitra_ipc::helper::{HELPER_ANSWER_TIMEOUT, HelperRequest, helper_limits};
use rakitra_ipc::{Envelope, Rejection, receive, require_peer_uid, send, send_rejection};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::runner::Runner;
use crate::system::System;

/// How long the helper waits for open connections when it stops: as long as
/// `rakitrad` waits for an ordinary answer, so a request that changes the
/// system is not killed half-way. The helper's own unit must allow more
/// than this before it kills the helper (`TimeoutStopSec=`). A build can
/// run far longer: when the wait is over, its `systemd-run` is killed and
/// `rakitrad` sees the connection close, while the build's own unit runs
/// on until its `RuntimeMaxSec=` and is collected by systemd.
pub(crate) const DRAIN_TIMEOUT: Duration = HELPER_ANSWER_TIMEOUT;

/// How long to pause after a failed `accept`, so a persistent error (such as
/// running out of file descriptors) does not turn into a busy loop.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Who may connect, how many connections are served at once, and how long
/// stopping may wait for them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    /// The only uid accepted on the socket: `rakitrad`'s.
    pub(crate) allowed_uid: u32,
    /// Connections beyond this are closed at once, which bounds memory.
    pub(crate) max_connections: usize,
    /// How long open connections may still run once shutdown starts.
    pub(crate) drain_timeout: Duration,
}

/// Serves connections until `shutdown` completes, then waits briefly for
/// the connections still open.
///
/// The peer is checked before a connection takes one of the
/// `max_connections` slots, so other users cannot crowd `rakitrad` out.
pub(crate) async fn serve<R: Runner>(
    listener: &UnixListener,
    settings: Settings,
    system: Arc<System<R>>,
    shutdown: impl Future<Output = ()>,
) {
    let permits = Arc::new(Semaphore::new(settings.max_connections));
    let mut connections = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        // Handlers return nothing and the release build aborts on panic,
        // so a finished task carries nothing worth looking at.
        while connections.try_join_next().is_some() {}
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if let Err(error) = require_peer_uid(&stream, settings.allowed_uid) {
                        warn!(error = %Chain(&error), "refused a connection");
                        continue;
                    }
                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        warn!(max_connections = settings.max_connections, "too many connections, closing a new one");
                        continue;
                    };
                    let system = Arc::clone(&system);
                    connections.spawn(async move {
                        handle(stream, &system).await;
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
    while connections.try_join_next().is_some() {}
    info!(
        open = connections.len(),
        "stopping; waiting for open connections"
    );
    if tokio::time::timeout(settings.drain_timeout, async {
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

/// Handles one connection from a checked peer: read one request, answer it.
async fn handle<R: Runner>(mut stream: UnixStream, system: &System<R>) {
    let limits = helper_limits();
    match receive::<_, HelperRequest>(&mut stream, limits).await {
        Ok(request) => {
            let response = system.answer(request.body()).await;
            // A terminal is asked several times a second.
            if matches!(
                request.body(),
                HelperRequest::ReadTerminal { .. } | HelperRequest::WriteTerminal { .. }
            ) {
                debug!(request_id = %request.id(), "handled a terminal request");
            } else {
                info!(request_id = %request.id(), request = ?request.body(), "handled a request");
            }
            if let Err(error) =
                send(&mut stream, &Envelope::new(request.id(), response), limits).await
            {
                warn!(request_id = %request.id(), error = %Chain(&error), "sending the response failed");
            }
        }
        Err(error) => {
            warn!(error = %Chain(&error), "receiving a request failed");
            if let Some(reason) = Rejection::for_error(&error)
                && let Err(error) = send_rejection(&mut stream, reason, limits).await
            {
                warn!(error = %Chain(&error), "sending the refusal failed");
            }
        }
    }
}

/// An error with its sources, as "outer: inner: innermost".
struct Chain<'a>(&'a dyn Error);

impl fmt::Display for Chain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut source = self.0.source();
        while let Some(error) = source {
            write!(f, ": {error}")?;
            source = error.source();
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Path;

    use rakitra_core::RequestId;
    use rakitra_ipc::helper::HelperResponse;
    use rakitra_ipc::{IpcError, Limits, PROTOCOL_VERSION, write_frame};
    use tokio::io::AsyncWriteExt;
    use tokio::sync::oneshot;

    use super::*;
    use crate::runner::tests::no_forking;
    use crate::system::tests::Fixture;

    /// A running helper on a temporary socket.
    struct Running {
        _no_forking: std::sync::RwLockWriteGuard<'static, ()>,
        _dir: tempfile::TempDir,
        _places: tempfile::TempDir,
        path: std::path::PathBuf,
        stop: oneshot::Sender<()>,
        task: tokio::task::JoinHandle<()>,
    }

    fn own_uid() -> u32 {
        rakitra_testkit::own_uid().unwrap()
    }

    fn start(allowed_uid: u32, max_connections: usize) -> Running {
        start_with(Settings {
            allowed_uid,
            max_connections,
            drain_timeout: DRAIN_TIMEOUT,
        })
    }

    fn start_with(settings: Settings) -> Running {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("helper.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (stop, stopped) = oneshot::channel();
        let Fixture {
            dir: places,
            system,
        } = Fixture::new();
        let system = Arc::new(system);
        let task = tokio::spawn(async move {
            serve(&listener, settings, system, async {
                // A dropped sender also means stop.
                let _ = stopped.await;
            })
            .await;
        });
        Running {
            _no_forking: no_forking(),
            _dir: dir,
            _places: places,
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
                version: env!("CARGO_PKG_VERSION").to_owned(),
                protocol: 13
            }
        );
    }

    #[tokio::test]
    async fn other_users_are_disconnected_without_an_answer() {
        let log = rakitra_testkit::log::capture();
        let helper = start(own_uid().wrapping_add(1), 4);

        let result = ask(&helper.path, HelperRequest::Ping).await;

        assert!(
            matches!(&result, Err(IpcError::Closed | IpcError::Io(_))),
            "an unknown uid must get nothing back: {result:?}"
        );
        let text = log.text();
        assert!(
            text.contains(&format!(
                "WARN rakitra_helper::server: refused a connection \
                 error=ipc peer runs as uid {}, only uid {} is allowed",
                own_uid(),
                own_uid().wrapping_add(1)
            )),
            "{text}"
        );
    }

    #[tokio::test]
    async fn requests_outside_the_allowlist_are_refused() {
        let helper = start(own_uid(), 4);
        let id = RequestId::generate();

        let result = send_raw(
            &helper.path,
            format!(r#"{{"v":14,"id":"{id}","body":"reboot"}}"#).as_bytes(),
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

        let result = send_raw(
            &helper.path,
            format!(r#"{{"v":{},"id":"x","body":"ping"}}"#, PROTOCOL_VERSION + 1).as_bytes(),
        )
        .await;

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

    /// Sends only a length prefix, so the helper refuses before any payload
    /// is in flight and its answer is never lost to a reset connection.
    async fn send_prefix(path: &Path, len: u32) -> Result<Envelope<HelperResponse>, IpcError> {
        let mut stream = UnixStream::connect(path).await.unwrap();
        stream.write_all(&len.to_be_bytes()).await.unwrap();
        receive(&mut stream, helper_limits()).await
    }

    #[tokio::test]
    async fn frames_above_the_helper_limit_are_refused() {
        let helper = start(own_uid(), 4);

        for len in [64 * 1024 + 1, u32::MAX] {
            let result = send_prefix(&helper.path, len).await;

            assert!(
                matches!(
                    &result,
                    Err(IpcError::Rejected {
                        reason: Rejection::InvalidFrame
                    })
                ),
                "{len}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn empty_frames_are_refused() {
        let helper = start(own_uid(), 4);

        let result = send_prefix(&helper.path, 0).await;

        assert!(
            matches!(
                &result,
                Err(IpcError::Rejected {
                    reason: Rejection::InvalidFrame
                })
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn frames_at_the_helper_limit_are_read() {
        let helper = start(own_uid(), 4);
        let id = RequestId::generate();
        let message = format!(r#"{{"v":14,"id":"{id}","body":"ping"}}"#);
        let mut payload = message.into_bytes();
        payload.resize(64 * 1024, b' ');

        let answer = send_raw(&helper.path, &payload).await.unwrap();

        assert_eq!(answer, Envelope::new(id, HelperResponse::Pong));
    }

    #[tokio::test]
    async fn connections_beyond_the_limit_are_closed() {
        let log = rakitra_testkit::log::capture();
        let helper = start(own_uid(), 1);
        // Accepted first (the backlog is in order), it holds the only slot
        // until the frame timeout.
        let busy = UnixStream::connect(&helper.path).await.unwrap();

        let result = ask(&helper.path, HelperRequest::Ping).await;

        assert!(
            matches!(&result, Err(IpcError::Closed | IpcError::Io(_))),
            "{result:?}"
        );
        let text = log.text();
        assert!(
            text.contains("too many connections, closing a new one max_connections=1"),
            "{text}"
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

    /// Pings until a fresh connection is answered, which shows the helper
    /// still serves.
    async fn still_serves(path: &Path) {
        assert_eq!(
            ask(path, HelperRequest::Ping).await.unwrap().into_body(),
            HelperResponse::Pong
        );
    }

    #[tokio::test]
    async fn a_peer_that_hangs_up_at_once_gets_nothing_and_the_helper_goes_on() {
        let log = rakitra_testkit::log::capture();
        let helper = start(own_uid(), 4);

        drop(UnixStream::connect(&helper.path).await.unwrap());

        still_serves(&helper.path).await;
        let text = log.text();
        assert!(text.contains("receiving a request failed"), "{text}");
        // Nobody is left to read a refusal.
        assert!(!text.contains("sending the refusal failed"), "{text}");
    }

    #[tokio::test]
    async fn a_peer_gone_before_its_answer_does_not_stop_the_helper() {
        let log = rakitra_testkit::log::capture();
        let helper = start(own_uid(), 4);
        let mut stream = UnixStream::connect(&helper.path).await.unwrap();
        send(
            &mut stream,
            &Envelope::new(RequestId::generate(), HelperRequest::Ping),
            helper_limits(),
        )
        .await
        .unwrap();

        // Closed before the helper writes the answer: that write fails.
        drop(stream);

        still_serves(&helper.path).await;
        let text = log.text();
        assert!(text.contains("sending the response failed"), "{text}");
        assert!(text.contains("handled a request"), "{text}");
    }

    #[tokio::test]
    async fn a_peer_gone_before_its_refusal_does_not_stop_the_helper() {
        let log = rakitra_testkit::log::capture();
        let helper = start(own_uid(), 4);
        let mut stream = UnixStream::connect(&helper.path).await.unwrap();
        let id = RequestId::generate();
        write_frame(
            &mut stream,
            format!(r#"{{"v":14,"id":"{id}","body":"reboot"}}"#).as_bytes(),
            helper_limits(),
        )
        .await
        .unwrap();

        // Closed before the helper writes the refusal: that write fails.
        drop(stream);

        still_serves(&helper.path).await;
        let text = log.text();
        assert!(
            text.contains("receiving a request failed")
                && text.contains("sending the refusal failed"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_request_still_coming_at_shutdown_is_answered() {
        let helper = start(own_uid(), 4);
        let mut stream = UnixStream::connect(&helper.path).await.unwrap();
        // Connections are accepted in order, so once this one is answered
        // the first has a handler waiting for its request.
        still_serves(&helper.path).await;

        helper.stop.send(()).unwrap();
        // The single-threaded test runtime runs the woken helper first: it
        // stops accepting and starts to drain while the handler waits.
        tokio::task::yield_now().await;
        send(
            &mut stream,
            &Envelope::new(RequestId::generate(), HelperRequest::Ping),
            helper_limits(),
        )
        .await
        .unwrap();
        let answer = receive::<_, HelperResponse>(&mut stream, helper_limits()).await;

        assert_eq!(answer.unwrap().into_body(), HelperResponse::Pong);
        tokio::time::timeout(Duration::from_secs(5), helper.task)
            .await
            .unwrap()
            .unwrap();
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
    async fn shutdown_gives_up_on_a_connection_after_the_drain_timeout() {
        let log = rakitra_testkit::log::capture();
        let drain_timeout = Duration::from_secs(1);
        let helper = start_with(Settings {
            allowed_uid: own_uid(),
            max_connections: 4,
            drain_timeout,
        });
        // A silent peer keeps its handler waiting for the 5 s frame timeout.
        let mut silent = UnixStream::connect(&helper.path).await.unwrap();
        // Connections are accepted in order, so once this one is answered
        // the silent one has a running handler.
        assert!(ask(&helper.path, HelperRequest::Ping).await.is_ok());
        let started = tokio::time::Instant::now();

        helper.stop.send(()).unwrap();
        helper.task.await.unwrap();

        let waited = started.elapsed();
        assert!(
            waited >= drain_timeout && waited < rakitra_ipc::helper::HELPER_FRAME_TIMEOUT,
            "{waited:?}"
        );
        // The dropped handler closed the connection without an answer.
        assert!(matches!(
            receive::<_, HelperResponse>(&mut silent, helper_limits()).await,
            Err(IpcError::Closed)
        ));
        let text = log.text();
        assert!(
            text.contains("stopping; waiting for open connections open=1")
                && text.contains(
                    "connections still open after the drain timeout; dropping them open=1"
                ),
            "{text}"
        );
    }

    #[test]
    fn a_formatter_that_fails_stops_the_chain() {
        /// Refuses every write after `room` of them.
        struct Full {
            room: usize,
        }
        impl fmt::Write for Full {
            fn write_str(&mut self, _: &str) -> fmt::Result {
                self.room = self.room.checked_sub(1).ok_or(fmt::Error)?;
                Ok(())
            }
        }
        use std::fmt::Write as _;
        let error = IpcError::Io(std::io::Error::other("broken pipe"));

        // At the first part, then at a source.
        assert!(write!(Full { room: 0 }, "{}", Chain(&error)).is_err());
        assert!(write!(Full { room: 1 }, "{}", Chain(&error)).is_err());
        assert!(write!(Full { room: 9 }, "{}", Chain(&error)).is_ok());
    }

    #[test]
    fn errors_are_logged_with_their_sources() {
        let error = IpcError::Io(std::io::Error::other("broken pipe"));

        assert_eq!(
            Chain(&error).to_string(),
            "ipc socket i/o failed: broken pipe"
        );
        assert_eq!(
            Chain(&IpcError::Closed).to_string(),
            IpcError::Closed.to_string()
        );
    }
}
