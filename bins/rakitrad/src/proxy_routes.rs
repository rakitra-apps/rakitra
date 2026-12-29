//! Keeps `rakitra-proxy`'s route table in step with the domains and the
//! live instances (ADR 0017, "Sisi `rakitrad`"), and its certificates with
//! those stored for the domains (ADR 0018).
//!
//! One task builds the whole table and sends it on `proxy.sock`: at start,
//! whenever something that changes it happens, and every period besides, so
//! a proxy that restarted or missed a table catches up. A proxy that cannot
//! be reached never fails a deployment or a domain change: the next table
//! that gets through makes the app reachable.
//!
//! After each table the proxy is told which certificates there are. It
//! answers which it is missing, and only those are opened with the master
//! key and sent, one at a time, so a single private key is in memory at
//! once. A route change goes before the certificates still to send.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use rakitra_core::{CertificateId, DomainHost, Hostname, RequestId, ServerId, ServerName};
use rakitra_crypto::{Keyring, MAX_CERTIFICATE_KEY_LEN};
use rakitra_db::{
    Database, DbError, MAX_CERTIFICATE_CHAIN_LEN, MAX_DOMAINS, ServedDomain, ServerRole,
    StoredCertificate,
};
use rakitra_ipc::proxy::{
    BadRouteTable, CertificateEntry, CertificateList, ChainPem, KeyPem, MAX_CERTIFICATES,
    MAX_CHAIN_PEM_LEN, MAX_KEY_PEM_LEN, PROXY_FRAME_TIMEOUT, PathPrefix, ProxyRequest,
    ProxyResponse, PutCertificate, Route, RouteTable, Upstream, Upstreams, proxy_limits,
};
use rakitra_ipc::{Envelope, receive, require_peer_uid, send};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::fleet::Fleet;
use crate::panel::{self, Mode};

// Every certificate that can be stored can be sent.
const _: () = assert!(MAX_CERTIFICATE_CHAIN_LEN == MAX_CHAIN_PEM_LEN);
const _: () = assert!(MAX_CERTIFICATE_KEY_LEN == MAX_KEY_PEM_LEN);
const _: () = assert!(MAX_DOMAINS <= MAX_CERTIFICATES);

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

/// How many certificates in a row the proxy may fail to store before the
/// rest wait for the next round: its disk is then likely full or broken,
/// and it would fail at each of up to [`rakitra_db::MAX_DOMAINS`].
const FAILED_PUTS: usize = 8;

/// Says that the table may have changed. Saying it again before the task
/// has looked is the same as saying it once. Each time has a number, and
/// [`RoutesChanged::accepted`] waits for the proxy to take a table read
/// after it.
#[derive(Debug, Clone)]
pub(crate) struct RoutesChanged {
    changes: Arc<watch::Sender<u64>>,
    taken: Arc<watch::Sender<u64>>,
}

impl Default for RoutesChanged {
    fn default() -> Self {
        Self {
            changes: Arc::new(watch::Sender::new(0)),
            taken: Arc::new(watch::Sender::new(0)),
        }
    }
}

impl RoutesChanged {
    /// Tells the task to build and send the table now; the number of this
    /// change.
    pub(crate) fn notify(&self) -> u64 {
        let mut number = 0;
        self.changes.send_modify(|last| {
            *last = last.saturating_add(1);
            number = *last;
        });
        number
    }

    /// Waits until the proxy has taken a table that holds change `number`.
    /// Without a task sending tables this never ends: bound it.
    pub(crate) async fn accepted(&self, number: u64) {
        // The sender is this value's, so waiting cannot fail.
        let _ = self
            .taken
            .subscribe()
            .wait_for(|taken| *taken >= number)
            .await;
    }

    /// The proxy took a table read after change `number`.
    pub(crate) fn accept(&self, number: u64) {
        self.taken.send_replace(number);
    }

    /// What the task waits on.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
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
    /// Sends `request` and returns the proxy's answer.
    pub(crate) async fn ask(&self, request: ProxyRequest) -> Result<ProxyResponse> {
        let limits = proxy_limits();
        let id = RequestId::generate();
        let mut stream =
            tokio::time::timeout(PROXY_FRAME_TIMEOUT, UnixStream::connect(&self.socket))
                .await
                .context("connecting timed out")?
                .with_context(|| format!("connecting to {}", self.socket.display()))?;
        require_peer_uid(&stream, self.uid)?;
        let request = Envelope::new(id, request);
        send(&mut stream, &request, limits).await?;
        let answer: Envelope<ProxyResponse> = receive(&mut stream, limits).await?;
        ensure!(answer.id() == id, "the answer is for another request");
        Ok(answer.into_body())
    }
}

/// The proxy a [`Sender`] talks to: the one on this server, or the one on a
/// worker, reached through the channel of its agent (ADR 0034).
#[derive(Clone)]
enum Target {
    /// `rakitra-proxy` on this server.
    Local(ProxyLink),
    /// The proxy of the worker called `name`.
    Worker { fleet: Arc<Fleet>, name: ServerName },
}

impl Target {
    async fn ask(&self, request: ProxyRequest) -> Result<ProxyResponse> {
        match self {
            Self::Local(link) => link.ask(request).await,
            Self::Worker { fleet, name } => fleet
                .proxy(name, request, WORKER_PROXY_TIMEOUT)
                .await
                .map_err(|error| anyhow::anyhow!("worker {name}: {error}")),
        }
    }
}

/// How long main waits for the proxy of a worker to answer.
const WORKER_PROXY_TIMEOUT: Duration = Duration::from_secs(30);

/// One route for each domain, in the same order. The panel's own domain
/// has one only in public mode: in private mode the proxy does not know the
/// host (ADR 0022).
#[cfg(test)]
fn routes(served: Vec<ServedDomain>, mode: Mode) -> Result<Vec<Route>> {
    scoped_routes(served, mode, &Scope::Home)
}

/// Which proxy a table is for: the one on the main server, or the one on a
/// worker (ADR 0034). An app's domains are in the table of the server it
/// runs on and in no other: its live port is a port of that server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The main server: its own apps and the panel.
    Home,
    /// A worker: the apps placed on it.
    Worker(ServerId),
}

impl Scope {
    /// Whether a domain whose app runs on `worker` (`None` on the main
    /// server) is this scope's.
    fn holds(&self, worker: Option<&ServerId>) -> bool {
        match self {
            Self::Home => worker.is_none(),
            Self::Worker(id) => worker == Some(id),
        }
    }
}

/// [`routes`] for the proxy of `scope`.
fn scoped_routes(served: Vec<ServedDomain>, mode: Mode, scope: &Scope) -> Result<Vec<Route>> {
    let served: Vec<ServedDomain> = served
        .into_iter()
        .filter(|served| scope.holds(served.worker.as_ref()))
        .filter(|served| served.domain.app_id.is_some() || mode == Mode::Public)
        .collect();
    let places: HashMap<&Hostname, usize> = served
        .iter()
        .enumerate()
        .filter_map(|(place, served)| match &served.domain.host {
            DomainHost::Exact(host) => Some((host, place)),
            DomainHost::Wildcard(_) => None,
        })
        .collect();
    // A redirect names the place of its target in the table, not its host,
    // so the longest table still fits one message.
    let targets: Vec<Option<u16>> = served
        .iter()
        .map(|served| {
            let Some(target) = &served.domain.redirect_to else {
                return Ok(None);
            };
            let place = places
                .get(target)
                .context("a domain redirects to one that is not there")?;
            Ok(Some(u16::try_from(*place)?))
        })
        .collect::<Result<_>>()?;
    Ok(served
        .into_iter()
        .zip(targets)
        .map(|(served, redirect_to)| route(served, redirect_to))
        .collect())
}

/// The route of one domain: the whole host to the app's live instance or
/// static site, or to nothing (503) without one. Domains have no path yet,
/// so every route is under `/`. A site's files are counted from the prefix,
/// so its route strips it (ADR 0020).
fn route(served: ServedDomain, redirect_to: Option<u16>) -> Route {
    if served.domain.app_id.is_none() {
        return Route {
            app_id: None,
            host: served.domain.host,
            path_prefix: PathPrefix::root(),
            strip_prefix: false,
            upstreams: Upstreams::from(Upstream::Panel),
            redirect_to: None,
        };
    }
    let (upstreams, strip_prefix) = match (served.site, served.live) {
        (Some(release), _) => (Upstreams::from(Upstream::Site(release)), true),
        (None, Some(port)) => (Upstreams::from(Upstream::Loopback(port)), false),
        (None, None) => (Upstreams::default(), false),
    };
    Route {
        app_id: served.domain.app_id,
        host: served.domain.host,
        path_prefix: PathPrefix::root(),
        strip_prefix,
        upstreams,
        redirect_to,
    }
}

/// Whether the last attempt at one of the two things sent failed, so a run
/// of failures warns once.
struct Sent {
    /// What is sent, in messages.
    what: &'static str,
    failing: bool,
    /// The wait after the next failure. Each kind has its own, so a
    /// certificate that keeps failing does not slow the route table down.
    retry: Duration,
}

impl Sent {
    const fn new(what: &'static str, pace: Pace) -> Self {
        Self {
            what,
            failing: false,
            retry: pace.first_retry,
        }
    }

    /// Logs how an attempt ended; how long to wait before the next one if
    /// it failed.
    fn report(&mut self, outcome: &Result<()>, pace: Pace) -> Option<Duration> {
        let what = self.what;
        match outcome {
            Ok(()) if self.failing => info!("rakitra-proxy has {what} again"),
            Ok(()) => {}
            Err(error) => {
                let error = format!("{error:#}");
                if self.failing {
                    debug!(%error, "sending {what} to rakitra-proxy failed again");
                } else {
                    warn!(%error, "sending {what} to rakitra-proxy failed; trying again");
                }
            }
        }
        self.failing = outcome.is_err();
        if !self.failing {
            self.retry = pace.first_retry;
            return None;
        }
        let wait = self.retry;
        self.retry = backoff(wait, pace);
        Some(wait)
    }
}

/// Builds and sends tables, remembering the last one built, and the
/// certificates the proxy is missing.
struct Sender {
    link: Target,
    /// Opens the private keys of certificates.
    keyring: Arc<Keyring>,
    pace: Pace,
    /// The last table built; its revision counts up from 1 at each start.
    current: Option<RouteTable>,
    routes: Sent,
    certificates: Sent,
    /// Stored certificates that do not open, or that the proxy refused.
    /// Neither changes until the domain has a new one, so each is warned
    /// about once and not tried again before the next start.
    unusable: HashSet<CertificateId>,
    /// Told which changes the proxy has taken.
    changes: RoutesChanged,
    /// Whose proxy this is.
    scope: Scope,
}

impl Sender {
    fn new(link: ProxyLink, keyring: Arc<Keyring>, pace: Pace) -> Self {
        Self::scoped(Target::Local(link), keyring, pace, Scope::Home)
    }

    fn scoped(link: Target, keyring: Arc<Keyring>, pace: Pace, scope: Scope) -> Self {
        Self {
            scope,
            link,
            keyring,
            pace,
            current: None,
            routes: Sent::new("the route table", pace),
            certificates: Sent::new("the certificates", pace),
            unusable: HashSet::new(),
            changes: RoutesChanged::default(),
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
    async fn send_routes(&mut self, database: &Database) -> Result<()> {
        let served = database
            .served_domains()
            .await
            .context("reading the domains")?;
        let mode = panel::mode(database)
            .await
            .context("reading the panel mode")?;
        let table = self
            .table(scoped_routes(served, mode, &self.scope)?)
            .context("building the route table")?;
        let (revision, routes) = (table.revision(), table.routes().len());
        match self.link.ask(ProxyRequest::ApplyRoutes(table)).await? {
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

    /// Tells the proxy which certificates there are, and sends those it is
    /// missing until a change waits in `changed`: the next round then sends
    /// the table first and goes on with the rest. At least one is sent
    /// before that, so steady changes do not hold certificates up for ever;
    /// one the proxy fails to store does not count, since the next round
    /// starts with it again.
    async fn send_certificates(
        &mut self,
        database: &Database,
        changed: &watch::Receiver<u64>,
    ) -> Result<()> {
        let mut stored = database
            .certificates()
            .await
            .context("reading the certificates")?;
        // Only the certificates of the domains this proxy serves: a worker
        // holds no key of an app that is not on it, and the main server
        // none of an app that is on a worker (ADR 0034).
        let served = database
            .served_domains()
            .await
            .context("reading the domains")?;
        let others: HashSet<&DomainHost> = served
            .iter()
            .filter(|served| !self.scope.holds(served.worker.as_ref()))
            .map(|served| &served.domain.host)
            .collect();
        let ours: HashSet<&DomainHost> = served
            .iter()
            .filter(|served| self.scope.holds(served.worker.as_ref()))
            .map(|served| &served.domain.host)
            .collect();
        // A host is one domain, so it is on one server: the main server
        // keeps what no worker serves, a worker what is served on it.
        stored.retain(|certificate| match &self.scope {
            Scope::Home => !others.contains(&certificate.host),
            Scope::Worker(_) => ours.contains(&certificate.host),
        });
        // The panel's certificate waits in the database while the panel is
        // private; the proxy does not get it, so it cannot answer for the host.
        if panel::mode(database)
            .await
            .context("reading the panel mode")?
            == Mode::Private
            && let Some(panel) = database
                .panel_domain()
                .await
                .context("reading the panel domain")?
        {
            stored.retain(|certificate| certificate.host != panel.host);
        }
        // Those replaced or removed are not worth remembering.
        self.unusable = stored
            .iter()
            .map(|certificate| certificate.id)
            .filter(|id| self.unusable.contains(id))
            .collect();
        let entries: Vec<CertificateEntry> = stored
            .iter()
            .map(|certificate| CertificateEntry {
                host: certificate.host.clone(),
                id: certificate.id,
            })
            .collect();
        let list = CertificateList::try_from(entries).context("listing the certificates")?;
        let missing = match self.link.ask(ProxyRequest::Certificates(list)).await? {
            ProxyResponse::Certificates { missing } => missing,
            ProxyResponse::Failed => bail!("rakitra-proxy could not check them; its log says why"),
            _ => bail!("rakitra-proxy answered about something else"),
        };
        // The proxy names them in the order of the list.
        let mut rest = stored.iter();
        let (mut failed, mut in_a_row) = (0_usize, 0_usize);
        for host in missing {
            let certificate = rest
                .find(|certificate| certificate.host == host)
                .context("rakitra-proxy asked for a certificate it was not told about")?;
            if self.unusable.contains(&certificate.id) {
                continue;
            }
            if self.put(database, certificate).await? {
                in_a_row = 0;
                if changed.has_changed().unwrap_or(false) {
                    break;
                }
            } else {
                failed = failed.saturating_add(1);
                in_a_row = in_a_row.saturating_add(1);
                if in_a_row == FAILED_PUTS {
                    break;
                }
            }
        }
        ensure!(
            failed == 0,
            "rakitra-proxy could not store {failed} of them; its log says why"
        );
        Ok(())
    }

    /// Opens `certificate` and sends it. One that does not open, or that
    /// the proxy refuses, is warned about. `false` when the proxy could not
    /// store it, which the next round tries again; an error when there is
    /// no point in sending the others now.
    async fn put(&mut self, database: &Database, certificate: &StoredCertificate) -> Result<bool> {
        let StoredCertificate { host, id, .. } = certificate;
        let opened = match database.certificate_key(&self.keyring, certificate).await {
            Ok(Some(opened)) => opened,
            // Replaced or removed since the list was read: the next one
            // has what took its place.
            Ok(None) => return Ok(true),
            Err(error @ (DbError::Crypto(_) | DbError::Corrupt { .. })) => {
                self.unusable.insert(*id);
                warn!(
                    %host,
                    certificate = %id,
                    error = crate::retention::chain(&error),
                    "the private key of this certificate does not open, so rakitra-proxy does not get it; the domain needs a new certificate"
                );
                return Ok(true);
            }
            Err(error) => return Err(error).context("reading a certificate"),
        };
        let put = PutCertificate {
            host: host.clone(),
            id: *id,
            chain: ChainPem::try_from(opened.chain).context("sending a certificate")?,
            key: KeyPem::try_from(opened.key).context("sending a certificate")?,
        };
        match self.link.ask(ProxyRequest::PutCertificate(put)).await? {
            ProxyResponse::Stored => {
                info!(%host, certificate = %id, "rakitra-proxy has a new certificate");
                Ok(true)
            }
            ProxyResponse::Refused => {
                self.unusable.insert(*id);
                warn!(
                    %host,
                    certificate = %id,
                    "rakitra-proxy refused this certificate; its log says why, and the domain needs a new one"
                );
                Ok(true)
            }
            ProxyResponse::Failed => Ok(false),
            _ => bail!("rakitra-proxy answered about something else"),
        }
    }

    /// One attempt at the table, then at the certificates, each logged; how
    /// long to wait before the next round.
    async fn round(&mut self, database: &Database, changed: &watch::Receiver<u64>) -> Duration {
        // Read before the domains are: the table holds every change up to it.
        let number = *changed.borrow();
        let routes = self.send_routes(database).await;
        if routes.is_ok() {
            self.changes.accept(number);
        }
        if let Some(wait) = self.routes.report(&routes, self.pace) {
            return wait;
        }
        let certificates = self.send_certificates(database, changed).await;
        self.certificates
            .report(&certificates, self.pace)
            .unwrap_or(self.pace.period)
    }
}

/// Sends the table and the missing certificates now, then whenever
/// `changed` says so, and otherwise at `pace`, for ever: the task ends only
/// when it is aborted.
pub(crate) async fn keep_in_step(
    database: Database,
    keyring: Arc<Keyring>,
    link: ProxyLink,
    routes: RoutesChanged,
    pace: Pace,
) {
    let mut changed = routes.subscribe();
    let mut sender = Sender::new(link, keyring, pace);
    sender.changes = routes;
    loop {
        // A change while this round runs starts the next one at once.
        changed.mark_unchanged();
        let wait = sender.round(&database, &changed).await;
        tokio::select! {
            // Cannot fail: `sender` holds the channel's other end.
            _ = changed.changed() => {}
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// How often [`keep_workers_in_step`] looks for workers that came or went.
pub(crate) const WORKER_WATCH: Duration = Duration::from_secs(5);

/// Keeps the proxy of each connected worker in step with the database, with
/// a [`Sender`] for each (ADR 0034): the table of the apps placed on it and
/// the certificates of their domains, nothing else.
///
/// A worker that is not connected has no sender; one that connects again
/// gets a new one, which sends everything afresh. Looks for such changes
/// every `watch`. Ends only when aborted.
pub(crate) async fn keep_workers_in_step(
    database: Database,
    keyring: Arc<Keyring>,
    fleet: Arc<Fleet>,
    routes: RoutesChanged,
    pace: Pace,
    watch: Duration,
) {
    let mut keeping: HashMap<ServerName, (ServerId, Stopping)> = HashMap::new();
    loop {
        let workers = match database.servers().await {
            Ok(servers) => servers
                .into_iter()
                .filter(|server| server.role == ServerRole::Worker)
                .filter(|server| fleet.is_connected(&server.name))
                .collect::<Vec<_>>(),
            Err(error) => {
                warn!(%error, "listing the workers failed; keeping the ones in step as they are");
                tokio::time::sleep(watch).await;
                continue;
            }
        };
        // Those gone, or replaced by a worker of the same name.
        keeping.retain(|name, (id, _)| {
            workers
                .iter()
                .any(|server| &server.name == name && server.id == *id)
        });
        for server in workers {
            if keeping.contains_key(&server.name) {
                continue;
            }
            info!(server = %server.name, "sending the route table and the certificates to the proxy of a worker");
            let task = tokio::spawn(keep_worker(
                database.clone(),
                Arc::clone(&keyring),
                Target::Worker {
                    fleet: Arc::clone(&fleet),
                    name: server.name.clone(),
                },
                server.id,
                routes.subscribe(),
                pace,
            ));
            keeping.insert(server.name, (server.id, Stopping(task)));
        }
        tokio::time::sleep(watch).await;
    }
}

/// A task that is aborted when this is dropped, so the senders of the
/// workers end with their keeper.
struct Stopping(tokio::task::JoinHandle<()>);

impl Drop for Stopping {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The loop of one worker's sender. Unlike [`keep_in_step`] it tells nobody
/// that a change was taken: that is for the proxy of this server.
async fn keep_worker(
    database: Database,
    keyring: Arc<Keyring>,
    target: Target,
    id: ServerId,
    mut changed: watch::Receiver<u64>,
    pace: Pace,
) {
    let mut sender = Sender::scoped(target, keyring, pace, Scope::Worker(id));
    loop {
        changed.mark_unchanged();
        let wait = sender.round(&database, &changed).await;
        tokio::select! {
            result = changed.changed() => {
                if result.is_err() {
                    return;
                }
            }
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Mutex;

    use rakitra_core::{AppId, AppPort, DomainHost, DomainId};
    use rakitra_db::{Actor, NewApp, NewCertificate, ServerRole};
    use rakitra_ipc::Rejection;
    use secrecy::zeroize::Zeroizing;
    use tokio::net::UnixListener;
    use tokio::sync::mpsc;

    use super::*;
    use crate::keys::tests::keyring;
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

    fn ring(ids: &[u8]) -> Arc<Keyring> {
        Arc::new(keyring(ids))
    }

    /// What a fake proxy was sent about certificates, and how it answers:
    /// with the next answer set, otherwise as the real one does.
    #[derive(Default)]
    struct Certificates {
        /// Every list, in order.
        lists: Vec<Vec<CertificateEntry>>,
        /// Every certificate it was given, in order.
        puts: Vec<PutCertificate>,
        /// The certificates it has.
        kept: Vec<CertificateEntry>,
        list_answers: VecDeque<ProxyResponse>,
        put_answers: VecDeque<ProxyResponse>,
    }

    impl Certificates {
        fn list(&mut self, list: &CertificateList) -> ProxyResponse {
            let list = list.as_slice().to_vec();
            self.kept.retain(|kept| list.contains(kept));
            let missing = list
                .iter()
                .filter(|entry| !self.kept.contains(entry))
                .map(|entry| entry.host.clone())
                .collect();
            self.lists.push(list);
            let real = ProxyResponse::Certificates { missing };
            self.list_answers.pop_front().unwrap_or(real)
        }

        fn put(&mut self, put: PutCertificate) -> ProxyResponse {
            let answer = self
                .put_answers
                .pop_front()
                .unwrap_or(ProxyResponse::Stored);
            if answer == ProxyResponse::Stored {
                self.kept.push(CertificateEntry {
                    host: put.host.clone(),
                    id: put.id,
                });
            }
            self.puts.push(put);
            answer
        }
    }

    /// How a fake proxy answers one table.
    #[derive(Debug, Clone, Copy)]
    enum Answer {
        Applied,
        Unchanged,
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
        certificates: Arc<Mutex<Certificates>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeProxy {
        fn start(answers: Vec<Answer>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("proxy.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let (sender, tables) = mpsc::channel(4);
            let certificates = Arc::<Mutex<Certificates>>::default();
            let asked = Arc::clone(&certificates);
            let task = tokio::spawn(async move {
                let mut answers = answers.into_iter();
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let request: Envelope<ProxyRequest> =
                        receive(&mut stream, proxy_limits()).await.unwrap();
                    let id = request.id();
                    let about_certificates = match request.body().clone() {
                        ProxyRequest::Certificates(list) => Ok(asked.lock().unwrap().list(&list)),
                        ProxyRequest::PutCertificate(put) => Ok(asked.lock().unwrap().put(put)),
                        ProxyRequest::ApplyRoutes(table) => Err(table),
                        ProxyRequest::Status => panic!("the status is not asked for"),
                        ProxyRequest::Challenges(_) => panic!("challenges are not sent yet"),
                    };
                    let table = match about_certificates {
                        Ok(body) => {
                            send(&mut stream, &Envelope::new(id, body), proxy_limits())
                                .await
                                .unwrap();
                            continue;
                        }
                        Err(table) => table,
                    };
                    let answer = answers.next().unwrap_or(Answer::Applied);
                    let body = match answer {
                        Answer::Applied | Answer::OtherId => ProxyResponse::Applied {
                            revision: table.revision(),
                            changed: true,
                        },
                        Answer::Unchanged => ProxyResponse::Applied {
                            revision: table.revision(),
                            changed: false,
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
                        _ => id,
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
                certificates,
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

    impl FakeProxy {
        /// One round of `sender`, with the table it sent taken away.
        async fn round(
            &mut self,
            sender: &mut Sender,
            database: &Database,
            changed: &watch::Receiver<u64>,
        ) -> Duration {
            let wait = sender.round(database, changed).await;
            self.table().await;
            wait
        }

        fn certificates(&self) -> std::sync::MutexGuard<'_, Certificates> {
            self.certificates.lock().unwrap()
        }

        /// The hosts of the certificates it was given, in order.
        fn puts(&self) -> Vec<String> {
            let certificates = self.certificates();
            certificates
                .puts
                .iter()
                .map(|put| put.host.to_string())
                .collect()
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
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = database.create_app(&actor, &new).await.unwrap().id;
        Fixture {
            _dir: dir,
            database,
            app,
        }
    }

    impl Fixture {
        async fn add_domain(&self, host: &str) -> DomainId {
            let host: DomainHost = host.parse().unwrap();
            self.database
                .add_domain(&owner(), self.app, &host)
                .await
                .unwrap()
                .id
        }

        /// Stores a certificate for `domain`, sealed with key `key`.
        async fn certify(&self, domain: DomainId, key: u8) -> CertificateId {
            let new = NewCertificate {
                id: CertificateId::generate(),
                chain: "chain".to_owned(),
                key: "private key".to_owned().into(),
                not_before_unix_ms: 1,
                not_after_unix_ms: 2,
            };
            self.database
                .set_certificate(&owner(), &keyring(&[key]), domain, &new)
                .await
                .unwrap();
            new.id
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
            app_id: Some(AppId::generate()),
            host: host.parse().unwrap(),
            path_prefix: PathPrefix::root(),
            strip_prefix: false,
            upstreams: upstream.map_or_default(|p| Upstreams::from(Upstream::Loopback(port(p)))),
            redirect_to: None,
        }
    }

    fn sender() -> Sender {
        let link = ProxyLink {
            socket: PathBuf::from("/nowhere/proxy.sock"),
            uid: 1,
        };
        Sender::new(link, ring(&[1]), PACE)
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
    fn only_the_first_success_after_a_failure_is_logged() {
        let log = rakitra_testkit::log::capture();
        let mut sent = Sent::new("the route table", PACE);

        assert_eq!(sent.report(&Ok(()), PACE), None);
        assert_eq!(log.text(), "");

        let failed = Err(anyhow::anyhow!("no answer"));
        assert_eq!(sent.report(&failed, PACE), Some(PACE.first_retry));
        assert!(!log.text().contains("has the route table again"));

        for _ in 0..2 {
            assert_eq!(sent.report(&Ok(()), PACE), None);
        }
        assert_eq!(log.text().matches("has the route table again").count(), 1);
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
        let app_id = AppId::generate();
        let last = u16::try_from(rakitra_db::MAX_DOMAINS - 1).unwrap();
        let routes = (0..=last)
            .map(|n| {
                // 253 bytes, the longest a host may be, with the `*.` too.
                // All but the last redirect to the last.
                let (first, redirect_to) = if n == last {
                    (format!("{n:0>61}"), None)
                } else {
                    (format!("*.{n:0>59}"), Some(last))
                };
                let host = format!("{first}.{label}.{label}.{label}");
                Route {
                    app_id: Some(app_id),
                    redirect_to,
                    ..route_to(&host, Some(29_999))
                }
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
            ring(&[1]),
            proxy.link(),
            routes.clone(),
            TOLD,
        ));

        let table = proxy.table().await;

        assert_eq!(table.revision(), 1);
        assert_eq!(hosts(&table), ["shop.test", "*.shop.test"]);
        for route in table.routes() {
            assert_eq!(route.app_id, Some(f.app));
            assert!(route.path_prefix.is_root());
            assert!(!route.strip_prefix);
            assert!(route.upstreams.as_slice().is_empty(), "no live instance");
        }
        task.abort();
    }

    #[tokio::test]
    async fn a_redirecting_domain_is_sent_with_the_place_of_its_target() {
        let f = fixture().await;
        f.add_domain("shop.test").await;
        for host in ["*.old.test", "www.shop.test"] {
            f.database
                .add_redirect(
                    &owner(),
                    f.app,
                    &host.parse().unwrap(),
                    &"shop.test".parse().unwrap(),
                )
                .await
                .unwrap();
        }

        let built = routes(f.database.served_domains().await.unwrap(), Mode::Private).unwrap();
        let table = RouteTable::new(1, built).unwrap();

        let seen: Vec<(String, Option<&str>)> = table
            .routes()
            .iter()
            .map(|route| {
                let target = table.redirect_target(route).map(Hostname::as_str);
                (route.host.to_string(), target)
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("*.old.test".to_owned(), Some("shop.test")),
                ("shop.test".to_owned(), None),
                ("www.shop.test".to_owned(), Some("shop.test")),
            ]
        );
    }

    #[tokio::test]
    async fn a_site_wins_the_route_and_strips_the_prefix_a_live_instance_does_not() {
        let f = fixture().await;
        f.add_domain("shop.test").await;
        let served = f.database.served_domains().await.unwrap().remove(0);
        let release = rakitra_core::ReleaseId::generate();
        let cases = [
            (
                Some(release),
                Some(port(20005)),
                vec![Upstream::Site(release)],
                true,
            ),
            (Some(release), None, vec![Upstream::Site(release)], true),
            (
                None,
                Some(port(20005)),
                vec![Upstream::Loopback(port(20005))],
                false,
            ),
            (None, None, Vec::new(), false),
        ];
        for (site, live, upstreams, strips) in cases {
            let mut served = served.clone();
            served.live = live;
            served.site = site;
            let built = route(served, None);

            assert_eq!(built.upstreams.as_slice().to_vec(), upstreams);
            assert_eq!(built.strip_prefix, strips);
        }
    }

    #[tokio::test]
    async fn a_redirect_without_its_target_is_no_table() {
        let f = fixture().await;
        f.add_domain("shop.test").await;
        let target: Hostname = "shop.test".parse().unwrap();
        f.database
            .add_redirect(&owner(), f.app, &"www.test".parse().unwrap(), &target)
            .await
            .unwrap();
        let mut served = f.database.served_domains().await.unwrap();
        served.retain(|served| served.domain.redirect_to.is_some());

        let refused = routes(served, Mode::Private).unwrap_err();

        assert_eq!(
            refused.to_string(),
            "a domain redirects to one that is not there"
        );
    }

    #[tokio::test]
    async fn a_change_is_accepted_once_a_table_with_it_is_taken() {
        let routes = RoutesChanged::default();
        let waits = async |number| {
            tokio::time::timeout(Duration::from_millis(10), routes.accepted(number))
                .await
                .is_err()
        };
        let first = routes.notify();
        let second = routes.notify();
        assert!(second > first);

        assert!(waits(first).await);
        routes.accept(first);
        assert!(!waits(first).await);
        assert!(waits(second).await);
        // A later table holds every earlier change.
        routes.accept(second);
        assert!(!waits(first).await);
        assert!(!waits(second).await);
    }

    #[tokio::test]
    async fn a_change_sends_the_table_again_with_the_next_revision() {
        let f = fixture().await;
        let mut proxy = FakeProxy::start(Vec::new());
        let routes = RoutesChanged::default();
        let task = tokio::spawn(keep_in_step(
            f.database.clone(),
            ring(&[1]),
            proxy.link(),
            routes.clone(),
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
            ring(&[1]),
            proxy.link(),
            routes,
            pace,
        ));

        // Nobody says anything changed.
        let revisions = [
            proxy.table().await.revision(),
            proxy.table().await.revision(),
            proxy.table().await.revision(),
        ];

        assert_eq!(revisions, [1, 1, 1]);
        task.abort();
    }

    #[tokio::test]
    async fn a_table_the_proxy_already_has_is_not_logged_as_new() {
        let log = rakitra_testkit::log::capture();
        let f = fixture().await;
        f.add_domain("a.test").await;
        let mut proxy = FakeProxy::start(vec![Answer::Applied, Answer::Unchanged]);
        let mut sender = Sender::new(proxy.link(), ring(&[1]), PACE);
        let changed = RoutesChanged::default().subscribe();

        proxy.round(&mut sender, &f.database, &changed).await;
        let first = log.text().matches("applied a new route table").count();
        proxy.round(&mut sender, &f.database, &changed).await;

        assert_eq!(first, 1, "{}", log.text());
        assert_eq!(
            log.text().matches("applied a new route table").count(),
            1,
            "{}",
            log.text()
        );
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
            ring(&[1]),
            proxy.link(),
            routes.clone(),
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

        let mut sender = Sender::new(stranger, ring(&[1]), TOLD);
        let refused = sender.send_routes(&f.database).await.unwrap_err();
        let mut sender = Sender::new(missing, ring(&[1]), TOLD);
        let absent = sender
            .round(&f.database, &RoutesChanged::default().subscribe())
            .await;

        assert!(format!("{refused:#}").contains("uid"), "{refused:#}");
        assert_eq!(absent, TOLD.first_retry);
        assert!(log.text().contains("/nonexistent/proxy.sock"));
    }

    #[tokio::test]
    async fn a_database_that_fails_is_a_failure_like_any_other() {
        let f = fixture().await;
        let proxy = FakeProxy::start(Vec::new());
        f.database.clone().close().await.unwrap();

        let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
        let error = sender.send_routes(&f.database).await.unwrap_err();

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

    /// Two domains with a certificate each, a fake proxy and a sender to it.
    async fn two_certificates() -> (Fixture, [DomainId; 2], FakeProxy, Sender) {
        let f = fixture().await;
        let domains = [f.add_domain("a.test").await, f.add_domain("b.test").await];
        for domain in domains {
            f.certify(domain, 1).await;
        }
        let proxy = FakeProxy::start(Vec::new());
        let sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
        (f, domains, proxy, sender)
    }

    #[tokio::test]
    async fn the_proxy_gets_the_certificates_it_is_missing_and_no_others() {
        let (f, [first, second], mut proxy, mut sender) = two_certificates().await;
        let changed = RoutesChanged::default().subscribe();

        let wait = proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(wait, TOLD.period);
        assert_eq!(proxy.puts(), ["a.test", "b.test"]);
        {
            let certificates = proxy.certificates();
            let put = certificates.puts.first().unwrap();
            assert_eq!(put.chain.as_str(), "chain");
            assert_eq!(put.key.expose(), "private key");
            assert_eq!(certificates.kept, certificates.lists[0]);
        }

        // Nothing is missing now; then one certificate is replaced, and the
        // other goes with its domain.
        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts().len(), 2);
        let renewed = f.certify(second, 1).await;
        f.database.remove_domain(&owner(), first).await.unwrap();
        proxy.round(&mut sender, &f.database, &changed).await;

        let certificates = proxy.certificates();
        assert_eq!(certificates.puts.len(), 3);
        assert_eq!(certificates.puts[2].id, renewed);
        let left = CertificateEntry {
            host: "b.test".parse().unwrap(),
            id: renewed,
        };
        assert_eq!(certificates.lists[2], [left]);
    }

    #[tokio::test]
    async fn the_proxy_here_is_not_given_the_certificate_of_a_domain_on_a_worker() {
        let f = fixture().await;
        let near = f.add_domain("near.test").await;
        f.certify(near, 1).await;
        far_worker(&f).await;
        let far = f
            .database
            .served_domains()
            .await
            .unwrap()
            .into_iter()
            .find(|served| served.domain.host.to_string() == "far.test")
            .unwrap()
            .domain
            .id;
        f.certify(far, 1).await;
        let mut proxy = FakeProxy::start(Vec::new());
        let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
        let changed = RoutesChanged::default().subscribe();

        proxy.round(&mut sender, &f.database, &changed).await;

        assert_eq!(proxy.puts(), ["near.test"]);
    }

    #[tokio::test]
    async fn a_database_call_that_fails_only_delays_the_round() {
        let mut walked = false;
        for n in 0..60 {
            let f = fixture().await;
            let shop = f.add_domain("shop.test").await;
            let panel = f
                .database
                .set_panel_domain(&owner(), &"panel.test".parse().unwrap())
                .await
                .unwrap();
            f.certify(shop, 1).await;
            f.certify(panel.id, 1).await;
            go_public(&f).await;
            let proxy = FakeProxy::start(Vec::new());
            let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
            let changed = RoutesChanged::default().subscribe();
            f.database.fail_call(n);

            let wait = sender.round(&f.database, &changed).await;

            if f.database.calls_made() <= n {
                assert_eq!(wait, TOLD.period, "{n}");
                walked = true;
                break;
            }
            // A failed call is retried soon, not at the period.
            assert_eq!(wait, TOLD.first_retry, "{n}");
        }
        assert!(walked);
    }

    /// A worker whose proxy is not there makes the round fail, and say why.
    #[tokio::test]
    async fn a_worker_whose_proxy_is_unavailable_is_retried() {
        let f = fixture().await;
        far_worker(&f).await;
        let fleet = Fleet::new();
        let (_link, mut incoming) = fleet.register(&"edge-1".parse().unwrap());
        tokio::spawn(async move {
            while let Some(call) = incoming.recv().await {
                call.finish_proxy(rakitra_link::ProxyOutcome::Unavailable);
            }
        });
        let id = f.database.servers().await.unwrap().last().unwrap().id;
        let target = Target::Worker {
            fleet,
            name: "edge-1".parse().unwrap(),
        };
        let mut sender = Sender::scoped(target, ring(&[1]), TOLD, Scope::Worker(id));
        let changed = RoutesChanged::default().subscribe();

        let wait = sender.round(&f.database, &changed).await;

        assert_eq!(wait, TOLD.first_retry);
    }

    async fn go_public(f: &Fixture) {
        let key: rakitra_db::SettingKey = panel::MODE_KEY.parse().unwrap();
        f.database.set_setting(&key, "public").await.unwrap();
    }

    #[tokio::test]
    async fn each_proxy_gets_the_domains_of_the_apps_on_its_server_only() {
        let f = fixture().await;
        f.add_domain("home.test").await;
        let actor = owner();
        let worker = f
            .database
            .add_server(&actor, &"edge-1".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
        let project = f
            .database
            .create_project(&actor, &"edge".parse().unwrap())
            .await
            .unwrap();
        let environment = f
            .database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: worker.id,
            name: "far".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let far = f.database.create_app(&actor, &new).await.unwrap();
        let host: DomainHost = "far.test".parse().unwrap();
        f.database.add_domain(&actor, far.id, &host).await.unwrap();
        let hosts_of = |scope: Scope| {
            let database = f.database.clone();
            async move {
                let served = database.served_domains().await.unwrap();
                scoped_routes(served, Mode::Private, &scope)
                    .unwrap()
                    .iter()
                    .map(|route| route.host.to_string())
                    .collect::<Vec<_>>()
            }
        };

        assert_eq!(hosts_of(Scope::Home).await, ["home.test"]);
        assert_eq!(hosts_of(Scope::Worker(worker.id)).await, ["far.test"]);
        let elsewhere = hosts_of(Scope::Worker(ServerId::generate())).await;
        assert!(elsewhere.is_empty(), "{elsewhere:?}");
    }

    /// A worker, `edge-1`, with the app `far` serving `far.test`.
    async fn far_worker(f: &Fixture) {
        let actor = owner();
        let worker = f
            .database
            .add_server(&actor, &"edge-1".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
        let project = f
            .database
            .create_project(&actor, &"edge".parse().unwrap())
            .await
            .unwrap();
        let environment = f
            .database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: worker.id,
            name: "far".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let far = f.database.create_app(&actor, &new).await.unwrap();
        let host: DomainHost = "far.test".parse().unwrap();
        f.database.add_domain(&actor, far.id, &host).await.unwrap();
    }

    /// Connects `edge-1` to `fleet`; the tables its proxy is given arrive
    /// on the returned channel.
    fn connect_edge(
        fleet: &Arc<Fleet>,
    ) -> (
        crate::fleet::Registration,
        mpsc::UnboundedReceiver<RouteTable>,
    ) {
        let (registration, mut incoming) = fleet.register(&"edge-1".parse().unwrap());
        let (tables, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(call) = incoming.recv().await {
                let answer = match &call.task {
                    crate::fleet::Task::Proxy(ProxyRequest::ApplyRoutes(table)) => {
                        tables.send(table.clone()).ok();
                        ProxyResponse::Applied {
                            revision: table.revision(),
                            changed: true,
                        }
                    }
                    crate::fleet::Task::Proxy(ProxyRequest::Certificates(_)) => {
                        ProxyResponse::Certificates {
                            missing: Vec::new(),
                        }
                    }
                    _ => ProxyResponse::Stored,
                };
                call.finish_proxy(rakitra_link::ProxyOutcome::Answered { response: answer });
            }
        });
        (registration, received)
    }

    #[tokio::test]
    async fn a_connected_worker_is_sent_its_table_again_after_it_reconnects() {
        let f = fixture().await;
        far_worker(&f).await;
        let fleet = Fleet::new();
        let changed = RoutesChanged::default();
        let keeping = tokio::spawn(keep_workers_in_step(
            f.database.clone(),
            ring(&[1]),
            Arc::clone(&fleet),
            changed,
            TOLD,
            Duration::from_millis(5),
        ));

        let (link, mut tables) = connect_edge(&fleet);
        let first = soon(tables.recv()).await.unwrap();
        assert_eq!(hosts(&first), ["far.test"]);

        // It goes away, and the watch ends what kept it in step...
        drop(link);
        let held = Arc::strong_count(&fleet);
        soon(async {
            while Arc::strong_count(&fleet) >= held {
                tokio::task::yield_now().await;
            }
        })
        .await;
        // ...and comes back: a new sender starts from revision 1.
        let (_link, mut tables) = connect_edge(&fleet);
        let again = soon(tables.recv()).await.unwrap();
        assert_eq!(hosts(&again), ["far.test"]);
        assert_eq!(again.revision(), 1);
        keeping.abort();
    }

    #[tokio::test]
    async fn a_worker_replaced_by_one_of_the_same_name_is_sent_its_own_table() {
        let f = fixture().await;
        far_worker(&f).await;
        let fleet = Fleet::new();
        let (_link, mut tables) = connect_edge(&fleet);
        let changed = RoutesChanged::default();
        let keeping = tokio::spawn(keep_workers_in_step(
            f.database.clone(),
            ring(&[1]),
            Arc::clone(&fleet),
            changed.clone(),
            TOLD,
            Duration::from_millis(5),
        ));
        let first = soon(tables.recv()).await.unwrap();
        assert_eq!(hosts(&first), ["far.test"]);
        // While it stays the same worker, its keeper is left alone: no
        // table is sent again.
        let again = tokio::time::timeout(Duration::from_millis(100), tables.recv()).await;
        assert!(again.is_err(), "{again:?}");

        // The worker is removed and another is made with its name, while
        // its channel stays open.
        let actor = owner();
        let old = f
            .database
            .servers()
            .await
            .unwrap()
            .into_iter()
            .find(|server| server.role == ServerRole::Worker)
            .unwrap();
        let project = f
            .database
            .projects()
            .await
            .unwrap()
            .into_iter()
            .find(|project| project.name.to_string() == "edge")
            .unwrap();
        let environment = f.database.environments(project.id).await.unwrap().remove(0);
        for app in f.database.apps(environment.id).await.unwrap() {
            for domain in f.database.domains(app.id).await.unwrap() {
                f.database.remove_domain(&actor, domain.id).await.unwrap();
            }
            f.database.delete_app(&actor, app.id).await.unwrap();
        }
        f.database.remove_server(&actor, old.id).await.unwrap();
        let new = f
            .database
            .add_server(&actor, &"edge-1".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
        let placed = NewApp {
            environment_id: environment.id,
            server_id: new.id,
            name: "near".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = f.database.create_app(&actor, &placed).await.unwrap();
        let host: DomainHost = "again.test".parse().unwrap();
        f.database.add_domain(&actor, app.id, &host).await.unwrap();

        // The watch may have seen the new worker before its domain was
        // added, so its first table can lack the domain: tell it to send
        // again; the table that holds the domain is the new worker's own.
        // Its revision is not asserted: the old keeper may still answer the
        // notice before it is stopped.
        changed.notify();
        let again = soon(async {
            loop {
                let table = tables.recv().await.unwrap();
                if hosts(&table) == ["again.test"] {
                    break table;
                }
            }
        })
        .await;
        assert_eq!(hosts(&again), ["again.test"]);
        keeping.abort();
    }

    #[tokio::test]
    async fn a_database_that_cannot_list_the_servers_is_waited_out() {
        let f = fixture().await;
        let fleet = Fleet::new();
        let changed = RoutesChanged::default();
        let log = rakitra_testkit::log::capture();
        f.database.clone().close().await.unwrap();
        let keeping = tokio::spawn(keep_workers_in_step(
            f.database.clone(),
            ring(&[1]),
            fleet,
            changed,
            TOLD,
            Duration::from_millis(1),
        ));

        soon(async {
            while !log.text().contains("listing the workers failed") {
                tokio::task::yield_now().await;
            }
        })
        .await;
        keeping.abort();
    }

    #[tokio::test]
    async fn a_worker_keeper_ends_when_the_change_channel_closes() {
        let f = fixture().await;
        far_worker(&f).await;
        let fleet = Fleet::new();
        let (_link, mut tables) = connect_edge(&fleet);
        let changed = RoutesChanged::default();
        let receiver = changed.subscribe();
        let id = f
            .database
            .servers()
            .await
            .unwrap()
            .into_iter()
            .find(|server| server.role == ServerRole::Worker)
            .unwrap()
            .id;
        let keeper = tokio::spawn(keep_worker(
            f.database.clone(),
            ring(&[1]),
            Target::Worker {
                fleet,
                name: "edge-1".parse().unwrap(),
            },
            id,
            receiver,
            TOLD,
        ));
        soon(tables.recv()).await.unwrap();

        drop(changed);

        soon(keeper).await.unwrap();
    }

    #[tokio::test]
    async fn the_panel_domain_is_routed_to_the_panel_only_in_public_mode() {
        let f = fixture().await;
        f.add_domain("shop.test").await;
        f.database
            .set_panel_domain(&owner(), &"panel.test".parse().unwrap())
            .await
            .unwrap();
        let served = || f.database.served_domains();

        let private = routes(served().await.unwrap(), Mode::Private).unwrap();
        let public = routes(served().await.unwrap(), Mode::Public).unwrap();

        assert_eq!(private.len(), 1, "the host is unknown to the proxy");
        assert_eq!(public.len(), 2);
        let panel = public.iter().find(|r| r.host.to_string() == "panel.test");
        let panel = panel.unwrap();
        assert_eq!(panel.app_id, None);
        assert_eq!(panel.upstreams.as_slice(), [Upstream::Panel]);
        assert!(!panel.strip_prefix && panel.redirect_to.is_none());
        // The table with the panel route passes the proxy's own checks.
        RouteTable::new(1, public).unwrap();
    }

    #[tokio::test]
    async fn redirect_places_stay_right_when_the_panel_route_is_left_out() {
        let f = fixture().await;
        f.database
            .set_panel_domain(&owner(), &"a-panel.test".parse().unwrap())
            .await
            .unwrap();
        f.add_domain("shop.test").await;
        f.database
            .add_redirect(
                &owner(),
                f.app,
                &"www.shop.test".parse().unwrap(),
                &"shop.test".parse().unwrap(),
            )
            .await
            .unwrap();

        let built = routes(f.database.served_domains().await.unwrap(), Mode::Private).unwrap();
        let table = RouteTable::new(1, built).unwrap();

        let target = table
            .routes()
            .iter()
            .find_map(|route| table.redirect_target(route))
            .unwrap();
        assert_eq!(target.as_str(), "shop.test");
    }

    #[tokio::test]
    async fn the_panel_certificate_goes_to_the_proxy_only_in_public_mode() {
        let f = fixture().await;
        let shop = f.add_domain("shop.test").await;
        let panel = f
            .database
            .set_panel_domain(&owner(), &"panel.test".parse().unwrap())
            .await
            .unwrap();
        f.certify(shop, 1).await;
        f.certify(panel.id, 1).await;
        let mut proxy = FakeProxy::start(Vec::new());
        let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
        let changed = RoutesChanged::default().subscribe();

        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts(), ["shop.test"]);

        go_public(&f).await;
        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts(), ["shop.test", "panel.test"]);
    }

    #[tokio::test]
    async fn an_empty_list_is_sent_too_so_the_proxy_forgets_old_certificates() {
        let f = fixture().await;
        let mut proxy = FakeProxy::start(Vec::new());
        let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);

        let changed = RoutesChanged::default().subscribe();
        proxy.round(&mut sender, &f.database, &changed).await;

        assert_eq!(proxy.certificates().lists, [Vec::new()]);
    }

    #[tokio::test]
    async fn a_waiting_change_goes_before_the_certificates_still_to_send() {
        let (f, _, mut proxy, mut sender) = two_certificates().await;
        let routes = RoutesChanged::default();
        let mut changed = routes.subscribe();
        routes.notify();

        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts(), ["a.test"]);
        changed.mark_unchanged();
        proxy.round(&mut sender, &f.database, &changed).await;

        assert_eq!(proxy.puts(), ["a.test", "b.test"]);
    }

    #[tokio::test]
    async fn a_certificate_of_no_use_is_warned_about_once_and_holds_up_no_other() {
        let log = rakitra_testkit::log::capture();
        let (f, [first, _], mut proxy, _) = two_certificates().await;
        // The sender has no key 2, and the proxy refuses the next one.
        let sealed_elsewhere = f.certify(first, 2).await;
        let third = f.add_domain("c.test").await;
        f.certify(third, 1).await;
        let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
        proxy
            .certificates()
            .put_answers
            .push_back(ProxyResponse::Refused);
        let changed = RoutesChanged::default().subscribe();

        let wait = proxy.round(&mut sender, &f.database, &changed).await;
        proxy.round(&mut sender, &f.database, &changed).await;

        assert_eq!(wait, TOLD.period);
        assert_eq!(proxy.puts(), ["b.test", "c.test"]);
        let text = log.text();
        assert_eq!(text.matches("does not open").count(), 1, "{text}");
        assert!(text.contains(&sealed_elsewhere.to_string()), "{text}");
        assert_eq!(text.matches("refused this certificate").count(), 1);
        assert_eq!(sender.unusable.len(), 2);

        // A new certificate for the domain is tried, and the old id goes.
        f.certify(first, 1).await;
        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts(), ["b.test", "c.test", "a.test"]);
        assert_eq!(sender.unusable.len(), 1);
    }

    #[tokio::test]
    async fn a_certificate_the_proxy_cannot_store_holds_up_no_other() {
        let log = rakitra_testkit::log::capture();
        let (f, _, mut proxy, mut sender) = two_certificates().await;
        let failed = [ProxyResponse::Failed, ProxyResponse::Stored];
        proxy.certificates().put_answers.extend(failed);
        let changed = RoutesChanged::default().subscribe();

        let failing = proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts(), ["a.test", "b.test"]);
        let stored = proxy.round(&mut sender, &f.database, &changed).await;

        // Only the one that failed is sent again.
        assert_eq!(proxy.puts(), ["a.test", "b.test", "a.test"]);
        assert_eq!((failing, stored), (TOLD.first_retry, TOLD.period));
        let text = log.text();
        assert!(text.contains("could not store 1 of them"), "{text}");
    }

    #[tokio::test]
    async fn a_failed_certificate_is_passed_over_even_while_changes_wait() {
        let (f, _, mut proxy, mut sender) = two_certificates().await;
        let third = f.add_domain("c.test").await;
        f.certify(third, 1).await;
        let answers = [ProxyResponse::Failed, ProxyResponse::Stored];
        proxy.certificates().put_answers.extend(answers);
        let routes = RoutesChanged::default();
        let changed = routes.subscribe();
        routes.notify();

        let wait = proxy.round(&mut sender, &f.database, &changed).await;

        // The change ends the round only once one certificate got through.
        assert_eq!(proxy.puts(), ["a.test", "b.test"]);
        assert_eq!(wait, TOLD.first_retry);
    }

    #[tokio::test]
    async fn a_round_ends_after_many_certificates_in_a_row_failed() {
        let f = fixture().await;
        for n in 0..FAILED_PUTS + 2 {
            let domain = f.add_domain(&format!("{n:02}.test")).await;
            f.certify(domain, 1).await;
        }
        let mut proxy = FakeProxy::start(Vec::new());
        let mut sender = Sender::new(proxy.link(), ring(&[1]), TOLD);
        let changed = RoutesChanged::default().subscribe();

        // One that is stored in between starts the count again.
        let failed = |n| vec![ProxyResponse::Failed; n];
        proxy
            .certificates()
            .put_answers
            .extend([failed(1), vec![ProxyResponse::Stored], failed(FAILED_PUTS)].concat());
        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts().len(), FAILED_PUTS + 2);

        // One is stored, so nine are missing; the last is not tried.
        let answers = failed(FAILED_PUTS);
        proxy.certificates().put_answers.extend(answers);
        proxy.round(&mut sender, &f.database, &changed).await;
        assert_eq!(proxy.puts().len(), 2 * FAILED_PUTS + 2);
    }

    #[tokio::test]
    async fn failing_certificates_do_not_slow_the_route_table_down() {
        let f = fixture().await;
        let domain = f.add_domain("a.test").await;
        f.certify(domain, 1).await;
        let mut proxy = FakeProxy::start(vec![
            Answer::Applied,
            Answer::Applied,
            Answer::Failed,
            Answer::Failed,
            Answer::Applied,
            Answer::Failed,
        ]);
        let mut sender = Sender::new(proxy.link(), ring(&[1]), PACE);
        let failed = vec![ProxyResponse::Failed; 3];
        proxy.certificates().put_answers.extend(failed);
        let changed = RoutesChanged::default().subscribe();

        let mut waits = Vec::new();
        for _ in 0..6 {
            let wait = proxy.round(&mut sender, &f.database, &changed).await;
            waits.push(wait.as_secs());
        }

        // Certificates wait 1, 2, 4 s; the table starts at 1 s each time.
        assert_eq!(waits, [1, 2, 1, 2, 4, 1]);
    }

    #[tokio::test]
    async fn a_failure_about_certificates_is_tried_again_and_warned_about_once() {
        let log = rakitra_testkit::log::capture();
        let (f, _, mut proxy, mut sender) = two_certificates().await;
        let changed = RoutesChanged::default().subscribe();
        let unknown = ProxyResponse::Certificates {
            missing: vec!["other.test".parse().unwrap()],
        };
        let both = [ProxyResponse::Failed, ProxyResponse::Stored];
        let both_puts = both.clone();
        {
            let mut certificates = proxy.certificates();
            certificates.list_answers.extend(both);
            certificates.list_answers.push_back(unknown);
            certificates.put_answers.extend(both_puts);
            certificates.put_answers.push_back(ProxyResponse::Status {
                revision: None,
                routes: 0,
            });
        }

        for _ in 0..5 {
            let wait = proxy.round(&mut sender, &f.database, &changed).await;
            assert_eq!(wait, TOLD.first_retry);
        }
        let wait = proxy.round(&mut sender, &f.database, &changed).await;

        assert_eq!(wait, TOLD.period);
        let text = log.text();
        let warned = "sending the certificates to rakitra-proxy failed; trying again";
        assert_eq!(text.matches(warned).count(), 1, "{text}");
        for (reason, times) in [
            ("could not check them", 1),
            ("answered about something else", 2),
            ("it was not told about", 1),
            ("could not store 1 of them", 1),
            ("rakitra-proxy has the certificates again", 1),
        ] {
            assert_eq!(text.matches(reason).count(), times, "{reason}: {text}");
        }
        assert!(!text.contains("the route table to rakitra-proxy failed"));
    }

    #[tokio::test]
    async fn a_certificate_replaced_since_the_list_waits_for_the_next_round() {
        let (f, _, proxy, mut sender) = two_certificates().await;
        let mut gone = f.database.certificates().await.unwrap().remove(0);
        gone.id = CertificateId::generate();

        sender.put(&f.database, &gone).await.unwrap();

        assert_eq!(proxy.puts(), Vec::<String>::new());
        assert!(sender.unusable.is_empty());
    }

    #[tokio::test]
    async fn a_database_that_fails_gives_up_no_certificate() {
        let (f, _, proxy, mut sender) = two_certificates().await;
        let certificate = f.database.certificates().await.unwrap().remove(0);
        f.database.clone().close().await.unwrap();

        let put = sender.put(&f.database, &certificate).await.unwrap_err();
        let changed = RoutesChanged::default().subscribe();
        let listed = sender.send_certificates(&f.database, &changed).await;

        assert!(format!("{put:#}").contains("reading a certificate"));
        assert!(format!("{:#}", listed.unwrap_err()).contains("reading the certificates"));
        assert!(sender.unusable.is_empty());
        assert_eq!(proxy.certificates().lists.len(), 0);
    }

    #[tokio::test]
    async fn the_longest_list_and_the_longest_certificate_fit_one_frame() {
        let label = "a".repeat(63);
        let longest = |n: usize| -> DomainHost {
            let tail = "a".repeat(59);
            format!("*.{n:0>63}.{label}.{label}.{tail}")
                .parse()
                .unwrap()
        };
        // As many as the server can have domains.
        let entries: Vec<_> = (0..MAX_DOMAINS)
            .map(|n| CertificateEntry {
                host: longest(n),
                id: CertificateId::generate(),
            })
            .collect();
        let put = PutCertificate {
            host: longest(0),
            id: CertificateId::generate(),
            // A line end takes two bytes in JSON.
            chain: ChainPem::try_from("\n".repeat(MAX_CHAIN_PEM_LEN)).unwrap(),
            key: KeyPem::try_from(Zeroizing::new("\n".repeat(MAX_KEY_PEM_LEN))).unwrap(),
        };
        for request in [
            ProxyRequest::Certificates(CertificateList::try_from(entries).unwrap()),
            ProxyRequest::PutCertificate(put),
        ] {
            let request = Envelope::new(RequestId::generate(), request);
            let mut frame = Vec::new();
            send(&mut frame, &request, proxy_limits()).await.unwrap();
            assert!(frame.len() > 2 * MAX_CHAIN_PEM_LEN, "{}", frame.len());
        }
    }
}
