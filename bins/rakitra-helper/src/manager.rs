//! The init system that runs the apps' instances (ADR 0040).
//!
//! [`ServiceManager`] is what the helper asks of it: write an instance,
//! start, stop or restart it, remove it, and tell whether an app still has
//! one. [`Init`] is the one chosen when the helper starts, and the only
//! implementation the rest of the helper sees; [`Systemd`] and [`OpenRc`] are
//! the two.

use std::path::Path;

use rakitra_core::{AppName, AppPort};
use rakitra_ipc::helper::{ServiceAction, UnitSpec};

use crate::openrc::OpenRc;
use crate::runner::Runner;
use crate::system::{Failure, System};
use crate::unit;

/// What the helper asks of an init system.
pub(crate) trait ServiceManager {
    /// Writes (or rewrites) the instance `spec` describes, without starting it.
    async fn write<R: Runner>(&self, system: &System<R>, spec: &UnitSpec) -> Result<(), Failure>;

    /// Stops an instance, keeps it from starting again, and removes it. One
    /// that is already gone counts as done.
    async fn remove<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
    ) -> Result<(), Failure>;

    /// Starts (and enables), stops (and disables) or restarts an instance.
    async fn service<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
        action: ServiceAction,
    ) -> Result<(), Failure>;

    /// Whether any instance of `app` is still written.
    async fn any_left<R: Runner>(&self, system: &System<R>, app: &AppName)
    -> Result<bool, Failure>;
}

/// systemd: one unit file per instance (ADR 0010).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Systemd;

impl ServiceManager for Systemd {
    async fn write<R: Runner>(&self, system: &System<R>, spec: &UnitSpec) -> Result<(), Failure> {
        unit::write(system, spec).await
    }

    async fn remove<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
    ) -> Result<(), Failure> {
        unit::remove(system, app, port).await
    }

    async fn service<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
        action: ServiceAction,
    ) -> Result<(), Failure> {
        unit::service(system, app, port, action).await
    }

    async fn any_left<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
    ) -> Result<bool, Failure> {
        unit::any_left(&system.paths.units, app).await
    }
}

/// The init system this host runs, found once when the helper starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Init {
    /// systemd.
    Systemd,
    /// `OpenRC` with `supervise-daemon` and `rakitra-run` (ADR 0040).
    OpenRc,
}

/// Why no init system was chosen.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DetectError {
    /// Neither systemd nor `OpenRC` is running.
    Unknown,
}

impl std::fmt::Display for DetectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unknown => "neither systemd nor OpenRC is running: Rakitra needs one of them",
        })
    }
}

impl std::error::Error for DetectError {}

impl Init {
    /// Finds the init system from the runtime directory `run` (`/run`):
    /// systemd marks itself with `systemd/system`, `OpenRC` with `openrc`.
    /// When both are there, systemd wins: it is the one that booted the
    /// host, since `OpenRC`'s directory outlives a switch.
    pub(crate) fn detect(run: &Path) -> Result<Self, DetectError> {
        if run.join("systemd/system").is_dir() {
            Ok(Self::Systemd)
        } else if run.join("openrc").is_dir() {
            Ok(Self::OpenRc)
        } else {
            Err(DetectError::Unknown)
        }
    }
}

impl ServiceManager for Init {
    async fn write<R: Runner>(&self, system: &System<R>, spec: &UnitSpec) -> Result<(), Failure> {
        match self {
            Self::Systemd => Systemd.write(system, spec).await,
            Self::OpenRc => OpenRc.write(system, spec).await,
        }
    }

    async fn remove<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
    ) -> Result<(), Failure> {
        match self {
            Self::Systemd => Systemd.remove(system, app, port).await,
            Self::OpenRc => OpenRc.remove(system, app, port).await,
        }
    }

    async fn service<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
        action: ServiceAction,
    ) -> Result<(), Failure> {
        match self {
            Self::Systemd => Systemd.service(system, app, port, action).await,
            Self::OpenRc => OpenRc.service(system, app, port, action).await,
        }
    }

    async fn any_left<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
    ) -> Result<bool, Failure> {
        match self {
            Self::Systemd => Systemd.any_left(system, app).await,
            Self::OpenRc => OpenRc.any_left(system, app).await,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn run_dir(made: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for sub in made {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        dir
    }

    #[test]
    fn no_init_system_says_what_is_needed() {
        let dir = run_dir(&[]);
        let error = Init::detect(dir.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "neither systemd nor OpenRC is running: Rakitra needs one of them"
        );
    }

    #[test]
    fn systemd_is_found_by_its_runtime_directory() {
        let dir = run_dir(&["systemd/system"]);
        assert_eq!(Init::detect(dir.path()), Ok(Init::Systemd));
    }

    #[test]
    fn systemd_wins_when_both_directories_are_there() {
        let dir = run_dir(&["systemd/system", "openrc"]);
        assert_eq!(Init::detect(dir.path()), Ok(Init::Systemd));
    }

    #[test]
    fn openrc_is_found_by_its_runtime_directory() {
        let dir = run_dir(&["openrc"]);
        assert_eq!(Init::detect(dir.path()), Ok(Init::OpenRc));
    }

    #[test]
    fn an_unknown_init_is_refused() {
        let dir = run_dir(&[]);
        assert_eq!(Init::detect(dir.path()), Err(DetectError::Unknown));
    }

    #[test]
    fn a_missing_run_directory_is_an_unknown_init() {
        let dir = run_dir(&[]);
        assert_eq!(
            Init::detect(&dir.path().join("absent")),
            Err(DetectError::Unknown)
        );
    }

    #[test]
    fn a_file_in_place_of_a_directory_is_not_an_init() {
        // The marker must be a directory: a plain file named like it is not.
        let dir = run_dir(&["systemd"]);
        std::fs::write(dir.path().join("systemd/system"), b"").unwrap();
        std::fs::write(dir.path().join("openrc"), b"").unwrap();
        assert_eq!(Init::detect(dir.path()), Err(DetectError::Unknown));
    }
}
