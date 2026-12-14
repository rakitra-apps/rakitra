//! Runs apps for `rakitrad`.
//!
//! [`RuntimeDriver`] is what the rest of `rakitrad` sees of a runtime
//! ([02-runtime](../../../docs/02-runtime.md)). [`NativeDriver`] runs apps
//! as systemd services: what needs root goes to `rakitra-helper` through
//! [`HelperClient`], and an instance's status is read with
//! `systemctl show`, which needs no privilege (ADR 0010).
//!
//! Building joined in step 3.4 (ADR 0012); health checks, logs and stats
//! join the trait in the roadmap steps that bring them.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::future::Future;

use rakitra_core::{AppName, AppPort};
use rakitra_ipc::IpcError;
use rakitra_ipc::helper::{BuildSpec, FetchSpec, HelperFailure, UnitSpec};

mod client;
mod native;
mod status;

pub use client::{DEFAULT_HELPER_SOCKET, HelperClient};
pub use native::NativeDriver;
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

    /// Builds a release from the source `rakitrad` put in place, as the
    /// app's user. Waits for the whole build: up to 30 minutes.
    fn build(&self, spec: &BuildSpec) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// Fetches a Git repository's branch into the app's build cache, as
    /// the app's user (ADR 0011, amendment 3.5b). Waits for the whole
    /// fetch: up to 10 minutes.
    fn fetch_git(&self, spec: &FetchSpec) -> impl Future<Output = Result<(), RuntimeError>> + Send;

    /// What an instance is doing.
    fn status(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<InstanceStatus, RuntimeError>> + Send;
}
