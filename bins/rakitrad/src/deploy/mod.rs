//! The deploy engine (ADR 0011): works through each app's queue, one
//! deployment at a time, builds what it is given (ADR 0012), and recovers
//! from a deployment cut short.
//!
//! The database decides; disk and systemd follow it. Everything before the
//! switch to live fails cleanly when it goes wrong, and everything after it
//! is done again by [`Deployer::recover`] when it was cut short. Disk work
//! runs on the blocking pool, so a large release tree never stalls the API.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use crate::fleet::{CallError, Fleet};
use crate::proxy_routes::RoutesChanged;
use anyhow::Context as _;
use rakitra_build::{CopyLimits, Toolchain, Toolchains};
use rakitra_core::{
    AppId, AppName, AppPort, ContainerEngine, DeploymentId, EnvVarName, HealthPath, ImageDigest,
    ImageRef, LogCursor, LogLines, ReleaseId, ReleasePath, ServerId, ServerName,
};
use rakitra_crypto::Keyring;
use rakitra_db::{
    Actor, App, AppCleanup, Database, DbError, Deployment, DeploymentFailure, DeploymentKind,
    DeploymentState, Failed, InstanceRole, ReleaseRun, ServerRole, SiteLive, StartCommand,
    StartProgram, WentLive,
};
use rakitra_ipc::helper::{
    BUILD_ANSWER_TIMEOUT, BuildSpec, BuildStep, ContainerUnitSpec, FetchSpec, GitAuth,
    HelperFailure, HelperRequest, HelperResponse, ImageBuild, ImageKeep, Program, SiteKeep,
    UnitSpec,
};
use rakitra_ipc::network::Network;
use rakitra_runtime::{
    AppLog, InstanceState, InstanceStatus, NativeDriver, RuntimeDriver, RuntimeError,
};
use tokio::sync::{Notify, Semaphore};
use tracing::{info, warn};

mod container;
pub(crate) mod env_file;
pub(crate) mod health;
pub(crate) mod layout;
mod network;
pub(crate) mod plan;
mod seat;
pub(crate) mod upload;

pub(crate) use layout::Layout;

/// How long a new instance has to become active.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long it must then stay active, without a restart, to go live: a
/// `Type=simple` service is active as soon as it is forked, even one that
/// crashes while it boots.
const SETTLE: Duration = Duration::from_secs(3);
/// How long to wait for the proxy to take the table with a switch.
const ACCEPT: Duration = Duration::from_secs(30);
/// How long the replaced instance stays up for the requests it still has.
const DRAIN: Duration = Duration::from_secs(10);

/// How often its status is read while it starts.
const POLL: Duration = Duration::from_millis(500);

/// How long a cleanup that failed waits before it is tried again, unless
/// the engine is woken sooner.
const CLEANUP_RETRY: Duration = Duration::from_secs(60);

/// How often recording a deployment's outcome is tried before the app's queue is left
/// waiting for the next start's recovery.
const RECORD_TRIES: u32 = 5;

/// How long after a start the queued deployments of a worker that has not
/// called back wait for it; its agent reconnects within a minute.
pub(crate) const WORKER_GRACE: Duration = Duration::from_secs(90);

/// How often a held deployment is looked at again.
const HELD_RECHECK: Duration = Duration::from_secs(1);

/// What came of [`Deployer::with_tries`].
#[derive(Debug)]
enum Tried<T> {
    /// Recorded, with what the database gave back.
    Done(T),
    /// The database says the deployment cannot fail now.
    Refused(DbError),
    /// Every try failed.
    GaveUp,
}

/// How often a build or fetch the helper is busy for asks again. The helper
/// is busy for a build or fetch `rakitrad` left when it stopped, or for
/// removing an app's data, and is free again within the answer timeout of
/// what it is busy with.
const BUILD_SLOT_POLL: Duration = Duration::from_secs(15);

/// How much of a fetched repository is copied into a deployment's source:
/// as much as the helper lets a fetch take.
const FETCH_LIMITS: CopyLimits = CopyLimits {
    // 1 GiB.
    max_bytes: 1_073_741_824,
    max_entries: 200_000,
};

/// How much of a build is copied into a release: `node_modules` included.
const RELEASE_LIMITS: CopyLimits = CopyLimits {
    // 2 GiB.
    max_bytes: 2_147_483_648,
    max_entries: 200_000,
};

/// A step that failed, with what the log says about it.
type Failure = (DeploymentFailure, String);

/// What building a deployment's source made.
enum Built {
    /// A program: its release and how to start it.
    Program(ReleaseId, StartCommand, Option<HealthPath>),
    /// A static site the helper published, and the folder of the source it
    /// serves.
    Site(ReleaseId, Option<ReleasePath>),
}

/// What going live changed.
enum Live {
    Program(WentLive),
    Site(SiteLive),
}

/// The runtime a [`Deployer`] drives: one type, so the engine's code is
/// built once, and the tests run the same code production does.
#[derive(Debug)]
pub(crate) enum Driver {
    /// Apps as systemd services, through `rakitra-helper`.
    Native(NativeDriver),
    /// A fake that records what it is asked.
    #[cfg(test)]
    Fake(Box<tests::FakeDriver>),
}

impl Driver {
    async fn prepare_app(&self, app: &AppName) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.prepare_app(app).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.prepare_app(app).await,
        }
    }

    async fn install_env(&self, app: &AppName) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.install_env(app).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.install_env(app).await,
        }
    }

    async fn write_instance(&self, spec: &UnitSpec) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.write_instance(spec).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.write_instance(spec).await,
        }
    }

    async fn start(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.start(app, port).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.start(app, port).await,
        }
    }

    async fn stop(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.stop(app, port).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.stop(app, port).await,
        }
    }

    async fn remove_instance(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.remove_instance(app, port).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.remove_instance(app, port).await,
        }
    }

    async fn remove_app(&self, app: &AppName) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.remove_app(app).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.remove_app(app).await,
        }
    }

    async fn pull_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        image: &ImageRef,
    ) -> Result<ImageDigest, RuntimeError> {
        match self {
            Self::Native(driver) => driver.pull_image(app, engine, image).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.pull_image(app, engine, image).await,
        }
    }

    async fn build_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        deployment: DeploymentId,
        build: &ImageBuild,
    ) -> Result<ImageDigest, RuntimeError> {
        match self {
            Self::Native(driver) => driver.build_image(app, engine, deployment, build).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.build_image(app, engine, deployment, build).await,
        }
    }

    async fn write_container(&self, spec: &ContainerUnitSpec) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.write_container(spec).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.write_container(spec).await,
        }
    }

    async fn remove_images(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        keep: ImageKeep,
    ) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.remove_images(app, engine, keep).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.remove_images(app, engine, keep).await,
        }
    }

    async fn build(&self, spec: &BuildSpec) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.build(spec).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.build(spec).await,
        }
    }

    async fn fetch_git(&self, spec: &FetchSpec) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.fetch_git(spec).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.fetch_git(spec).await,
        }
    }

    async fn publish_site(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        dir: Option<&ReleasePath>,
    ) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.publish_site(app, deployment, release, dir).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.publish_site(app, deployment, release, dir).await,
        }
    }

    async fn remove_site(&self, release: ReleaseId) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.remove_site(release).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.remove_site(release).await,
        }
    }

    async fn prune_sites(&self, keep: SiteKeep) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.prune_sites(keep).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.prune_sites(keep).await,
        }
    }

    async fn apply_connections(&self, network: Network) -> Result<(), RuntimeError> {
        match self {
            Self::Native(driver) => driver.apply_connections(network).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.apply_connections(network).await,
        }
    }

    async fn status(&self, app: &AppName, port: AppPort) -> Result<InstanceStatus, RuntimeError> {
        match self {
            Self::Native(driver) => driver.status(app, port).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.status(app, port).await,
        }
    }

    /// One health check of the instance on `port` (ADR 0021). A port that
    /// is `published` for a container is accepted on by Podman's forwarder,
    /// whether or not anything listens behind it.
    async fn check(
        &self,
        port: AppPort,
        path: Option<&HealthPath>,
        published: bool,
    ) -> Result<(), String> {
        let address = (Ipv4Addr::LOCALHOST, port.get()).into();
        match self {
            Self::Native(_) if published && path.is_none() => {
                health::check_published(address).await
            }
            Self::Native(_) => health::check(address, path).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.check(port, path, published),
        }
    }

    async fn logs(
        &self,
        app: &AppName,
        after: Option<LogCursor>,
        max: LogLines,
    ) -> Result<AppLog, RuntimeError> {
        match self {
            Self::Native(driver) => driver.logs(app, after, max).await,
            #[cfg(test)]
            Self::Fake(driver) => driver.logs(app, after, max).await,
        }
    }
}

/// Logs a step that failed, and says whether it went through. Steps after
/// going live, and recovery's, are done again by the next recovery, so a
/// failure there stops nothing.
fn log_failure<E: std::fmt::Display>(what: &str, outcome: Result<(), E>) -> bool {
    match outcome {
        Ok(()) => true,
        Err(error) => {
            warn!(error = format!("{error:#}"), "{what} failed");
            false
        }
    }
}

/// What the API holds of the deploy engine: a way to wake it, for a queued
/// deployment or a deleted app to clean up after, and the engine itself,
/// which receives uploads.
#[derive(Debug, Clone)]
pub(crate) struct Deploys {
    wake: Arc<Notify>,
    /// `None` when there is no engine: uploads are refused then.
    engine: Option<Arc<Deployer>>,
    /// Bounds the uploads under way ([`upload::MAX_UPLOADS`]).
    uploads: Arc<Semaphore>,
}

impl Deploys {
    /// A handle on no engine: waking does nothing and uploads are refused.
    /// For tests that do not deploy.
    pub(crate) fn detached() -> Self {
        Self {
            wake: Arc::new(Notify::new()),
            engine: None,
            uploads: upload::upload_slots(),
        }
    }

    /// A handle whose waking a test can watch.
    #[cfg(test)]
    pub(crate) fn for_tests() -> (Self, Arc<Notify>) {
        let wake = Arc::new(Notify::new());
        (
            Self {
                wake: Arc::clone(&wake),
                engine: None,
                uploads: upload::upload_slots(),
            },
            wake,
        )
    }

    /// A handle on an engine that drives a fake runtime, with its apps
    /// under `root`, and the signal its waking sends.
    #[cfg(test)]
    pub(crate) fn with_fake_engine(
        database: rakitra_db::Database,
        root: &std::path::Path,
    ) -> (Self, Arc<Notify>) {
        let engine = Arc::new(tests::fake_engine(database, root));
        (engine.handle(), Arc::clone(&engine.wake))
    }

    /// Wakes the engine: a deployment was queued or an app deleted.
    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Has the engine apply the connection rules again.
    pub(crate) fn network_changed(&self) {
        if let Some(engine) = &self.engine {
            engine.network_wake.notify_one();
        }
    }

    /// Reads at most `max` entries of `app`'s log after `after`, or its
    /// last ones, through the engine's runtime. `None` when there is no
    /// engine, and so no runtime to read from.
    pub(crate) async fn logs(
        &self,
        app: &AppName,
        after: Option<LogCursor>,
        max: LogLines,
    ) -> Option<Result<AppLog, RuntimeError>> {
        let engine = self.engine.as_ref()?;
        let seat = engine.seat_named(app).await;
        Some(seat.logs(app, after, max).await)
    }

    /// Asks the helper of the worker `name`. `Away` without a channel to
    /// workers.
    pub(crate) async fn ask_worker(
        &self,
        name: &ServerName,
        request: HelperRequest,
        timeout: Duration,
    ) -> Result<HelperResponse, CallError> {
        let fleet = self
            .engine
            .as_ref()
            .and_then(|engine| engine.fleet.as_ref());
        match fleet {
            Some(fleet) => fleet.ask(name, request, timeout).await,
            None => Err(CallError::Away),
        }
    }

    /// The fake runtime of an engine [`Self::with_fake_engine`] made.
    #[cfg(test)]
    pub(crate) fn fake_driver(&self) -> &tests::FakeDriver {
        match self.engine.as_deref().map(|engine| &engine.driver) {
            Some(Driver::Fake(fake)) => fake,
            _ => unreachable!("only a fake engine's handle is asked"),
        }
    }
}

/// Runs deployments with a runtime driver.
#[derive(Debug)]
pub(crate) struct Deployer {
    database: Database,
    /// Opens a private repository's token for its fetch.
    keyring: Arc<Keyring>,
    driver: Driver,
    layout: Layout,
    /// The pinned toolchains, or `None` on an architecture none is pinned
    /// for.
    toolchains: Option<Toolchains>,
    actor: Actor,
    wake: Arc<Notify>,
    patience: Duration,
    settle: Duration,
    poll: Duration,
    retry: Duration,
    accept: Duration,
    drain: Duration,
    /// The upload slots every handle shares.
    uploads: Arc<Semaphore>,
    /// Told whenever an app switches, so the proxy follows; `None` without
    /// a proxy to send tables to, and then there is nothing to wait for.
    routes: Option<RoutesChanged>,
    /// The channel to the workers, or `None` when main takes none: then
    /// every app is at home.
    fleet: Option<Arc<Fleet>>,
    /// Until then an app on a worker that is away keeps its queue: a
    /// restart of main drops every channel, and the workers take a while to
    /// come back.
    grace_ends: tokio::time::Instant,
    /// Told when the connection rules of a server may have changed.
    network_wake: Notify,
    /// Lets one send of rules run at a time.
    network_turn: Semaphore,
    /// The rules each server was last sent.
    networks_sent: std::sync::Mutex<BTreeMap<ServerId, Network>>,
}

/// Runs `work` on the layout on the blocking pool.
async fn on_disk<T, F>(layout: &Layout, work: F) -> anyhow::Result<T>
where
    F: FnOnce(&Layout) -> anyhow::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let layout = layout.clone();
    tokio::task::spawn_blocking(move || work(&layout)).await?
}

/// Removes a unit left on `port`, of this app or of one since deleted. It
/// may still run there when removing it failed after the database let the
/// port go, and starting would reuse it. Whether there was one.
async fn clear_port(seat: &seat::Seat<'_>, port: AppPort) -> Result<bool, Failure> {
    let units = seat.units().await.map_err(|e| {
        (
            DeploymentFailure::StartFailed,
            format!("listing units: {e:#}"),
        )
    })?;
    let mut cleared = false;
    for (owner, port) in units.into_iter().filter(|(_, used)| *used == port) {
        seat.remove_instance(&owner, port).await.map_err(|e| {
            (
                DeploymentFailure::HelperFailed,
                format!("removing a unit left on the port: {e}"),
            )
        })?;
        cleared = true;
    }
    Ok(cleared)
}

impl Deployer {
    /// An engine that records its changes as `rakitrad` from `deploy`.
    pub(crate) fn new(
        database: Database,
        keyring: Arc<Keyring>,
        driver: Driver,
        layout: Layout,
    ) -> anyhow::Result<Self> {
        let toolchains = plan::pinned_toolchains(&layout);
        Ok(Self {
            database,
            keyring,
            driver,
            layout,
            toolchains,
            actor: Actor::new("rakitrad", "deploy")?,
            wake: Arc::new(Notify::new()),
            patience: PATIENCE,
            settle: SETTLE,
            poll: POLL,
            retry: CLEANUP_RETRY,
            accept: ACCEPT,
            drain: DRAIN,
            uploads: upload::upload_slots(),
            routes: None,
            fleet: None,
            grace_ends: tokio::time::Instant::now(),
            network_wake: Notify::new(),
            network_turn: Semaphore::new(1),
            networks_sent: std::sync::Mutex::new(BTreeMap::new()),
        })
    }

    /// The same engine, telling `routes` whenever an app switches.
    pub(crate) fn with_routes(self, routes: Option<RoutesChanged>) -> Self {
        Self { routes, ..self }
    }

    /// The same engine, reaching workers through `fleet`.
    pub(crate) fn with_fleet(self, fleet: Option<Arc<Fleet>>) -> Self {
        Self { fleet, ..self }
    }

    /// The same engine, waiting `grace` from now for workers to call back
    /// before it gives up on their queued deployments.
    pub(crate) fn with_worker_grace(self, grace: Duration) -> Self {
        Self {
            grace_ends: tokio::time::Instant::now()
                .checked_add(grace)
                .unwrap_or_else(tokio::time::Instant::now),
            ..self
        }
    }

    /// Whether `app`'s deployments wait for its worker to call back. An app
    /// that cannot be read does not: running it says what is wrong.
    async fn awaits_worker(&self, app: AppId) -> bool {
        let Some(fleet) = &self.fleet else {
            return false;
        };
        if tokio::time::Instant::now() >= self.grace_ends {
            return false;
        }
        let Ok(Some(app)) = self.database.app(app).await else {
            return false;
        };
        matches!(
            self.database.server(app.server_id).await,
            Ok(Some(server))
                if server.role == ServerRole::Worker && !fleet.is_connected(&server.name)
        )
    }

    /// The engine's hands where `app` lives.
    async fn seat_of(&self, app: &App) -> Result<seat::Seat<'_>, DbError> {
        self.seat_on(app.server_id).await
    }

    /// The engine's hands on the server `id`.
    async fn seat_on(&self, id: ServerId) -> Result<seat::Seat<'_>, DbError> {
        let place = match self.database.server(id).await? {
            Some(server) if server.role == ServerRole::Worker => seat::Place::Worker {
                id: server.id,
                name: server.name,
            },
            _ => seat::Place::Home,
        };
        Ok(seat::Seat::new(self, place, self.fleet.as_ref()))
    }

    /// The engine's hands where the app named `app` lives. An app the
    /// database does not know any more, and one it cannot read, count as
    /// at home: that is where what is left of a deleted app is looked for.
    async fn seat_named(&self, app: &AppName) -> seat::Seat<'_> {
        match self.database.app_by_name(app).await {
            Ok(Some(found)) => match self.seat_of(&found).await {
                Ok(seat) => return seat,
                Err(error) => warn!(%error, %app, "reading the app's server failed"),
            },
            Ok(None) => {}
            Err(error) => warn!(%error, %app, "reading the app failed"),
        }
        seat::Seat::new(self, seat::Place::Home, self.fleet.as_ref())
    }

    /// The engine's hands where a deleted app ran. `None` when that cannot
    /// be read: cleaning at home instead would free the name while the app
    /// still runs on its worker.
    async fn seat_of_cleanup(&self, cleanup: &AppCleanup) -> Option<seat::Seat<'_>> {
        let Some(id) = cleanup.server_id else {
            return Some(self.seat_named(&cleanup.name).await);
        };
        let place = match self.database.server(id).await {
            Ok(Some(server)) if server.role == ServerRole::Worker => seat::Place::Worker {
                id: server.id,
                name: server.name,
            },
            Ok(_) => seat::Place::Home,
            Err(error) => {
                warn!(%error, app = %cleanup.name, "reading the app's server failed");
                return None;
            }
        };
        Some(seat::Seat::new(self, place, self.fleet.as_ref()))
    }

    /// The handle the API holds.
    pub(crate) fn handle(self: &Arc<Self>) -> Deploys {
        Deploys {
            wake: Arc::clone(&self.wake),
            engine: Some(Arc::clone(self)),
            uploads: Arc::clone(&self.uploads),
        }
    }

    /// Recovers, then cleans up after deleted apps and works through the
    /// queues, waiting to be woken in between, for ever. Recovery runs here
    /// rather than before the API opens, because it may wait on the helper;
    /// nothing is deployed before it is done.
    pub(crate) async fn work(self: Arc<Self>) {
        tokio::join!(self.run_deployments(), self.keep_networks());
    }

    async fn run_deployments(&self) {
        self.recover().await;
        loop {
            // Deployments first: a cleanup stuck on the helper must not
            // hold them up.
            let held = self.drain().await;
            let clean = self.clean_up().await;
            if held {
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = tokio::time::sleep(HELD_RECHECK) => {}
                }
            } else if clean {
                self.wake.notified().await;
            } else {
                // Some cleanup is left: try again after a while, or sooner
                // when woken.
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = tokio::time::sleep(self.retry) => {}
                }
            }
        }
    }

    /// Cleans up after each deleted app still in `app_cleanups`, and frees
    /// its name and ports once everything of it is gone; whether none is
    /// left. One that fails stays for the next try.
    pub(crate) async fn clean_up(&self) -> bool {
        let cleanups = match self.database.app_cleanups().await {
            Ok(cleanups) => cleanups,
            Err(error) => {
                warn!(%error, "reading the apps to clean up after failed");
                return false;
            }
        };
        let mut all = true;
        if !cleanups.is_empty() {
            self.network_wake.notify_one();
        }
        for cleanup in cleanups {
            let name = cleanup.name.clone();
            all &= self.forget(cleanup).await
                && log_failure(
                    &format!("freeing the name {name}"),
                    self.database.finish_app_cleanup(&self.actor, &name).await,
                );
        }
        all
    }

    /// Removes what runs on the server of a deleted app: units left of it,
    /// its data, env file and user (through the helper), its directory and
    /// its staged env file, on the server it ran on. Whether all of it went.
    async fn forget(&self, cleanup: AppCleanup) -> bool {
        let app = &cleanup.name;
        info!(%app, "cleaning up after a deleted app");
        let Some(seat) = self.seat_of_cleanup(&cleanup).await else {
            return false;
        };
        let mut done = match seat.units().await {
            Ok(units) => {
                let mut all = true;
                for (_, port) in units.into_iter().filter(|(owner, _)| owner == app) {
                    // Not `remove_instance`: the app's row is gone, so only
                    // the cleanup's seat knows which server it ran on.
                    all &= log_failure(
                        &format!("removing instance {app} on port {}", port.get()),
                        seat.remove_instance(app, port).await,
                    );
                }
                all
            }
            Err(error) => log_failure("listing units", Err::<(), _>(error)),
        };
        done &= log_failure(
            &format!("removing {app}'s data and user"),
            seat.remove_app(app).await,
        );
        done &= log_failure(
            &format!("removing {app}'s directories"),
            seat.remove_app_dirs(app).await,
        );
        self.resend_networks();
        done
    }

    /// Runs queued deployments until none can start; whether some are held
    /// for a worker that has not called back yet.
    pub(crate) async fn drain(&self) -> bool {
        loop {
            let queued = match self.database.deployments_in(DeploymentState::Queued).await {
                Ok(queued) => queued,
                Err(error) => {
                    warn!(%error, "reading the deployment queue failed");
                    return false;
                }
            };
            let apps: BTreeSet<_> = queued.iter().map(|d| d.app_id).collect();
            let mut ran = false;
            let mut held = false;
            for app in apps {
                if self.awaits_worker(app).await {
                    held = true;
                    continue;
                }
                match self.database.take_queued_deployment(app).await {
                    Ok(Some(deployment)) => {
                        self.run(&deployment).await;
                        ran = true;
                    }
                    Ok(None) => {}
                    Err(error) => warn!(%error, %app, "taking a queued deployment failed"),
                }
            }
            if !ran {
                return held;
            }
        }
    }

    /// Runs one taken deployment to live or failed.
    async fn run(&self, deployment: &Deployment) {
        info!(deployment = %deployment.id, "deploying");
        let outcome = match deployment.state {
            DeploymentState::Building => match self.build(deployment).await {
                Ok(built) => self.start(&built).await,
                Err(failure) => Err(failure),
            },
            DeploymentState::Starting => self.start(deployment).await,
            // Taking a queued deployment gives one of the two above.
            state => Err((
                DeploymentFailure::StartFailed,
                format!("a deployment that is {state:?} is not at work"),
            )),
        };
        match outcome {
            Ok((app, Live::Program(went))) => {
                info!(deployment = %deployment.id, port = went.live.port.get(), "switching");
                self.after_live(&app, &went).await;
            }
            Ok((app, Live::Site(site))) => {
                info!(deployment = %deployment.id, "switching to a static site");
                self.after_site_live(&app.name, &site).await;
            }
            Err(failure) => self.fail(deployment, failure).await,
        }
    }

    /// Builds a deployment's source into a new release and records it; the
    /// deployment, now starting. The source goes whatever happens.
    async fn build(&self, deployment: &Deployment) -> Result<Deployment, Failure> {
        let app = match self.database.app(deployment.app_id).await {
            Ok(Some(app)) => app,
            Ok(None) => return Err(build_failed("reading the app", &"it is gone")),
            Err(error) => return Err(build_failed("reading the app", &error)),
        };
        let seat = self
            .seat_of(&app)
            .await
            .map_err(|e| build_failed("reading the app's server", &e))?;
        // A container app is built into an image, or pulled: either way the
        // image is the release.
        if let Some(container) = app.runtime.container()
            && deployment.kind != DeploymentKind::Image
        {
            return if container.compose {
                self.build_services_release(&seat, &app, deployment).await
            } else {
                self.build_image_release(&seat, &app, deployment).await
            };
        }
        let built = match deployment.kind {
            DeploymentKind::Git => match self.fetch_source(&seat, &app, deployment.id).await {
                Ok(()) => self.build_source(&seat, &app, deployment.id).await,
                Err(failure) => Err(failure),
            },
            // There is no source: the image is the release.
            DeploymentKind::Image => return self.pull_release(&seat, &app, deployment).await,
            _ => self.build_source(&seat, &app, deployment.id).await,
        };
        self.remove_source(&seat, &app.name, deployment.id).await;
        match built? {
            Built::Program(release, start, health) => match self
                .database
                .release_built(&self.actor, deployment.id, release, &start, health.as_ref())
                .await
            {
                Ok((starting, _)) => Ok(starting),
                Err(error) => {
                    self.remove_releases(&app.name, vec![release]).await;
                    Err(build_failed("recording the release", &error))
                }
            },
            Built::Site(release, dir) => match self
                .database
                .site_built(&self.actor, deployment.id, release, dir)
                .await
            {
                Ok((starting, _)) => Ok(starting),
                Err(error) => {
                    self.remove_sites(&[release]).await;
                    Err(build_failed("recording the release", &error))
                }
            },
        }
    }

    /// Has the helper fetch the app's Git source, as it is now, and copies
    /// the fetch into the deployment's source (ADR 0011, amendment 3.5c).
    async fn fetch_source(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: DeploymentId,
    ) -> Result<(), Failure> {
        let what = "reading the Git source";
        let (source, auth) = match self.database.git_fetch(&self.keyring, app.id).await {
            Ok(Some(found)) => found,
            Ok(None) => return Err(build_failed(what, &"the app has none")),
            // Never the token itself: only that it cannot be opened.
            Err(DbError::Crypto(_)) => {
                return Err(build_failed(
                    "opening the repository's token",
                    &"no loaded key opens the stored token; set the token again",
                ));
            }
            Err(error) => return Err(build_failed(what, &error)),
        };
        let spec = FetchSpec {
            app: app.name.clone(),
            deployment,
            url: source.url,
            branch: source.branch,
            auth: auth.map(|auth| GitAuth {
                username: auth.username,
                token: auth.token,
            }),
        };
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        info!(app = %app.name, %deployment, "fetching the repository");
        // The helper's one slot may be held by a build of any app, the
        // longest work it does: a fetch waits as long as a build would.
        self.when_free(&app.name, BUILD_ANSWER_TIMEOUT, || seat.fetch_git(&spec))
            .await
            .map_err(|error| match error {
                RuntimeError::Refused(HelperFailure::FetchFailed) => build_failed(
                    "fetching the repository",
                    &"the fetch failed; its log is in the journal",
                ),
                error => helper_failed("fetching the repository", &error),
            })?;
        seat.copy_fetch(&app.name, deployment, &FETCH_LIMITS)
            .await
            .map_err(|e| build_failed("copying the repository", &format!("{e:#}")))
    }

    /// Detects the project in the source, installs its toolchain, has the
    /// helper build it, and copies the build into a new release: its id
    /// and how to start it.
    async fn build_source(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: DeploymentId,
    ) -> Result<Built, Failure> {
        let planned = seat.plan(&app.name, deployment).await?;
        self.build_planned(seat, app, deployment, planned).await
    }

    /// Carries out a plan: publishes the site, copies the binary, or has
    /// the helper build the program and copies the build into a release.
    async fn build_planned(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: DeploymentId,
        planned: plan::Planned,
    ) -> Result<Built, Failure> {
        let (spec, start, health) = match planned {
            plan::Planned::Site { dir } => {
                return self.publish_site(seat, app, deployment, dir).await;
            }
            plan::Planned::Binary { start, health } => {
                return self
                    .copy_binary(seat, &app.name, deployment, start)
                    .await
                    .map(|(release, start)| Built::Program(release, start, health));
            }
            plan::Planned::Program {
                build,
                start,
                health,
            } => (build, start, health),
        };
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        info!(app = %app.name, %deployment, "building");
        self.when_free(&app.name, BUILD_ANSWER_TIMEOUT, || seat.build(&spec))
            .await
            .map_err(|error| match error {
                RuntimeError::Refused(HelperFailure::BuildFailed) => build_failed(
                    "building",
                    &"a build step failed; its log is in the journal",
                ),
                error => helper_failed("building", &error),
            })?;
        let release = ReleaseId::generate();
        seat.copy_build(&app.name, release, &RELEASE_LIMITS)
            .await
            .map_err(|e| build_failed("copying the build", &format!("{e:#}")))?;
        Ok(Built::Program(release, start, health))
    }

    /// Has the helper copy a static site's public folder to where the proxy
    /// serves it (ADR 0020): no build, no toolchain, no process.
    async fn publish_site(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: DeploymentId,
        dir: Option<ReleasePath>,
    ) -> Result<Built, Failure> {
        let release = ReleaseId::generate();
        info!(app = %app.name, %deployment, %release, "publishing a static site");
        let published = seat
            .publish_site(&app.name, deployment, release, dir.as_ref())
            .await;
        if published.is_err() {
            // A copy that timed out may still have left its folder.
            self.remove_sites(&[release]).await;
        }
        published.map_err(|error| match error {
            RuntimeError::Refused(HelperFailure::SiteInvalid) => build_failed(
                "publishing the site",
                &"it holds something a site may not: a link, a device or a hard link",
            ),
            RuntimeError::Refused(HelperFailure::SiteTooLarge) => {
                build_failed("publishing the site", &"it is too large")
            }
            error => helper_failed("publishing the site", &error),
        })?;
        Ok(Built::Site(release, dir))
    }

    /// Copies a finished program's source into a new release, with no build
    /// and no toolchain (ADR 0013): its id and how to start it.
    async fn copy_binary(
        &self,
        seat: &seat::Seat<'_>,
        app: &AppName,
        deployment: DeploymentId,
        start: StartCommand,
    ) -> Result<(ReleaseId, StartCommand), Failure> {
        seat.prepare_app(app)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        let release = ReleaseId::generate();
        seat.copy_source(app, deployment, release, &RELEASE_LIMITS)
            .await
            .map_err(|e| build_failed("copying the program", &format!("{e:#}")))?;
        Ok((release, start))
    }

    /// Removes a deployment's source, logging a failure; recovery removes
    /// it otherwise.
    async fn remove_source(&self, seat: &seat::Seat<'_>, app: &AppName, deployment: DeploymentId) {
        log_failure(
            &format!("removing the source of {deployment}"),
            seat.remove_source(app, deployment).await,
        );
    }

    /// Writes the env vars as they are now into the env file every start
    /// reads, rollbacks too (ADR 0015), and answers with their names: a
    /// container gets each by name.
    async fn install_env_file(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
    ) -> Result<Vec<EnvVarName>, Failure> {
        let start_failed = |what: &str, error: &dyn std::fmt::Display| {
            (DeploymentFailure::StartFailed, format!("{what}: {error}"))
        };
        let vars = self
            .database
            .env_values(&self.keyring, app.id)
            .await
            .map_err(|e| start_failed("opening the env vars", &e))?;
        let names = vars.iter().map(|(name, _)| name.clone()).collect();
        seat.stage_env(&app.name, vars)
            .await
            .map_err(|e| start_failed("staging the env file", &format!("{e:#}")))?;
        let installed = seat.install_env(&app.name).await;
        // The values stay open only in the file the helper installed.
        log_failure(
            &format!("removing {}'s staged env file", app.name),
            seat.remove_env(&app.name).await,
        );
        installed.map_err(|e| {
            (
                DeploymentFailure::HelperFailed,
                format!("installing the env file: {e}"),
            )
        })?;
        Ok(names)
    }

    /// Starts the next instance and switches to it.
    async fn start(&self, deployment: &Deployment) -> Result<(App, Live), Failure> {
        let start_failed = |what: &str, error: &dyn std::fmt::Display| {
            (DeploymentFailure::StartFailed, format!("{what}: {error}"))
        };
        let helper_failed = |what: &str, error: &dyn std::fmt::Display| {
            (DeploymentFailure::HelperFailed, format!("{what}: {error}"))
        };
        let app = match self.database.app(deployment.app_id).await {
            Ok(Some(app)) => app,
            Ok(None) => return Err(start_failed("reading the app", &"it is gone")),
            Err(error) => return Err(start_failed("reading the app", &error)),
        };
        let release = deployment
            .release_id
            .ok_or_else(|| start_failed("reading the release", &"none is named"))?;
        let release = match self.database.release(release).await {
            Ok(Some(release)) => release,
            Ok(None) => return Err(start_failed("reading the release", &"it is gone")),
            Err(error) => return Err(start_failed("reading the release", &error)),
        };
        let site = self
            .database
            .site_dir(release.id)
            .await
            .map_err(|e| start_failed("reading the release", &e))?;
        if site.is_some() {
            // Nothing to start: the proxy serves the files already there.
            let went = self.database.go_live_site(&self.actor, deployment.id).await;
            return match went {
                Ok(site) => Ok((app, Live::Site(site))),
                // The failure removes the release's files, a rollback's
                // excepted: its release is kept (see `fail`).
                Err(error) => Err(start_failed("going live", &error)),
            };
        }
        let health = self
            .database
            .release_health(release.id)
            .await
            .map_err(|e| start_failed("reading the release", &e))?;
        let seat = self
            .seat_of(&app)
            .await
            .map_err(|e| start_failed("reading the app's server", &e))?;
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        let names = self.install_env_file(&seat, &app).await?;
        let next = self
            .database
            .open_next_instance(deployment.id)
            .await
            .map_err(|e| start_failed("giving the instance a port", &e))?;
        if clear_port(&seat, next.port).await? {
            self.resend_networks();
        }
        // The rules come before the unit: an app that has some never
        // starts without them.
        let guarded = self
            .database
            .app_network(app.id)
            .await
            .map(|rules| rules.strict || !rules.connections.is_empty())
            .map_err(|e| start_failed("reading the app's connections", &e))?;
        match self.sync_network(app.server_id).await {
            Err(error) if guarded => {
                return Err(helper_failed(
                    "applying the connections",
                    &format!("{error:#}"),
                ));
            }
            outcome => {
                log_failure("applying the connections", outcome);
            }
        }
        let published = self
            .write_release_unit(&seat, &app, next.port, &release, names)
            .await?;
        // Two instances must not write one volume at once: the live one stops
        // first, and `resume_live` starts it again if this deployment fails.
        if matches!(&release.run, ReleaseRun::Services(services) if services.has_volumes())
            && let Some(live) = self
                .live_port(app.id)
                .await
                .map_err(|e| start_failed("reading the instances", &e))?
        {
            seat.stop(&app.name, live)
                .await
                .map_err(|e| helper_failed("stopping the running instance", &e))?;
        }
        seat.start(&app.name, next.port)
            .await
            .map_err(|e| helper_failed("starting the instance", &e))?;
        self.wait_settled(&seat, &app.name, next.port, health.as_ref(), published)
            .await?;
        let went = self
            .database
            .go_live(&self.actor, deployment.id)
            .await
            .map_err(|e| start_failed("going live", &e))?;
        // Apps that connect to this one follow it to its new port before
        // the old instance stops.
        log_failure(
            "applying the connections",
            self.sync_network(app.server_id).await,
        );
        Ok((app, Live::Program(went)))
    }

    /// Waits until the instance is active and then stays active, without a
    /// restart, for the settle time, and passes its health check; all
    /// within the patience.
    async fn wait_settled(
        &self,
        seat: &seat::Seat<'_>,
        app: &AppName,
        port: AppPort,
        health: Option<&HealthPath>,
        published: bool,
    ) -> Result<(), Failure> {
        let mut last = String::from("not read yet");
        let waited = tokio::time::timeout(self.patience, async {
            let mut active_since: Option<(tokio::time::Instant, u32)> = None;
            loop {
                match seat.status(app, port).await {
                    Ok(status) => match (status.state, active_since) {
                        (InstanceState::Active, Some((since, restarts)))
                            if status.restarts == restarts =>
                        {
                            if since.elapsed() >= self.settle {
                                match seat.check(port, health, published).await {
                                    Ok(()) => return Ok(()),
                                    Err(error) => last = error,
                                }
                            }
                        }
                        (InstanceState::Active, _) => {
                            active_since = Some((tokio::time::Instant::now(), status.restarts));
                            "active".clone_into(&mut last);
                        }
                        (
                            InstanceState::Activating
                            | InstanceState::Reloading
                            | InstanceState::Other,
                            _,
                        ) => last = format!("{:?}", status.state),
                        // Stopped, crashed, gone or broken after its start.
                        (state, _) => {
                            return Err((
                                DeploymentFailure::StartFailed,
                                format!("the instance is {state:?} ({})", status.sub_state),
                            ));
                        }
                    },
                    Err(error) => last = error.to_string(),
                }
                tokio::time::sleep(self.poll).await;
            }
        })
        .await;
        waited.unwrap_or_else(|_| {
            Err((
                DeploymentFailure::StartFailed,
                format!("the instance did not settle in time ({last})"),
            ))
        })
    }

    /// What follows the switch (ADR 0021): `current`, the proxy, the
    /// drain, the old instance, pruned releases. Each step that fails is
    /// done again by recovery.
    async fn after_live(&self, app: &App, went: &WentLive) {
        // A container runs its image: there is no release directory.
        let container = app.runtime.container().is_some();
        if !container {
            self.point_current(&app.name, went.live.release_id).await;
        }
        let found = app;
        let app = &app.name;
        self.follow_switch(went.replaced.is_some()).await;
        if let Some(old) = &went.replaced {
            self.remove_instance(app, old.port).await;
        }
        self.remove_releases(app, went.pruned.clone()).await;
        // Retention prunes sites and programs alike.
        self.remove_sites(&went.pruned).await;
        self.prune_images(found).await;
        self.finish(went.deployment.id).await;
    }

    /// The same after a switch to a static site, which has no `current`.
    async fn after_site_live(&self, app: &AppName, site: &SiteLive) {
        self.remove_current(app).await;
        self.follow_switch(site.replaced.is_some()).await;
        if let Some(old) = &site.replaced {
            self.remove_instance(app, old.port).await;
        }
        self.remove_releases(app, site.pruned.clone()).await;
        self.remove_sites(&site.pruned).await;
        self.finish(site.deployment.id).await;
    }

    /// Waits for the proxy to take the table with the switch, then, when
    /// there is an instance to stop, for its requests to drain. A proxy
    /// that does not answer holds the deploy up no longer than that: it
    /// gets the table when it is back.
    async fn follow_switch(&self, replaces: bool) {
        let Some(routes) = &self.routes else {
            return;
        };
        let number = routes.notify();
        if tokio::time::timeout(self.accept, routes.accepted(number))
            .await
            .is_err()
        {
            warn!("rakitra-proxy has not taken the new route table; going on without it");
        }
        if replaces {
            tokio::time::sleep(self.drain).await;
        }
    }

    /// Records that the switch of `id` is over.
    async fn finish(&self, id: DeploymentId) {
        match self
            .with_tries(id, || self.database.finish_switch(id))
            .await
        {
            Tried::Done(_) => info!(deployment = %id, "live"),
            Tried::Refused(error) => {
                warn!(%error, deployment = %id, "the switch cannot finish now");
            }
            Tried::GaveUp => warn!(
                deployment = %id,
                "the app's queue waits until the next start finishes this switch"
            ),
        }
    }

    /// Removes an app's `current`, logging a failure.
    async fn remove_current(&self, app: &AppName) {
        log_failure(
            &format!("removing {app}'s current"),
            self.seat_named(app).await.remove_current(app).await,
        );
    }

    /// Has the helper remove the files of static releases, logging a
    /// failure; one that is not a site counts as done there.
    async fn remove_sites(&self, releases: &[ReleaseId]) {
        for release in releases {
            log_failure(
                &format!("removing the files of site {release}"),
                self.driver.remove_site(*release).await,
            );
        }
    }

    /// Records a failure, trying again for a while, and removes what the
    /// deployment left.
    async fn fail(&self, deployment: &Deployment, (failure, detail): Failure) {
        warn!(deployment = %deployment.id, ?failure, %detail, "deployment failed");
        let Some(failed) = self.record_failure(deployment, failure).await else {
            self.stop_next(deployment).await;
            return;
        };
        let Ok(Some(app)) = self.database.app(deployment.app_id).await else {
            warn!(deployment = %deployment.id, "reading the app to clean up failed; recovery will");
            return;
        };
        if let Some(next) = failed.next {
            self.remove_instance(&app.name, next.port).await;
        }
        self.resume_live(&app).await;
        let pruned: Vec<ReleaseId> = failed.pruned.into_iter().collect();
        self.remove_releases(&app.name, pruned.clone()).await;
        self.remove_sites(&pruned).await;
        self.prune_images(&app).await;
        self.network_wake.notify_one();
    }

    /// Removes the next instance of a deployment whose failure could not be
    /// recorded, as far as the database can still be read, so a crashing
    /// unit does not run until the next start.
    async fn stop_next(&self, deployment: &Deployment) {
        let (Ok(instances), Ok(Some(app))) = (
            self.database.instances().await,
            self.database.app(deployment.app_id).await,
        ) else {
            return;
        };
        let next = instances
            .into_iter()
            .find(|i| i.app_id == deployment.app_id && i.role == InstanceRole::Next);
        if let Some(next) = next {
            self.remove_instance(&app.name, next.port).await;
        }
        self.resume_live(&app).await;
    }

    /// The port of the app's live instance, if it has one.
    async fn live_port(&self, app: AppId) -> Result<Option<AppPort>, DbError> {
        let instances = self.database.instances().await?;
        Ok(instances
            .into_iter()
            .find(|i| i.app_id == app && i.role == InstanceRole::Live)
            .map(|i| i.port))
    }

    /// Starts a Compose app's live instance again, which a failed deployment
    /// may have stopped. Starting one that runs changes nothing.
    async fn resume_live(&self, app: &App) {
        if !app
            .runtime
            .container()
            .is_some_and(|container| container.compose)
        {
            return;
        }
        match self.live_port(app.id).await {
            Ok(Some(port)) => log_failure(
                &format!("starting {}'s running instance again", app.name),
                self.seat_named(&app.name)
                    .await
                    .start(&app.name, port)
                    .await,
            ),
            Ok(None) => true,
            Err(error) => log_failure("reading the instances", Err::<(), _>(error)),
        };
    }

    /// Removes an instance's unit through the helper, logging a failure;
    /// whether it went.
    async fn remove_instance(&self, app: &AppName, port: AppPort) -> bool {
        let went = log_failure(
            &format!("removing instance {app} on port {}", port.get()),
            self.seat_named(app).await.remove_instance(app, port).await,
        );
        self.resend_networks();
        went
    }

    /// Points `current` at a release, logging a failure.
    async fn point_current(&self, app: &AppName, release: ReleaseId) {
        log_failure(
            &format!("pointing {app}'s current at {release}"),
            self.seat_named(app).await.point_current(app, release).await,
        );
    }

    /// Removes release directories, logging each one that fails.
    async fn remove_releases(&self, app: &AppName, releases: Vec<ReleaseId>) {
        let removed = self
            .seat_named(app)
            .await
            .remove_releases(app, releases)
            .await;
        log_failure("removing release directories", removed);
    }

    async fn record_failure(
        &self,
        deployment: &Deployment,
        failure: DeploymentFailure,
    ) -> Option<Failed> {
        let id = deployment.id;
        let tried = self
            .with_tries(id, || {
                self.database.fail_deployment(&self.actor, id, failure)
            })
            .await;
        match tried {
            Tried::Done(failed) => Some(failed),
            Tried::Refused(error) => {
                warn!(%error, deployment = %id, "the deployment cannot fail now");
                None
            }
            Tried::GaveUp => {
                warn!(
                    deployment = %id,
                    "the app's queue waits until the next start recovers this deployment"
                );
                None
            }
        }
    }

    /// Records the outcome of the deployment `id` with `record`, trying
    /// again with a doubling pause, `RECORD_TRIES` times in all, unless
    /// the database says it cannot fail now.
    async fn with_tries<T, F, Fut>(&self, id: DeploymentId, mut record: F) -> Tried<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, DbError>>,
    {
        let mut pause = self.poll;
        for attempt in 1..=RECORD_TRIES {
            match record().await {
                Ok(done) => return Tried::Done(done),
                // Not at work any more, or gone: trying again changes nothing.
                Err(error @ (DbError::Invalid { .. } | DbError::NotFound { .. })) => {
                    return Tried::Refused(error);
                }
                Err(error) => {
                    warn!(%error, deployment = %id, "recording the deployment's outcome failed");
                    if attempt < RECORD_TRIES {
                        tokio::time::sleep(pause).await;
                        pause = pause.saturating_mul(2);
                    }
                }
            }
        }
        Tried::GaveUp
    }

    /// Makes disk and systemd match the database after a stop (ADR 0011):
    /// fails what was cut short before going live, removes units and
    /// release directories of known apps that nothing names, and points
    /// each `current` at its live release. Each step that fails is logged
    /// and the others go on; all are tried again at the next start.
    ///
    /// Apps the database does not know are left alone, with a warning: a
    /// database that is new, or another installation's, must never make
    /// `rakitrad` remove apps it has not seen.
    pub(crate) async fn recover(&self) {
        // Nothing staged is needed any more, and it holds secrets.
        log_failure(
            "clearing the env staging directory",
            on_disk(&self.layout, Layout::clear_env_staging).await,
        );
        // Before anything removes a unit: the proxy may still send requests
        // to an instance the database has let go.
        self.finish_switches().await;
        for state in [DeploymentState::Building, DeploymentState::Starting] {
            match self.database.deployments_in(state).await {
                Ok(cut_short) => {
                    for deployment in cut_short {
                        let why = "rakitrad stopped while it ran".to_owned();
                        self.fail(&deployment, (DeploymentFailure::Interrupted, why))
                            .await;
                    }
                }
                Err(error) => warn!(%error, "reading deployments cut short failed"),
            }
        }
        let apps = match self.known_apps().await {
            Ok(apps) => apps,
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "reading the apps to recover failed"
                );
                return;
            }
        };
        self.recover_units(&apps).await;
        self.recover_directories(&apps).await;
        self.recover_sites().await;
    }

    /// Finishes the switches a stop cut short (ADR 0021).
    async fn finish_switches(&self) {
        match self
            .database
            .deployments_in(DeploymentState::Switching)
            .await
        {
            Ok(cut_short) if cut_short.is_empty() => {}
            Ok(cut_short) => {
                self.follow_switch(true).await;
                for deployment in cut_short {
                    self.finish(deployment.id).await;
                }
            }
            Err(error) => warn!(%error, "reading switching deployments failed"),
        }
    }

    /// Has the helper remove the static release files no release in the
    /// database owns: what a crash between the copy and its record left,
    /// and what apps removed since the last start had.
    ///
    /// Nothing is removed when the list to keep cannot be read, does not
    /// fit one request, or is empty: removing on a guess would take live
    /// sites, and a database that is new or another installation's knows
    /// none. The files of the last site are reclaimed once another exists.
    async fn recover_sites(&self) {
        let keep = match self.database.site_release_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                warn!(%error, "reading the static releases failed; their files are left");
                return;
            }
        };
        if keep.is_empty() {
            return;
        }
        let Ok(keep) = SiteKeep::try_from(keep) else {
            warn!("too many static releases to list; their files are left");
            return;
        };
        log_failure(
            "removing the files of unknown sites",
            self.driver.prune_sites(keep).await,
        );
    }

    /// Asks the helper with `ask`, asking again while it is busy, for as
    /// long as `patience`: as long as the work it is busy with may take.
    async fn when_free<T, F, A>(
        &self,
        app: &AppName,
        patience: Duration,
        ask: F,
    ) -> Result<T, RuntimeError>
    where
        F: Fn() -> A,
        A: Future<Output = Result<T, RuntimeError>>,
    {
        let asked = tokio::time::Instant::now();
        let busy = |answer: &Result<T, RuntimeError>| {
            matches!(answer, Err(RuntimeError::Refused(HelperFailure::InUse)))
        };
        let mut answer = ask().await;
        if !busy(&answer) {
            return answer;
        }
        info!(%app, "the helper is busy; waiting");
        while busy(&answer) && asked.elapsed() < patience {
            tokio::time::sleep(BUILD_SLOT_POLL).await;
            answer = ask().await;
        }
        answer
    }

    /// Removes the sources of an app that no queued deployment builds, and
    /// what uploads cut short left.
    ///
    /// The queue is read after the sources are listed: a deployment is
    /// queued before its source is written, and nothing is taken from the
    /// queue during recovery, so a source listed here whose deployment is
    /// not queued then is never built. An upload under way is queued, so
    /// what it writes stays; one a stop cut short was failed before the
    /// API opened.
    async fn recover_sources(&self, name: &AppName, app_id: AppId) {
        let app = name.clone();
        let listed = on_disk(&self.layout, move |layout| {
            Ok((layout.sources(&app)?, layout.partial_sources(&app)?))
        })
        .await;
        let (sources, partial) = match listed {
            Ok(listed) => listed,
            Err(error) => {
                log_failure("listing sources", Err::<(), _>(error));
                return;
            }
        };
        let queued: BTreeSet<DeploymentId> =
            match self.database.deployments_in(DeploymentState::Queued).await {
                Ok(queued) => queued
                    .into_iter()
                    .filter(|d| d.app_id == app_id)
                    .map(|d| d.id)
                    .collect(),
                Err(error) => {
                    warn!(app = %name, %error, "reading the deployment queue failed; sources stay");
                    return;
                }
            };
        for deployment in sources.into_iter().filter(|id| !queued.contains(id)) {
            info!(app = %name, %deployment, "removing a source no queued deployment builds");
            self.remove_source(&self.seat_named(name).await, name, deployment)
                .await;
        }
        for deployment in partial.into_iter().filter(|id| !queued.contains(id)) {
            info!(app = %name, %deployment, "removing what an upload cut short left");
            let app = name.clone();
            log_failure(
                "removing an upload cut short",
                on_disk(&self.layout, move |layout| {
                    layout.discard_upload(&app, deployment)
                })
                .await,
            );
        }
    }

    /// Each app the database knows, by name, with its instances' ports and
    /// its live release.
    async fn known_apps(&self) -> anyhow::Result<BTreeMap<AppName, Known>> {
        let instances = self.database.instances().await?;
        // Every app named on disk, by a directory or a unit, that the
        // database knows; and every app with an instance.
        let mut names: BTreeSet<AppName> = on_disk(&self.layout, Layout::apps)
            .await?
            .into_iter()
            .collect();
        let units = on_disk(&self.layout, Layout::units)
            .await
            .unwrap_or_default();
        names.extend(units.into_iter().map(|(app, _)| app));
        let mut apps = BTreeMap::new();
        for name in names {
            if let Some(app) = self.database.app_by_name(&name).await? {
                apps.insert(name, Known::new(app));
            }
        }
        for instance in instances {
            let app = self
                .database
                .app(instance.app_id)
                .await?
                .context("an instance of an app the database does not have")?;
            let known = apps
                .entry(app.name.clone())
                .or_insert_with(|| Known::new(app));
            known.ports.insert(instance.port);
            if instance.role == InstanceRole::Live {
                known.live = Some(instance.release_id);
            }
        }
        Ok(apps)
    }

    async fn recover_units(&self, apps: &BTreeMap<AppName, Known>) {
        let units = match on_disk(&self.layout, Layout::units).await {
            Ok(units) => units,
            Err(error) => {
                warn!(error = format!("{error:#}"), "listing units failed");
                return;
            }
        };
        for (app, port) in units {
            let Some(known) = apps.get(&app) else {
                warn!(%app, port = port.get(), "leaving a unit of an app this database does not know");
                continue;
            };
            if known.ports.contains(&port) {
                continue;
            }
            info!(%app, port = port.get(), "removing a unit no instance names");
            self.remove_instance(&app, port).await;
        }
    }

    async fn recover_directories(&self, apps: &BTreeMap<AppName, Known>) {
        let on_disk_apps = match on_disk(&self.layout, Layout::apps).await {
            Ok(names) => names,
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "listing app directories failed"
                );
                return;
            }
        };
        for name in on_disk_apps {
            let Some(known) = apps.get(&name) else {
                warn!(app = %name, "leaving the directory of an app this database does not know");
                continue;
            };
            match known.live {
                Some(live) if known.app.runtime.container().is_none() => {
                    self.point_current(&name, live).await;
                }
                _ => self.remove_current(&name).await,
            }
            self.recover_sources(&name, known.app.id).await;
            match self.stray_releases(&name, known).await {
                Ok(strays) => self.remove_releases(&name, strays).await,
                Err(error) => {
                    log_failure("finding stray releases", Err::<(), _>(error));
                }
            }
        }
    }

    /// The release directories of an app that the database does not keep.
    async fn stray_releases(
        &self,
        name: &AppName,
        known: &Known,
    ) -> anyhow::Result<Vec<ReleaseId>> {
        let kept: BTreeSet<ReleaseId> = self
            .database
            .releases(known.app.id)
            .await?
            .into_iter()
            .map(|release| release.id)
            .collect();
        let app = name.clone();
        let on_disk_releases = on_disk(&self.layout, move |layout| layout.releases(&app)).await?;
        Ok(on_disk_releases
            .into_iter()
            .filter(|release| !kept.contains(release))
            .collect())
    }
}

/// What recovery knows of an app.
#[derive(Debug)]
struct Known {
    app: App,
    ports: BTreeSet<AppPort>,
    live: Option<ReleaseId>,
}

impl Known {
    fn new(app: App) -> Self {
        Self {
            app,
            ports: BTreeSet::new(),
            live: None,
        }
    }
}

/// A failed build step, with what failed and why.
fn build_failed(what: &str, error: &dyn std::fmt::Display) -> Failure {
    (DeploymentFailure::BuildFailed, format!("{what}: {error}"))
}

/// A helper request that failed, with what failed and why.
fn helper_failed(what: &str, error: &dyn std::fmt::Display) -> Failure {
    (DeploymentFailure::HelperFailed, format!("{what}: {error}"))
}

/// How the database keeps a detected start.
fn start_command(start: rakitra_build::Start) -> Result<StartCommand, &'static str> {
    let program = match start.program {
        rakitra_build::Program::Release(path) => StartProgram::Release(path),
        rakitra_build::Program::Toolchain(path) => StartProgram::Toolchain(path),
        _ => return Err("this version cannot start such a program"),
    };
    Ok(StartCommand {
        program,
        args: start.args,
    })
}

/// The helper's build request for a detected plan.
fn build_spec(
    app: &AppName,
    deployment: DeploymentId,
    toolchain: Toolchain,
    steps: &[rakitra_build::Step],
) -> Result<BuildSpec, String> {
    let steps = steps
        .iter()
        .map(|step| match step {
            rakitra_build::Step::NpmCi => Ok(BuildStep::NpmCi),
            rakitra_build::Step::NpmRunBuild => Ok(BuildStep::NpmRunBuild),
            rakitra_build::Step::GoBuild { package } => Ok(BuildStep::GoBuild {
                package: package
                    .as_ref()
                    .map(|package| package.as_str().parse())
                    .transpose()
                    .map_err(|e| format!("the Go package: {e}"))?,
            }),
            _ => Err("this version cannot run such a step".to_owned()),
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(BuildSpec {
        app: app.clone(),
        deployment,
        toolchain: toolchain
            .dir_name()
            .parse()
            .map_err(|e| format!("the toolchain: {e}"))?,
        steps: steps.try_into().map_err(|e| format!("the steps: {e}"))?,
    })
}

/// The unit spec of an instance of `app` on `port` running `release`.
fn unit_spec(
    app: &App,
    port: AppPort,
    release: ReleaseId,
    start: &rakitra_db::StartCommand,
) -> UnitSpec {
    let program = match &start.program {
        StartProgram::Release(path) => Program::Release(path.clone()),
        StartProgram::Toolchain(path) => Program::Toolchain(path.clone()),
    };
    UnitSpec {
        app: app.name.clone(),
        port,
        release,
        program,
        // The database holds at most 64, as many as a unit takes.
        args: start.args.clone().try_into().unwrap_or_default(),
        memory: app.memory,
        cpu: app.cpu,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests;

#[cfg(test)]
pub(crate) use tests::app_go as test_upload;
