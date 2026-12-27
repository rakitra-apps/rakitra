//! Where an app's deployment works: at home, or on a worker (step 7.5c-2,
//! ADR 0032).
//!
//! The engine runs on main. For an app on main every operation is the one
//! it always was, on main's layout and through main's driver. For an app
//! on a worker the same operations go over the agent channel: helper
//! requests through [`Fleet::ask`] and disk work through [`Fleet::work`],
//! so the worker's own helper and disk do them.

use std::sync::Arc;
use std::time::Duration;

use rakitra_build::ImageSource;
use rakitra_core::{
    AppName, AppPort, ContainerEngine, DeploymentId, EnvVarName, HealthPath, ImageDigest, ImageRef,
    LogCursor, LogLines, MemorySize, ReleaseId, ReleasePath, ServerId, ServerName, Services,
};
use rakitra_crypto::{WorkerPublicKey, secret_context};
use rakitra_db::DeploymentFailure;
use rakitra_ipc::helper::{
    BUILD_ANSWER_TIMEOUT, BuildSpec, ContainerUnitSpec, FetchSpec, HelperRequest, HelperResponse,
    IMAGE_ANSWER_TIMEOUT, ImageBuild, ImageKeep, ServiceAction, UnitSpec,
};
use rakitra_ipc::network::Network;
use rakitra_link::{
    CopyBounds, DiskOutcome, DiskRequest, SealedVar, UPLOAD_CHUNK, encode_chunk, env_parts,
};
use rakitra_runtime::{AppLog, InstanceState, InstanceStatus, RuntimeError};
use secrecy::SecretString;

use super::plan::{Planned, plan_compose, plan_image, plan_source, services_from_wire};
use super::upload::UploadError;
use super::{Deployer, Failure, Layout, build_failed, env_file, on_disk};
use crate::fleet::Fleet;
use crate::worker_upload::ARCHIVE_PREFIX;

/// How long a worker has for a helper request that is not a build or a
/// fetch.
const QUICK: Duration = Duration::from_secs(30);

/// How long a worker has for a build or a fetch: what its helper takes,
/// and a little more for the channel.
const LONG: Duration = Duration::from_secs(BUILD_ANSWER_TIMEOUT.as_secs() + 15);

/// How long a worker has to pull or remove images: what its helper takes,
/// and the way there and back.
const IMAGE: Duration = Duration::from_secs(IMAGE_ANSWER_TIMEOUT.as_secs() + 15);

/// How long a copy on a worker's disk may take.
const COPY: Duration = Duration::from_mins(10);

/// Where an app lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Place {
    /// On main.
    Home,
    /// On a worker.
    Worker {
        /// Its id.
        id: ServerId,
        /// Its name.
        name: ServerName,
    },
}

/// The engine's hands at one place.
pub(super) struct Seat<'a> {
    engine: &'a Deployer,
    place: Place,
    fleet: Option<&'a Arc<Fleet>>,
}

fn remote(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Remote(error.to_string())
}

impl<'a> Seat<'a> {
    pub(super) const fn new(
        engine: &'a Deployer,
        place: Place,
        fleet: Option<&'a Arc<Fleet>>,
    ) -> Self {
        Self {
            engine,
            place,
            fleet,
        }
    }

    /// The worker, and the fleet that reaches it; `None` at home.
    fn far(&self) -> Option<Result<(&ServerName, &Fleet), RuntimeError>> {
        match &self.place {
            Place::Home => None,
            Place::Worker { name, .. } => Some(
                self.fleet
                    .map(|fleet| (name, &**fleet))
                    .ok_or_else(|| remote("this installation has no channel to workers")),
            ),
        }
    }

    async fn carry_out(
        &self,
        request: HelperRequest,
        timeout: Duration,
    ) -> Result<(), RuntimeError> {
        let Some(far) = self.far() else {
            unreachable!("only a worker's requests are carried out through the channel");
        };
        let (name, fleet) = far?;
        match fleet.ask(name, request, timeout).await.map_err(remote)? {
            HelperResponse::Done => Ok(()),
            HelperResponse::Failed { reason } => Err(RuntimeError::Refused(reason)),
            _ => Err(RuntimeError::UnexpectedAnswer),
        }
    }

    /// Puts this server's connection rules in place.
    pub(super) async fn apply_connections(&self, network: Network) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.apply_connections(network).await;
        }
        self.carry_out(HelperRequest::ApplyConnections { network }, QUICK)
            .await
    }

    /// Has the worker's helper pull or build an image.
    async fn image_from(
        &self,
        request: HelperRequest,
        timeout: Duration,
    ) -> Result<ImageDigest, RuntimeError> {
        let Some(far) = self.far() else {
            unreachable!("only a worker's requests are carried out through the channel");
        };
        let (name, fleet) = far?;
        match fleet.ask(name, request, timeout).await.map_err(remote)? {
            HelperResponse::Image { digest } => Ok(digest),
            HelperResponse::Failed { reason } => Err(RuntimeError::Refused(reason)),
            _ => Err(RuntimeError::UnexpectedAnswer),
        }
    }

    async fn work(&self, request: DiskRequest, timeout: Duration) -> anyhow::Result<DiskOutcome> {
        let Some(far) = self.far() else {
            unreachable!("only a worker's disk work goes through the channel");
        };
        let (name, fleet) = far.map_err(anyhow::Error::new)?;
        let outcome = fleet
            .work(name, request, timeout)
            .await
            .map_err(anyhow::Error::new)?;
        match outcome {
            DiskOutcome::Failed { reason } => Err(anyhow::anyhow!(reason)),
            DiskOutcome::Busy => Err(anyhow::anyhow!("the worker is busy")),
            outcome => Ok(outcome),
        }
    }

    async fn done(&self, request: DiskRequest, timeout: Duration) -> anyhow::Result<()> {
        match self.work(request, timeout).await? {
            DiskOutcome::Done => Ok(()),
            _ => Err(anyhow::anyhow!("the worker answered with something else")),
        }
    }

    pub(super) async fn prepare_app(&self, app: &AppName) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.prepare_app(app).await;
        }
        self.carry_out(HelperRequest::CreateAppUser { app: app.clone() }, QUICK)
            .await
    }

    pub(super) async fn install_env(&self, app: &AppName) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.install_env(app).await;
        }
        self.carry_out(HelperRequest::InstallEnvFile { app: app.clone() }, QUICK)
            .await
    }

    pub(super) async fn write_instance(&self, spec: &UnitSpec) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.write_instance(spec).await;
        }
        self.carry_out(HelperRequest::WriteUnit { spec: spec.clone() }, QUICK)
            .await
    }

    pub(super) async fn start(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.start(app, port).await;
        }
        let request = HelperRequest::Service {
            app: app.clone(),
            port,
            action: ServiceAction::Start,
        };
        self.carry_out(request, QUICK).await
    }

    pub(super) async fn stop(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.stop(app, port).await;
        }
        let request = HelperRequest::Service {
            app: app.clone(),
            port,
            action: ServiceAction::Stop,
        };
        self.carry_out(request, QUICK).await
    }

    pub(super) async fn remove_instance(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.remove_instance(app, port).await;
        }
        let request = HelperRequest::RemoveUnit {
            app: app.clone(),
            port,
        };
        self.carry_out(request, QUICK).await
    }

    pub(super) async fn remove_app(&self, app: &AppName) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.remove_app(app).await;
        }
        // Data first, as at home: the user must outlive its files.
        self.carry_out(HelperRequest::RemoveAppData { app: app.clone() }, QUICK)
            .await?;
        self.carry_out(HelperRequest::DeleteAppUser { app: app.clone() }, QUICK)
            .await
    }

    pub(super) async fn pull_image(
        &self,
        app: &AppName,
        container: ContainerEngine,
        image: &ImageRef,
    ) -> Result<ImageDigest, RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.pull_image(app, container, image).await;
        }
        let request = HelperRequest::PullImage {
            app: app.clone(),
            engine: container,
            image: image.clone(),
            memory: MemorySize::IMAGE_PULL,
        };
        self.image_from(request, IMAGE).await
    }

    pub(super) async fn build_image(
        &self,
        app: &AppName,
        container: ContainerEngine,
        deployment: DeploymentId,
        build: &ImageBuild,
    ) -> Result<ImageDigest, RuntimeError> {
        if self.place == Place::Home {
            return self
                .engine
                .driver
                .build_image(app, container, deployment, build)
                .await;
        }
        let request = HelperRequest::BuildImage {
            app: app.clone(),
            engine: container,
            deployment,
            build: build.clone(),
        };
        self.image_from(request, LONG).await
    }

    /// The Dockerfile a container app's image is built with.
    pub(super) async fn plan_image(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> Result<ReleasePath, Failure> {
        if self.place == Place::Home {
            return plan_image(&self.engine.layout, app, deployment).await;
        }
        let request = DiskRequest::PlanImage {
            app: app.to_string(),
            deployment: deployment.to_string(),
        };
        let what = "finding the Dockerfile";
        match self.work(request, QUICK).await {
            Ok(DiskOutcome::Dockerfile { path }) => Ok(path),
            Ok(_) => Err(build_failed(
                what,
                &"the worker answered with something else",
            )),
            Err(error) => Err(build_failed(what, &format!("{error:#}"))),
        }
    }

    /// The services of a Compose app.
    pub(super) async fn plan_compose(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> Result<Services<ImageSource>, Failure> {
        if self.place == Place::Home {
            return plan_compose(&self.engine.layout, app, deployment).await;
        }
        let request = DiskRequest::PlanCompose {
            app: app.to_string(),
            deployment: deployment.to_string(),
        };
        let what = "reading the Compose file";
        match self.work(request, QUICK).await {
            Ok(DiskOutcome::Services { services }) => {
                services_from_wire(&services).map_err(|e| build_failed(what, &e))
            }
            Ok(_) => Err(build_failed(
                what,
                &"the worker answered with something else",
            )),
            Err(error) => Err(build_failed(what, &format!("{error:#}"))),
        }
    }

    pub(super) async fn write_container(
        &self,
        spec: &ContainerUnitSpec,
    ) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.write_container(spec).await;
        }
        let request = HelperRequest::WriteContainerUnit { spec: spec.clone() };
        self.carry_out(request, QUICK).await
    }

    pub(super) async fn remove_images(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        keep: ImageKeep,
    ) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.remove_images(app, engine, keep).await;
        }
        let request = HelperRequest::RemoveImages {
            app: app.clone(),
            engine,
            keep,
        };
        self.carry_out(request, IMAGE).await
    }

    pub(super) async fn build(&self, spec: &BuildSpec) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.build(spec).await;
        }
        self.carry_out(HelperRequest::RunBuild { spec: spec.clone() }, LONG)
            .await
    }

    pub(super) async fn fetch_git(&self, spec: &FetchSpec) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.fetch_git(spec).await;
        }
        self.carry_out(HelperRequest::FetchGit { spec: spec.clone() }, LONG)
            .await
    }

    /// Static sites are published by main's helper only: a worker's are
    /// not supported yet (ADR 0032).
    pub(super) async fn publish_site(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        dir: Option<&ReleasePath>,
    ) -> Result<(), RuntimeError> {
        if self.place == Place::Home {
            return self
                .engine
                .driver
                .publish_site(app, deployment, release, dir)
                .await;
        }
        Err(remote("static sites on a worker are not supported yet"))
    }

    pub(super) async fn status(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> Result<InstanceStatus, RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.status(app, port).await;
        }
        let request = DiskRequest::Status {
            app: app.to_string(),
            port: port.get(),
        };
        match self.work(request, QUICK).await.map_err(remote)? {
            DiskOutcome::Status {
                state,
                sub_state,
                main_pid,
                restarts,
            } => Ok(InstanceStatus {
                state: InstanceState::from_name(&state),
                sub_state,
                main_pid,
                restarts,
            }),
            _ => Err(RuntimeError::UnexpectedAnswer),
        }
    }

    /// One health check of the instance on `port`, where it runs.
    pub(super) async fn check(
        &self,
        port: AppPort,
        path: Option<&HealthPath>,
        published: bool,
    ) -> Result<(), String> {
        if self.place == Place::Home {
            return self.engine.driver.check(port, path, published).await;
        }
        let request = DiskRequest::Probe {
            port: port.get(),
            path: path.map(|p| p.as_str().to_owned()),
            published,
        };
        self.done(request, QUICK)
            .await
            .map_err(|e| format!("{e:#}"))
    }

    pub(super) async fn logs(
        &self,
        app: &AppName,
        after: Option<LogCursor>,
        max: LogLines,
    ) -> Result<AppLog, RuntimeError> {
        if self.place == Place::Home {
            return self.engine.driver.logs(app, after, max).await;
        }
        let request = HelperRequest::ReadLogs {
            app: app.clone(),
            after,
            max,
        };
        let Some(far) = self.far() else {
            return Err(RuntimeError::UnexpectedAnswer);
        };
        let (name, fleet) = far?;
        match fleet.ask(name, request, QUICK).await.map_err(remote)? {
            HelperResponse::Logs { entries, cursor } => Ok(AppLog { entries, cursor }),
            HelperResponse::Failed { reason } => Err(RuntimeError::Refused(reason)),
            _ => Err(RuntimeError::UnexpectedAnswer),
        }
    }

    /// Detects the project in a deployment's source, where the source is.
    pub(super) async fn plan(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> Result<Planned, Failure> {
        if self.place == Place::Home {
            return plan_source(
                &self.engine.layout,
                self.engine.toolchains.as_ref(),
                app,
                deployment,
            )
            .await;
        }
        let request = DiskRequest::Plan {
            app: app.to_string(),
            deployment: deployment.to_string(),
        };
        match self.work(request, COPY).await {
            Ok(DiskOutcome::Planned { plan }) => {
                Planned::from_wire(&plan).map_err(|e| build_failed("reading the worker's plan", &e))
            }
            Ok(_) => Err(build_failed(
                "planning the build",
                &"the worker answered with something else",
            )),
            Err(error) => Err((
                DeploymentFailure::BuildFailed,
                format!("planning the build: {error:#}"),
            )),
        }
    }

    pub(super) async fn point_current(
        &self,
        app: &AppName,
        release: ReleaseId,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |l| {
                l.point_current(&name, release)
            })
            .await;
        }
        let request = DiskRequest::PointCurrent {
            app: app.to_string(),
            release: release.to_string(),
        };
        self.done(request, QUICK).await
    }

    pub(super) async fn remove_current(&self, app: &AppName) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |l| l.remove_current(&name)).await;
        }
        let request = DiskRequest::RemoveCurrent {
            app: app.to_string(),
        };
        self.done(request, QUICK).await
    }

    /// Removes release directories, logging each one that fails.
    pub(super) async fn remove_releases(
        &self,
        app: &AppName,
        releases: Vec<ReleaseId>,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |layout| {
                for release in releases {
                    tracing::info!(app = %name, %release, "removing a release directory");
                    super::log_failure(
                        &format!("removing release {release}"),
                        layout.remove_release(&name, release),
                    );
                }
                Ok(())
            })
            .await;
        }
        for release in releases {
            tracing::info!(%app, %release, "removing a release directory");
            let request = DiskRequest::RemoveRelease {
                app: app.to_string(),
                release: release.to_string(),
            };
            super::log_failure(
                &format!("removing release {release}"),
                self.done(request, QUICK).await,
            );
        }
        Ok(())
    }

    pub(super) async fn remove_source(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |l| {
                l.remove_source(&name, deployment)
            })
            .await;
        }
        let request = DiskRequest::RemoveSource {
            app: app.to_string(),
            deployment: deployment.to_string(),
        };
        self.done(request, QUICK).await
    }

    /// Drops what an upload left of `deployment`.
    pub(super) async fn remove_partial(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |l| {
                l.remove_partial(&name, deployment)
            })
            .await;
        }
        self.done(
            DiskRequest::UploadAbort {
                app: app.to_string(),
                deployment: deployment.to_string(),
            },
            QUICK,
        )
        .await
    }

    /// Whether this is the engine's own server.
    pub(super) fn is_home(&self) -> bool {
        self.place == Place::Home
    }

    /// One step of an upload that goes to a worker in pieces.
    async fn upload_step(
        &self,
        request: DiskRequest,
        timeout: Duration,
    ) -> Result<(), UploadError> {
        match self.work(request, timeout).await {
            Ok(DiskOutcome::Done) => Ok(()),
            Ok(_) => Err(UploadError::Internal(anyhow::anyhow!(
                "the worker answered with something else"
            ))),
            Err(error) => {
                let text = format!("{error:#}");
                match text.strip_prefix(ARCHIVE_PREFIX) {
                    Some(reason) => Err(UploadError::Rejected(anyhow::anyhow!(reason.to_owned()))),
                    None => Err(UploadError::Internal(error)),
                }
            }
        }
    }

    /// Opens the upload of `deployment` on the worker.
    pub(super) async fn begin_upload(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> Result<(), UploadError> {
        let request = DiskRequest::UploadBegin {
            app: app.to_string(),
            deployment: deployment.to_string(),
        };
        self.upload_step(request, QUICK).await
    }

    /// Sends `bytes` of the archive, in pieces of at most [`UPLOAD_CHUNK`].
    pub(super) async fn send_upload(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        bytes: &[u8],
    ) -> Result<(), UploadError> {
        for piece in bytes.chunks(UPLOAD_CHUNK) {
            let request = DiskRequest::UploadChunk {
                app: app.to_string(),
                deployment: deployment.to_string(),
                data: encode_chunk(piece),
            };
            self.upload_step(request, QUICK).await?;
        }
        Ok(())
    }

    /// The archive ended: the worker makes it the deployment's source.
    pub(super) async fn finish_upload(
        &self,
        app: &AppName,
        deployment: DeploymentId,
    ) -> Result<(), UploadError> {
        let request = DiskRequest::UploadFinish {
            app: app.to_string(),
            deployment: deployment.to_string(),
        };
        self.upload_step(request, COPY).await
    }

    pub(super) async fn units(&self) -> anyhow::Result<Vec<(AppName, AppPort)>> {
        if self.place == Place::Home {
            return on_disk(&self.engine.layout, Layout::units).await;
        }
        let DiskOutcome::Units { units } = self.work(DiskRequest::Units, QUICK).await? else {
            anyhow::bail!("the worker answered with something else");
        };
        units
            .into_iter()
            .map(|(app, port)| {
                let app = app
                    .parse()
                    .map_err(|_| anyhow::anyhow!("a unit's app is not valid"))?;
                let port = AppPort::try_from(port)
                    .map_err(|_| anyhow::anyhow!("a unit's port is not valid"))?;
                Ok((app, port))
            })
            .collect()
    }

    pub(super) async fn copy_fetch(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        bounds: &rakitra_build::CopyLimits,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let (name, bounds) = (app.clone(), *bounds);
            return on_disk(&self.engine.layout, move |l| {
                l.copy_fetch(&name, deployment, &bounds)
            })
            .await;
        }
        let request = DiskRequest::CopyFetch {
            app: app.to_string(),
            deployment: deployment.to_string(),
            bounds: bounds_of(bounds),
        };
        self.done(request, COPY).await
    }

    pub(super) async fn copy_build(
        &self,
        app: &AppName,
        release: ReleaseId,
        bounds: &rakitra_build::CopyLimits,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let (name, bounds) = (app.clone(), *bounds);
            return on_disk(&self.engine.layout, move |l| {
                l.copy_build(&name, release, &bounds)
            })
            .await;
        }
        let request = DiskRequest::CopyBuild {
            app: app.to_string(),
            release: release.to_string(),
            bounds: bounds_of(bounds),
        };
        self.done(request, COPY).await
    }

    pub(super) async fn copy_source(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        bounds: &rakitra_build::CopyLimits,
    ) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let (name, bounds) = (app.clone(), *bounds);
            return on_disk(&self.engine.layout, move |l| {
                l.copy_source(&name, deployment, release, &bounds)
            })
            .await;
        }
        let request = DiskRequest::CopySource {
            app: app.to_string(),
            deployment: deployment.to_string(),
            release: release.to_string(),
            bounds: bounds_of(bounds),
        };
        self.done(request, COPY).await
    }

    /// Removes an app's directories and its staged env file.
    pub(super) async fn remove_app_dirs(&self, app: &AppName) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |layout| {
                layout.remove_app(&name)?;
                layout.remove_env(&name)
            })
            .await;
        }
        let one = DiskRequest::RemoveApp {
            app: app.to_string(),
        };
        let two = DiskRequest::RemoveEnv {
            app: app.to_string(),
        };
        self.done(one, QUICK).await?;
        self.done(two, QUICK).await
    }

    pub(super) async fn remove_env(&self, app: &AppName) -> anyhow::Result<()> {
        if self.place == Place::Home {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |l| l.remove_env(&name)).await;
        }
        let request = DiskRequest::RemoveEnv {
            app: app.to_string(),
        };
        self.done(request, QUICK).await
    }

    /// Stages the app's env file for the helper to install: written
    /// plainly at home; sealed to the worker's key, which alone opens it,
    /// on a worker (ADR 0029).
    pub(super) async fn stage_env(
        &self,
        app: &AppName,
        vars: Vec<(EnvVarName, SecretString)>,
    ) -> anyhow::Result<()> {
        let Place::Worker { id, name } = &self.place else {
            let name = app.clone();
            return on_disk(&self.engine.layout, move |layout| {
                let contents = env_file::render(&vars)?;
                layout.stage_env(&name, &contents)
            })
            .await;
        };
        let bytes = self
            .engine
            .database
            .worker_box_key(*id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("the worker has no key to seal secrets to"))?;
        let key = WorkerPublicKey::from_bytes(&bytes)?;
        let sealed = vars
            .iter()
            .map(|(var, value)| {
                let context = secret_context(name.as_str(), app.as_str(), var.as_str());
                Ok(SealedVar {
                    name: var.to_string(),
                    sealed: key.seal(value, &context)?,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        for request in env_parts(name.as_str(), app.as_str(), sealed) {
            self.done(request, QUICK).await?;
        }
        Ok(())
    }
}

fn bounds_of(limits: &rakitra_build::CopyLimits) -> CopyBounds {
    CopyBounds {
        max_bytes: limits.max_bytes,
        max_entries: limits.max_entries,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::deploy::tests::fake_engine;
    use rakitra_db::Database;

    fn engine() -> (Deployer, tempfile::TempDir) {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        (fake_engine(database, dir.path()), dir)
    }

    fn worker() -> Place {
        Place::Worker {
            id: ServerId::generate(),
            name: "edge-1".parse().unwrap(),
        }
    }

    #[test]
    fn a_build_on_a_worker_has_the_helper_time_and_fifteen_seconds_more() {
        assert_eq!(LONG, BUILD_ANSWER_TIMEOUT + Duration::from_secs(15));
        assert_eq!(QUICK, Duration::from_secs(30));
        assert_eq!(COPY, Duration::from_secs(600));
    }

    #[test]
    fn bounds_carry_both_limits_unchanged() {
        let bounds = bounds_of(&rakitra_build::CopyLimits {
            max_bytes: 7,
            max_entries: 3,
        });
        assert_eq!((bounds.max_bytes, bounds.max_entries), (7, 3));
    }

    #[tokio::test]
    async fn a_worker_without_a_fleet_refuses_instead_of_acting_at_home() {
        let (engine, _dir) = engine();
        let seat = Seat::new(&engine, worker(), None);
        let app: AppName = "web".parse().unwrap();
        let error = seat.prepare_app(&app).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Remote(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_worker_without_a_fleet_has_no_status_and_no_log() {
        let (engine, _dir) = engine();
        let seat = Seat::new(&engine, worker(), None);
        let app: AppName = "web".parse().unwrap();
        let port = AppPort::try_from(20001).unwrap();

        let status = seat.status(&app, port).await.unwrap_err();
        let log = seat.logs(&app, None, LogLines::DEFAULT).await.unwrap_err();

        assert!(matches!(status, RuntimeError::Remote(_)), "{status:?}");
        assert!(matches!(log, RuntimeError::Remote(_)), "{log:?}");
    }

    #[tokio::test]
    async fn a_worker_without_a_fleet_fails_disk_work_with_a_reason() {
        let (engine, _dir) = engine();
        let seat = Seat::new(&engine, worker(), None);
        let app: AppName = "web".parse().unwrap();
        let reason = seat.remove_app_dirs(&app).await;
        assert!(reason.is_err());
    }

    #[tokio::test]
    async fn a_worker_log_waits_for_step_7_5d() {
        let (engine, _dir) = engine();
        let seat = Seat::new(&engine, worker(), None);
        let app: AppName = "web".parse().unwrap();
        let error = seat
            .logs(&app, None, rakitra_core::LogLines::DEFAULT)
            .await
            .unwrap_err();
        assert!(matches!(error, RuntimeError::Remote(_)));
    }

    #[tokio::test]
    async fn a_worker_without_a_fleet_cannot_take_an_upload() {
        let (engine, _dir) = engine();
        let seat = Seat::new(&engine, worker(), None);
        let app: AppName = "web".parse().unwrap();
        let error = seat
            .begin_upload(&app, DeploymentId::generate())
            .await
            .unwrap_err();
        assert!(matches!(error, UploadError::Internal(_)), "{error:?}");
        assert_eq!(error.failure(), DeploymentFailure::Interrupted);
    }

    /// What a scripted worker answers to every call.
    #[derive(Clone)]
    enum Reply {
        Helper(HelperResponse),
        Disk(DiskOutcome),
    }

    /// A fleet whose only worker, `edge-1`, answers each call with `reply`
    /// and records what it was asked.
    fn scripted(
        reply: Reply,
    ) -> (
        Arc<Fleet>,
        crate::fleet::Registration,
        Arc<std::sync::Mutex<Vec<crate::fleet::Task>>>,
    ) {
        let fleet = Fleet::new();
        let (registration, mut incoming) = fleet.register(&"edge-1".parse().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Some(call) = incoming.recv().await {
                record.lock().unwrap().push(call.task.clone());
                match reply.clone() {
                    Reply::Helper(response) => {
                        call.finish(rakitra_link::Outcome::Answered { response });
                    }
                    Reply::Disk(outcome) => {
                        call.finish_disk(outcome);
                    }
                }
            }
        });
        (fleet, registration, seen)
    }

    fn app() -> AppName {
        "web".parse().unwrap()
    }

    fn port() -> AppPort {
        AppPort::try_from(20001).unwrap()
    }

    fn limits() -> rakitra_build::CopyLimits {
        rakitra_build::CopyLimits {
            max_bytes: 10,
            max_entries: 2,
        }
    }

    fn unit_spec() -> UnitSpec {
        UnitSpec {
            app: app(),
            port: port(),
            release: ReleaseId::generate(),
            program: rakitra_ipc::helper::Program::Release("bin/app".parse().unwrap()),
            args: Vec::new().try_into().unwrap(),
            memory: None,
            cpu: None,
        }
    }

    fn build_spec() -> BuildSpec {
        BuildSpec {
            app: app(),
            deployment: DeploymentId::generate(),
            toolchain: "node@24.24.0".parse().unwrap(),
            steps: vec![rakitra_ipc::helper::BuildStep::NpmCi]
                .try_into()
                .unwrap(),
        }
    }

    fn fetch_spec() -> FetchSpec {
        FetchSpec {
            app: app(),
            deployment: DeploymentId::generate(),
            url: "https://example.com/web.git".parse().unwrap(),
            branch: "main".parse().unwrap(),
            auth: None,
        }
    }

    /// Runs every helper-backed operation of a worker's seat and gives
    /// each one's result.
    async fn helper_operations(seat: &Seat<'_>) -> Vec<Result<(), RuntimeError>> {
        vec![
            seat.prepare_app(&app()).await,
            seat.install_env(&app()).await,
            seat.write_instance(&unit_spec()).await,
            seat.start(&app(), port()).await,
            seat.stop(&app(), port()).await,
            seat.remove_instance(&app(), port()).await,
            seat.remove_app(&app()).await,
            seat.build(&build_spec()).await,
            seat.fetch_git(&fetch_spec()).await,
        ]
    }

    /// Runs every disk-backed operation of a worker's seat that answers
    /// with `Done`.
    async fn disk_operations(seat: &Seat<'_>) -> Vec<anyhow::Result<()>> {
        let deployment = DeploymentId::generate();
        let release = ReleaseId::generate();
        vec![
            seat.point_current(&app(), release).await,
            seat.remove_current(&app()).await,
            seat.remove_source(&app(), deployment).await,
            seat.remove_partial(&app(), deployment).await,
            seat.copy_fetch(&app(), deployment, &limits()).await,
            seat.copy_build(&app(), release, &limits()).await,
            seat.copy_source(&app(), deployment, release, &limits())
                .await,
            seat.remove_app_dirs(&app()).await,
            seat.remove_env(&app()).await,
            seat.check(port(), None, false)
                .await
                .map_err(anyhow::Error::msg),
        ]
    }

    #[tokio::test]
    async fn a_worker_does_what_its_helper_says_is_done() {
        let (engine, _dir) = engine();
        let (fleet, _registration, seen) = scripted(Reply::Helper(HelperResponse::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        let results = helper_operations(&seat).await;

        assert!(results.iter().all(Result::is_ok), "{results:?}");
        // remove_app asks twice: data, then the user.
        assert_eq!(seen.lock().unwrap().len(), 10);
        assert!(!seat.is_home());
    }

    fn digest() -> ImageDigest {
        format!("sha256:{}", "a".repeat(64)).parse().unwrap()
    }

    #[tokio::test]
    async fn a_worker_pulls_and_builds_images_with_its_own_helper() {
        let (engine, _dir) = engine();
        let reply = HelperResponse::Image { digest: digest() };
        let (fleet, _registration, seen) = scripted(Reply::Helper(reply));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let image: ImageRef = "docker.io/library/nginx:1.27".parse().unwrap();
        let build = ImageBuild {
            dockerfile: "Dockerfile".parse().unwrap(),
            context: None,
            service: None,
        };

        let pulled = seat
            .pull_image(&app(), ContainerEngine::Podman, &image)
            .await;
        let made = seat
            .build_image(
                &app(),
                ContainerEngine::Podman,
                DeploymentId::generate(),
                &build,
            )
            .await;

        assert_eq!(pulled.unwrap(), digest());
        assert_eq!(made.unwrap(), digest());
        let seen = seen.lock().unwrap();
        assert!(matches!(
            seen[0],
            crate::fleet::Task::Helper(HelperRequest::PullImage { .. })
        ));
        assert!(matches!(
            seen[1],
            crate::fleet::Task::Helper(HelperRequest::BuildImage { .. })
        ));
    }

    #[tokio::test]
    async fn an_image_answer_of_the_wrong_kind_is_unexpected() {
        let (engine, _dir) = engine();
        let (fleet, _registration, _seen) = scripted(Reply::Helper(HelperResponse::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let image: ImageRef = "docker.io/library/nginx:1.27".parse().unwrap();

        let pulled = seat
            .pull_image(&app(), ContainerEngine::Podman, &image)
            .await;

        assert!(matches!(pulled, Err(RuntimeError::UnexpectedAnswer)));
    }

    #[tokio::test]
    async fn a_worker_reads_the_dockerfile_of_its_own_source() {
        let (engine, _dir) = engine();
        let path: ReleasePath = "docker/Dockerfile".parse().unwrap();
        let reply = DiskOutcome::Dockerfile { path: path.clone() };
        let (fleet, _registration, _seen) = scripted(Reply::Disk(reply));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        let found = seat.plan_image(&app(), DeploymentId::generate()).await;

        assert_eq!(found.unwrap(), path);
    }

    #[tokio::test]
    async fn a_worker_that_cannot_read_the_source_fails_the_build() {
        let (engine, _dir) = engine();
        let reply = DiskOutcome::Failed {
            reason: "no Compose file".to_owned(),
        };
        let (fleet, _registration, _seen) = scripted(Reply::Disk(reply));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        let planned = seat.plan_compose(&app(), DeploymentId::generate()).await;

        let (failure, message) = planned.unwrap_err();
        assert_eq!(failure, DeploymentFailure::BuildFailed);
        assert!(message.contains("no Compose file"), "{message}");
    }

    #[tokio::test]
    async fn a_worker_helper_refusal_is_carried_back_as_a_refusal() {
        let (engine, _dir) = engine();
        let failed = HelperResponse::Failed {
            reason: rakitra_ipc::helper::HelperFailure::InUse,
        };
        let (fleet, _registration, _seen) = scripted(Reply::Helper(failed));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        for result in helper_operations(&seat).await {
            assert!(
                matches!(result, Err(RuntimeError::Refused(_))),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_worker_helper_answer_of_the_wrong_kind_is_unexpected() {
        let (engine, _dir) = engine();
        let (fleet, _registration, _seen) = scripted(Reply::Helper(HelperResponse::Pong));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        for result in helper_operations(&seat).await {
            assert!(
                matches!(result, Err(RuntimeError::UnexpectedAnswer)),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_worker_that_is_away_fails_helper_calls_as_remote() {
        let (engine, _dir) = engine();
        let fleet = Fleet::new();
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        for result in helper_operations(&seat).await {
            assert!(matches!(result, Err(RuntimeError::Remote(_))), "{result:?}");
        }
    }

    #[tokio::test]
    async fn a_worker_does_the_disk_work_it_reports_done() {
        let (engine, _dir) = engine();
        let (fleet, _registration, seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let results = disk_operations(&seat).await;
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        // remove_app_dirs asks twice.
        assert_eq!(seen.lock().unwrap().len(), 11);

        seat.remove_releases(&app(), vec![ReleaseId::generate(), ReleaseId::generate()])
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 13);
    }

    #[tokio::test]
    async fn failed_or_busy_disk_work_is_an_error_with_a_reason() {
        let (engine, _dir) = engine();
        for (outcome, text) in [
            (
                DiskOutcome::Failed {
                    reason: "disk full".to_owned(),
                },
                "disk full",
            ),
            (DiskOutcome::Busy, "too many calls"),
            (DiskOutcome::Present { present: true }, "something else"),
        ] {
            let (fleet, _registration, _seen) = scripted(Reply::Disk(outcome));
            let seat = Seat::new(&engine, worker(), Some(&fleet));
            for result in disk_operations(&seat).await {
                let message = format!("{:#}", result.unwrap_err());
                assert!(message.contains(text), "{message}");
            }
            // A failed removal of releases is logged, not returned.
            seat.remove_releases(&app(), vec![ReleaseId::generate()])
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_workers_status_is_read_from_its_answer() {
        let (engine, _dir) = engine();
        let status = DiskOutcome::Status {
            state: "running".to_owned(),
            sub_state: "running".to_owned(),
            main_pid: Some(42),
            restarts: 3,
        };
        let (fleet, _registration, _seen) = scripted(Reply::Disk(status));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        let got = seat.status(&app(), port()).await.unwrap();

        assert_eq!(got.main_pid, Some(42));
        assert_eq!(got.restarts, 3);
        assert_eq!(got.state, InstanceState::from_name("running"));

        let (fleet, _registration, _seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        assert!(matches!(
            seat.status(&app(), port()).await,
            Err(RuntimeError::UnexpectedAnswer)
        ));
    }

    #[tokio::test]
    async fn a_workers_log_is_read_from_its_helper() {
        let (engine, _dir) = engine();
        let logs = HelperResponse::Logs {
            entries: Vec::new(),
            cursor: None,
        };
        let (fleet, _registration, _seen) = scripted(Reply::Helper(logs));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let log = seat.logs(&app(), None, LogLines::DEFAULT).await.unwrap();
        assert_eq!(log.entries.len(), 0);

        let failed = HelperResponse::Failed {
            reason: rakitra_ipc::helper::HelperFailure::InUse,
        };
        let (fleet, _registration, _seen) = scripted(Reply::Helper(failed));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        assert!(matches!(
            seat.logs(&app(), None, LogLines::DEFAULT).await,
            Err(RuntimeError::Refused(_))
        ));

        let (fleet, _registration, _seen) = scripted(Reply::Helper(HelperResponse::Pong));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        assert!(matches!(
            seat.logs(&app(), None, LogLines::DEFAULT).await,
            Err(RuntimeError::UnexpectedAnswer)
        ));
    }

    #[tokio::test]
    async fn a_workers_units_are_checked_before_they_are_trusted() {
        let (engine, _dir) = engine();
        let good = DiskOutcome::Units {
            units: vec![("web".to_owned(), 20001)],
        };
        let (fleet, _registration, _seen) = scripted(Reply::Disk(good));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        assert_eq!(seat.units().await.unwrap(), [(app(), port())]);

        for units in [
            vec![("Not A Name".to_owned(), 20001)],
            vec![("web".to_owned(), 1)],
        ] {
            let (fleet, _registration, _seen) = scripted(Reply::Disk(DiskOutcome::Units { units }));
            let seat = Seat::new(&engine, worker(), Some(&fleet));
            assert!(seat.units().await.is_err());
        }

        let (fleet, _registration, _seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        assert!(seat.units().await.is_err());
    }

    #[tokio::test]
    async fn an_upload_goes_to_the_worker_in_pieces() {
        let (engine, _dir) = engine();
        let (fleet, _registration, seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let deployment = DeploymentId::generate();
        let bytes = vec![7_u8; UPLOAD_CHUNK + 1];

        seat.begin_upload(&app(), deployment).await.unwrap();
        seat.send_upload(&app(), deployment, &bytes).await.unwrap();
        seat.finish_upload(&app(), deployment).await.unwrap();
        seat.remove_partial(&app(), deployment).await.unwrap();

        // begin, two chunks, finish, abort.
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn an_upload_the_worker_rejects_is_told_apart_from_a_broken_channel() {
        let (engine, _dir) = engine();
        let deployment = DeploymentId::generate();

        let rejected = DiskOutcome::Failed {
            reason: format!("{ARCHIVE_PREFIX}a link leaves the source"),
        };
        let (fleet, _registration, _seen) = scripted(Reply::Disk(rejected));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let error = seat.begin_upload(&app(), deployment).await.unwrap_err();
        assert!(matches!(error, UploadError::Rejected(_)), "{error:?}");

        let broken = DiskOutcome::Failed {
            reason: "disk full".to_owned(),
        };
        let (fleet, _registration, _seen) = scripted(Reply::Disk(broken));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let error = seat.finish_upload(&app(), deployment).await.unwrap_err();
        assert!(matches!(error, UploadError::Internal(_)), "{error:?}");

        let (fleet, _registration, _seen) =
            scripted(Reply::Disk(DiskOutcome::Present { present: true }));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        let error = seat
            .send_upload(&app(), deployment, b"x")
            .await
            .unwrap_err();
        assert!(matches!(error, UploadError::Internal(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_worker_cannot_publish_a_static_site() {
        let (engine, _dir) = engine();
        let seat = Seat::new(&engine, worker(), None);
        let error = seat
            .publish_site(
                &app(),
                DeploymentId::generate(),
                ReleaseId::generate(),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, RuntimeError::Remote(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_worker_plan_that_is_not_a_plan_fails_the_build() {
        let (engine, _dir) = engine();
        let deployment = DeploymentId::generate();
        for outcome in [
            DiskOutcome::Done,
            DiskOutcome::Failed {
                reason: "no source".to_owned(),
            },
        ] {
            let (fleet, _registration, _seen) = scripted(Reply::Disk(outcome));
            let seat = Seat::new(&engine, worker(), Some(&fleet));
            let (failure, _) = seat.plan(&app(), deployment).await.unwrap_err();
            assert_eq!(failure, DeploymentFailure::BuildFailed);
        }
    }

    #[tokio::test]
    async fn secrets_are_not_staged_for_a_worker_that_has_no_key() {
        let (engine, _dir) = engine();
        let (fleet, _registration, seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));

        let error = seat.stage_env(&app(), Vec::new()).await.unwrap_err();

        assert!(format!("{error:#}").contains("no key"), "{error:#}");
        assert!(seen.lock().unwrap().is_empty());
    }

    /// A worker `edge-1` the database knows, with the key it joined with.
    async fn keyed_worker(engine: &Deployer) -> Place {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let name: rakitra_core::ServerName = "edge-1".parse().unwrap();
        let server = engine
            .database
            .add_server(&actor, &name, rakitra_db::ServerRole::Worker)
            .await
            .unwrap();
        engine
            .database
            .set_join_token(&actor, server.id, [1; 32], i64::MAX / 2)
            .await
            .unwrap();
        let key = rakitra_crypto::WorkerSecretKey::generate().unwrap();
        engine
            .database
            .redeem_join_token(
                &actor,
                [1; 32],
                "0123456789abcdef0123456789abcdef",
                i64::MAX / 2,
                *key.public().unwrap().as_bytes(),
            )
            .await
            .unwrap();
        Place::Worker {
            id: server.id,
            name,
        }
    }

    #[tokio::test]
    async fn a_worker_gets_its_secrets_sealed_to_its_key() {
        let (engine, _dir) = engine();
        let place = keyed_worker(&engine).await;
        let (fleet, _registration, seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, place, Some(&fleet));
        let vars = vec![(
            "TOKEN".parse().unwrap(),
            SecretString::from("hunter2".to_owned()),
        )];

        seat.stage_env(&app(), vars).await.unwrap();

        let seen = seen.lock().unwrap();
        let [crate::fleet::Task::Disk(DiskRequest::StageEnv { vars, .. })] = seen.as_slice() else {
            panic!("one StageEnv expected, got {seen:?}");
        };
        assert_eq!(vars.len(), 1);
        assert!(!format!("{vars:?}").contains("hunter2"));
    }

    #[tokio::test]
    async fn a_worker_removes_an_app_in_two_steps_and_stops_at_the_first_failure() {
        let (engine, _dir) = engine();
        let (fleet, _registration, seen) = scripted(Reply::Disk(DiskOutcome::Done));
        let seat = Seat::new(&engine, worker(), Some(&fleet));
        seat.remove_app_dirs(&app()).await.unwrap();
        seat.remove_env(&app()).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 3);

        let busy = scripted(Reply::Disk(DiskOutcome::Busy));
        let seat = Seat::new(&engine, worker(), Some(&busy.0));
        let error = seat.remove_app_dirs(&app()).await.unwrap_err();
        assert!(format!("{error:#}").contains("too many"), "{error:#}");
        assert_eq!(
            busy.2.lock().unwrap().len(),
            1,
            "the second step is not tried"
        );
        seat.remove_env(&app()).await.unwrap_err();
    }

    #[test]
    fn a_rejection_by_the_worker_fails_the_build_not_the_server() {
        let error = UploadError::Rejected(anyhow::anyhow!("a link leaves the source"));
        assert_eq!(error.failure(), DeploymentFailure::BuildFailed);
    }

    #[tokio::test]
    async fn the_native_driver_sends_every_operation_to_a_helper_that_is_not_there() {
        let dir = tempfile::tempdir().unwrap();
        let driver = crate::deploy::Driver::Native(rakitra_runtime::NativeDriver::new(
            rakitra_runtime::HelperClient::new(dir.path().join("helper.sock")),
            rakitra_runtime::StatusSource::OpenRc(rakitra_runtime::RcService::default()),
        ));
        let release = ReleaseId::generate();

        // Health checks do not go through the helper: nothing listens here.
        let path = "/healthz".parse().unwrap();
        for (path, published) in [(None, true), (None, false), (Some(&path), true)] {
            let checked = driver.check(port(), path, published).await;
            assert!(checked.is_err(), "{published}: {checked:?}");
        }

        let results = [
            driver.prepare_app(&app()).await,
            driver.install_env(&app()).await,
            driver.write_instance(&unit_spec()).await,
            driver.start(&app(), port()).await,
            driver.remove_instance(&app(), port()).await,
            driver.remove_app(&app()).await,
            driver.build(&build_spec()).await,
            driver.fetch_git(&fetch_spec()).await,
            driver
                .publish_site(&app(), DeploymentId::generate(), release, None)
                .await,
            driver.remove_site(release).await,
            driver
                .prune_sites(rakitra_ipc::helper::SiteKeep::default())
                .await,
        ];

        for (n, result) in results.into_iter().enumerate() {
            assert!(
                matches!(result, Err(RuntimeError::Helper(_))),
                "operation {n}: {result:?}"
            );
        }
        // Status is read from the init system, not asked of the helper:
        // a service that has no script is simply not found.
        assert!(driver.status(&app(), port()).await.is_ok());
        let log = driver.logs(&app(), None, LogLines::DEFAULT).await;
        assert!(matches!(log, Err(RuntimeError::Helper(_))), "{log:?}");
        // Nothing listens on the port.
        assert!(driver.check(port(), None, false).await.is_err());
    }
}
