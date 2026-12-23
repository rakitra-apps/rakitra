//! Where releases, `current` links, units and staged env files are
//! (ADR 0010, ADR 0011).
//!
//! `rakitrad` owns the apps directory: it copies builds into releases,
//! removes release and source directories, and swaps `current` itself.
//! Units and build directories belong to others, so it only reads them;
//! changing them goes through the helper.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result};
use rakitra_build::{CopyLimits, TOOLCHAINS_DIR, copy_release};
use rakitra_core::{AppName, AppPort, DeploymentId, ReleaseId};
use rakitra_ipc::helper::unit_prefix;

/// Where apps live unless a test says otherwise.
pub(crate) const APPS_DIR: &str = "/srv/rakitra/apps";

/// Where the helper writes units.
pub(crate) const UNITS_DIR: &str = "/etc/systemd/system";

/// Where systemd keeps each app's build directory (ADR 0012).
pub(crate) const BUILD_CACHE_DIR: &str = "/var/cache/rakitra-build";

/// The mode of the directories `rakitrad` makes for an app: its user reads
/// and runs what is inside.
const APP_DIR_MODE: u32 = 0o755;

/// The places the deploy engine works with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Layout {
    /// `<apps>/<app>/releases/<release>` and `<apps>/<app>/current`.
    pub(crate) apps: PathBuf,
    /// The units the helper wrote, read to find strays.
    pub(crate) units: PathBuf,
    /// Where env files are staged for the helper to install.
    pub(crate) env_staging: PathBuf,
    /// Installed toolchains, `<name>@<x.y.z>`.
    pub(crate) toolchains: PathBuf,
    /// `<cache>/<app>/work`: the build the helper ran last.
    pub(crate) build_cache: PathBuf,
}

/// Numbers the temporary files of [`Layout::point_current`] and
/// [`Layout::stage_env`].
static LINKS: AtomicU64 = AtomicU64::new(0);

impl Layout {
    /// The installed places, with env files staged in `data_dir`.
    pub(crate) fn installed(data_dir: &Path) -> Self {
        Self {
            apps: PathBuf::from(APPS_DIR),
            units: PathBuf::from(UNITS_DIR),
            env_staging: data_dir.join("env-staging"),
            toolchains: PathBuf::from(TOOLCHAINS_DIR),
            build_cache: PathBuf::from(BUILD_CACHE_DIR),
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

    /// Removes `current`, for an app that runs no release as a process.
    pub(crate) fn remove_current(&self, app: &AppName) -> Result<()> {
        let current = self.app(app).join("current");
        match fs::remove_file(&current) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", current.display()))
            }
            _ => Ok(()),
        }
    }

    /// Removes a release's directory, if it is there.
    pub(crate) fn remove_release(&self, app: &AppName, release: ReleaseId) -> Result<()> {
        let path = self.app(app).join("releases").join(release.to_string());
        remove_tree(&path)
    }

    /// The source a deployment builds: `<app>/sources/<deployment>`.
    pub(crate) fn source(&self, app: &AppName, deployment: DeploymentId) -> PathBuf {
        self.app(app).join("sources").join(deployment.to_string())
    }

    /// Whether a deployment's source is a directory, not a link to one.
    pub(crate) fn has_source(&self, app: &AppName, deployment: DeploymentId) -> Result<bool> {
        let path = self.source(app, deployment);
        match fs::symlink_metadata(&path) {
            Ok(meta) => Ok(meta.file_type().is_dir()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Removes a deployment's source, if it is there.
    pub(crate) fn remove_source(&self, app: &AppName, deployment: DeploymentId) -> Result<()> {
        remove_tree(&self.source(app, deployment))
    }

    /// The deployments an app has a source for; other entries are skipped.
    pub(crate) fn sources(&self, app: &AppName) -> Result<Vec<DeploymentId>> {
        Ok(names(&self.app(app).join("sources"))?
            .into_iter()
            .filter_map(|name| name.parse().ok())
            .collect())
    }

    /// Where an upload is extracted until it is whole:
    /// `<app>/sources/.<deployment>.part`, which [`Self::sources`] skips.
    fn partial(&self, app: &AppName, deployment: DeploymentId) -> PathBuf {
        self.app(app)
            .join("sources")
            .join(format!(".{deployment}.part"))
    }

    /// Makes an empty directory to extract an upload into, in place of
    /// what an earlier try left there, and answers its path. The app's
    /// directory must be there already: the helper makes it.
    pub(crate) fn begin_source(&self, app: &AppName, deployment: DeploymentId) -> Result<PathBuf> {
        make_app_dir(&self.app(app).join("sources"))?;
        let partial = self.partial(app, deployment);
        remove_tree(&partial)?;
        make_app_dir(&partial)?;
        Ok(partial)
    }

    /// Makes a whole upload the deployment's source, at once. A source
    /// already there stays: it is not this upload's.
    pub(crate) fn finish_source(&self, app: &AppName, deployment: DeploymentId) -> Result<()> {
        let partial = self.partial(app, deployment);
        let source = self.source(app, deployment);
        if fs::symlink_metadata(&source).is_ok() {
            anyhow::bail!("{} is there already", source.display());
        }
        fs::rename(&partial, &source).with_context(|| format!("renaming {}", partial.display()))
    }

    /// Copies the repository the helper fetched last for the app into the
    /// deployment's source, through a partial directory renamed whole, with
    /// the same rules as a build (ADR 0011, amendment 3.5c). A copy that
    /// fails leaves no partial directory behind.
    pub(crate) fn copy_fetch(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        limits: &CopyLimits,
    ) -> Result<()> {
        make_app_dir(&self.app(app).join("sources"))?;
        let partial = self.partial(app, deployment);
        remove_tree(&partial)?;
        let from = self.build_cache.join(app.as_str()).join("fetch");
        if let Err(error) = copy_release(&from, &partial, limits) {
            let _ = remove_tree(&partial);
            return Err(anyhow::Error::new(error).context("copying the fetched repository"));
        }
        self.finish_source(app, deployment).inspect_err(|_| {
            let _ = remove_tree(&partial);
        })
    }

    /// Removes what an upload left, whole or not, if anything.
    pub(crate) fn discard_upload(&self, app: &AppName, deployment: DeploymentId) -> Result<()> {
        self.remove_partial(app, deployment)?;
        self.remove_source(app, deployment)
    }

    /// Removes an upload not yet whole, if it is there.
    pub(crate) fn remove_partial(&self, app: &AppName, deployment: DeploymentId) -> Result<()> {
        remove_tree(&self.partial(app, deployment))
    }

    /// The deployments an app has an upload under way, or cut short, for.
    pub(crate) fn partial_sources(&self, app: &AppName) -> Result<Vec<DeploymentId>> {
        Ok(names(&self.app(app).join("sources"))?
            .into_iter()
            .filter_map(|name| name.strip_prefix('.')?.strip_suffix(".part")?.parse().ok())
            .collect())
    }

    /// Copies the app's last build into the new release directory. A copy
    /// that fails leaves no release directory behind.
    pub(crate) fn copy_build(
        &self,
        app: &AppName,
        release: ReleaseId,
        limits: &CopyLimits,
    ) -> Result<()> {
        let from = self.build_cache.join(app.as_str()).join("work");
        self.copy_into_release(app, release, &from, limits)
            .context("copying the build into the release")
    }

    /// Copies a deployment's source, a finished program that needs no
    /// build (ADR 0013), into the new release directory, with the same
    /// rules as a build. A copy that fails leaves no release directory
    /// behind.
    pub(crate) fn copy_source(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        limits: &CopyLimits,
    ) -> Result<()> {
        let from = self.source(app, deployment);
        self.copy_into_release(app, release, &from, limits)
            .context("copying the source into the release")
    }

    /// Copies `from` into the new release directory `release`.
    fn copy_into_release(
        &self,
        app: &AppName,
        release: ReleaseId,
        from: &Path,
        limits: &CopyLimits,
    ) -> Result<()> {
        let app_dir = self.app(app);
        // The helper makes the app's directory with the app's user, closed
        // to other apps; making it here would leave it open to them.
        if !fs::symlink_metadata(&app_dir).is_ok_and(|seen| seen.file_type().is_dir()) {
            anyhow::bail!(
                "{} is not a directory the helper made for the app",
                app_dir.display()
            );
        }
        let releases = app_dir.join("releases");
        make_app_dir(&releases)?;
        let to = releases.join(release.to_string());
        // Only a directory this copy makes may be removed when it fails.
        if !matches!(fs::symlink_metadata(&to), Err(error) if error.kind() == ErrorKind::NotFound) {
            anyhow::bail!("release {release} is already there");
        }
        copy_release(from, &to, limits).map(drop).map_err(|error| {
            // Whatever made it across goes; it is removed again by
            // recovery as a stray release when this fails too.
            let _ = remove_tree(&to);
            anyhow::Error::new(error)
        })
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

    /// Stages an app's env file for the helper, in place of the one there.
    ///
    /// `contents` goes into a new temporary file only `rakitrad` reads,
    /// renamed over the staged file once whole: the helper never reads a
    /// file half written, nor one another process could have opened.
    pub(crate) fn stage_env(&self, app: &AppName, contents: &[u8]) -> Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.env_staging)
            .with_context(|| format!("creating {}", self.env_staging.display()))?;
        let number = LINKS.fetch_add(1, Ordering::Relaxed);
        let temporary = self.env_staging.join(format!(".{app}.env.{number}.tmp"));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| file.write_all(contents));
        if let Err(error) = written {
            let _ = fs::remove_file(&temporary);
            return Err(error).with_context(|| format!("writing {}", temporary.display()));
        }
        let path = self.env_staging.join(format!("{app}.env"));
        fs::rename(&temporary, &path).with_context(|| {
            let _ = fs::remove_file(&temporary);
            format!("replacing {}", path.display())
        })
    }

    /// Removes every staged env file, and the temporary files a stop cut
    /// short left: what is staged is installed before a deployment goes
    /// on, so none is needed once `rakitrad` starts again.
    pub(crate) fn clear_env_staging(&self) -> Result<()> {
        let entries = match fs::read_dir(&self.env_staging) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("listing {}", self.env_staging.display()));
            }
        };
        // Every name, text or not: nothing else belongs here. One entry
        // that will not go does not keep the others, and their secrets.
        let mut first = Ok(());
        for entry in entries {
            let entry = entry.with_context(|| format!("listing {}", self.env_staging.display()))?;
            let path = entry.path();
            // Nothing else changes the directory while recovery runs.
            if let Err(error) = fs::remove_file(&path)
                && first.is_ok()
            {
                first = Err(error).with_context(|| format!("removing {}", path.display()));
            }
        }
        first
    }
}

/// Makes `path` a directory with [`APP_DIR_MODE`], whatever the umask, or
/// leaves the directory there. A link there is refused.
fn make_app_dir(path: &Path) -> Result<()> {
    open_app_dir(path).with_context(|| format!("making {} a directory", path.display()))
}

/// The work of [`make_app_dir`]. The mode is set through the directory
/// opened, and only when that is the directory seen without following a
/// link: a directory made before, or under a tighter umask, opens up too.
fn open_app_dir(path: &Path) -> io::Result<()> {
    if let Err(error) = DirBuilder::new().mode(APP_DIR_MODE).create(path)
        && error.kind() != ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let seen = fs::symlink_metadata(path)?;
    let dir = fs::File::open(path)?;
    let opened = dir.metadata()?;
    if !seen.file_type().is_dir() || (seen.dev(), seen.ino()) != (opened.dev(), opened.ino()) {
        return Err(io::Error::from(ErrorKind::NotADirectory));
    }
    dir.set_permissions(fs::Permissions::from_mode(APP_DIR_MODE))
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
    use super::*;

    fn layout(root: &Path) -> Layout {
        Layout {
            apps: root.join("apps"),
            units: root.join("units"),
            env_staging: root.join("staging"),
            toolchains: root.join("toolchains"),
            build_cache: root.join("cache"),
        }
    }

    fn web() -> AppName {
        "web".parse().unwrap()
    }

    #[test]
    fn current_is_removed_when_it_is_there() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.app(&web()).join("releases")).unwrap();
        let current = layout.app(&web()).join("current");

        // Nothing to remove is no failure.
        layout.remove_current(&web()).unwrap();
        layout.point_current(&web(), ReleaseId::generate()).unwrap();
        layout.remove_current(&web()).unwrap();
        assert!(fs::symlink_metadata(&current).is_err());

        // A directory in its place is left, and said.
        fs::create_dir(&current).unwrap();
        assert!(layout.remove_current(&web()).is_err());
        assert!(current.is_dir());
    }

    #[test]
    fn the_installed_places_are_fixed() {
        rakitra_testkit::log::init();
        let layout = Layout::installed(Path::new("/var/lib/rakitra"));
        assert_eq!(layout.apps, Path::new("/srv/rakitra/apps"));
        assert_eq!(layout.units, Path::new("/etc/systemd/system"));
        assert_eq!(
            layout.env_staging,
            Path::new("/var/lib/rakitra/env-staging")
        );
        assert_eq!(layout.toolchains, Path::new("/srv/rakitra/toolchains"));
        assert_eq!(layout.build_cache, Path::new("/var/cache/rakitra-build"));
    }

    #[test]
    fn current_points_at_the_release_and_moves_at_once() {
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.app(&web()).join("current").join("x")).unwrap();

        assert!(layout.point_current(&web(), ReleaseId::generate()).is_err());
        assert_eq!(names(&layout.app(&web())).unwrap(), ["current"]);
    }

    #[test]
    fn release_and_app_directories_are_listed_and_removed() {
        rakitra_testkit::log::init();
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

    const LIMITS: CopyLimits = CopyLimits {
        max_bytes: 1024,
        max_entries: 16,
    };

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn a_source_is_a_directory_named_by_its_deployment() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        let (kept, other) = (DeploymentId::generate(), DeploymentId::generate());
        assert!(!layout.has_source(&web(), kept).unwrap());
        assert_eq!(layout.sources(&web()).unwrap(), []);
        let source = layout.source(&web(), kept);
        assert_eq!(
            source,
            dir.path().join("apps/web/sources").join(kept.to_string())
        );
        fs::create_dir_all(source.join("src")).unwrap();
        fs::create_dir_all(layout.app(&web()).join("sources/not-an-id")).unwrap();
        // A link to a directory is not a source.
        std::os::unix::fs::symlink(&source, layout.source(&web(), other)).unwrap();

        assert!(layout.has_source(&web(), kept).unwrap());
        assert!(!layout.has_source(&web(), other).unwrap());
        let mut both = vec![kept, other];
        both.sort();
        let mut listed = layout.sources(&web()).unwrap();
        listed.sort();
        assert_eq!(listed, both);
        layout.remove_source(&web(), other).unwrap();
        layout.remove_source(&web(), kept).unwrap();
        layout.remove_source(&web(), kept).unwrap();
        assert_eq!(layout.sources(&web()).unwrap(), []);
        assert!(source.parent().unwrap().join("not-an-id").is_dir());
    }

    #[test]
    fn an_upload_is_extracted_aside_and_becomes_the_source_at_once() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        let (upload, other) = (DeploymentId::generate(), DeploymentId::generate());
        // No app directory: the helper has not made it.
        assert!(layout.begin_source(&web(), upload).is_err());
        assert!(!dir.path().join("apps/web").exists());
        fs::create_dir_all(layout.app(&web())).unwrap();

        let partial = layout.begin_source(&web(), upload).unwrap();
        assert_eq!(
            partial,
            dir.path()
                .join("apps/web/sources")
                .join(format!(".{upload}.part"))
        );
        assert_eq!(mode(&partial), 0o755);
        assert_eq!(mode(partial.parent().unwrap()), 0o755);
        fs::write(partial.join("left"), "x").unwrap();
        // A second try starts empty.
        let partial = layout.begin_source(&web(), upload).unwrap();
        assert_eq!(names(&partial).unwrap(), Vec::<String>::new());
        fs::write(partial.join("main.go"), "package main").unwrap();
        fs::create_dir_all(layout.app(&web()).join("sources/.not-an-id.part")).unwrap();
        fs::create_dir_all(layout.app(&web()).join("sources/.x.y")).unwrap();
        assert_eq!(layout.partial_sources(&web()).unwrap(), [upload]);
        assert_eq!(layout.sources(&web()).unwrap(), []);

        layout.finish_source(&web(), upload).unwrap();
        assert!(layout.has_source(&web(), upload).unwrap());
        assert!(layout.source(&web(), upload).join("main.go").is_file());
        assert_eq!(layout.partial_sources(&web()).unwrap(), []);
        // Nothing to finish twice.
        assert!(layout.finish_source(&web(), upload).is_err());
        // A second upload of the same deployment never replaces its source.
        let again = layout.begin_source(&web(), upload).unwrap();
        fs::write(again.join("evil.go"), "package evil").unwrap();
        assert!(layout.finish_source(&web(), upload).is_err());
        assert!(layout.source(&web(), upload).join("main.go").is_file());
        assert!(!layout.source(&web(), upload).join("evil.go").exists());
        layout.remove_partial(&web(), upload).unwrap();

        layout.begin_source(&web(), other).unwrap();
        layout.discard_upload(&web(), other).unwrap();
        layout.discard_upload(&web(), upload).unwrap();
        layout.discard_upload(&web(), upload).unwrap();
        assert_eq!(layout.sources(&web()).unwrap(), []);
        assert_eq!(layout.partial_sources(&web()).unwrap(), []);
        assert_eq!(
            names(&layout.app(&web()).join("sources")).unwrap(),
            [".not-an-id.part", ".x.y"]
        );
    }

    #[test]
    fn an_upload_is_never_extracted_through_a_link() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        let upload = DeploymentId::generate();
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(layout.app(&web())).unwrap();
        std::os::unix::fs::symlink(&elsewhere, layout.app(&web()).join("sources")).unwrap();
        assert!(layout.begin_source(&web(), upload).is_err());

        fs::remove_file(layout.app(&web()).join("sources")).unwrap();
        fs::create_dir_all(layout.app(&web()).join("sources")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, layout.partial(&web(), upload)).unwrap();
        // The link is removed, not followed, and a directory made instead.
        let partial = layout.begin_source(&web(), upload).unwrap();
        assert!(fs::symlink_metadata(&partial).unwrap().is_dir());
        assert!(elsewhere.is_dir());
    }

    #[test]
    fn a_source_that_cannot_be_read_is_an_error() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::write(dir.path().join("apps"), "").unwrap();
        assert!(layout.has_source(&web(), DeploymentId::generate()).is_err());
    }

    #[test]
    fn a_build_is_copied_into_a_new_release_others_can_read() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir(&layout.apps).unwrap();
        // The helper made the app's directory closed to other apps; it
        // stays that way.
        fs::create_dir(layout.app(&web())).unwrap();
        fs::set_permissions(layout.app(&web()), fs::Permissions::from_mode(0o750)).unwrap();
        let work = layout.build_cache.join("web/work");
        fs::create_dir_all(work.join("lib")).unwrap();
        fs::write(work.join("lib/app.js"), "ok").unwrap();
        let release = ReleaseId::generate();

        layout.copy_build(&web(), release, &LIMITS).unwrap();

        let copied = layout
            .app(&web())
            .join("releases")
            .join(release.to_string());
        assert_eq!(fs::read_to_string(copied.join("lib/app.js")).unwrap(), "ok");
        assert_eq!(mode(&layout.app(&web())), 0o750);
        assert_eq!(mode(&layout.app(&web()).join("releases")), 0o755);
        // The same release twice is refused, and the first copy stays.
        assert!(layout.copy_build(&web(), release, &LIMITS).is_err());
        assert_eq!(layout.releases(&web()).unwrap(), [release]);
    }

    #[test]
    fn a_build_that_cannot_be_copied_leaves_no_release() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.app(&web())).unwrap();
        let release = ReleaseId::generate();
        // No build at all.
        assert!(layout.copy_build(&web(), release, &LIMITS).is_err());
        // A build over the limits, cut short after some was copied.
        let work = layout.build_cache.join("web/work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("big"), vec![0_u8; 2048]).unwrap();
        let error = layout.copy_build(&web(), release, &LIMITS).unwrap_err();
        assert!(
            format!("{error:#}").contains("more than 1024 bytes"),
            "{error:#}"
        );
        assert_eq!(layout.releases(&web()).unwrap(), []);
        assert!(
            !layout
                .app(&web())
                .join("releases")
                .join(release.to_string())
                .exists()
        );
    }

    #[test]
    fn a_fetched_repository_becomes_the_source_whole_or_not_at_all() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.app(&web())).unwrap();
        let deployment = DeploymentId::generate();
        // Nothing fetched: nothing is left.
        assert!(layout.copy_fetch(&web(), deployment, &LIMITS).is_err());
        assert_eq!(layout.partial_sources(&web()).unwrap(), []);
        assert!(!layout.has_source(&web(), deployment).unwrap());
        // A fetch over the limits is cut short and leaves nothing either.
        let fetch = layout.build_cache.join("web/fetch");
        fs::create_dir_all(fetch.join("src")).unwrap();
        fs::write(fetch.join("big"), vec![0_u8; 2048]).unwrap();
        let error = layout.copy_fetch(&web(), deployment, &LIMITS).unwrap_err();
        assert!(
            format!("{error:#}").contains("more than 1024 bytes"),
            "{error:#}"
        );
        assert_eq!(layout.partial_sources(&web()).unwrap(), []);
        assert!(!layout.has_source(&web(), deployment).unwrap());
        // What an earlier try left aside is replaced.
        fs::remove_file(fetch.join("big")).unwrap();
        fs::write(fetch.join("src/main.rs"), "fn main() {}").unwrap();
        fs::create_dir_all(layout.partial(&web(), deployment).join("stale")).unwrap();
        layout.copy_fetch(&web(), deployment, &LIMITS).unwrap();
        let source = layout.source(&web(), deployment);
        assert_eq!(
            fs::read_to_string(source.join("src/main.rs")).unwrap(),
            "fn main() {}"
        );
        assert!(!source.join("stale").exists());
        assert_eq!(mode(&layout.app(&web()).join("sources")), 0o755);
        assert_eq!(layout.partial_sources(&web()).unwrap(), []);
        // A source already there stays, and the second copy is removed.
        fs::write(fetch.join("src/main.rs"), "changed").unwrap();
        assert!(layout.copy_fetch(&web(), deployment, &LIMITS).is_err());
        assert_eq!(
            fs::read_to_string(source.join("src/main.rs")).unwrap(),
            "fn main() {}"
        );
        assert_eq!(layout.partial_sources(&web()).unwrap(), []);
    }

    #[test]
    fn app_directories_are_never_made_through_a_link() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.build_cache.join("web/work")).unwrap();
        fs::create_dir_all(&layout.apps).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, layout.app(&web())).unwrap();

        assert!(
            layout
                .copy_build(&web(), ReleaseId::generate(), &LIMITS)
                .is_err()
        );
        assert_eq!(names(&elsewhere).unwrap(), Vec::<String>::new());
        fs::remove_file(layout.app(&web())).unwrap();
        fs::create_dir(layout.app(&web())).unwrap();
        fs::write(layout.app(&web()).join("releases"), "").unwrap();
        assert!(
            layout
                .copy_build(&web(), ReleaseId::generate(), &LIMITS)
                .is_err()
        );
    }

    #[test]
    fn the_app_directory_is_left_to_the_helper() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(layout.build_cache.join("web/work")).unwrap();
        let error = layout
            .copy_build(&web(), ReleaseId::generate(), &LIMITS)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("the helper made"),
            "{error:#}"
        );
        assert!(!layout.apps.exists());
        fs::create_dir(&layout.apps).unwrap();
        fs::write(layout.app(&web()), "").unwrap();
        assert!(
            layout
                .copy_build(&web(), ReleaseId::generate(), &LIMITS)
                .is_err()
        );
        assert!(layout.app(&web()).is_file());
    }

    #[test]
    fn a_directory_is_never_made_over_a_file_or_where_it_cannot_be() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        fs::create_dir(&closed).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o500)).unwrap();
        let error = make_app_dir(&closed.join("releases")).unwrap_err();
        assert!(format!("{error:#}").contains("making"), "{error:#}");

        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        let error = make_app_dir(&file).unwrap_err();
        assert_eq!(
            error
                .root_cause()
                .downcast_ref::<io::Error>()
                .map(io::Error::kind),
            Some(ErrorKind::NotADirectory)
        );
        assert!(file.is_file());
    }

    #[test]
    fn sources_and_releases_that_cannot_be_listed_are_errors() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::write(dir.path().join("apps"), "").unwrap();
        assert!(layout.sources(&web()).is_err());
        assert!(layout.releases(&web()).is_err());
    }

    #[test]
    fn a_tree_that_cannot_be_removed_or_listed_is_an_error() {
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let odd = std::ffi::OsStr::from_bytes(b"web\xff");
        fs::write(dir.path().join(odd), "").unwrap();
        fs::write(dir.path().join("web"), "").unwrap();

        assert_eq!(names(dir.path()).unwrap(), ["web"]);
    }

    #[test]
    fn only_rakitra_units_are_read() {
        rakitra_testkit::log::init();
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
    fn an_env_file_is_staged_whole_and_root_only() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());

        layout.stage_env(&web(), b"A=\"1\"\n").unwrap();
        let path = layout.env_staging.join("web.env");
        assert_eq!(fs::read(&path).unwrap(), b"A=\"1\"\n");
        layout.stage_env(&web(), b"").unwrap();

        // Replaced, not appended to, with no temporary file left.
        assert_eq!(fs::read(&path).unwrap(), b"");
        assert_eq!(names(&layout.env_staging).unwrap(), ["web.env"]);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&layout.env_staging), 0o700);
    }

    #[test]
    fn a_staged_env_file_replaces_a_link_without_following_it() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::create_dir_all(&layout.env_staging).unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "kept").unwrap();
        let path = layout.env_staging.join("web.env");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        layout.stage_env(&web(), b"A=\"1\"\n").unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
    }

    #[test]
    fn staging_an_env_file_that_cannot_be_written_leaves_nothing() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        fs::write(dir.path().join("blocked"), "").unwrap();
        let blocked = Layout {
            env_staging: dir.path().join("blocked"),
            ..layout.clone()
        };
        assert!(blocked.stage_env(&web(), b"").is_err());

        // A directory where the file goes cannot be replaced by it.
        fs::create_dir_all(layout.env_staging.join("web.env/inside")).unwrap();
        let error = layout.stage_env(&web(), b"A=\"1\"\n").unwrap_err();
        assert!(format!("{error:#}").contains("replacing"), "{error:#}");
        assert_eq!(names(&layout.env_staging).unwrap(), ["web.env"]);

        let unwritable = Layout {
            env_staging: dir.path().join("ro"),
            ..layout
        };
        fs::create_dir(&unwritable.env_staging).unwrap();
        fs::set_permissions(&unwritable.env_staging, fs::Permissions::from_mode(0o500)).unwrap();
        let result = unwritable.stage_env(&web(), b"");
        fs::set_permissions(&unwritable.env_staging, fs::Permissions::from_mode(0o700)).unwrap();
        // Root writes anyway; anyone else is refused, and nothing is left.
        if rakitra_testkit::own_uid().unwrap() != 0 {
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains("writing"), "{error:#}");
            assert_eq!(
                names(&unwritable.env_staging).unwrap(),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn clearing_env_staging_removes_every_file_and_link() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path());
        // Nothing staged yet: nothing to do.
        layout.clear_env_staging().unwrap();
        layout.stage_env(&web(), b"A=\"1\"\n").unwrap();
        fs::write(layout.env_staging.join(".web.env.7.tmp"), "A=").unwrap();
        let not_text: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(b"web\xff.env");
        fs::write(layout.env_staging.join(not_text), "A=").unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "kept").unwrap();
        std::os::unix::fs::symlink(&target, layout.env_staging.join("shop.env")).unwrap();

        layout.clear_env_staging().unwrap();

        assert_eq!(names(&layout.env_staging).unwrap(), Vec::<String>::new());
        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");

        // Entries that will not go are named once; the rest still go,
        // whichever order the directory lists them in.
        for name in ["a", "z"] {
            fs::create_dir(layout.env_staging.join(name)).unwrap();
        }
        for name in ["b.env", "y.env"] {
            fs::write(layout.env_staging.join(name), "A=").unwrap();
        }
        let error = layout.clear_env_staging().unwrap_err();
        assert!(format!("{error:#}").contains("removing"), "{error:#}");
        assert_eq!(names(&layout.env_staging).unwrap(), ["a", "z"]);

        fs::write(dir.path().join("blocked"), "").unwrap();
        let blocked = Layout {
            env_staging: dir.path().join("blocked"),
            ..layout
        };
        let error = blocked.clear_env_staging().unwrap_err();
        assert!(format!("{error:#}").contains("listing"), "{error:#}");
    }
}
