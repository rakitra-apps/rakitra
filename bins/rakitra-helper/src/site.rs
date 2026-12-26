//! Publishes the files of a static site for the proxy (ADR 0020).
//!
//! The source is a folder of `rakitrad`'s, put in
//! `/srv/rakitra/apps/<app>/sources/<deployment>`. The helper copies it, as
//! root, into `/srv/rakitra/sites/<release>`: owned by root, readable by the
//! group `rakitra-proxy`, and never changed again. `rakitrad` could be
//! compromised and put anything in its own folder, so the copy never follows
//! a symlink: every component of the path is opened with `O_NOFOLLOW`, and
//! what is found is judged from the open descriptor, not from the name.
//!
//! The copy is made in `.<release>.part` and renamed, so the proxy never
//! sees half a site, and a copy that is already there counts as published.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rakitra_core::{AppName, DeploymentId, ReleaseId, ReleasePath};
use rakitra_ipc::helper::{HelperFailure, SiteKeep};
use rustix::fs::{
    AtFlags, Dir, FileType, Gid, Mode, OFlags, Timestamps, Uid, fchmod, fchown, fstat, fsync,
    futimens, lstat, mkdir, mkdirat, openat, renameat, statat, syncfs,
};
use rustix::io::Errno;

use crate::runner::Runner;
use crate::system::{Failure, System, blocking};

/// Holds the publish slot for as long as it lives.
struct Slot<'a>(&'a AtomicBool);

impl<'a> Slot<'a> {
    /// Takes the slot, or refuses with `in_use` while it is held.
    fn take(publishing: &'a AtomicBool) -> Result<Self, Failure> {
        publishing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self(publishing))
            .map_err(|_| {
                Failure::new(
                    HelperFailure::InUse,
                    "another site is being published or removed",
                )
            })
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The folder the sites are published in.
pub(crate) const SITES_DIR: &str = "/srv/rakitra/sites";

/// The group that may read the sites: the proxy's.
pub(crate) const PROXY_GROUP: &str = "rakitra-proxy";

/// The most bytes of files a site may have: as much as a release copy
/// (ADR 0012).
pub(crate) const MAX_BYTES: u64 = 2_147_483_648;

/// The most files and folders a site may have, as for a release copy.
pub(crate) const MAX_ENTRIES: u64 = 200_000;

/// The deepest a folder of a site may be.
pub(crate) const MAX_DEPTH: u32 = 32;

/// The longest name of a file or folder, in bytes.
pub(crate) const MAX_NAME_LEN: usize = 255;

/// The most of `/etc/group` read: far more than any real one.
const MAX_GROUP_LEN: u64 = 8_388_608;

/// Folders of a site are readable by root and the proxy's group only.
const DIR_MODE: u32 = 0o750;

/// So are its files.
const FILE_MODE: u32 = 0o640;

/// `publish_site`: copies the folder `dir` of a source as the files of
/// `release`.
pub(crate) async fn publish<R: Runner>(
    system: &System<R>,
    app: &AppName,
    deployment: &DeploymentId,
    release: &ReleaseId,
    dir: Option<&ReleasePath>,
) -> Result<(), Failure> {
    let slot = Slot::take(&system.publishing)?;
    let plan = Plan {
        sites: system.paths.sites.clone(),
        group: system.paths.group.clone(),
        source: source_parts(app, deployment, dir),
        apps: system.paths.apps.clone(),
        release: release.to_string(),
        owner: system.helper_uid,
    };
    let outcome = blocking(move || plan.carry_out()).await;
    drop(slot);
    outcome
}

/// `remove_site`: removes the files of `release`, and a copy that was never
/// finished.
pub(crate) async fn remove<R: Runner>(
    system: &System<R>,
    release: &ReleaseId,
) -> Result<(), Failure> {
    let slot = Slot::take(&system.publishing)?;
    let sites = system.paths.sites.clone();
    let release = release.to_string();
    let outcome = blocking(move || remove_release(&sites, &release)).await;
    drop(slot);
    outcome
}

/// `prune_sites`: removes whatever is in the folder of sites besides the
/// files of the releases to keep: unfinished copies, and the files of
/// releases the database no longer knows, such as an app's that was deleted.
pub(crate) async fn prune<R: Runner>(system: &System<R>, keep: &SiteKeep) -> Result<(), Failure> {
    let slot = Slot::take(&system.publishing)?;
    let sites = system.paths.sites.clone();
    let keep: BTreeSet<String> = keep.as_slice().iter().map(ToString::to_string).collect();
    let outcome = blocking(move || prune_sites(&sites, &keep)).await;
    drop(slot);
    outcome
}

/// The folders under the apps' directory that lead to the public folder.
fn source_parts(
    app: &AppName,
    deployment: &DeploymentId,
    dir: Option<&ReleasePath>,
) -> Vec<String> {
    let mut parts = vec![
        app.to_string(),
        "sources".to_owned(),
        deployment.to_string(),
    ];
    if let Some(dir) = dir {
        parts.extend(dir.as_str().split('/').map(str::to_owned));
    }
    parts
}

/// Everything one publish needs, so that it can run off the async threads.
struct Plan {
    sites: PathBuf,
    group: PathBuf,
    apps: PathBuf,
    source: Vec<String>,
    release: String,
    owner: u32,
}

/// What a copy has used of the limits so far.
#[derive(Default)]
struct Used {
    bytes: u64,
    entries: u64,
}

/// Who owns the copy.
#[derive(Clone, Copy)]
struct Owner {
    uid: Uid,
    gid: Gid,
}

impl Plan {
    fn carry_out(&self) -> Result<(), Failure> {
        let gid = proxy_gid(&self.group)?;
        let owner = Owner {
            uid: Uid::from_raw(self.owner),
            gid: Gid::from_raw(gid),
        };
        let sites = open_sites(&self.sites, owner)?;
        let final_name = self.release.as_str();
        if exists_in(&sites, final_name)? {
            return Ok(());
        }
        let part = format!(".{}.part", self.release);
        remove_in(&sites, &self.sites, &part)?;

        let mut source = open_own(&self.apps)?;
        for name in &self.source {
            source = open_below(&source, name)?;
        }

        let result = self.copy_into(&sites, &part, &source, owner);
        match result {
            Ok(()) => self.settle_down(&sites, &part, final_name),
            Err(failure) => {
                // The copy is useless: what stays would only be in the way
                // of the next try, and it was never published.
                let _ = remove_in(&sites, &self.sites, &part);
                Err(failure)
            }
        }
    }

    /// Makes the copy durable, then gives it its name, so a crash never
    /// leaves a release that looks whole but is not.
    fn settle_down(&self, sites: &OwnedFd, part: &str, name: &str) -> Result<(), Failure> {
        syncfs(sites).map_err(os("syncing", &self.sites))?;
        rename(sites, &self.sites, part, name)?;
        fsync(sites).map_err(os("syncing", &self.sites))
    }

    fn copy_into(
        &self,
        sites: &OwnedFd,
        part: &str,
        source: &OwnedFd,
        owner: Owner,
    ) -> Result<(), Failure> {
        let path = self.sites.join(part);
        make_dir(sites, part, &path)?;
        let target = open_own_below(sites, part)?;
        settle(&target, &path, owner, None)?;
        let mut used = Used::default();
        copy_dir(source, &target, &path, owner, 0, &mut used)
    }
}

/// The gid of the group `rakitra-proxy`.
fn proxy_gid(group: &Path) -> Result<u32, Failure> {
    let mut text = Vec::new();
    File::open(group)
        .and_then(|file| file.take(MAX_GROUP_LEN).read_to_end(&mut text))
        .map_err(Failure::io_with("reading", group))?;
    text.split(|&byte| byte == b'\n')
        .find_map(|line| {
            let mut fields = line.split(|&byte| byte == b':');
            if fields.next() != Some(PROXY_GROUP.as_bytes()) {
                return None;
            }
            let _password = fields.next();
            let gid: u32 = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            // Root's group is never the proxy's.
            (gid != 0).then_some(gid)
        })
        .ok_or_else(|| {
            Failure::new(
                HelperFailure::Io,
                format!("{} has no group {PROXY_GROUP}", group.display()),
            )
        })
}

/// The mapping of an error of the helper's own places: always `io`.
fn os<'a>(what: &'a str, path: &'a Path) -> impl FnOnce(Errno) -> Failure + 'a {
    move |errno| Failure::io(what, path, &errno.into())
}

/// The mapping of an error on the source: see [`source_error`].
fn src<'a>(what: &'a str, path: &'a Path) -> impl FnOnce(Errno) -> Failure + 'a {
    move |errno| source_error(what, path, errno)
}

/// A file of the source: never a symlink, and a FIFO is judged, not waited
/// on.
const SOURCE_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

/// A file of the copy: new, and never through a symlink.
const COPY_FLAGS: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Opens one of the helper's own folders by `path`, without following a
/// symlink. A folder that is missing or is a symlink is the host's fault,
/// not the site's, so every failure here is an `io` one.
fn open_own(path: &Path) -> Result<OwnedFd, Failure> {
    rustix::fs::open(path, DIR_FLAGS, Mode::empty()).map_err(os("opening", path))
}

/// Opens the folder `name` inside `dir`, one of the helper's own, in the
/// way of [`open_own`].
fn open_own_below(dir: &OwnedFd, name: &str) -> Result<OwnedFd, Failure> {
    openat(dir, name, DIR_FLAGS, Mode::empty()).map_err(os("opening", Path::new(name)))
}

/// Opens the folder `name` inside `dir`, a part of the source, without
/// following a symlink.
fn open_below(dir: &OwnedFd, name: &str) -> Result<OwnedFd, Failure> {
    openat(dir, name, DIR_FLAGS, Mode::empty()).map_err(src("opening", Path::new(name)))
}

/// A failed open of a source: a name that is missing, is not a directory or
/// is a symlink says the source is not a site; anything else is the
/// system's.
fn source_error(what: &str, path: &Path, errno: Errno) -> Failure {
    let reason = match errno {
        Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::NXIO => HelperFailure::SiteInvalid,
        _ => HelperFailure::Io,
    };
    Failure::new(reason, format!("{what} {}: {errno}", path.display()))
}

/// Opens `/srv/rakitra/sites`, making it when it is not there: root's, and
/// closed to everyone but the proxy's group.
fn open_sites(path: &Path, owner: Owner) -> Result<OwnedFd, Failure> {
    match mkdir(path, Mode::from_raw_mode(DIR_MODE)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(errno) => return Err(os("making", path)(errno)),
    }
    let dir = open_own(path)?;
    let metadata = fstat(&dir).map_err(os("reading", path))?;
    if metadata.st_uid != owner.uid.as_raw() {
        return Err(Failure::new(
            HelperFailure::NotRakitra,
            format!("{} is not the helper's", path.display()),
        ));
    }
    settle(&dir, path, owner, None)?;
    Ok(dir)
}

/// Gives a file or folder its owner, its mode and, when given, its time.
fn settle(
    fd: &impl AsFd,
    path: &Path,
    owner: Owner,
    times: Option<Timestamps>,
) -> Result<(), Failure> {
    let stat = fstat(fd).map_err(os("reading", path))?;
    let mode = if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
        DIR_MODE
    } else {
        FILE_MODE
    };
    fchown(fd, Some(owner.uid), Some(owner.gid)).map_err(os("giving", path))?;
    fchmod(fd, Mode::from_raw_mode(mode)).map_err(os("closing", path))?;
    if let Some(times) = times {
        futimens(fd, &times).map_err(os("dating", path))?;
    }
    Ok(())
}

fn make_dir(dir: &OwnedFd, name: &str, path: &Path) -> Result<(), Failure> {
    mkdirat(dir, name, Mode::from_raw_mode(DIR_MODE)).map_err(os("making", path))
}

/// Whether `name` is in `dir`, which it is when it is anything, even a
/// symlink: the helper only ever makes folders there.
fn exists_in(dir: &OwnedFd, name: &str) -> Result<bool, Failure> {
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(errno) => Err(Failure::io("reading", Path::new(name), &errno.into())),
    }
}

fn rename(dir: &OwnedFd, sites: &Path, from: &str, to: &str) -> Result<(), Failure> {
    renameat(dir, from, dir, to).map_err(os("renaming", &sites.join(to)))
}

/// Removes `name` from `dir` with everything in it, never following a
/// symlink. It is not an error for it to be missing.
fn remove_in(dir: &OwnedFd, sites: &Path, name: &str) -> Result<(), Failure> {
    if !exists_in(dir, name)? {
        return Ok(());
    }
    let path = sites.join(name);
    std::fs::remove_dir_all(&path).map_err(Failure::io_with("removing", &path))
}

/// Removes `<sites>/<release>`, and its unfinished copy.
fn remove_release(sites: &Path, release: &str) -> Result<(), Failure> {
    match lstat(sites) {
        Ok(_) => {}
        // No folder of sites: nothing was ever published.
        Err(Errno::NOENT) => return Ok(()),
        Err(errno) => return Err(os("reading", sites)(errno)),
    }
    let dir = open_own(sites)?;
    remove_in(&dir, sites, release)?;
    remove_in(&dir, sites, &format!(".{release}.part"))
}

/// Removes every entry of `sites` whose name is not in `keep`: folders with
/// what is in them, anything else (which the helper never makes) by itself,
/// and never through a link. The first failure stops the pass; the rest is
/// left for the next.
fn prune_sites(sites: &Path, keep: &BTreeSet<String>) -> Result<(), Failure> {
    match lstat(sites) {
        Ok(_) => {}
        Err(Errno::NOENT) => return Ok(()),
        Err(errno) => return Err(os("reading", sites)(errno)),
    }
    let dir = open_own(sites)?;
    let reader = Dir::read_from(&dir).map_err(os("listing", sites))?;
    let mut strays = Vec::new();
    for entry in reader {
        let entry = entry.map_err(os("listing", sites))?;
        let raw = entry.file_name().to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        let kept = std::str::from_utf8(raw).is_ok_and(|name| keep.contains(name));
        if !kept {
            strays.push(std::ffi::OsStr::from_bytes(raw).to_owned());
        }
    }
    for name in strays {
        let path = sites.join(name);
        let stray = std::fs::symlink_metadata(&path).map_err(Failure::io_with("reading", &path))?;
        let gone = if stray.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        gone.map_err(Failure::io_with("removing", &path))?;
    }
    Ok(())
}

/// Copies the files and folders of `from` into `to`.
fn copy_dir(
    from: &OwnedFd,
    to: &OwnedFd,
    path: &Path,
    owner: Owner,
    depth: u32,
    used: &mut Used,
) -> Result<(), Failure> {
    let reader = Dir::read_from(from).map_err(src("listing", path))?;
    for entry in reader {
        let entry = entry.map_err(src("listing", path))?;
        let raw = entry.file_name().to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        // Counted as each one is read, so a huge folder is refused early.
        used.entries = used.entries.saturating_add(1);
        if used.entries > MAX_ENTRIES {
            return Err(too_large(path, "too many files"));
        }
        let name = valid_name(raw, path)?;
        copy_entry(from, to, name, path, owner, depth, used)?;
    }
    Ok(())
}

/// A name the proxy can serve: UTF-8, short, and without control
/// characters.
fn valid_name<'a>(raw: &'a [u8], path: &Path) -> Result<&'a str, Failure> {
    let invalid = |why: &str| {
        Failure::new(
            HelperFailure::SiteInvalid,
            format!("a file in {} {why}", path.display()),
        )
    };
    let name = std::str::from_utf8(raw).map_err(|_| invalid("has a name that is not UTF-8"))?;
    if name.len() > MAX_NAME_LEN {
        return Err(invalid("has a name longer than 255 bytes"));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid("has a control character in its name"));
    }
    Ok(name)
}

fn too_large(path: &Path, why: &str) -> Failure {
    Failure::new(
        HelperFailure::SiteTooLarge,
        format!("the site in {} has {why}", path.display()),
    )
}

fn copy_entry(
    from: &OwnedFd,
    to: &OwnedFd,
    name: &str,
    path: &Path,
    owner: Owner,
    depth: u32,
    used: &mut Used,
) -> Result<(), Failure> {
    let here = path.join(name);
    // O_NONBLOCK so that a FIFO is judged, not waited on; O_NOFOLLOW so that
    // a symlink is refused, whatever it was a moment ago.
    let flags = SOURCE_FLAGS;
    let opened = openat(from, name, flags, Mode::empty()).map_err(src("opening", &here))?;
    let stat = fstat(&opened).map_err(os("reading", &here))?;
    let times = Timestamps {
        last_access: stat_time(&stat),
        last_modification: stat_time(&stat),
    };
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => {
            if depth >= MAX_DEPTH {
                return Err(too_large(&here, "folders nested too deep"));
            }
            make_dir(to, name, &here)?;
            let made = open_below(to, name)?;
            copy_dir(&opened, &made, &here, owner, depth.saturating_add(1), used)?;
            settle(&made, &here, owner, Some(times))
        }
        FileType::RegularFile => {
            if stat.st_nlink > 1 {
                return Err(Failure::new(
                    HelperFailure::SiteInvalid,
                    format!("{} has another hard link", here.display()),
                ));
            }
            copy_file(opened, to, name, &here, owner, times, used)
        }
        _ => Err(Failure::new(
            HelperFailure::SiteInvalid,
            format!("{} is neither a file nor a folder", here.display()),
        )),
    }
}

fn stat_time(stat: &rustix::fs::Stat) -> rustix::fs::Timespec {
    rustix::fs::Timespec {
        tv_sec: stat.st_mtime,
        tv_nsec: i64::try_from(stat.st_mtime_nsec).unwrap_or_default(),
    }
}

fn copy_file(
    source: OwnedFd,
    to: &OwnedFd,
    name: &str,
    path: &Path,
    owner: Owner,
    times: Timestamps,
    used: &mut Used,
) -> Result<(), Failure> {
    let flags = COPY_FLAGS;
    let made =
        openat(to, name, flags, Mode::from_raw_mode(FILE_MODE)).map_err(os("making", path))?;
    let mut made = File::from(made);
    let room = MAX_BYTES.saturating_sub(used.bytes);
    // One byte past the room says that there was more.
    let mut reader = File::from(source).take(room.saturating_add(1));
    let copied =
        std::io::copy(&mut reader, &mut made).map_err(Failure::io_with("copying", path))?;
    used.bytes = used.bytes.saturating_add(copied);
    if used.bytes > MAX_BYTES {
        return Err(too_large(path, "more than 2 GiB of files"));
    }
    made.flush().map_err(Failure::io_with("writing", path))?;
    settle(&made, path, owner, Some(times))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

    use rakitra_ipc::helper::{HelperRequest, HelperResponse};

    use super::*;
    use crate::system::tests::{Fixture, app, own};

    const DEPLOYMENT: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";
    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8ea0";

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    fn publish_dir(dir: Option<&str>) -> HelperRequest {
        HelperRequest::PublishSite {
            app: app(),
            deployment: DEPLOYMENT.parse().unwrap(),
            release: RELEASE.parse().unwrap(),
            dir: dir.map(|dir| dir.parse().unwrap()),
        }
    }

    fn prune_request(keep: &[&str]) -> HelperRequest {
        let keep = keep
            .iter()
            .map(|id| id.parse().unwrap())
            .collect::<Vec<_>>();
        HelperRequest::PruneSites {
            keep: SiteKeep::try_from(keep).unwrap(),
        }
    }

    fn remove_request() -> HelperRequest {
        HelperRequest::RemoveSite {
            release: RELEASE.parse().unwrap(),
        }
    }

    /// A helper with the proxy's group in its group file, and an empty
    /// source.
    fn fixture() -> (Fixture, PathBuf) {
        let fixture = Fixture::new();
        std::fs::write(
            &fixture.system.paths.group,
            format!("root:x:0:\nrakitra-proxy:x:{}:\n", own().gid),
        )
        .unwrap();
        let source = fixture
            .system
            .paths
            .apps
            .join("web/sources")
            .join(DEPLOYMENT);
        std::fs::create_dir_all(&source).unwrap();
        (fixture, source)
    }

    fn sites(fixture: &Fixture) -> PathBuf {
        fixture.system.paths.sites.clone()
    }

    fn published(fixture: &Fixture) -> PathBuf {
        sites(fixture).join(RELEASE)
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[tokio::test]
    async fn the_files_of_the_source_are_copied_for_the_proxy() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "<h1>hi</h1>").unwrap();
        std::fs::create_dir_all(source.join("assets/img")).unwrap();
        std::fs::write(source.join("assets/app.js"), "let a;").unwrap();
        std::fs::write(source.join("assets/img/logo.svg"), "<svg/>").unwrap();
        std::fs::write(source.join("empty"), "").unwrap();
        std::fs::create_dir(source.join("void")).unwrap();

        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        let copy = published(&fixture);
        assert_eq!(
            std::fs::read_to_string(copy.join("index.html")).unwrap(),
            "<h1>hi</h1>"
        );
        assert_eq!(
            std::fs::read_to_string(copy.join("assets/img/logo.svg")).unwrap(),
            "<svg/>"
        );
        assert_eq!(std::fs::read(copy.join("empty")).unwrap(), b"");
        assert!(copy.join("void").is_dir());
        assert_eq!(names(&copy), ["assets", "empty", "index.html", "void"]);
        // Only the finished copy is left in the sites folder.
        assert_eq!(names(&sites(&fixture)), [RELEASE]);
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_copy_is_closed_to_everyone_but_the_proxys_group() {
        let (fixture, source) = fixture();
        std::fs::create_dir(source.join("sub")).unwrap();
        std::fs::write(source.join("index.html"), "x").unwrap();
        std::fs::write(source.join("sub/a.css"), "x").unwrap();
        // A source that is more open than the copy.
        std::fs::set_permissions(
            source.join("index.html"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        std::fs::set_permissions(source.join("sub"), std::fs::Permissions::from_mode(0o777))
            .unwrap();

        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        let copy = published(&fixture);
        assert_eq!(mode(&sites(&fixture)), 0o750);
        assert_eq!(mode(&copy), 0o750);
        assert_eq!(mode(&copy.join("sub")), 0o750);
        assert_eq!(mode(&copy.join("index.html")), 0o640);
        assert_eq!(mode(&copy.join("sub/a.css")), 0o640);
        for path in [&copy, &copy.join("sub"), &copy.join("sub/a.css")] {
            let metadata = std::fs::metadata(path).unwrap();
            assert_eq!(
                (metadata.uid(), metadata.gid()),
                (own().uid, own().gid),
                "{path:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_time_of_a_file_is_kept_for_the_etag() {
        let (fixture, source) = fixture();
        std::fs::create_dir(source.join("sub")).unwrap();
        let file = source.join("sub/index.html");
        std::fs::write(&file, "x").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(784_887_332);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();

        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        let copy = std::fs::metadata(published(&fixture).join("sub/index.html")).unwrap();
        assert_eq!(copy.mtime(), 784_887_332);
    }

    #[tokio::test]
    async fn only_the_public_folder_is_copied() {
        let (fixture, source) = fixture();
        std::fs::create_dir_all(source.join("dist/css")).unwrap();
        std::fs::write(source.join("dist/index.html"), "x").unwrap();
        std::fs::write(source.join("dist/css/a.css"), "x").unwrap();
        std::fs::write(source.join("secret.env"), "TOKEN=1").unwrap();
        std::fs::write(source.join("rakitra.toml"), "").unwrap();

        assert_eq!(
            fixture.ask(publish_dir(Some("dist"))).await,
            HelperResponse::Done
        );

        assert_eq!(names(&published(&fixture)), ["css", "index.html"]);
        assert!(published(&fixture).join("css/a.css").is_file());
    }

    #[tokio::test]
    async fn a_nested_public_folder_is_found_one_name_at_a_time() {
        let (fixture, source) = fixture();
        std::fs::create_dir_all(source.join("a/b/c")).unwrap();
        std::fs::write(source.join("a/b/c/index.html"), "x").unwrap();

        assert_eq!(
            fixture.ask(publish_dir(Some("a/b/c"))).await,
            HelperResponse::Done
        );

        assert_eq!(names(&published(&fixture)), ["index.html"]);
    }

    #[tokio::test]
    async fn publishing_again_leaves_the_published_files_alone() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "first").unwrap();
        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);
        std::fs::write(source.join("index.html"), "second").unwrap();
        std::fs::write(source.join("more.html"), "x").unwrap();

        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        assert_eq!(
            std::fs::read_to_string(published(&fixture).join("index.html")).unwrap(),
            "first"
        );
        assert_eq!(names(&published(&fixture)), ["index.html"]);
    }

    #[tokio::test]
    async fn an_unfinished_copy_of_an_earlier_try_is_replaced() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        let part = sites(&fixture).join(format!(".{RELEASE}.part"));
        std::fs::create_dir_all(part.join("old")).unwrap();
        std::fs::write(part.join("old/stale"), "stale").unwrap();

        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        assert_eq!(names(&sites(&fixture)), [RELEASE]);
        assert_eq!(names(&published(&fixture)), ["index.html"]);
    }

    /// A refused publish leaves nothing behind, not even a part.
    async fn refused(fixture: &Fixture, request: HelperRequest, reason: HelperFailure) {
        assert_eq!(fixture.ask(request).await, failed(reason));
        assert_eq!(names(&sites(fixture)), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_symlink_in_the_source_refuses_the_site() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        symlink("/etc/shadow", source.join("shadow")).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_symlink_to_a_folder_is_not_followed() {
        let (fixture, source) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "x").unwrap();
        symlink(outside.path(), source.join("link")).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_symlink_deep_in_the_source_refuses_the_site() {
        let (fixture, source) = fixture();
        std::fs::create_dir_all(source.join("a/b")).unwrap();
        symlink("../..", source.join("a/b/up")).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_symlink_on_the_way_to_the_public_folder_is_not_followed() {
        let (fixture, source) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("index.html"), "x").unwrap();
        symlink(outside.path(), source.join("dist")).unwrap();
        refused(
            &fixture,
            publish_dir(Some("dist")),
            HelperFailure::SiteInvalid,
        )
        .await;

        std::fs::remove_file(source.join("dist")).unwrap();
        std::fs::create_dir(source.join("real")).unwrap();
        symlink(source.join("real"), source.join("dist")).unwrap();
        refused(
            &fixture,
            publish_dir(Some("dist")),
            HelperFailure::SiteInvalid,
        )
        .await;
    }

    #[tokio::test]
    async fn a_symlink_for_the_source_itself_is_not_followed() {
        let (fixture, source) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("index.html"), "x").unwrap();
        std::fs::remove_dir(&source).unwrap();
        symlink(outside.path(), &source).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_symlink_for_the_apps_sources_folder_is_not_followed() {
        let (fixture, _source) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join(DEPLOYMENT)).unwrap();
        let sources = fixture.system.paths.apps.join("web/sources");
        std::fs::remove_dir_all(&sources).unwrap();
        symlink(outside.path(), &sources).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_fifo_in_the_source_is_refused_and_not_waited_on() {
        let (fixture, source) = fixture();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            source.join("pipe"),
            FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_socket_in_the_source_is_refused() {
        let (fixture, source) = fixture();
        let _listener = std::os::unix::net::UnixListener::bind(source.join("sock")).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_file_with_another_hard_link_is_refused() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("a"), "x").unwrap();
        std::fs::hard_link(source.join("a"), source.join("b")).unwrap();

        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_missing_source_or_public_folder_is_not_a_site() {
        let (fixture, source) = fixture();
        refused(
            &fixture,
            publish_dir(Some("dist")),
            HelperFailure::SiteInvalid,
        )
        .await;

        std::fs::remove_dir(&source).unwrap();
        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[tokio::test]
    async fn a_public_folder_that_is_a_file_is_not_a_site() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("dist"), "x").unwrap();

        refused(
            &fixture,
            publish_dir(Some("dist")),
            HelperFailure::SiteInvalid,
        )
        .await;
    }

    #[tokio::test]
    async fn names_the_proxy_cannot_serve_are_refused() {
        let (fixture, source) = fixture();
        std::fs::write(source.join(OsStr::from_bytes(b"caf\xe9.html")), "x").unwrap();
        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;

        std::fs::remove_file(source.join(OsStr::from_bytes(b"caf\xe9.html"))).unwrap();
        std::fs::write(source.join("a\nb.html"), "x").unwrap();
        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;

        std::fs::remove_file(source.join("a\nb.html")).unwrap();
        std::fs::write(source.join("a\u{7f}.html"), "x").unwrap();
        refused(&fixture, publish_dir(None), HelperFailure::SiteInvalid).await;
    }

    #[test]
    fn a_name_is_utf8_without_control_characters_and_at_most_255_bytes() {
        let path = Path::new("/x");
        for name in [
            "index.html",
            "café.html",
            "a b",
            ".well-known",
            &"a".repeat(255),
        ] {
            assert_eq!(valid_name(name.as_bytes(), path).unwrap(), name);
        }
        for name in [
            &b"caf\xe9"[..],
            b"a\0b",
            b"a\tb",
            b"a\x7fb",
            "a\u{85}b".as_bytes(),
            "a".repeat(256).as_bytes(),
        ] {
            let failure = valid_name(name, path).unwrap_err();
            assert_eq!(failure.reason, HelperFailure::SiteInvalid, "{name:?}");
        }
    }

    #[tokio::test]
    async fn a_dotfile_is_copied_as_it_is_and_left_to_the_proxy() {
        let (fixture, source) = fixture();
        std::fs::create_dir(source.join(".well-known")).unwrap();
        std::fs::write(source.join(".well-known/security.txt"), "x").unwrap();
        std::fs::write(source.join(".env"), "x").unwrap();

        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        assert_eq!(names(&published(&fixture)), [".env", ".well-known"]);
    }

    /// Runs a copy of `source` with `used` already counted.
    fn copy_with(fixture: &Fixture, source: &Path, used: &mut Used) -> Result<(), Failure> {
        let target = fixture.dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let from = open_own(source).unwrap();
        let to = open_own(&target).unwrap();
        let owner = Owner {
            uid: Uid::from_raw(own().uid),
            gid: Gid::from_raw(own().gid),
        };
        copy_dir(&from, &to, &target, owner, 0, used)
    }

    #[test]
    fn the_entry_limit_counts_files_and_folders() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("a"), "x").unwrap();
        std::fs::create_dir(source.join("b")).unwrap();

        let mut used = Used {
            entries: MAX_ENTRIES - 2,
            bytes: 0,
        };
        copy_with(&fixture, &source, &mut used).unwrap();
        assert_eq!(used.entries, MAX_ENTRIES);

        std::fs::remove_dir_all(fixture.dir.path().join("target")).unwrap();
        let mut used = Used {
            entries: MAX_ENTRIES - 1,
            bytes: 0,
        };
        let failure = copy_with(&fixture, &source, &mut used).unwrap_err();
        assert_eq!(failure.reason, HelperFailure::SiteTooLarge);
    }

    #[test]
    fn the_byte_limit_is_two_gib_of_content() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("a"), "xy").unwrap();

        let mut used = Used {
            entries: 0,
            bytes: MAX_BYTES - 2,
        };
        copy_with(&fixture, &source, &mut used).unwrap();
        assert_eq!(used.bytes, MAX_BYTES);

        std::fs::remove_dir_all(fixture.dir.path().join("target")).unwrap();
        let mut used = Used {
            entries: 0,
            bytes: MAX_BYTES - 1,
        };
        let failure = copy_with(&fixture, &source, &mut used).unwrap_err();
        assert_eq!(failure.reason, HelperFailure::SiteTooLarge);
    }

    #[test]
    fn folders_may_be_nested_32_deep_and_no_deeper() {
        let (fixture, source) = fixture();
        // 31 folders inside the source, then a file: the file sits at depth 31.
        let mut deep = source.clone();
        for _ in 0..MAX_DEPTH {
            deep = deep.join("d");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f"), "x").unwrap();
        copy_with(&fixture, &source, &mut Used::default()).unwrap();

        std::fs::remove_dir_all(fixture.dir.path().join("target")).unwrap();
        std::fs::remove_file(deep.join("f")).unwrap();
        std::fs::create_dir(deep.join("d")).unwrap();
        let failure = copy_with(&fixture, &source, &mut Used::default()).unwrap_err();
        assert_eq!(failure.reason, HelperFailure::SiteTooLarge);
    }

    #[tokio::test]
    async fn without_the_proxys_group_nothing_is_published() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        for group in [
            "root:x:0:\n",
            "rakitra-proxy:x:0:\n",
            "rakitra-proxy:x:nine:\n",
            "rakitra-proxy\n",
            "rakitra-proxy-x:x:5:\n",
        ] {
            std::fs::write(&fixture.system.paths.group, group).unwrap();
            assert_eq!(
                fixture.ask(publish_dir(None)).await,
                failed(HelperFailure::Io),
                "{group:?}"
            );
        }
        std::fs::remove_file(&fixture.system.paths.group).unwrap();
        assert_eq!(
            fixture.ask(publish_dir(None)).await,
            failed(HelperFailure::Io)
        );
        assert!(!sites(&fixture).exists());
    }

    #[tokio::test]
    async fn a_sites_folder_that_is_not_the_helpers_is_refused() {
        let (mut fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        std::fs::create_dir(sites(&fixture)).unwrap();
        fixture.system.helper_uid = own().uid.wrapping_add(1);

        assert_eq!(
            fixture.ask(publish_dir(None)).await,
            failed(HelperFailure::NotRakitra)
        );
    }

    #[tokio::test]
    async fn a_symlink_for_the_sites_folder_is_not_followed() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), sites(&fixture)).unwrap();

        assert_eq!(
            fixture.ask(publish_dir(None)).await,
            failed(HelperFailure::Io)
        );
        assert_eq!(names(outside.path()), Vec::<String>::new());
        assert_eq!(
            fixture.ask(remove_request()).await,
            failed(HelperFailure::Io)
        );
    }

    #[tokio::test]
    async fn a_sites_folder_that_cannot_be_made_is_an_io_failure() {
        let (mut fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        fixture.system.paths.sites = fixture.dir.path().join("missing/sites");

        assert_eq!(
            fixture.ask(publish_dir(None)).await,
            failed(HelperFailure::Io)
        );
    }

    #[tokio::test]
    async fn removing_takes_the_files_and_an_unfinished_copy() {
        let (fixture, source) = fixture();
        std::fs::create_dir(source.join("sub")).unwrap();
        std::fs::write(source.join("sub/a"), "x").unwrap();
        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);
        let other = sites(&fixture).join("0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8eff");
        std::fs::create_dir(&other).unwrap();
        std::fs::create_dir(sites(&fixture).join(format!(".{RELEASE}.part"))).unwrap();

        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);

        assert_eq!(
            names(&sites(&fixture)),
            ["0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8eff"]
        );
    }

    #[tokio::test]
    async fn a_publish_or_remove_while_one_runs_is_in_use() {
        let (fixture, _source) = fixture();
        fixture
            .system
            .publishing
            .store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(
            fixture.ask(publish_dir(None)).await,
            failed(HelperFailure::InUse)
        );
        assert_eq!(
            fixture.ask(remove_request()).await,
            failed(HelperFailure::InUse)
        );
        assert!(!sites(&fixture).join(RELEASE).exists());
    }

    #[tokio::test]
    async fn the_slot_is_free_again_after_a_publish_even_a_failed_one() {
        let (fixture, _source) = fixture();

        assert_eq!(
            fixture.ask(publish_dir(Some("missing"))).await,
            failed(HelperFailure::SiteInvalid)
        );
        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);
        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);
    }

    #[tokio::test]
    async fn a_sites_path_under_a_file_is_an_io_failure() {
        let (mut fixture, _source) = fixture();
        let file = sites(&fixture).with_file_name("a-file");
        std::fs::write(&file, "x").unwrap();
        fixture.system.paths.sites = file.join("sites");

        assert_eq!(
            fixture.ask(remove_request()).await,
            failed(HelperFailure::Io)
        );
        assert_eq!(
            fixture.ask(publish_dir(None)).await,
            failed(HelperFailure::Io)
        );
    }

    #[tokio::test]
    async fn pruning_keeps_the_named_releases_and_removes_everything_else() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);
        let folder = sites(&fixture);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep-me"), "x").unwrap();
        std::fs::create_dir_all(folder.join("0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8eff/sub")).unwrap();
        std::fs::create_dir(folder.join(".0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8eff.part")).unwrap();
        std::fs::write(folder.join("a-file"), "x").unwrap();
        symlink(outside.path(), folder.join("a-link")).unwrap();
        std::fs::write(folder.join(OsStr::from_bytes(b"not-utf8-\xff")), "x").unwrap();

        assert_eq!(
            fixture.ask(prune_request(&[RELEASE])).await,
            HelperResponse::Done
        );

        assert_eq!(names(&folder), [RELEASE]);
        assert!(outside.path().join("keep-me").exists());
    }

    #[tokio::test]
    async fn pruning_with_nothing_to_keep_empties_the_folder() {
        let (fixture, source) = fixture();
        std::fs::write(source.join("index.html"), "x").unwrap();
        assert_eq!(fixture.ask(publish_dir(None)).await, HelperResponse::Done);

        assert_eq!(fixture.ask(prune_request(&[])).await, HelperResponse::Done);

        assert_eq!(names(&sites(&fixture)), Vec::<String>::new());
    }

    #[tokio::test]
    async fn pruning_without_a_sites_folder_is_done() {
        let (fixture, _source) = fixture();

        assert_eq!(fixture.ask(prune_request(&[])).await, HelperResponse::Done);
    }

    #[tokio::test]
    async fn pruning_while_a_publish_runs_is_in_use() {
        let (fixture, _source) = fixture();
        fixture
            .system
            .publishing
            .store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(
            fixture.ask(prune_request(&[])).await,
            failed(HelperFailure::InUse)
        );
    }

    #[tokio::test]
    async fn pruning_never_follows_a_symlink_for_the_sites_folder() {
        let (fixture, _source) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep-me"), "x").unwrap();
        symlink(outside.path(), sites(&fixture)).unwrap();

        assert_eq!(
            fixture.ask(prune_request(&[])).await,
            failed(HelperFailure::Io)
        );
        assert_eq!(names(outside.path()), ["keep-me"]);
    }

    #[tokio::test]
    async fn a_stray_that_cannot_be_removed_is_an_io_failure() {
        let (fixture, _source) = fixture();
        let stray = sites(&fixture).join("stray");
        std::fs::create_dir_all(stray.join("locked/inner")).unwrap();
        std::fs::set_permissions(stray.join("locked"), std::fs::Permissions::from_mode(0o000))
            .unwrap();

        let answer = fixture.ask(prune_request(&[])).await;

        std::fs::set_permissions(stray.join("locked"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        assert_eq!(answer, failed(HelperFailure::Io));
        assert!(stray.exists());
    }

    #[tokio::test]
    async fn removing_what_is_not_there_is_done() {
        let (fixture, _source) = fixture();
        // No sites folder at all.
        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);

        std::fs::create_dir(sites(&fixture)).unwrap();
        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);
    }

    #[tokio::test]
    async fn removing_never_follows_a_symlink() {
        let (fixture, _source) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), "x").unwrap();
        std::fs::create_dir(sites(&fixture)).unwrap();
        // The release itself, and something inside it, are symlinks.
        symlink(outside.path(), published(&fixture)).unwrap();
        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);
        assert!(!published(&fixture).exists());

        std::fs::create_dir(published(&fixture)).unwrap();
        symlink(outside.path(), published(&fixture).join("link")).unwrap();
        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);

        assert_eq!(names(&sites(&fixture)), Vec::<String>::new());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("keep")).unwrap(),
            "x"
        );
    }
}
