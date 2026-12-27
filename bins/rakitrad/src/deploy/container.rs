//! The deploy engine's part for an app that runs in a container (ADR 0045):
//! its release is a pinned image instead of a directory.

use std::collections::HashSet;

use rakitra_build::ImageSource;
use rakitra_core::{
    AppPort, ContainerEngine, DeploymentId, EnvVarName, ImageDigest, ImageRef, PinnedImage,
    ReleaseId, Service, Services,
};
use rakitra_db::{App, Deployment, DeploymentFailure, DeploymentKind, Release, ReleaseRun};
use rakitra_ipc::helper::{
    BUILD_ANSWER_TIMEOUT, ContainerEnv, ContainerRun, ContainerUnitSpec, HelperFailure,
    IMAGE_ANSWER_TIMEOUT, ImageBuild, ImageKeep,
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
        self.check_container_env(app).await?;
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        info!(app = %app.name, deployment = %deployment.id, %image, "pulling the image");
        let digest = self.pull_image(seat, app, image).await?;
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
        if deployment.kind == DeploymentKind::Git {
            self.fetch_source(seat, app, deployment.id).await?;
        }
        let dockerfile = seat.plan_image(&app.name, deployment.id).await?;
        // Before the build: the start would refuse these names anyway.
        self.check_container_env(app).await?;
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        info!(app = %app.name, deployment = %deployment.id, %dockerfile, "building the image");
        let build = ImageBuild {
            dockerfile,
            context: None,
            service: None,
        };
        self.run_build(seat, app, deployment.id, &build).await
    }

    /// Pulls or builds the image of every service of a Compose app, from the
    /// deployment's source, and records them as one release (ADR 0046). The
    /// source goes whatever happens.
    pub(super) async fn build_services_release(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: &Deployment,
    ) -> Result<Deployment, Failure> {
        let services = self.service_images(seat, app, deployment).await;
        self.remove_source(seat, &app.name, deployment.id).await;
        let services = services?;
        let release = ReleaseId::generate();
        let (starting, _) = self
            .database
            .release_services_built(&self.actor, deployment.id, release, &services)
            .await
            .map_err(|e| build_failed("recording the release", &e))?;
        Ok(starting)
    }

    async fn service_images(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: &Deployment,
    ) -> Result<Services<PinnedImage>, Failure> {
        if deployment.kind == DeploymentKind::Git {
            self.fetch_source(seat, app, deployment.id).await?;
        }
        let planned = seat.plan_compose(&app.name, deployment.id).await?;
        self.check_container_env(app).await?;
        seat.prepare_app(&app.name)
            .await
            .map_err(|e| helper_failed("preparing the app's user", &e))?;
        let mut services = Vec::new();
        for service in planned.as_slice() {
            let what = "reading the Compose file";
            let name = &service.name;
            info!(app = %app.name, deployment = %deployment.id, service = name.as_str(), "getting the image");
            let image = match &service.image {
                ImageSource::Pull(image) => {
                    let digest = self.pull_image(seat, app, image).await;
                    image.pinned(&digest.map_err(|failure| of_service(name.as_str(), failure))?)
                }
                ImageSource::Build {
                    context,
                    dockerfile,
                } => {
                    let build = ImageBuild {
                        dockerfile: dockerfile.clone(),
                        context: context.clone(),
                        service: Some(name.clone()),
                    };
                    let digest = self.run_build(seat, app, deployment.id, &build).await;
                    let image: ImageRef =
                        format!("localhost/rakitra/{}/{}", app.name, name.as_str())
                            .parse()
                            .map_err(|_| build_failed(what, &"the names make no image name"))?;
                    image.pinned(&digest.map_err(|failure| of_service(name.as_str(), failure))?)
                }
            };
            services.push(Service {
                name: service.name.clone(),
                image,
                command: service.command.clone(),
                env: service.env.clone(),
                volumes: service.volumes.clone(),
            });
        }
        Services::try_from(services).map_err(|e| build_failed("reading the Compose file", &e))
    }

    /// Refuses the app's env vars a container cannot have.
    async fn check_container_env(&self, app: &App) -> Result<(), Failure> {
        let vars = self
            .database
            .env_vars(app.id)
            .await
            .map_err(|e| build_failed("reading the env vars", &e))?;
        container_env(vars.into_iter().map(|var| var.name).collect())
            .map_err(|e| build_failed("reading the env vars", &e))?;
        Ok(())
    }

    async fn pull_image(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        image: &ImageRef,
    ) -> Result<ImageDigest, Failure> {
        let what = "pulling the image";
        // A pull takes the helper's one build slot.
        self.when_free(&app.name, IMAGE_ANSWER_TIMEOUT, || {
            seat.pull_image(&app.name, engine_of(app), image)
        })
        .await
        .map_err(|error| match error {
            RuntimeError::Refused(HelperFailure::NotInstalled) => {
                build_failed(what, &not_installed(engine_of(app)))
            }
            RuntimeError::Refused(HelperFailure::CommandFailed) => build_failed(
                what,
                &"the pull failed; check the image's name, and the journal",
            ),
            error => helper_failed(what, &error),
        })
    }

    async fn run_build(
        &self,
        seat: &seat::Seat<'_>,
        app: &App,
        deployment: DeploymentId,
        build: &ImageBuild,
    ) -> Result<ImageDigest, Failure> {
        let what = "building the image";
        self.when_free(&app.name, BUILD_ANSWER_TIMEOUT, || {
            seat.build_image(&app.name, engine_of(app), deployment, build)
        })
        .await
        .map_err(|error| match error {
            RuntimeError::Refused(HelperFailure::NotInstalled) => {
                build_failed(what, &not_installed(engine_of(app)))
            }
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
        let run = match &release.run {
            ReleaseRun::Program(command) => {
                seat.write_instance(&unit_spec(app, port, release.id, command))
                    .await
                    .map_err(|e| helper_failed(what, &e))?;
                return Ok(false);
            }
            ReleaseRun::Image(image) => ContainerRun::Image(image.clone()),
            ReleaseRun::Services(services) => ContainerRun::Services(services.clone()),
        };
        let start_failed = |error: String| (DeploymentFailure::StartFailed, error);
        let container = app
            .runtime
            .container()
            .ok_or_else(|| start_failed("the app does not run in a container".to_owned()))?;
        let spec = ContainerUnitSpec {
            app: app.name.clone(),
            engine: container.engine,
            port,
            release: release.id,
            run,
            container_port: container.port,
            memory: app.memory,
            cpu: app.cpu,
            // A service names its own; the unit's env file holds them all.
            env: match &release.run {
                ReleaseRun::Services(_) => ContainerEnv::default(),
                _ => container_env(env).map_err(start_failed)?,
            },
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
            .flat_map(|release| match release.run {
                ReleaseRun::Image(image) => vec![image],
                ReleaseRun::Services(services) => services
                    .as_slice()
                    .iter()
                    .map(|service| service.image.clone())
                    .collect(),
                ReleaseRun::Program(_) => Vec::new(),
            })
            // A pinned image always has a digest that parses.
            .filter_map(|image| image.digest().parse().ok())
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
            seat.remove_images(&app.name, engine_of(app), keep).await,
        );
    }
}

/// The engine of a container app.
fn engine_of(app: &App) -> ContainerEngine {
    app.runtime
        .container()
        .map_or(ContainerEngine::Podman, |container| container.engine)
}

/// Why a server cannot get or build an image for `engine`.
fn not_installed(engine: ContainerEngine) -> &'static str {
    match engine {
        ContainerEngine::Podman => "Podman is not installed on this server, or it has no systemd",
        ContainerEngine::Docker => {
            "a Docker app needs Docker and Podman (which builds its images) on a server with systemd"
        }
    }
}

/// `failure`, saying which service it is of.
fn of_service(service: &str, (kind, detail): Failure) -> Failure {
    (kind, format!("service {service}: {detail}"))
}

/// The names a container gets its values by, or why it cannot have them.
fn container_env(names: Vec<EnvVarName>) -> Result<ContainerEnv, String> {
    ContainerEnv::try_from(names).map_err(|error| {
        format!("{error}; rename or remove PATH, HOME, TMPDIR and names like LD_* or PODMAN_*")
    })
}
