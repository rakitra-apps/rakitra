//! The deploy engine's part for an app that runs in a container (ADR 0045):
//! its release is a pinned image instead of a directory.

use std::collections::HashSet;

use rakitra_core::{AppPort, EnvVarName, ImageDigest, ImageRef, ReleaseId};
use rakitra_db::{App, Deployment, DeploymentFailure, DeploymentKind, Release, ReleaseRun};
use rakitra_ipc::helper::{
    BUILD_ANSWER_TIMEOUT, ContainerEnv, ContainerUnitSpec, HelperFailure, IMAGE_ANSWER_TIMEOUT,
    ImageKeep,
};
use rakitra_runtime::RuntimeError;
use tracing::info;

use super::{Deployer, Failure, build_failed, helper_failed, log_failure, seat, unit_spec};

impl Deployer {
    /// Pulls the image a deployment names and records it, by digest, as the
    /// deployment's release; the deployment, now starting.
    pub(super) async fn pull_release(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: &Deployment,
    ) -> Result<Deployment, Failure> {
        let what = "pulling the image";
        let image = deployment
            .image
            .as_ref()
            .ok_or_else(|| build_failed(what, &"the deployment names none"))?;
        // Before the pull: the start would refuse these names anyway.
        let vars = self
            .database
            .env_vars(app.id)
            .await
            .map_err(|e| build_failed("reading the env vars", &e))?;
        container_env(vars.into_iter().map(|var| var.name).collect())
            .map_err(|e| build_failed("reading the env vars", &e))?;
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        info!(app = %app.name, deployment = %deployment.id, %image, "pulling the image");
        // A pull takes the helper's one build slot.
        let digest = self
            .when_free(&app.name, IMAGE_ANSWER_TIMEOUT, || {
                seat.pull_image(&app.name, image)
            })
            .await
            .map_err(|error| match error {
                RuntimeError::Refused(HelperFailure::NotInstalled) => build_failed(
                    what,
                    &"Podman is not installed on this server, or it has no systemd",
                ),
                RuntimeError::Refused(HelperFailure::CommandFailed) => build_failed(
                    what,
                    &"the pull failed; check the image's name, and the journal",
                ),
                error => helper_failed(what, &error),
            })?;
        let release = ReleaseId::generate();
        let (starting, _) = self
            .database
            .release_image_built(&self.actor, deployment.id, release, &image.pinned(&digest))
            .await
            .map_err(|e| build_failed("recording the release", &e))?;
        Ok(starting)
    }

    /// Builds the image of a container app from the deployment's source,
    /// fetching it first for a Git one, and records it as the release
    /// (ADR 0045, amendment 1.4). The source goes whatever happens.
    pub(super) async fn build_image_release(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: &Deployment,
    ) -> Result<Deployment, Failure> {
        let digest = self.build_image(seat, app, deployment).await;
        self.remove_source(seat, &app.name, deployment.id).await;
        let digest = digest?;
        let what = "recording the release";
        let image: ImageRef = format!("localhost/rakitra/{}", app.name)
            .parse()
            .map_err(|_| build_failed(what, &"the app's name makes no image name"))?;
        let release = ReleaseId::generate();
        let (starting, _) = self
            .database
            .release_image_built(&self.actor, deployment.id, release, &image.pinned(&digest))
            .await
            .map_err(|e| build_failed(what, &e))?;
        Ok(starting)
    }

    async fn build_image(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: &Deployment,
    ) -> Result<ImageDigest, Failure> {
        let what = "building the image";
        if deployment.kind == DeploymentKind::Git {
            self.fetch_source(seat, app, deployment.id).await?;
        }
        let dockerfile = seat.plan_image(&app.name, deployment.id).await?;
        // Before the build: the start would refuse these names anyway.
        let vars = self
            .database
            .env_vars(app.id)
            .await
            .map_err(|e| build_failed("reading the env vars", &e))?;
        container_env(vars.into_iter().map(|var| var.name).collect())
            .map_err(|e| build_failed("reading the env vars", &e))?;
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        info!(app = %app.name, deployment = %deployment.id, %dockerfile, "building the image");
        self.when_free(&app.name, BUILD_ANSWER_TIMEOUT, || {
            seat.build_image(&app.name, deployment.id, &dockerfile)
        })
        .await
        .map_err(|error| match error {
            RuntimeError::Refused(HelperFailure::NotInstalled) => build_failed(
                what,
                &"Podman is not installed on this server, or it has no systemd",
            ),
            RuntimeError::Refused(HelperFailure::BuildFailed) => {
                build_failed(what, &"the build failed; its log is in the journal")
            }
            RuntimeError::Refused(HelperFailure::DiskFull) => build_failed(
                what,
                &"the app's storage passed 5 GiB, or the disk is nearly full",
            ),
            error => helper_failed(what, &error),
        })
    }

    /// Writes the unit of the instance on `port` that runs `release`, as a
    /// process or as a container; whether it is a container, whose port
    /// Podman publishes.
    pub(super) async fn write_release_unit(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        port: AppPort,
        release: &Release,
        env: Vec<EnvVarName>,
    ) -> Result<bool, Failure> {
        let what = "writing the unit";
        let image = match &release.run {
            ReleaseRun::Program(command) => {
                seat.write_instance(&unit_spec(app, port, release.id, command))
                    .await
                    .map_err(|e| helper_failed(what, &e))?;
                return Ok(false);
            }
            ReleaseRun::Image(image) => image,
        };
        let start_failed = |error: String| (DeploymentFailure::StartFailed, error);
        let container = app
            .runtime
            .container()
            .ok_or_else(|| start_failed("the app does not run in a container".to_owned()))?;
        let spec = ContainerUnitSpec {
            app: app.name.clone(),
            port,
            release: release.id,
            image: image.clone(),
            container_port: container.port,
            memory: app.memory,
            cpu: app.cpu,
            env: container_env(env).map_err(start_failed)?,
            writable_root: container.options.writable_root,
            capabilities: container.options.capabilities.clone(),
        };
        seat.write_container(&spec)
            .await
            .map_err(|e| helper_failed(what, &e))?;
        Ok(true)
    }

    /// Has the helper remove a container app's images that no release it
    /// keeps runs, logging a failure.
    pub(super) async fn prune_images(&self, app: &App) {
        if app.runtime.container().is_none() {
            return;
        }
        let releases = match self.database.releases(app.id).await {
            Ok(releases) => releases,
            Err(error) => {
                log_failure("reading the images to keep", Err::<(), _>(error));
                return;
            }
        };
        let digests: HashSet<_> = releases
            .into_iter()
            .filter_map(|release| match release.run {
                // A pinned image always has a digest that parses.
                ReleaseRun::Image(image) => image.digest().parse().ok(),
                ReleaseRun::Program(_) => None,
            })
            .collect();
        let Ok(keep) = ImageKeep::try_from(digests.into_iter().collect::<Vec<_>>()) else {
            tracing::warn!(app = %app.name, "too many images to list; all are left");
            return;
        };
        let seat = match self.seat_of(app).await {
            Ok(seat) => seat,
            Err(error) => {
                log_failure("reading the app's server", Err::<(), _>(error));
                return;
            }
        };
        log_failure(
            &format!("removing {}'s unused images", app.name),
            seat.remove_images(&app.name, keep).await,
        );
    }
}

/// The names a container gets its values by, or why it cannot have them.
fn container_env(names: Vec<EnvVarName>) -> Result<ContainerEnv, String> {
    ContainerEnv::try_from(names).map_err(|error| {
        format!("{error}; rename or remove PATH, HOME, TMPDIR and names like LD_* or PODMAN_*")
    })
}
