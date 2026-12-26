//! Where an instance's status is read from: systemd or `OpenRC` (ADR 0040).

use std::path::Path;

use rakitra_core::{AppName, AppPort};
use rakitra_ipc::helper::{instance_name, unit_name};

use crate::{InstanceStatus, RcService, StatusError, Systemctl};

/// The init system `rakitrad` reads statuses from, as the helper chose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusSource {
    /// `systemctl show`.
    Systemd(Systemctl),
    /// `rc-service … status`.
    OpenRc(RcService),
}

impl Default for StatusSource {
    /// What this host runs, found as [`Self::detect`] does in `/run`.
    fn default() -> Self {
        Self::detect(Path::new("/run"))
    }
}

impl StatusSource {
    /// `OpenRC` when `run` (`/run`) holds `openrc` and no `systemd/system`:
    /// the same rule as the helper's, in which systemd wins when both are
    /// there. Anything else reads as systemd, whose failures name
    /// `systemctl`.
    #[must_use]
    pub fn detect(run: &Path) -> Self {
        if !run.join("systemd/system").is_dir() && run.join("openrc").is_dir() {
            Self::OpenRc(RcService::default())
        } else {
            Self::Systemd(Systemctl::default())
        }
    }

    /// The status of the instance of `app` on `port`.
    ///
    /// # Errors
    ///
    /// See [`StatusError`].
    pub async fn show(&self, app: &AppName, port: AppPort) -> Result<InstanceStatus, StatusError> {
        match self {
            Self::Systemd(systemctl) => systemctl.show(&unit_name(app, port)).await,
            Self::OpenRc(rc) => rc.show(&instance_name(app, port)).await,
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
    fn openrc_is_chosen_only_without_systemd() {
        let both = run_dir(&["systemd/system", "openrc"]);
        assert!(matches!(
            StatusSource::detect(both.path()),
            StatusSource::Systemd(_)
        ));
        let openrc = run_dir(&["openrc"]);
        assert!(matches!(
            StatusSource::detect(openrc.path()),
            StatusSource::OpenRc(_)
        ));
    }

    #[test]
    fn anything_else_reads_as_systemd() {
        let none = run_dir(&[]);
        assert!(matches!(
            StatusSource::detect(none.path()),
            StatusSource::Systemd(_)
        ));
        let file = run_dir(&[]);
        std::fs::write(file.path().join("openrc"), "").unwrap();
        assert!(matches!(
            StatusSource::detect(file.path()),
            StatusSource::Systemd(_)
        ));
    }
}
