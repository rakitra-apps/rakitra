//! The control socket: rakitrad sends route tables and certificates and
//! asks for the status, one connection at a time (ADR 0017, ADR 0018).

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse, RouteTable, proxy_limits};
use rakitra_ipc::{Envelope, Rejection, receive, require_peer_uid, send, send_rejection};
use tokio::net::{UnixListener, UnixStream};
use tracing::{error, info, warn};

use crate::certs::{Certificates, Put};
use crate::state::StateDir;
use crate::table::Routes;

/// How long to pause after a failed `accept`, so a persistent error (such as
/// running out of file descriptors) does not turn into a busy loop.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// What the control socket needs: who may connect, the table in use and
/// where it is kept.
#[derive(Debug, Clone)]
pub(crate) struct Control {
    /// The only uid accepted on the socket: rakitrad's.
    pub(crate) allowed_uid: u32,
    pub(crate) routes: Arc<Routes>,
    pub(crate) state: StateDir,
    pub(crate) certificates: Arc<Certificates>,
    /// Set when a write failed: the file may then hold another table than
    /// the one in use (a rename that went through before the directory
    /// sync failed), so the next table is written even when its routes are
    /// the ones in use.
    disk_unsure: Arc<AtomicBool>,
}

impl Control {
    pub(crate) fn new(
        allowed_uid: u32,
        routes: Arc<Routes>,
        state: StateDir,
        certificates: Arc<Certificates>,
    ) -> Self {
        Self {
            allowed_uid,
            routes,
            state,
            certificates,
            disk_unsure: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Serves connections until `shutdown` completes.
///
/// There is one sender, rakitrad, so connections are served one after the
/// other: the next waits in the socket's backlog. Each is bounded by the
/// link's frame timeout, so a stuck peer holds the socket for seconds at
/// most. A connection being served is finished before `shutdown` is seen.
pub(crate) async fn serve(
    listener: &UnixListener,
    control: &Control,
    shutdown: impl Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if let Err(error) = require_peer_uid(&stream, control.allowed_uid) {
                        warn!(error = %Chain(&error), "refused a connection");
                        continue;
                    }
                    handle(stream, control).await;
                }
                Err(error) => {
                    warn!(%error, "accepting a connection failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
}

/// Handles one connection from rakitrad: read one request, answer it.
async fn handle(mut stream: UnixStream, control: &Control) {
    let limits = proxy_limits();
    match receive::<_, ProxyRequest>(&mut stream, limits).await {
        Ok(request) => {
            let id = request.id();
            let response = answer(request.into_body(), control).await;
            if let Err(error) = send(&mut stream, &Envelope::new(id, response), limits).await {
                warn!(request_id = %id, error = %Chain(&error), "sending the response failed");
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

async fn answer(request: ProxyRequest, control: &Control) -> ProxyResponse {
    match request {
        ProxyRequest::Status => {
            let current = control.routes.current();
            ProxyResponse::Status {
                revision: current.as_ref().map(|table| table.revision()),
                routes: current.map_or(0, |table| count(&table)),
            }
        }
        ProxyRequest::ApplyRoutes(table) => apply(table, control).await,
        ProxyRequest::Certificates(list) => {
            let certificates = Arc::clone(&control.certificates);
            on_disk(move || ProxyResponse::Certificates {
                missing: certificates.keep(&list),
            })
            .await
        }
        ProxyRequest::Challenges(list) => {
            let certificates = Arc::clone(&control.certificates);
            on_disk(move || match certificates.challenges().replace(&list) {
                Ok(()) => ProxyResponse::Stored,
                Err(failure) => {
                    warn!(
                        error = format!("{failure:#}"),
                        "refused the ACME challenges"
                    );
                    ProxyResponse::Refused
                }
            })
            .await
        }
        ProxyRequest::PutCertificate(put) => {
            let certificates = Arc::clone(&control.certificates);
            on_disk(move || match certificates.put(&put) {
                Put::Stored => ProxyResponse::Stored,
                Put::Refused => ProxyResponse::Refused,
                Put::Failed => ProxyResponse::Failed,
            })
            .await
        }
    }
}

/// Runs `work`, which reads and writes files, off the runtime, so it holds
/// up no request.
async fn on_disk(work: impl FnOnce() -> ProxyResponse + Send + 'static) -> ProxyResponse {
    // Fails only when `work` panics, and the release build aborts then.
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or(ProxyResponse::Failed)
}

/// Keeps `table` on disk, then puts it in use; a table with the same
/// routes as the one in use changes nothing, unless the last write failed:
/// then it is written again, so the file holds the table in use.
async fn apply(table: RouteTable, control: &Control) -> ProxyResponse {
    let revision = table.revision();
    let same = control
        .routes
        .current()
        .is_some_and(|current| current.same_routes(&table));
    if same && !control.disk_unsure.load(Ordering::Acquire) {
        info!(revision, "route table unchanged");
        return ProxyResponse::Applied {
            revision,
            changed: false,
        };
    }
    let table = Arc::new(table);
    let to_write = Arc::clone(&table);
    let state = control.state.clone();
    // Writing and syncing block; off the runtime, they hold up no request.
    let written = tokio::task::spawn_blocking(move || state.save(&to_write))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|saved| saved);
    control
        .disk_unsure
        .store(written.is_err(), Ordering::Release);
    match written {
        Ok(()) if same => {
            // The same routes, so nothing a request sees changes; the
            // revision follows the file.
            control.routes.replace(table);
            info!(revision, "route table unchanged and written again");
            ProxyResponse::Applied {
                revision,
                changed: false,
            }
        }
        Ok(()) => {
            let routes = count(&table);
            control.routes.replace(table);
            info!(revision, routes, "route table applied");
            ProxyResponse::Applied {
                revision,
                changed: true,
            }
        }
        Err(failure) => {
            error!(
                revision,
                error = format!("{failure:#}"),
                "keeping the route table failed; the table in use stays"
            );
            ProxyResponse::Failed
        }
    }
}

/// How many routes `table` has; at most 10,000, so always a `u32`.
fn count(table: &RouteTable) -> u32 {
    u32::try_from(table.routes().len()).unwrap_or(u32::MAX)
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
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use rakitra_core::RequestId;
    use rakitra_ipc::proxy::PutCertificate;
    use rakitra_ipc::{IpcError, Limits, write_frame};
    use tokio::sync::oneshot;

    use super::*;
    use crate::certs::CERTIFICATES_DIR;
    use crate::certs::tests::{certificate, list};
    use crate::socket::tests::{fixture, own};
    use crate::state::tests::table;

    /// A control socket served on a temporary path.
    struct Running {
        _dir: tempfile::TempDir,
        path: PathBuf,
        control: Control,
        _stop: oneshot::Sender<()>,
    }

    fn start(allowed_uid: u32, on_disk: Option<RouteTable>) -> Running {
        rakitra_testkit::log::init();
        let (dir, state_dir) = fixture();
        let state = StateDir::prepare(&state_dir, own()).unwrap();
        let path = dir.path().join("proxy.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let certificates = Arc::new(Certificates::open(&state).unwrap());
        let control = Control::new(
            allowed_uid,
            Arc::new(Routes::new(on_disk)),
            state,
            certificates,
        );
        let (stop, stopped) = oneshot::channel();
        let serving = control.clone();
        tokio::spawn(async move {
            serve(&listener, &serving, async {
                // A dropped sender also means stop.
                let _ = stopped.await;
            })
            .await;
        });
        Running {
            _dir: dir,
            path,
            control,
            _stop: stop,
        }
    }

    async fn ask(path: &Path, request: ProxyRequest) -> Result<ProxyResponse, IpcError> {
        let mut stream = UnixStream::connect(path).await.unwrap();
        send(
            &mut stream,
            &Envelope::new(RequestId::generate(), request),
            proxy_limits(),
        )
        .await?;
        receive(&mut stream, proxy_limits())
            .await
            .map(Envelope::into_body)
    }

    async fn status(path: &Path) -> ProxyResponse {
        ask(path, ProxyRequest::Status).await.unwrap()
    }

    #[tokio::test]
    async fn without_a_table_the_status_says_so() {
        let proxy = start(own(), None);

        assert_eq!(
            status(&proxy.path).await,
            ProxyResponse::Status {
                revision: None,
                routes: 0
            }
        );
    }

    #[tokio::test]
    async fn a_new_table_is_kept_on_disk_and_put_in_use() {
        let proxy = start(own(), None);
        let new = table(3, &["example.com", "*.example.com"]);

        let answer = ask(&proxy.path, ProxyRequest::ApplyRoutes(new.clone())).await;

        assert_eq!(
            answer.unwrap(),
            ProxyResponse::Applied {
                revision: 3,
                changed: true
            }
        );
        assert_eq!(proxy.control.state.load().unwrap(), Some(new.clone()));
        assert_eq!(proxy.control.routes.current().as_deref(), Some(&new));
        assert_eq!(
            status(&proxy.path).await,
            ProxyResponse::Status {
                revision: Some(3),
                routes: 2
            }
        );
    }

    #[tokio::test]
    async fn an_empty_table_replaces_having_none() {
        let proxy = start(own(), None);

        let answer = ask(&proxy.path, ProxyRequest::ApplyRoutes(table(1, &[]))).await;

        assert_eq!(
            answer.unwrap(),
            ProxyResponse::Applied {
                revision: 1,
                changed: true
            }
        );
        assert_eq!(
            status(&proxy.path).await,
            ProxyResponse::Status {
                revision: Some(1),
                routes: 0
            }
        );
    }

    #[tokio::test]
    async fn the_same_routes_again_change_nothing_whatever_their_revision() {
        let old = table(1, &["example.com"]);
        let proxy = start(own(), Some(old.clone()));

        let answer = ask(
            &proxy.path,
            ProxyRequest::ApplyRoutes(table(9, &["example.com"])),
        )
        .await;

        assert_eq!(
            answer.unwrap(),
            ProxyResponse::Applied {
                revision: 9,
                changed: false
            }
        );
        // Not written: there was no file, and there still is none.
        assert_eq!(proxy.control.state.load().unwrap(), None);
        assert_eq!(proxy.control.routes.current().as_deref(), Some(&old));
    }

    #[tokio::test]
    async fn an_older_revision_with_other_routes_still_wins() {
        let proxy = start(own(), Some(table(5, &["example.com"])));
        let last = table(1, &["other.example"]);

        let answer = ask(&proxy.path, ProxyRequest::ApplyRoutes(last.clone())).await;

        assert_eq!(
            answer.unwrap(),
            ProxyResponse::Applied {
                revision: 1,
                changed: true
            }
        );
        assert_eq!(proxy.control.routes.current().as_deref(), Some(&last));
    }

    #[tokio::test]
    async fn a_table_that_cannot_be_kept_is_not_used() {
        let old = table(1, &["example.com"]);
        let proxy = start(own(), Some(old.clone()));
        let dir = proxy.control.state.routes_file();
        let dir = dir.parent().unwrap();
        fs::set_permissions(dir, Permissions::from_mode(0o500)).unwrap();

        let answer = ask(
            &proxy.path,
            ProxyRequest::ApplyRoutes(table(2, &["other.example"])),
        )
        .await;
        fs::set_permissions(dir, Permissions::from_mode(0o700)).unwrap();

        assert_eq!(answer.unwrap(), ProxyResponse::Failed);
        assert_eq!(proxy.control.routes.current().as_deref(), Some(&old));
        assert_eq!(proxy.control.state.load().unwrap(), None);
    }

    #[tokio::test]
    async fn after_a_failed_write_the_table_in_use_is_written_again() {
        // A failed write may leave another table on disk than the one in
        // use; the next table, even one with the same routes, is written.
        let proxy = start(own(), Some(table(1, &["example.com"])));
        let routes_file = proxy.control.state.routes_file();
        let dir = routes_file.parent().unwrap();
        fs::set_permissions(dir, Permissions::from_mode(0o500)).unwrap();
        let failed = ask(
            &proxy.path,
            ProxyRequest::ApplyRoutes(table(2, &["other.example"])),
        )
        .await;
        fs::set_permissions(dir, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(failed.unwrap(), ProxyResponse::Failed);

        let again = ask(
            &proxy.path,
            ProxyRequest::ApplyRoutes(table(3, &["example.com"])),
        )
        .await;

        assert_eq!(
            again.unwrap(),
            ProxyResponse::Applied {
                revision: 3,
                changed: false
            }
        );
        let written = table(3, &["example.com"]);
        assert_eq!(proxy.control.routes.current().as_deref(), Some(&written));
        assert_eq!(proxy.control.state.load().unwrap(), Some(written));

        // Written once, the shortcut is back: nothing is written.
        fs::remove_file(&routes_file).unwrap();
        let once_more = ask(
            &proxy.path,
            ProxyRequest::ApplyRoutes(table(4, &["example.com"])),
        )
        .await;

        assert_eq!(
            once_more.unwrap(),
            ProxyResponse::Applied {
                revision: 4,
                changed: false
            }
        );
        assert_eq!(proxy.control.state.load().unwrap(), None);
    }

    async fn send_raw(path: &Path, payload: &[u8]) -> Result<ProxyResponse, IpcError> {
        let mut stream = UnixStream::connect(path).await.unwrap();
        let roomy = Limits::new(rakitra_ipc::MAX_FRAME_LEN, Duration::from_secs(5)).unwrap();
        write_frame(&mut stream, payload, roomy).await?;
        receive(&mut stream, proxy_limits())
            .await
            .map(Envelope::into_body)
    }

    /// Hands `handle` one frame from a client that has already hung up, and
    /// returns what it logged.
    async fn handle_after_hang_up(payload: &[u8]) -> String {
        let proxy = start(own(), None);
        let log = rakitra_testkit::log::capture();
        let (mut client, server) = UnixStream::pair().unwrap();
        write_frame(&mut client, payload, proxy_limits())
            .await
            .unwrap();
        drop(client);

        handle(server, &proxy.control).await;

        log.text()
    }

    #[tokio::test]
    async fn an_answer_to_a_client_that_hung_up_is_logged() {
        let id = RequestId::generate();
        let payload = format!(r#"{{"v":11,"id":"{id}","body":"status"}}"#);

        let log = handle_after_hang_up(payload.as_bytes()).await;

        assert!(log.contains("sending the response failed"), "{log}");
        assert!(log.contains(&id.to_string()), "{log}");
    }

    #[tokio::test]
    async fn a_refusal_to_a_client_that_hung_up_is_logged() {
        let log = handle_after_hang_up(b"not json").await;

        assert!(log.contains("receiving a request failed"), "{log}");
        assert!(log.contains("sending the refusal failed"), "{log}");
    }

    #[tokio::test]
    async fn an_invalid_table_is_refused_and_the_table_in_use_stays() {
        let old = table(1, &["example.com"]);
        let proxy = start(own(), Some(old.clone()));
        let id = RequestId::generate();
        let route = r#"{"app_id":"01890a5d-ac96-774b-bcce-b302099a0000","host":"a.example","path_prefix":"/","strip_prefix":false,"upstreams":[]}"#;
        let bodies = [
            format!(r#"{{"apply_routes":{{"revision":2,"routes":[{route},{route}]}}}}"#),
            r#"{"apply_routes":{"revision":2,"routes":[],"extra":1}}"#.to_owned(),
            r#""reload""#.to_owned(),
        ];
        for body in bodies {
            let payload = format!(r#"{{"v":11,"id":"{id}","body":{body}}}"#);

            let result = send_raw(&proxy.path, payload.as_bytes()).await;

            assert!(
                matches!(
                    result,
                    Err(IpcError::Rejected {
                        reason: Rejection::InvalidMessage
                    })
                ),
                "{body}: {result:?}"
            );
        }
        assert_eq!(proxy.control.routes.current().as_deref(), Some(&old));
    }

    #[tokio::test]
    async fn another_users_connection_is_closed_unanswered() {
        let proxy = start(own().wrapping_add(1), None);

        let result = ask(&proxy.path, ProxyRequest::Status).await;

        assert!(
            matches!(result, Err(IpcError::Closed | IpcError::Io(_))),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn connections_are_served_one_after_the_other() {
        let proxy = start(own(), None);
        // Connected and silent: the proxy waits on it.
        let first = UnixStream::connect(&proxy.path).await.unwrap();
        let second = tokio::spawn(status_of(proxy.path.clone()));
        tokio::task::yield_now().await;
        assert!(!second.is_finished());

        drop(first);

        assert_eq!(
            second.await.unwrap(),
            ProxyResponse::Status {
                revision: None,
                routes: 0
            }
        );
    }

    async fn status_of(path: PathBuf) -> ProxyResponse {
        status(&path).await
    }

    #[tokio::test]
    async fn certificates_are_asked_for_stored_and_refused() {
        let proxy = start(own(), None);
        let (good, other) = (certificate("example.com"), certificate("example.org"));
        let ask_for =
            |puts: &[&PutCertificate]| ask(&proxy.path, ProxyRequest::Certificates(list(puts)));

        assert_eq!(
            ask_for(&[&good, &other]).await.unwrap(),
            ProxyResponse::Certificates {
                missing: vec![good.host.clone(), other.host.clone()]
            }
        );
        assert_eq!(
            ask(&proxy.path, ProxyRequest::PutCertificate(good.clone()))
                .await
                .unwrap(),
            ProxyResponse::Stored
        );
        let mut mismatched = other.clone();
        mismatched.key = good.key.clone();
        assert_eq!(
            ask(&proxy.path, ProxyRequest::PutCertificate(mismatched))
                .await
                .unwrap(),
            ProxyResponse::Refused
        );
        assert_eq!(
            ask_for(&[&good, &other]).await.unwrap(),
            ProxyResponse::Certificates {
                missing: vec![other.host.clone()]
            }
        );
        // Nothing is written where the directory is gone.
        std::fs::remove_dir_all(proxy.control.state.path().join(CERTIFICATES_DIR)).unwrap();
        assert_eq!(
            ask(&proxy.path, ProxyRequest::PutCertificate(other))
                .await
                .unwrap(),
            ProxyResponse::Failed
        );
    }

    #[tokio::test]
    async fn challenges_are_put_in_force_replaced_and_refused() {
        use crate::challenges::tests::{alpn, http, list};

        let proxy = start(own(), None);
        let host: rakitra_core::Hostname = "example.com".parse().unwrap();
        let send = |entries| ask(&proxy.path, ProxyRequest::Challenges(list(entries)));
        let challenges = || proxy.control.certificates.challenges().page(&host, "tok");

        assert_eq!(challenges(), None);
        assert_eq!(
            send(vec![http("example.com", "tok"), alpn("example.com")])
                .await
                .unwrap(),
            ProxyResponse::Stored
        );
        assert_eq!(challenges().as_deref(), Some("tok.thumb"));
        // A challenge that cannot be used refuses the list; the one in force
        // stays.
        let other = certificate("other.example");
        let wrong = rakitra_ipc::proxy::Challenge::TlsAlpn01 {
            host: host.clone(),
            chain: other.chain,
            key: other.key,
        };
        assert_eq!(send(vec![wrong]).await.unwrap(), ProxyResponse::Refused);
        assert_eq!(challenges().as_deref(), Some("tok.thumb"));
        assert_eq!(send(Vec::new()).await.unwrap(), ProxyResponse::Stored);
        assert_eq!(challenges(), None);
    }

    #[tokio::test]
    async fn serving_stops_when_asked() {
        let (dir, state_dir) = fixture();
        let state = StateDir::prepare(&state_dir, own()).unwrap();
        let listener = UnixListener::bind(dir.path().join("proxy.sock")).unwrap();
        let certificates = Arc::new(Certificates::open(&state).unwrap());
        let control = Control::new(own(), Arc::new(Routes::new(None)), state, certificates);

        serve(&listener, &control, std::future::ready(())).await;
    }

    #[test]
    fn an_error_chain_shows_every_cause() {
        let inner = std::io::Error::other("inner");
        let outer = IpcError::Io(inner);

        assert_eq!(Chain(&outer).to_string(), format!("{outer}: inner"));
    }
}
