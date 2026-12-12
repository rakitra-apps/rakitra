//! Where releases, `current` links, units and staged env files are
//! (ADR 0010, ADR 0011).
//!
//! `rakitrad` owns the apps directory: it removes release directories and
//! swaps `current` itself. Units belong to root, so it only reads their
//! names; changing them goes through the helper.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result};
use rakitra_core::{AppName, AppPort, ReleaseId};
use rakitra_ipc::helper::unit_prefix;

/// Where apps live unless a test says otherwise.
pub(crate) const APPS_DIR: &str = "/srv/rakitra/apps";

/// Where the helper writes units.
pub(crate) const UNITS_DIR: &str = "/etc/systemd/system";

/// The places the deploy engine works with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Layout {
    /// `<apps>/<app>/releases/<release>` and `<apps>/<app>/current`.
    pub(crate) apps: PathBuf,
    /// The units the helper wrote, read to find strays.
    pub(crate) units: PathBuf,
    /// Where env files are staged for the helper to install.
    pub(crate) env_staging: PathBuf,
}

/// Numbers the temporary links of [`Layout::point_current`].
static LINKS: AtomicU64 = AtomicU64::new(0);

impl Layout {
    /// The installed places, with env files staged in `data_dir`.
    pub(crate) fn installed(data_dir: &Path) -> Self {
        Self {
            apps: PathBuf::from(APPS_DIR),
            units: PathBuf::from(UNITS_DIR),
            env_staging: data_dir.join("env-staging"),
        }
    }

    fn app(&self, app: &AppName) -> PathBuf {
        self.apps.join(app.as_str())
    }

    /// Points `<app>/current` at `release`, replacing the link at once: a
    /// new link next to it, renamed over it.
    pub(crate) fn point_current(&self, app: &AppName, release: ReleaseId) -> Result<()> {
        let dir = self.app(app);
        let number = LINKS.fetch_add(1, Ordering::Relaxed);
        let temporary = dir.join(format!(".current.{number}.tmp"));
        let _ = fs::remove_file(&temporary);
        std::os::unix::fs::symlink(format!("releases/{release}"), &temporary)
            .with_context(|| format!("linking {}", temporary.display()))?;
        fs::rename(&temporary, dir.join("current")).with_context(|| {
            let _ = fs::remove_file(&temporary);
            format!("replacing {}/current", dir.display())
        })
    }

    /// Removes a release's directory, if it is there.
    pub(crate) fn remove_release(&self, app: &AppName, release: ReleaseId) -> Result<()> {
        let path = self.app(app).join("releases").join(release.to_string());
        remove_tree(&path)
    }

    /// Removes an app's whole directory, if it is there.
    pub(crate) fn remove_app(&self, app: &AppName) -> Result<()> {
        remove_tree(&self.app(app))
    }

    /// Removes an app's staged env file, if it is there.
    pub(crate) fn remove_env(&self, app: &AppName) -> Result<()> {
        let path = self.env_staging.join(format!("{app}.env"));
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
        }
    }

    /// The apps that have a directory, by name; other entries are skipped.
    pub(crate) fn apps(&self) -> Result<Vec<AppName>> {
        Ok(names(&self.apps)?
            .into_iter()
            .filter_map(|name| name.parse().ok())
            .collect())
    }

    /// The release directories an app has; other entries are skipped.
    pub(crate) fn releases(&self, app: &AppName) -> Result<Vec<ReleaseId>> {
        Ok(names(&self.app(app).join("releases"))?
            .into_iter()
            .filter_map(|name| name.parse().ok())
            .collect())
    }

    /// The instances that have a unit, from the units' names.
    pub(crate) fn units(&self) -> Result<Vec<(AppName, AppPort)>> {
        Ok(names(&self.units)?
            .into_iter()
            .filter_map(|name| unit(&name))
            .collect())
    }

    /// Makes sure an app has a staged env file for the helper: an empty one
    /// unless one is there. Values join in step 3.7.
    pub(crate) fn stage_env(&self, app: &AppName) -> Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.env_staging)
            .with_context(|| format!("creating {}", self.env_staging.display()))?;
        let path = self.env_staging.join(format!("{app}.env"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error).with_context(|| format!("creating {}", path.display())),
        }
    }
}

/// The app and port a unit's file name holds, if it is one of Rakitra's.
fn unit(name: &str) -> Option<(AppName, AppPort)> {
    let rest = name.strip_prefix("rakitra-")?.strip_suffix(".service")?;
    let (app, port) = rest.split_once("--")?;
    let app: AppName = app.parse().ok()?;
    let port: AppPort = port.parse().ok()?;
    // Only the one spelling the helper writes.
    (format!("{}{}.service", unit_prefix(&app), port.get()) == name).then_some((app, port))
}

/// The names in `dir`, or none when it does not exist.
fn names(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("listing {}", dir.display())),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        if let Ok(name) = entry.file_name().into_string() {
            found.push(name);
        }
    }
    found.sort();
    Ok(found)
}

/// Removes a directory tree without following links inside it.
fn remove_tree(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn layout(root: &Path) -> Layout {
        Layout {
            apps: root.join("apps"),
            units: root.join("units"),
            env_staging: root.join("staging"),
        }
    }

    fn web() -> AppName {
        "web".parse().unwrap()
    }

    #[test]
    fn the_installed_places_are_fixed() {
        let layout = Layout::installed(Path::new("/var/lib/rakitra"));
        assert_eq!(layout.apps, Path::new("/srv/rakitra/apps"));
        assert_eq!(layout.units, Path::new("/etc/systemd/system"));
        assert_eq!(
            layout.env_staging,
            Path::new("/var/lib/rakitra/env-staging")
        );
    }

    #[test]
    fn current_points_at_the_release_and_moves_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        let (first, second) = (ReleaseId::generate(), ReleaseId::generate());
        fs::create_dir_all(layout.app(&web()).join("releases")).unwrap();

        layout.point_current(&web(), first).unwrap();
        layout.point_current(&web(), second).unwrap();

        let current = layout.app(&web()).join("current");
        let target = fs::read_link(&current).unwrap();
        assert_eq!(target, Path::new(&format!("releases/{second}")));
        assert_eq!(names(&layout.app(&web())).unwrap(), ["current", "releases"]);
        // An app directory that is not there cannot hold a link.
        assert!(
            layout
                .point_current(&"api".parse().unwrap(), first)
                .is_err()
        );
    }

    #[test]
    fn replacing_a_directory_named_current_fails_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.app(&web()).join("current").join("x")).unwrap();

        assert!(layout.point_current(&web(), ReleaseId::generate()).is_err());
        assert_eq!(names(&layout.app(&web())).unwrap(), ["current"]);
    }

    #[test]
    fn release_and_app_directories_are_listed_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        let release = ReleaseId::generate();
        let releases = layout.app(&web()).join("releases");
        fs::create_dir_all(releases.join(release.to_string()).join("bin")).unwrap();
        fs::create_dir_all(releases.join("not-a-release")).unwrap();
        fs::create_dir_all(dir.path().join("apps").join("Not_An_App")).unwrap();

        assert_eq!(layout.apps().unwrap(), [web()]);
        assert_eq!(layout.releases(&web()).unwrap(), [release]);
        layout.remove_release(&web(), release).unwrap();
        layout.remove_release(&web(), release).unwrap();
        assert_eq!(layout.releases(&web()).unwrap(), []);
        remove_tree(&layout.app(&web())).unwrap();
        assert_eq!(layout.apps().unwrap(), []);
        assert_eq!(layout.releases(&web()).unwrap(), []);
    }

    #[test]
    fn a_tree_that_cannot_be_removed_or_listed_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::write(dir.path().join("apps"), "").unwrap();
        assert!(layout.apps().is_err());
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(remove_tree(&file).is_err());
    }

    #[test]
    fn names_that_are_not_text_are_skipped() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let odd = std::ffi::OsStr::from_bytes(b"web\xff");
        fs::write(dir.path().join(odd), "").unwrap();
        fs::write(dir.path().join("web"), "").unwrap();

        assert_eq!(names(dir.path()).unwrap(), ["web"]);
    }

    #[test]
    fn only_rakitra_units_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        assert_eq!(layout.units().unwrap(), []);
        fs::create_dir(&layout.units).unwrap();
        for name in [
            "rakitra-web--20001.service",
            "rakitra-web--20001.service.d",
            "rakitra-web--8080.service",
            "rakitra-Web--20002.service",
            "rakitra-web--020003.service",
            "rakitra-web.service",
            ".rakitra-web--20004.service.1.tmp",
            "sshd.service",
        ] {
            fs::write(layout.units.join(name), "").unwrap();
        }

        assert_eq!(layout.units().unwrap(), [(web(), "20001".parse().unwrap())]);
    }

    #[test]
    fn an_env_file_is_staged_once_and_root_only() {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());

        layout.stage_env(&web()).unwrap();
        let path = layout.env_staging.join("web.env");
        fs::write(&path, "A=1\n").unwrap();
        layout.stage_env(&web()).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "A=1\n");
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&layout.env_staging), 0o700);

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::remove_dir(&path).unwrap();
        fs::write(dir.path().join("blocked"), "").unwrap();
        let blocked = Layout {
            env_staging: dir.path().join("blocked"),
            ..layout.clone()
        };
        assert!(blocked.stage_env(&web()).is_err());
        let unwritable = Layout {
            env_staging: dir.path().join("ro"),
            ..layout
        };
        fs::create_dir(&unwritable.env_staging).unwrap();
        fs::set_permissions(&unwritable.env_staging, fs::Permissions::from_mode(0o500)).unwrap();
        let result = unwritable.stage_env(&web());
        fs::set_permissions(&unwritable.env_staging, fs::Permissions::from_mode(0o700)).unwrap();
        // Root writes anyway; anyone else is refused.
        if rakitra_testkit::own_uid().unwrap() != 0 {
            assert!(result.is_err());
        }
    }
}
