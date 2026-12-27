//! The native runtime: apps as systemd services under their own user.

use rakitra_core::{
    AppName, AppPort, ContainerEngine, DeploymentId, ImageDigest, ImageRef, LogCursor, LogLines,
    MemorySize, ReleaseId, ReleasePath,
};
use rakitra_ipc::helper::{
    BuildSpec, ContainerUnitSpec, FetchSpec, HelperRequest, HelperResponse, ImageBuild, ImageKeep,
    ServiceAction, SiteKeep, UnitSpec,
};

use rakitra_ipc::network::Network;

use crate::{AppLog, HelperClient, InstanceStatus, RuntimeDriver, RuntimeError, StatusSource};

/// Runs apps as services of systemd or `OpenRC` through `rakitra-helper`
/// (ADR 0010, ADR 0040).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeDriver {
    helper: HelperClient,
    status: StatusSource,
}

impl NativeDriver {
    /// A driver that asks `helper` for changes and `status` for status.
    #[must_use]
    pub const fn new(helper: HelperClient, status: StatusSource) -> Self {
        Self { helper, status }
    }

    async fn service(
        &self,
        app: &AppName,
        port: AppPort,
        action: ServiceAction,
    ) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::Service {
                app: app.clone(),
                port,
                action,
            })
            .await
    }
}

impl RuntimeDriver for NativeDriver {
    async fn prepare_app(&self, app: &AppName) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::CreateAppUser { app: app.clone() })
            .await
    }

    async fn install_env(&self, app: &AppName) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::InstallEnvFile { app: app.clone() })
            .await
    }

    async fn write_instance(&self, spec: &UnitSpec) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::WriteUnit { spec: spec.clone() })
            .await
    }

    async fn start(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        self.service(app, port, ServiceAction::Start).await
    }

    async fn stop(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        self.service(app, port, ServiceAction::Stop).await
    }

    async fn restart(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        self.service(app, port, ServiceAction::Restart).await
    }

    async fn remove_instance(&self, app: &AppName, port: AppPort) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::RemoveUnit {
                app: app.clone(),
                port,
            })
            .await
    }

    async fn remove_app(&self, app: &AppName) -> Result<(), RuntimeError> {
        // Data first: the helper refuses while a unit is left, and the user
        // must outlive the files it owns until they are gone.
        self.helper
            .carry_out(HelperRequest::RemoveAppData { app: app.clone() })
            .await?;
        self.helper
            .carry_out(HelperRequest::DeleteAppUser { app: app.clone() })
            .await
    }

    async fn pull_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        image: &ImageRef,
    ) -> Result<ImageDigest, RuntimeError> {
        self.helper
            .image(HelperRequest::PullImage {
                app: app.clone(),
                engine,
                image: image.clone(),
                memory: MemorySize::IMAGE_PULL,
            })
            .await
    }

    async fn build_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        deployment: DeploymentId,
        build: &ImageBuild,
    ) -> Result<ImageDigest, RuntimeError> {
        self.helper
            .image(HelperRequest::BuildImage {
                app: app.clone(),
                engine,
                deployment,
                build: build.clone(),
            })
            .await
    }

    async fn write_container(&self, spec: &ContainerUnitSpec) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::WriteContainerUnit { spec: spec.clone() })
            .await
    }

    async fn remove_images(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        keep: ImageKeep,
    ) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::RemoveImages {
                app: app.clone(),
                engine,
                keep,
            })
            .await
    }

    async fn build(&self, spec: &BuildSpec) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::RunBuild { spec: spec.clone() })
            .await
    }

    async fn fetch_git(&self, spec: &FetchSpec) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::FetchGit { spec: spec.clone() })
            .await
    }

    async fn publish_site(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        dir: Option<&ReleasePath>,
    ) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::PublishSite {
                app: app.clone(),
                deployment,
                release,
                dir: dir.cloned(),
            })
            .await
    }

    async fn remove_site(&self, release: ReleaseId) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::RemoveSite { release })
            .await
    }

    async fn prune_sites(&self, keep: SiteKeep) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::PruneSites { keep })
            .await
    }

    async fn apply_connections(&self, network: Network) -> Result<(), RuntimeError> {
        self.helper
            .carry_out(HelperRequest::ApplyConnections { network })
            .await
    }

    async fn status(&self, app: &AppName, port: AppPort) -> Result<InstanceStatus, RuntimeError> {
        self.status
            .show(app, port)
            .await
            .map_err(RuntimeError::Status)
    }

    async fn logs(
        &self,
        app: &AppName,
        after: Option<LogCursor>,
        max: LogLines,
    ) -> Result<AppLog, RuntimeError> {
        let request = HelperRequest::ReadLogs {
            app: app.clone(),
            after,
            max,
        };
        match self.helper.ask(request).await? {
            HelperResponse::Logs { entries, cursor } => Ok(AppLog { entries, cursor }),
            HelperResponse::Failed { reason } => Err(RuntimeError::Refused(reason)),
            HelperResponse::Pong
            | HelperResponse::Version { .. }
            | HelperResponse::Done
            | HelperResponse::Image { .. }
            | HelperResponse::ServerManagement { .. }
            | HelperResponse::Inventory { .. }
            | HelperResponse::Inspected { .. }
            | HelperResponse::HostUsage { .. }
            | HelperResponse::AppUsage { .. }
            | HelperResponse::BuildLog { .. }
            | HelperResponse::Usage { .. }
            | HelperResponse::ContainerLog { .. }
            | HelperResponse::Services { .. }
            | HelperResponse::Created { .. }
            | HelperResponse::ItemsPresent { .. }
            | HelperResponse::Terminal { .. }
            | HelperResponse::TerminalOutput { .. }
            | HelperResponse::Registries { .. } => Err(RuntimeError::UnexpectedAnswer),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::PathBuf;

    use rakitra_ipc::helper::{ContainerRun, HelperFailure, LogEntry, Program};

    use super::*;
    use crate::StatusError;
    use crate::client::tests::FakeHelper;

    fn app() -> AppName {
        "web".parse().unwrap()
    }

    fn port() -> AppPort {
        "20001".parse().unwrap()
    }

    fn spec() -> UnitSpec {
        UnitSpec {
            app: app(),
            port: port(),
            release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            program: Program::Release("bin/server".parse().unwrap()),
            args: Vec::new().try_into().unwrap(),
            memory: None,
            cpu: None,
        }
    }

    fn driver(helper: &FakeHelper) -> NativeDriver {
        NativeDriver::new(helper.client(), StatusSource::default())
    }

    #[tokio::test]
    async fn a_pull_gives_the_digest_the_helper_read() {
        let digest: ImageDigest = format!("sha256:{}", "a".repeat(64)).parse().unwrap();
        let image: ImageRef = "docker.io/library/nginx:1.27".parse().unwrap();
        let helper = FakeHelper::start(vec![
            HelperResponse::Image {
                digest: digest.clone(),
            },
            HelperResponse::Done,
            HelperResponse::Failed {
                reason: HelperFailure::InUse,
            },
        ]);
        let driver = driver(&helper);

        let pulled = driver
            .pull_image(&app(), ContainerEngine::Podman, &image)
            .await
            .unwrap();
        let other = driver
            .pull_image(&app(), ContainerEngine::Podman, &image)
            .await
            .unwrap_err();
        let busy = driver
            .pull_image(&app(), ContainerEngine::Podman, &image)
            .await
            .unwrap_err();

        assert_eq!(pulled, digest);
        assert!(matches!(other, RuntimeError::UnexpectedAnswer), "{other:?}");
        assert!(
            matches!(busy, RuntimeError::Refused(HelperFailure::InUse)),
            "{busy:?}"
        );
        assert_eq!(
            helper.asked().first(),
            Some(&HelperRequest::PullImage {
                app: app(),
                engine: ContainerEngine::Podman,
                image,
                memory: MemorySize::IMAGE_PULL,
            })
        );
    }

    #[tokio::test]
    async fn each_change_is_one_helper_request() {
        let helper = FakeHelper::start(vec![HelperResponse::Done; 7]);
        let driver = driver(&helper);

        driver.prepare_app(&app()).await.unwrap();
        driver.install_env(&app()).await.unwrap();
        driver.write_instance(&spec()).await.unwrap();
        driver.start(&app(), port()).await.unwrap();
        driver.stop(&app(), port()).await.unwrap();
        driver.restart(&app(), port()).await.unwrap();
        driver.remove_instance(&app(), port()).await.unwrap();

        let service = |action| HelperRequest::Service {
            app: app(),
            port: port(),
            action,
        };
        assert_eq!(
            helper.asked(),
            [
                HelperRequest::CreateAppUser { app: app() },
                HelperRequest::InstallEnvFile { app: app() },
                HelperRequest::WriteUnit { spec: spec() },
                service(ServiceAction::Start),
                service(ServiceAction::Stop),
                service(ServiceAction::Restart),
                HelperRequest::RemoveUnit {
                    app: app(),
                    port: port()
                },
            ]
        );
    }

    #[tokio::test]
    async fn each_container_change_is_one_helper_request() {
        let digest: ImageDigest = format!("sha256:{}", "a".repeat(64)).parse().unwrap();
        let helper = FakeHelper::start(vec![
            HelperResponse::Image {
                digest: digest.clone(),
            },
            HelperResponse::Done,
            HelperResponse::Done,
            HelperResponse::Done,
        ]);
        let driver = driver(&helper);
        let deployment: DeploymentId = "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap();
        let build = ImageBuild {
            dockerfile: "Dockerfile".parse().unwrap(),
            context: None,
            service: None,
        };
        let unit = ContainerUnitSpec {
            app: app(),
            engine: ContainerEngine::Podman,
            port: port(),
            release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8e".parse().unwrap(),
            run: ContainerRun::Image(format!("docker.io/library/nginx@{digest}").parse().unwrap()),
            container_port: "80".parse().unwrap(),
            memory: None,
            cpu: None,
            env: Vec::new().try_into().unwrap(),
            writable_root: false,
            capabilities: std::collections::BTreeSet::new(),
        };

        let built = driver
            .build_image(&app(), ContainerEngine::Podman, deployment, &build)
            .await
            .unwrap();
        driver.write_container(&unit).await.unwrap();
        driver
            .remove_images(&app(), ContainerEngine::Podman, ImageKeep::default())
            .await
            .unwrap();
        driver.apply_connections(Network::default()).await.unwrap();

        assert_eq!(built, digest);
        assert_eq!(
            helper.asked(),
            [
                HelperRequest::BuildImage {
                    app: app(),
                    engine: ContainerEngine::Podman,
                    deployment,
                    build,
                },
                HelperRequest::WriteContainerUnit { spec: unit },
                HelperRequest::RemoveImages {
                    app: app(),
                    engine: ContainerEngine::Podman,
                    keep: ImageKeep::default(),
                },
                HelperRequest::ApplyConnections {
                    network: Network::default(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn logs_answered_with_something_else_are_refused() {
        let helper = FakeHelper::start(vec![HelperResponse::Done]);

        let error = driver(&helper)
            .logs(&app(), None, "10".parse().unwrap())
            .await
            .unwrap_err();

        assert!(matches!(error, RuntimeError::UnexpectedAnswer), "{error:?}");
    }

    #[tokio::test]
    async fn a_build_is_one_helper_request() {
        let helper = FakeHelper::start(vec![HelperResponse::Failed {
            reason: HelperFailure::BuildFailed,
        }]);
        let spec = BuildSpec {
            app: app(),
            deployment: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            toolchain: "go@1.27.5".parse().unwrap(),
            steps: vec![rakitra_ipc::helper::BuildStep::GoBuild { package: None }]
                .try_into()
                .unwrap(),
        };

        let error = driver(&helper).build(&spec).await.unwrap_err();

        assert!(matches!(
            error,
            RuntimeError::Refused(HelperFailure::BuildFailed)
        ));
        assert_eq!(helper.asked(), [HelperRequest::RunBuild { spec }]);
    }

    #[tokio::test]
    async fn publishing_and_removing_a_site_are_one_helper_request_each() {
        let helper = FakeHelper::start(vec![
            HelperResponse::Failed {
                reason: HelperFailure::SiteInvalid,
            },
            HelperResponse::Done,
            HelperResponse::Done,
        ]);
        let deployment: DeploymentId = "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap();
        let release: ReleaseId = "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8e".parse().unwrap();
        let dir: ReleasePath = "dist".parse().unwrap();

        let error = driver(&helper)
            .publish_site(&app(), deployment, release, Some(&dir))
            .await
            .unwrap_err();
        driver(&helper)
            .publish_site(&app(), deployment, release, None)
            .await
            .unwrap();
        driver(&helper).remove_site(release).await.unwrap();

        assert!(matches!(
            error,
            RuntimeError::Refused(HelperFailure::SiteInvalid)
        ));
        let publish = |dir| HelperRequest::PublishSite {
            app: app(),
            deployment,
            release,
            dir,
        };
        assert_eq!(
            helper.asked(),
            [
                publish(Some(dir)),
                publish(None),
                HelperRequest::RemoveSite { release },
            ]
        );
    }

    #[tokio::test]
    async fn pruning_sites_is_one_helper_request() {
        let helper = FakeHelper::start(vec![HelperResponse::Done]);
        let release: ReleaseId = "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8e".parse().unwrap();
        let keep = SiteKeep::try_from(vec![release]).unwrap();

        driver(&helper).prune_sites(keep.clone()).await.unwrap();

        assert_eq!(helper.asked(), [HelperRequest::PruneSites { keep }]);
    }

    #[tokio::test]
    async fn a_fetch_is_one_helper_request() {
        let helper = FakeHelper::start(vec![
            HelperResponse::Failed {
                reason: HelperFailure::FetchFailed,
            },
            HelperResponse::Done,
        ]);
        let spec = FetchSpec {
            app: app(),
            deployment: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            url: "https://git.example.com/shop/web".parse().unwrap(),
            branch: "main".parse().unwrap(),
            auth: None,
        };

        let error = driver(&helper).fetch_git(&spec).await.unwrap_err();
        driver(&helper).fetch_git(&spec).await.unwrap();

        assert!(matches!(
            error,
            RuntimeError::Refused(HelperFailure::FetchFailed)
        ));
        assert_eq!(
            helper.asked(),
            [
                HelperRequest::FetchGit { spec: spec.clone() },
                HelperRequest::FetchGit { spec }
            ]
        );
    }

    #[tokio::test]
    async fn removing_an_app_removes_its_data_then_its_user() {
        let helper = FakeHelper::start(vec![HelperResponse::Done, HelperResponse::Done]);

        driver(&helper).remove_app(&app()).await.unwrap();

        assert_eq!(
            helper.asked(),
            [
                HelperRequest::RemoveAppData { app: app() },
                HelperRequest::DeleteAppUser { app: app() },
            ]
        );
    }

    #[tokio::test]
    async fn the_user_stays_when_the_data_cannot_go() {
        let helper = FakeHelper::start(vec![HelperResponse::Failed {
            reason: HelperFailure::InUse,
        }]);

        let error = driver(&helper).remove_app(&app()).await.unwrap_err();

        assert!(
            matches!(error, RuntimeError::Refused(HelperFailure::InUse)),
            "{error:?}"
        );
        assert_eq!(
            helper.asked(),
            [HelperRequest::RemoveAppData { app: app() }]
        );
    }

    #[tokio::test]
    async fn a_log_read_is_one_helper_request() {
        let entry = LogEntry {
            time: 1_796_947_200_000_000,
            port: port(),
            priority: Some(6),
            message: "listening".to_owned(),
        };
        let cursor: LogCursor = "s=1;i=2".parse().unwrap();
        let helper = FakeHelper::start(vec![
            HelperResponse::Logs {
                entries: vec![entry.clone()],
                cursor: Some(cursor.clone()),
            },
            HelperResponse::Failed {
                reason: HelperFailure::InUse,
            },
            HelperResponse::Done,
        ]);
        let driver = driver(&helper);
        let max = LogLines::try_from(7).unwrap();

        let read = driver.logs(&app(), None, max).await.unwrap();
        let busy = driver
            .logs(&app(), Some(cursor.clone()), LogLines::MAX)
            .await
            .unwrap_err();
        let odd = driver.logs(&app(), None, max).await.unwrap_err();

        assert_eq!(
            read,
            AppLog {
                entries: vec![entry],
                cursor: Some(cursor.clone())
            }
        );
        assert!(
            matches!(busy, RuntimeError::Refused(HelperFailure::InUse)),
            "{busy:?}"
        );
        assert!(matches!(odd, RuntimeError::UnexpectedAnswer), "{odd:?}");
        assert_eq!(
            helper.asked(),
            [
                HelperRequest::ReadLogs {
                    app: app(),
                    after: None,
                    max
                },
                HelperRequest::ReadLogs {
                    app: app(),
                    after: Some(cursor),
                    max: LogLines::MAX
                },
                HelperRequest::ReadLogs {
                    app: app(),
                    after: None,
                    max
                },
            ]
        );
    }

    #[tokio::test]
    async fn status_reads_the_instances_unit() {
        let helper = FakeHelper::start(Vec::new());
        // echo answers with the arguments, which are not a status.
        let driver = NativeDriver::new(
            helper.client(),
            StatusSource::Systemd(crate::Systemctl::at(PathBuf::from("/usr/bin/echo"))),
        );

        let error = driver.status(&app(), port()).await.unwrap_err();

        assert!(
            matches!(error, RuntimeError::Status(StatusError::Malformed(_))),
            "{error:?}"
        );
    }
}
