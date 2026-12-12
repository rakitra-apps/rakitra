//! The deploy engine (ADR 0011): works through each app's queue, one
//! deployment at a time, and recovers at start from a deployment cut
//! short.
//!
//! The database decides; disk and systemd follow it. Everything before the
//! switch to live fails cleanly when it goes wrong, and everything after it
//! is done again by [`Deployer::recover`] when it was cut short.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rakitra_core::{AppId, AppName, AppPort, ReleaseId};
use rakitra_db::{
    Actor, App, Database, Deployment, DeploymentFailure, DeploymentState, InstanceRole,
    StartProgram, WentLive,
};
use rakitra_ipc::helper::{Program, UnitSpec};
use rakitra_runtime::{InstanceState, RuntimeDriver};
use tokio::sync::Notify;
use tracing::{info, warn};

mod layout;

pub(crate) use layout::Layout;

/// How long a new instance has to become active.
const PATIENCE: Duration = Duration::from_secs(30);

/// How often its status is read while it starts.
const POLL: Duration = Duration::from_millis(500);

/// A step that failed, with what the log says about it.
type Failure = (DeploymentFailure, String);

/// Runs deployments with a runtime driver.
#[derive(Debug)]
pub(crate) struct Deployer<D> {
    database: Database,
    driver: D,
    layout: Layout,
    actor: Actor,
    wake: Arc<Notify>,
    patience: Duration,
    poll: Duration,
}

impl<D: RuntimeDriver + 'static> Deployer<D> {
    /// An engine that records its changes as `rakitrad` from `deploy`.
    pub(crate) fn new(database: Database, driver: D, layout: Layout) -> anyhow::Result<Self> {
        Ok(Self {
            database,
            driver,
            layout,
            actor: Actor::new("rakitrad", "deploy")?,
            wake: Arc::new(Notify::new()),
            patience: PATIENCE,
            poll: POLL,
        })
    }

    /// Works through the queues, then waits to be woken, for ever.
    pub(crate) async fn work(self: Arc<Self>) {
        loop {
            self.drain().await;
            self.wake.notified().await;
        }
    }

    /// Runs queued deployments until none can start.
    pub(crate) async fn drain(&self) {
        loop {
            let queued = match self.database.deployments_in(DeploymentState::Queued).await {
                Ok(queued) => queued,
                Err(error) => {
                    warn!(%error, "reading the deployment queue failed");
                    return;
                }
            };
            let apps: BTreeSet<AppId> = queued.iter().map(|d| d.app_id).collect();
            let mut ran = false;
            for app in apps {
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
                return;
            }
        }
    }

    /// Runs one taken deployment to live or failed.
    async fn run(&self, deployment: &Deployment) {
        info!(deployment = %deployment.id, "deploying");
        let outcome = match deployment.state {
            DeploymentState::Starting => self.start(deployment).await,
            // Building joins in step 3.4.
            _ => Err((
                DeploymentFailure::BuildFailed,
                "nothing builds releases yet".to_owned(),
            )),
        };
        match outcome {
            Ok((app, went)) => {
                info!(deployment = %deployment.id, port = went.live.port.get(), "live");
                self.after_live(&app.name, &went).await;
            }
            Err(failure) => self.fail(deployment, failure).await,
        }
    }

    /// Starts the next instance and switches to it.
    async fn start(&self, deployment: &Deployment) -> Result<(App, WentLive), Failure> {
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
        self.driver
            .prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        self.layout
            .stage_env(&app.name)
            .map_err(|e| start_failed("staging the env file", &format!("{e:#}")))?;
        self.driver
            .install_env(&app.name)
            .await
            .map_err(|e| helper_failed("installing the env file", &e))?;
        let next = self
            .database
            .open_next_instance(deployment.id)
            .await
            .map_err(|e| start_failed("giving the instance a port", &e))?;
        let spec = unit_spec(&app, next.port, release.id, &release.start);
        self.driver
            .write_instance(&spec)
            .await
            .map_err(|e| helper_failed("writing the unit", &e))?;
        self.driver
            .start(&app.name, next.port)
            .await
            .map_err(|e| helper_failed("starting the instance", &e))?;
        self.wait_active(&app.name, next.port).await?;
        let went = self
            .database
            .go_live(&self.actor, deployment.id)
            .await
            .map_err(|e| start_failed("going live", &e))?;
        Ok((app, went))
    }

    /// Waits until the instance is active, for at most the patience.
    async fn wait_active(&self, app: &AppName, port: AppPort) -> Result<(), Failure> {
        let mut last = String::from("not read yet");
        let waited = tokio::time::timeout(self.patience, async {
            loop {
                match self.driver.status(app, port).await {
                    Ok(status) => match status.state {
                        InstanceState::Active => return Ok(()),
                        InstanceState::Failed | InstanceState::Broken | InstanceState::NotFound => {
                            return Err((
                                DeploymentFailure::StartFailed,
                                format!(
                                    "the instance is {:?} ({})",
                                    status.state, status.sub_state
                                ),
                            ));
                        }
                        other => last = format!("{other:?}"),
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
                format!("the instance was not active in time ({last})"),
            ))
        })
    }

    /// What follows the switch: `current`, the old instance, pruned
    /// releases. Each step that fails is done again at the next start.
    async fn after_live(&self, app: &AppName, went: &WentLive) {
        if let Err(error) = self.layout.point_current(app, went.live.release_id) {
            warn!(
                error = format!("{error:#}"),
                "pointing current at the live release failed"
            );
        }
        if let Some(old) = &went.replaced
            && let Err(error) = self.driver.remove_instance(app, old.port).await
        {
            warn!(%error, port = old.port.get(), "removing the replaced instance failed");
        }
        for release in &went.pruned {
            if let Err(error) = self.layout.remove_release(app, *release) {
                warn!(
                    error = format!("{error:#}"),
                    "removing a pruned release failed"
                );
            }
        }
    }

    /// Records a failure and removes what the deployment left.
    async fn fail(&self, deployment: &Deployment, (failure, detail): Failure) {
        warn!(deployment = %deployment.id, ?failure, %detail, "deployment failed");
        let failed = match self
            .database
            .fail_deployment(&self.actor, deployment.id, failure)
            .await
        {
            Ok(failed) => failed,
            Err(error) => {
                warn!(%error, deployment = %deployment.id, "recording the failure failed");
                return;
            }
        };
        if failed.next.is_none() && failed.pruned.is_none() {
            return;
        }
        let Ok(Some(app)) = self.database.app(deployment.app_id).await else {
            return;
        };
        if let Some(next) = failed.next
            && let Err(error) = self.driver.remove_instance(&app.name, next.port).await
        {
            warn!(%error, port = next.port.get(), "removing the failed instance failed");
        }
        if let Some(release) = failed.pruned
            && let Err(error) = self.layout.remove_release(&app.name, release)
        {
            warn!(
                error = format!("{error:#}"),
                "removing the failed release failed"
            );
        }
    }

    /// Makes disk and systemd match the database after a stop (ADR 0011):
    /// fails what was cut short before going live, removes units and
    /// directories nothing names, and points each `current` at its live
    /// release. Steps that fail are logged and done again next time.
    pub(crate) async fn recover(&self) {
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
        if let Err(error) = self.reconcile().await {
            warn!(
                error = format!("{error:#}"),
                "matching disk and systemd to the database failed"
            );
        }
    }

    async fn reconcile(&self) -> anyhow::Result<()> {
        let instances = self.database.instances().await?;
        let mut names = std::collections::BTreeMap::new();
        for instance in &instances {
            if let Some(app) = self.database.app(instance.app_id).await? {
                names.insert(instance.app_id, app.name);
            }
        }
        let known: BTreeSet<(String, u16)> = instances
            .iter()
            .filter_map(|i| names.get(&i.app_id).map(|n| (n.to_string(), i.port.get())))
            .collect();
        for (app, port) in self.layout.units()? {
            if !known.contains(&(app.to_string(), port.get())) {
                info!(%app, port = port.get(), "removing a unit no instance names");
                if let Err(error) = self.driver.remove_instance(&app, port).await {
                    warn!(%error, %app, port = port.get(), "removing a stray unit failed");
                }
            }
        }
        for instance in instances.iter().filter(|i| i.role == InstanceRole::Live) {
            if let Some(app) = names.get(&instance.app_id)
                && let Err(error) = self.layout.point_current(app, instance.release_id)
            {
                warn!(error = format!("{error:#}"), %app, "pointing current failed");
            }
        }
        for app in self.layout.apps()? {
            let Some(stored) = self.database.app_by_name(&app).await? else {
                info!(%app, "removing the directory of an app that is gone");
                self.layout.remove_app(&app)?;
                continue;
            };
            let kept: BTreeSet<ReleaseId> = self
                .database
                .releases(stored.id)
                .await?
                .into_iter()
                .map(|release| release.id)
                .collect();
            for release in self.layout.releases(&app)? {
                if !kept.contains(&release) {
                    info!(%app, %release, "removing a release directory nothing names");
                    self.layout.remove_release(&app, release)?;
                }
            }
        }
        Ok(())
    }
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
mod tests;
