//! Runs apps for `rakitrad`.
//!
//! [`RuntimeDriver`] is what the rest of `rakitrad` sees of a runtime
//! ([02-runtime](../../../docs/02-runtime.md)). [`NativeDriver`] runs apps
//! as systemd services: what needs root goes to `rakitra-helper` through
//! [`HelperClient`], and an instance's status is read with
//! `systemctl show`, which needs no privilege (ADR 0010).
//!
//! Building joined in step 3.4 (ADR 0012) and reading an app's log in
//! step 3.7 (ADR 0015); health checks and stats join the trait in the
//! roadmap steps that bring them.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::future::Future;

use rakitra_core::{
    AppName, AppPort, ContainerEngine, DeploymentId, ImageDigest, ImageRef, LogCursor, LogLines,
    ReleaseId, ReleasePath,
};
use rakitra_ipc::IpcError;
use rakitra_ipc::helper::{
    BuildSpec, ContainerUnitSpec, FetchSpec, HelperFailure, ImageBuild, ImageKeep, LogEntry,
    SiteKeep, UnitSpec,
};
use rakitra_ipc::network::Network;

mod client;
mod native;
mod rc_status;
mod source;
mod status;

pub use client::{DEFAULT_HELPER_SOCKET, HelperClient};
pub use native::NativeDriver;
pub use rc_status::RcService;
pub use source::StatusSource;
pub use status::{InstanceState, InstanceStatus, StatusError, Systemctl};

/// Why the runtime could not do what it was asked.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    /// Talking to `rakitra-helper` failed.
    #[error("talking to rakitra-helper failed")]
    Helper(#[source] IpcError),
    /// `rakitra-helper` did not carry the request out.
    #[error("rakitra-helper did not carry the request out: {0:?}")]
    Refused(HelperFailure),
    /// `rakitra-helper` answered with something that does not answer the
    /// request, such as `pong` to a change.
    #[error("rakitra-helper gave an answer that does not fit the request")]
    UnexpectedAnswer,
    /// Reading an instance's status failed.
    #[error("reading the instance's status failed")]
    Status(#[source] StatusError),
    /// A worker's `rakitra-helper` could not be asked: the worker is away,
    /// busy, or did not answer, or the request is one it does not take.
    #[error("the worker could not be asked: {0}")]
    Remote(String),
}

/// What one read of an app's log found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLog {
    /// The entries, oldest first.
    pub entries: Vec<LogEntry>,
    /// Where the next read goes on from: the cursor of the last entry, the
    /// read's `after` when there was none, or nothing when the app has no
    /// log yet.
    pub cursor: Option<LogCursor>,
}

/// What `rakitrad` asks of a runtime.
///
/// One app has one Linux user and its env file; each running release of it
/// is an instance on its own port.
pub trait RuntimeDriver: Send + Sync {
    /// Makes what an app needs before its first instance: its user.
    fn prepare_app(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Installs the env file `rakitrad` staged for the app.
    fn install_env(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Writes (or rewrites) one instance, without starting it.
    fn write_instance(
        &self,
        spec: &UnitSpec,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Starts an instance, and starts it again after a reboot.
    fn start(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Stops an instance, and keeps it stopped after a reboot.
    fn stop(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Restarts an instance.
    fn restart(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Stops an instance and removes it.
    fn remove_instance(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Removes an app whose instances are all removed: its data, its env
    /// file and its user.
    fn remove_app(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Pulls a container app's image from its registry, for `engine`,
    /// and says which content it got (ADR 0045). Waits for the whole pull:
    /// up to 10 minutes.
    fn pull_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        image: &ImageRef,
    ) -> impl Future<Output = Result<ImageDigest, RuntimeError>> + Send;

    /// Builds a container app's image from a deployment's source, as the
    /// app's user, and says which content it made (ADR 0045, amendment
    /// 1.4). Waits for the whole build: up to half an hour.
    fn build_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        deployment: DeploymentId,
        build: &ImageBuild,
    ) -> impl Future<Output = Result<ImageDigest, RuntimeError>> + Send;

    /// Writes (or rewrites) one container instance, without starting it.
    fn write_container(
        &self,
        spec: &ContainerUnitSpec,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Removes the images a container app has pulled, except `keep`.
    fn remove_images(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        keep: ImageKeep,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Builds a release from the source `rakitrad` put in place, as the
    /// app's user. Waits for the whole build: up to 30 minutes.
    fn build(&self, spec: &BuildSpec) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Fetches a Git repository's branch into the app's build cache, as
    /// the app's user (ADR 0011, amendment 3.5b). Waits for the whole
    /// fetch: up to 10 minutes.
    fn fetch_git(&self, spec: &FetchSpec) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Copies the public folder of a deployment's source into the files the
    /// proxy serves as a static release (ADR 0020). A release already
    /// published counts as done. Waits for the whole copy: up to 10
    /// minutes.
    fn publish_site(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        dir: Option<&ReleasePath>,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Removes the files of a static release. One that is not there counts
    /// as done.
    fn remove_site(
        &self,
        release: ReleaseId,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Removes every static release the helper holds that is not in
    /// `keep`, and what a copy cut short left.
    fn prune_sites(&self, keep: SiteKeep) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Puts in place the rules of the connections between this server's
    /// apps, replacing the ones before (ADR 0049).
    fn apply_connections(
        &self,
        network: Network,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// What an instance is doing.
    fn status(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<InstanceStatus, RuntimeError>> + Send;

    /// Reads at most `max` entries of the app's log: those after `after`,
    /// or the last ones without it.
    fn logs(
        &self,
        app: &AppName,
        after: Option<LogCursor>,
        max: LogLines,
    ) -> impl Future<Output = Result<AppLog, RuntimeError>> + Send;
}
