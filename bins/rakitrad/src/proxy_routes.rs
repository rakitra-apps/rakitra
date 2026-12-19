//! Keeps `rakitra-proxy`'s route table in step with the domains and the
//! live instances (ADR 0017, "Sisi `rakitrad`").
//!
//! One task builds the whole table and sends it on `proxy.sock`: at start,
//! whenever something that changes it happens, and every period besides, so
//! a proxy that restarted or missed a table catches up. A proxy that cannot
//! be reached never fails a deployment or a domain change: the next table
//! that gets through makes the app reachable.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use rakitra_core::RequestId;
use rakitra_db::{Database, ServedDomain};
use rakitra_ipc::proxy::{
    BadRouteTable, PROXY_FRAME_TIMEOUT, PathPrefix, ProxyRequest, ProxyResponse, Route, RouteTable,
    Upstream, Upstreams, proxy_limits,
};
use rakitra_ipc::{Envelope, receive, require_peer_uid, send};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// Where `rakitra-proxy` listens.
pub(crate) const DEFAULT_PROXY_SOCKET: &str = "/run/rakitra/proxy/proxy.sock";

/// How often the table is sent, and how long to wait after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pace {
    /// Between two tables that got through, when nothing changed.
    pub(crate) period: Duration,
    /// After the first failure of a run.
    pub(crate) first_retry: Duration,
    /// The longest wait after a failure: each failure doubles it until then.
    pub(crate) last_retry: Duration,
}

/// The pace ADR 0017 sets.
pub(crate) const PACE: Pace = Pace {
    period: Duration::from_secs(30),
    first_retry: Duration::from_secs(1),
    last_retry: Duration::from_secs(30),
};

/// The wait after the failure that came after waiting `retry`.
fn backoff(retry: Duration, pace: Pace) -> Duration {
    retry.saturating_mul(2).min(pace.last_retry)
}

/// Says that the table may have changed. Saying it again before the task
/// has looked is the same as saying it once.
#[derive(Debug, Clone)]
pub(crate) struct RoutesChanged(Arc<watch::Sender<()>>);

impl Default for RoutesChanged {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(())))
    }
}

impl RoutesChanged {
    /// Tells the task to build and send the table now.
    pub(crate) fn notify(&self) {
        self.0.send_replace(());
    }

    /// What the task waits on.
    pub(crate) fn subscribe(&self) -> watch::Receiver<()> {
        self.0.subscribe()
    }
}

/// The proxy at the other end of `proxy.sock`, which must run as `uid`:
/// `rakitrad` sends no table to another process on that path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProxyLink {
    pub(crate) socket: PathBuf,
    pub(crate) uid: u32,
}

impl ProxyLink {
    /// Sends `table` and returns the proxy's answer.
    async fn apply(&self, table: RouteTable) -> Result<ProxyResponse> {
        let limits = proxy_limits();
        let id = RequestId::generate();
        let mut stream =
            tokio::time::timeout(PROXY_FRAME_TIMEOUT, UnixStream::connect(&self.socket))
                .await
                .context("connecting timed out")?
                .with_context(|| format!("connecting to {}", self.socket.display()))?;
        require_peer_uid(&stream, self.uid)?;
        let request = Envelope::new(id, ProxyRequest::ApplyRoutes(table));
        send(&mut stream, &request, limits).await?;
        let answer: Envelope<ProxyResponse> = receive(&mut stream, limits).await?;
        ensure!(answer.id() == id, "the answer is for another request");
        Ok(answer.into_body())
    }
}

/// The route of one domain: the whole host to the app's live instance, or
/// to nothing (503) without one. Domains have no path yet, so every
/// route is under `/`.
fn route(served: ServedDomain) -> Route {
    Route {
        app_id: served.domain.app_id,
        host: served.domain.host,
        path_prefix: PathPrefix::root(),
        strip_prefix: false,
        upstreams: served
            .live
            .map_or_default(|port| Upstreams::from(Upstream::Loopback(port))),
    }
}

/// Builds and sends tables, remembering the last one built.
struct Sender {
    link: ProxyLink,
    pace: Pace,
    /// The last table built; its revision counts up from 1 at each start.
    current: Option<RouteTable>,
    /// Whether the last attempt failed, so a run of failures warns once.
    failing: bool,
    /// The wait after the next failure.
    retry: Duration,
}

impl Sender {
    fn new(link: ProxyLink, pace: Pace) -> Self {
        Self {
            link,
            pace,
            current: None,
            failing: false,
            retry: pace.first_retry,
        }
    }

    /// The table for `routes`: the current one when they did not change,
    /// otherwise a new one with the next revision.
    fn table(&mut self, routes: Vec<Route>) -> Result<RouteTable, BadRouteTable> {
        let revision = match &self.current {
            Some(current) if current.routes() == routes.as_slice() => return Ok(current.clone()),
            Some(current) => current.revision().saturating_add(1),
            None => 1,
        };
        let table = RouteTable::new(revision, routes)?;
        self.current = Some(table.clone());
        Ok(table)
    }

    /// Builds the table from the database and sends it.
    async fn attempt(&mut self, database: &Database) -> Result<()> {
        let served = database
            .served_domains()
            .await
            .context("reading the domains")?;
        let table = self
            .table(served.into_iter().map(route).collect())
            .context("building the route table")?;
        let (revision, routes) = (table.revision(), table.routes().len());
        match self.link.apply(table).await? {
            ProxyResponse::Applied { changed, .. } => {
                if changed {
                    info!(revision, routes, "rakitra-proxy applied a new route table");
                }
                Ok(())
            }
            ProxyResponse::Failed => bail!("rakitra-proxy could not store it; its log says why"),
            ProxyResponse::Status { .. } => bail!("rakitra-proxy answered with its status"),
            ProxyResponse::Certificates { .. } | ProxyResponse::Stored | ProxyResponse::Refused => {
                bail!("rakitra-proxy answered about certificates")
            }
        }
    }

    /// One attempt, logged; how long to wait before the next one.
    async fn round(&mut self, database: &Database) -> Duration {
        match self.attempt(database).await {
            Ok(()) => {
                if self.failing {
                    info!("rakitra-proxy has the route table again");
                }
                self.failing = false;
                self.retry = self.pace.first_retry;
                self.pace.period
            }
            Err(error) => {
                let error = format!("{error:#}");
                if self.failing {
                    debug!(%error, "sending the route table to rakitra-proxy failed again");
                } else {
                    warn!(%error, "sending the route table to rakitra-proxy failed; trying again");
                }
                self.failing = true;
                let wait = self.retry;
                self.retry = backoff(wait, self.pace);
                wait
            }
        }
    }
}

/// Sends the table now, then whenever `changed` says so, and otherwise at
/// `pace`, for ever: the task ends only when it is aborted.
pub(crate) async fn keep_in_step(
    database: Database,
    link: ProxyLink,
    mut changed: watch::Receiver<()>,
    pace: Pace,
) {
    let mut sender = Sender::new(link, pace);
    loop {
        // A change while this round runs starts the next one at once.
        changed.mark_unchanged();
        let wait = sender.round(&database).await;
        tokio::select! {
            outcome = changed.changed() => {
                // Every `RoutesChanged` is gone: only the period is left.
                if outcome.is_err() {
                    tokio::time::sleep(wait).await;
                }
            }
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Path;

    use rakitra_core::{AppId, AppPort, DomainHost};
    use rakitra_db::{Actor, NewApp, ServerRole};
    use rakitra_ipc::Rejection;
    use tokio::net::UnixListener;
    use tokio::sync::mpsc;

    use super::*;
    use crate::socket::own_uid;

    /// Long enough for any step of a test, short enough to fail fast.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// A pace that sends again only when told to, and retries at once.
    const TOLD: Pace = Pace {
        period: Duration::from_secs(3600),
        first_retry: Duration::from_millis(1),
        last_retry: Duration::from_millis(1),
    };

    async fn soon<F: Future>(future: F) -> F::Output {
        tokio::time::timeout(PATIENCE, future)
            .await
            .expect("waited too long")
    }

    /// How a fake proxy answers one table.
    #[derive(Debug, Clone, Copy)]
    enum Answer {
        Applied,
        Failed,
        Status,
        Certificates,
        Stored,
        Refused,
        OtherId,
        Rejected,
    }

    /// A stand-in for the proxy: hands every table it gets to the test,
    /// answering each with the next answer, then with `Applied`.
    struct FakeProxy {
        _dir: tempfile::TempDir,
        socket: PathBuf,
        tables: mpsc::Receiver<RouteTable>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeProxy {
        fn start(answers: Vec<Answer>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("proxy.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let (sender, tables) = mpsc::channel(4);
            let task = tokio::spawn(async move {
                let mut answers = answers.into_iter();
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let request: Envelope<ProxyRequest> =
                        receive(&mut stream, proxy_limits()).await.unwrap();
                    let ProxyRequest::ApplyRoutes(table) = request.body().clone() else {
                        panic!("only tables are sent");
                    };
                    let answer = answers.next().unwrap_or(Answer::Applied);
                    let body = match answer {
                        Answer::Applied | Answer::OtherId => ProxyResponse::Applied {
                            revision: table.revision(),
                            changed: true,
                        },
                        Answer::Failed => ProxyResponse::Failed,
                        Answer::Status => ProxyResponse::Status {
                            revision: None,
                            routes: 0,
                        },
                        Answer::Certificates => ProxyResponse::Certificates {
                            missing: Vec::new(),
                        },
                        Answer::Stored => ProxyResponse::Stored,
                        Answer::Refused => ProxyResponse::Refused,
                        Answer::Rejected => {
                            rakitra_ipc::send_rejection(
                                &mut stream,
                                Rejection::InvalidMessage,
                                proxy_limits(),
                            )
                            .await
                            .unwrap();
                            sender.send(table).await.unwrap();
                            continue;
                        }
                    };
                    let id = match answer {
                        Answer::OtherId => RequestId::generate(),
                        _ => request.id(),
                    };
                    send(&mut stream, &Envelope::new(id, body), proxy_limits())
                        .await
                        .unwrap();
                    sender.send(table).await.unwrap();
                }
            });
            Self {
                _dir: dir,
                socket,
                tables,
                task,
            }
        }

        fn link(&self) -> ProxyLink {
            ProxyLink {
                socket: self.socket.clone(),
                uid: own_uid().unwrap(),
            }
        }

        async fn table(&mut self) -> RouteTable {
            soon(self.tables.recv()).await.unwrap()
        }
    }

    impl Drop for FakeProxy {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        database: Database,
        app: AppId,
    }

    fn owner() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let actor = owner();
        let server = database
            .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
            .await
            .unwrap();
        let project = database
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: server.id,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
        };
        let app = database.create_app(&actor, &new).await.unwrap().id;
        Fixture {
            _dir: dir,
            database,
            app,
        }
    }

    impl Fixture {
        async fn add_domain(&self, host: &str) {
            let host: DomainHost = host.parse().unwrap();
            self.database
                .add_domain(&owner(), self.app, &host)
                .await
                .unwrap();
        }
    }

    fn hosts(table: &RouteTable) -> Vec<String> {
        table
            .routes()
            .iter()
            .map(|route| route.host.to_string())
            .collect()
    }

    fn port(port: u16) -> AppPort {
        AppPort::try_from(port).unwrap()
    }

    fn route_to(host: &str, upstream: Option<u16>) -> Route {
        Route {
            app_id: AppId::generate(),
            host: host.parse().unwrap(),
            path_prefix: PathPrefix::root(),
            strip_prefix: false,
            upstreams: upstream.map_or_default(|p| Upstreams::from(Upstream::Loopback(port(p)))),
        }
    }

    fn sender() -> Sender {
        let link = ProxyLink {
            socket: PathBuf::from("/nowhere/proxy.sock"),
            uid: 1,
        };
        Sender::new(link, PACE)
    }

    #[test]
    fn a_failure_doubles_the_wait_up_to_the_last_retry() {
        let mut waits = vec![PACE.first_retry];
        for _ in 0..6 {
            waits.push(backoff(*waits.last().unwrap(), PACE));
        }

        let secs: Vec<u64> = waits.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn the_revision_counts_up_from_1_only_when_the_routes_change() {
        let mut sender = sender();
        let one = vec![route_to("a.test", Some(20000))];
        let two = vec![route_to("a.test", Some(20001))];

        let first = sender.table(one.clone()).unwrap();
        let same = sender.table(one).unwrap();
        let changed = sender.table(two).unwrap();
        let empty = sender.table(Vec::new()).unwrap();

        assert_eq!(
            [
                first.revision(),
                same.revision(),
                changed.revision(),
                empty.revision()
            ],
            [1, 1, 2, 3]
        );
        assert_eq!(empty.routes(), []);
    }

    #[test]
    fn a_table_over_the_limit_is_refused_and_the_last_one_is_kept() {
        let mut sender = sender();
        let one = route_to("a.test", None);
        let kept = sender.table(vec![one.clone()]).unwrap();
        let many: Vec<_> = (0..=rakitra_ipc::proxy::MAX_ROUTES)
            .map(|n| route_to(&format!("h{n}.test"), None))
            .collect();

        let refused = sender.table(many);
        let again = sender.table(vec![one]).unwrap();

        assert_eq!(refused, Err(BadRouteTable::TooManyRoutes));
        assert_eq!(again.revision(), kept.revision());
    }

    #[tokio::test]
    async fn the_most_domains_with_the_longest_hosts_fit_one_frame() {
        let label = "a".repeat(63);
        let routes = (0..rakitra_db::MAX_DOMAINS)
            .map(|n| {
                // 253 bytes with the `*.`, the longest a wildcard may be.
                let host = format!("*.{n:0>63}.{label}.{label}.{}", "a".repeat(59));
                route_to(&host, Some(29_999))
            })
            .collect();
        let table = RouteTable::new(u64::MAX, routes).unwrap();
        let request = Envelope::new(RequestId::generate(), ProxyRequest::ApplyRoutes(table));
        let mut frame = Vec::new();

        send(&mut frame, &request, proxy_limits()).await.unwrap();

        assert!(frame.len() > 512 * 1024, "{}", frame.len());
    }

    #[tokio::test]
    async fn the_table_is_sent_at_start_with_each_domain_and_its_live_port() {
        let f = fixture().await;
        f.add_domain("shop.test").await;
        f.add_domain("*.shop.test").await;
        let mut proxy = FakeProxy::start(Vec::new());
        let routes = RoutesChanged::default();
        let task = tokio::spawn(keep_in_step(
            f.database.clone(),
            proxy.link(),
            routes.subscribe(),
            TOLD,
        ));

        let table = proxy.table().await;

        assert_eq!(table.revision(), 1);
        assert_eq!(hosts(&table), ["shop.test", "*.shop.test"]);
        for route in table.routes() {
            assert_eq!(route.app_id, f.app);
            assert!(route.path_prefix.is_root());
            assert!(!route.strip_prefix);
            assert!(route.upstreams.as_slice().is_empty(), "no live instance");
        }
        task.abort();
    }

    #[tokio::test]
    async fn a_change_sends_the_table_again_with_the_next_revision() {
        let f = fixture().await;
        let mut proxy = FakeProxy::start(Vec::new());
        let routes = RoutesChanged::default();
        let task = tokio::spawn(keep_in_step(
            f.database.clone(),
            proxy.link(),
            routes.subscribe(),
            TOLD,
        ));
        assert_eq!(proxy.table().await.routes(), []);

        f.add_domain("shop.test").await;
        routes.notify();
        let changed = proxy.table().await;
        routes.notify();
        let same = proxy.table().await;

        assert_eq!(
            (changed.revision(), hosts(&changed)),
            (2, vec!["shop.test".to_owned()])
        );
        assert_eq!(same.revision(), 2);
        task.abort();
    }

    #[tokio::test]
    async fn the_table_is_sent_again_every_period() {
        let f = fixture().await;
        let mut proxy = FakeProxy::start(Vec::new());
        let pace = Pace {
            period: Duration::from_millis(1),
            ..TOLD
        };
        let routes = RoutesChanged::default();
        let task = tokio::spawn(keep_in_step(
            f.database.clone(),
            proxy.link(),
            routes.subscribe(),
            pace,
        ));

        // Nobody says anything changed, and every RoutesChanged is gone.
        drop(routes);
        let revisions = [
            proxy.table().await.revision(),
            proxy.table().await.revision(),
            proxy.table().await.revision(),
        ];

        assert_eq!(revisions, [1, 1, 1]);
        task.abort();
    }

    #[tokio::test]
    async fn a_run_of_failures_warns_once_and_the_recovery_is_logged() {
        let log = rakitra_testkit::log::capture();
        let f = fixture().await;
        let mut proxy = FakeProxy::start(vec![
            Answer::Failed,
            Answer::Status,
            Answer::Certificates,
            Answer::Stored,
            Answer::Refused,
            Answer::OtherId,
            Answer::Rejected,
        ]);
        let routes = RoutesChanged::default();
        let task = tokio::spawn(keep_in_step(
            f.database.clone(),
            proxy.link(),
            routes.subscribe(),
            TOLD,
        ));

        for _ in 0..8 {
            proxy.table().await;
        }
        soon(async {
            while !log.text().contains("has the route table again") {
                tokio::task::yield_now().await;
            }
        })
        .await;

        let text = log.text();
        assert_eq!(text.matches("failed; trying again").count(), 1, "{text}");
        assert_eq!(text.matches("failed again").count(), 6, "{text}");
        for reason in [
            "could not store it",
            "answered with its status",
            "answered about certificates",
            "another request",
        ] {
            assert!(text.contains(reason), "{reason} missing from {text}");
        }
        task.abort();
    }

    #[tokio::test]
    async fn no_table_goes_to_a_proxy_of_another_user_or_one_not_there() {
        let log = rakitra_testkit::log::capture();
        let f = fixture().await;
        let proxy = FakeProxy::start(Vec::new());
        let stranger = ProxyLink {
            uid: own_uid().unwrap() + 1,
            ..proxy.link()
        };
        let missing = ProxyLink {
            socket: Path::new("/nonexistent/proxy.sock").to_path_buf(),
            ..proxy.link()
        };

        let mut sender = Sender::new(stranger, TOLD);
        let refused = sender.attempt(&f.database).await.unwrap_err();
        let mut sender = Sender::new(missing, TOLD);
        let absent = sender.round(&f.database).await;

        assert!(format!("{refused:#}").contains("uid"), "{refused:#}");
        assert_eq!(absent, TOLD.first_retry);
        assert!(log.text().contains("/nonexistent/proxy.sock"));
    }

    #[tokio::test]
    async fn a_database_that_fails_is_a_failure_like_any_other() {
        let f = fixture().await;
        let proxy = FakeProxy::start(Vec::new());
        f.database.clone().close().await.unwrap();

        let mut sender = Sender::new(proxy.link(), TOLD);
        let error = sender.attempt(&f.database).await.unwrap_err();

        assert!(
            format!("{error:#}").contains("reading the domains"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn a_live_instance_is_the_route_s_only_upstream() {
        let served = vec![route_to("a.test", Some(20005)), route_to("b.test", None)];
        let mut sender = sender();

        let table = sender.table(served).unwrap();

        let upstreams: Vec<_> = table
            .routes()
            .iter()
            .map(|route| route.upstreams.as_slice().to_vec())
            .collect();
        assert_eq!(
            upstreams,
            [vec![Upstream::Loopback(port(20005))], Vec::new()]
        );
    }
}
