//! The directories an app's user shares with `rakitrad`, closed to every
//! other app (ADR 0010, ADR 0012).
//!
//! - `/srv/rakitra/apps/<app>` belongs to `rakitrad` with the app's group,
//!   mode `0750`. `rakitrad` writes sources and releases there, the app's
//!   user reads them through its group, and no other app can enter.
//! - `/var/cache/rakitra-build/<app>` belongs to the app's user with
//!   `rakitrad`'s group, mode `0750`. Builds write there as the app's user,
//!   and `rakitrad` reads the result through its group.
//! - `/var/lib/rakitra-apps/<app>`, on `OpenRC` only (under systemd the unit's
//!   `StateDirectory=` makes it), belongs to the app's user, mode `0700`.
//!
//! Each directory is opened without following a link, checked, and changed
//! through that handle, so a link or a directory swapped in after the check
//! is never handed to anyone.

use std::fs::{DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::ErrorKind;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, fchown,
};
use std::path::{Path, PathBuf};

use rakitra_core::AppName;
use rakitra_ipc::helper::HelperFailure;

use crate::manager::Init;
use crate::system::{Failure, System, blocking};

/// The mode of an app's directories: the owner may change them, the group
/// may read and enter them, nobody else may do anything.
const SHARED_MODE: u32 = 0o750;

/// The mode the build cache's top directory is made with. The umask may
/// take bits off it; only the one `rakitrad` needs is put back.
const CACHE_ROOT_MODE: u32 = 0o755;

/// The mode of an app's data directory: its own user's alone.
const PRIVATE_MODE: u32 = 0o700;

/// The bit that lets others, `rakitrad` among them, enter a directory.
const OTHERS_ENTER: u32 = 0o001;

/// How a directory is opened: `O_DIRECTORY | O_NOFOLLOW`, as a directory
/// only and never through a link. The values are Linux's on `x86_64` and
/// `aarch64`, the targets Rakitra builds for (docs/09-platform-support.md);
/// a test checks them against libc's.
#[cfg(target_arch = "x86_64")]
const OPEN_FLAGS: i32 = 0o600_000;

/// See the `x86_64` value.
#[cfg(target_arch = "aarch64")]
const OPEN_FLAGS: i32 = 0o140_000;

/// The write bits for group and others.
const SHARED_WRITE: u32 = 0o022;

/// A user's or a process's uid and primary gid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ids {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
}

/// Who may own a directory before the helper hands it over.
#[derive(Debug, Clone, Copy)]
struct Owners {
    /// An owner that is always accepted.
    expected: u32,
    /// The helper itself: accepted only when the directory is empty, unless
    /// `helper_always` says otherwise. An empty one is what a helper call
    /// running at the same time, or one stopped before handing it over,
    /// leaves behind.
    helper: u32,
    /// Whether a directory the helper owns is accepted whatever it holds:
    /// true where nobody but root can put one.
    helper_always: bool,
}

/// What [`prepare`] works on, taken out of the [`System`] for the blocking
/// thread.
struct Plan {
    app_dir: PathBuf,
    cache_root: PathBuf,
    cache_dir: PathBuf,
    /// The data directory, when making it is the helper's job.
    data_dir: Option<PathBuf>,
    rakitrad: Ids,
    helper_uid: u32,
    user: Ids,
}

/// Makes or fixes the app's source directory and build directory for the
/// app's user `user`.
pub(crate) async fn prepare<R>(
    system: &System<R>,
    app: &AppName,
    user: Ids,
) -> Result<(), Failure> {
    let plan = Plan {
        app_dir: system.paths.apps.join(app.as_str()),
        cache_root: system.paths.build_cache.clone(),
        cache_dir: system.paths.build_cache.join(app.as_str()),
        data_dir: (system.init == Init::OpenRc).then(|| system.paths.app_data.join(app.as_str())),
        rakitrad: system.rakitrad,
        helper_uid: system.helper_uid,
        user,
    };
    blocking(move || carry_out(&plan)).await
}

/// Makes the app's data directory and, inside it, the directory `name`,
/// both the app's user's alone.
pub(crate) async fn prepare_private<R>(
    system: &System<R>,
    app: &AppName,
    user: Ids,
    name: &'static str,
) -> Result<(), Failure> {
    let data_dir = system.paths.app_data.join(app.as_str());
    let helper_uid = system.helper_uid;
    blocking(move || {
        make_data_dir(user, helper_uid, &data_dir)?;
        // The app's user owns the parent, so it may have put a link here:
        // it is never followed.
        make_private_dir(user, helper_uid, &data_dir.join(name))
    })
    .await
}

/// Makes a directory the app's user alone may use.
fn make_private_dir(user: Ids, helper_uid: u32, path: &Path) -> Result<(), Failure> {
    let dir = make_dir(path, PRIVATE_MODE)?;
    check_owner(
        path,
        &dir,
        Owners {
            expected: user.uid,
            helper: helper_uid,
            helper_always: true,
        },
    )?;
    fchown(&dir.file, Some(user.uid), Some(user.gid))
        .map_err(Failure::io_with("changing the owner of", path))?;
    dir.file
        .set_permissions(Permissions::from_mode(PRIVATE_MODE))
        .map_err(Failure::io_with("setting the mode of", path))
}

/// The work of [`prepare`].
fn carry_out(plan: &Plan) -> Result<(), Failure> {
    // rakitrad owns the apps directory, so it may have made the app's
    // directory itself; a root-owned one is only taken while empty.
    let app_dir = make_dir(&plan.app_dir, SHARED_MODE)?;
    check_owner(
        &plan.app_dir,
        &app_dir,
        Owners {
            expected: plan.rakitrad.uid,
            helper: plan.helper_uid,
            helper_always: false,
        },
    )?;
    hand_over(
        &plan.app_dir,
        &app_dir.file,
        plan.rakitrad.uid,
        plan.user.gid,
    )?;

    let cache_root = make_dir(&plan.cache_root, CACHE_ROOT_MODE)?;
    check_cache_root(&plan.cache_root, &cache_root.metadata, plan.helper_uid)?;
    // rakitrad must be able to enter it to copy builds out, whatever umask
    // it was made with; a mode root chose is otherwise left alone.
    let mode = cache_root.metadata.mode() & 0o7777;
    let wanted = mode | OTHERS_ENTER;
    if wanted != mode {
        cache_root
            .file
            .set_permissions(Permissions::from_mode(wanted))
            .map_err(Failure::io_with("setting the mode of", &plan.cache_root))?;
    }
    // Only root can make entries in the cache's top directory.
    let cache_dir = make_dir(&plan.cache_dir, SHARED_MODE)?;
    check_owner(
        &plan.cache_dir,
        &cache_dir,
        Owners {
            expected: plan.user.uid,
            helper: plan.helper_uid,
            helper_always: true,
        },
    )?;
    hand_over(
        &plan.cache_dir,
        &cache_dir.file,
        plan.user.uid,
        plan.rakitrad.gid,
    )?;

    match &plan.data_dir {
        Some(data_dir) => make_data_dir(plan.user, plan.helper_uid, data_dir),
        None => Ok(()),
    }
}

/// Makes the app's data directory, and the root-only directory that holds
/// every app's.
fn make_data_dir(user: Ids, helper_uid: u32, data_dir: &Path) -> Result<(), Failure> {
    if let Some(root) = data_dir.parent() {
        let opened = make_dir(root, CACHE_ROOT_MODE)?;
        check_cache_root(root, &opened.metadata, helper_uid)?;
        // The app must be able to enter it, whatever the umask was.
        opened
            .file
            .set_permissions(Permissions::from_mode(
                opened.metadata.mode() & 0o7777 | OTHERS_ENTER,
            ))
            .map_err(Failure::io_with("setting the mode of", root))?;
    }
    make_private_dir(user, helper_uid, data_dir)
}

/// A directory opened without following a link.
struct Opened {
    file: File,
    metadata: Metadata,
}

/// Makes `path` a directory with `mode` unless something is there, then
/// opens what is there as a directory, never through a link.
fn make_dir(path: &Path, mode: u32) -> Result<Opened, Failure> {
    match DirBuilder::new().mode(mode).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Failure::io("creating", path, &error)),
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_FLAGS)
        .open(path)
        .map_err(Failure::io_with("opening", path))?;
    let metadata = file
        .metadata()
        .map_err(Failure::io_with("looking at", path))?;
    Ok(Opened { file, metadata })
}

/// Refuses a directory that belongs to someone the helper must not hand it
/// over from.
fn check_owner(path: &Path, opened: &Opened, owners: Owners) -> Result<(), Failure> {
    let owner = opened.metadata.uid();
    if owner == owners.expected
        || (owner == owners.helper && (owners.helper_always || is_empty(path, &opened.file)?))
    {
        return Ok(());
    }
    Err(Failure::new(
        HelperFailure::NotRakitra,
        format!("{} belongs to uid {owner}", path.display()),
    ))
}

/// Whether the opened directory holds nothing. It is listed through the
/// handle, by its `/proc/self/fd` entry, so a directory swapped in at `path`
/// is never the one looked at; the helper always has its own `/proc`.
fn is_empty(path: &Path, dir: &File) -> Result<bool, Failure> {
    let through_handle = format!("/proc/self/fd/{}", dir.as_raw_fd());
    let mut entries =
        std::fs::read_dir(through_handle).map_err(Failure::io_with("listing", path))?;
    Ok(entries.next().is_none())
}

/// The build cache's top directory must be root's alone: anyone else who
/// can write there could swap an app's directory.
fn check_cache_root(path: &Path, metadata: &Metadata, helper_uid: u32) -> Result<(), Failure> {
    if metadata.uid() != helper_uid {
        return Err(Failure::new(
            HelperFailure::NotRakitra,
            format!("{} belongs to uid {}", path.display(), metadata.uid()),
        ));
    }
    if metadata.mode() & SHARED_WRITE != 0 {
        return Err(Failure::new(
            HelperFailure::NotRakitra,
            format!("{} is writable by group or others", path.display()),
        ));
    }
    Ok(())
}

/// Gives the opened directory to `uid` and `gid` with [`SHARED_MODE`].
fn hand_over(path: &Path, dir: &File, uid: u32, gid: u32) -> Result<(), Failure> {
    fchown(dir, Some(uid), Some(gid)).map_err(Failure::io_with("changing the owner of", path))?;
    dir.set_permissions(Permissions::from_mode(SHARED_MODE))
        .map_err(Failure::io_with("setting the mode of", path))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_ipc::helper::{HelperRequest, HelperResponse};

    use super::*;
    use crate::system::tests::{Fixture, app, own, user_line};

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    fn mode_and_owner(path: &Path) -> (u32, u32, u32) {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(metadata.is_dir(), "{}", path.display());
        (metadata.mode() & 0o7777, metadata.uid(), metadata.gid())
    }

    /// Makes the build cache's top directory as root would: `0755`,
    /// whatever the test's umask.
    fn make_cache_root(fixture: &Fixture) {
        let root = &fixture.system.paths.build_cache;
        std::fs::create_dir(root).unwrap();
        std::fs::set_permissions(root, Permissions::from_mode(0o755)).unwrap();
    }

    async fn create(fixture: &Fixture) -> HelperResponse {
        fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await
    }

    #[tokio::test]
    async fn the_app_and_cache_directories_are_made_for_the_user() {
        let fixture = Fixture::new();
        fixture.passwd(&user_line("rakitra app web"));
        let own = own();

        assert_eq!(create(&fixture).await, HelperResponse::Done);

        let paths = &fixture.system.paths;
        assert_eq!(
            mode_and_owner(&paths.apps.join("web")),
            (0o750, own.uid, own.gid)
        );
        assert_eq!(
            mode_and_owner(&paths.build_cache.join("web")),
            (0o750, own.uid, own.gid)
        );
        assert_eq!(
            mode_and_owner(&paths.build_cache),
            (0o755, own.uid, own.gid)
        );
    }

    #[tokio::test]
    async fn on_openrc_the_data_directory_is_made_for_the_app_alone() {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;
        fixture.passwd(&user_line("rakitra app web"));
        let own = own();

        assert_eq!(create(&fixture).await, HelperResponse::Done);

        assert_eq!(
            mode_and_owner(&fixture.system.paths.app_data.join("web")),
            (0o700, own.uid, own.gid)
        );
    }

    #[tokio::test]
    async fn under_systemd_the_data_directory_is_left_to_the_unit() {
        let fixture = Fixture::new();
        fixture.passwd(&user_line("rakitra app web"));

        assert_eq!(create(&fixture).await, HelperResponse::Done);

        assert!(!fixture.system.paths.app_data.join("web").exists());
    }

    #[tokio::test]
    async fn a_link_where_the_data_directory_goes_is_refused() {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;
        fixture.passwd(&user_line("rakitra app web"));
        let elsewhere = fixture.system.paths.apps.clone();
        std::os::unix::fs::symlink(&elsewhere, fixture.system.paths.app_data.join("web")).unwrap();

        assert_eq!(create(&fixture).await, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn directories_made_before_are_closed_again() {
        let fixture = Fixture::new();
        fixture.passwd(&user_line("rakitra app web"));
        let paths = &fixture.system.paths;
        make_cache_root(&fixture);
        std::fs::create_dir(paths.build_cache.join("web")).unwrap();
        std::fs::create_dir(paths.apps.join("web")).unwrap();
        for dir in [paths.apps.join("web"), paths.build_cache.join("web")] {
            std::fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
        }

        assert_eq!(create(&fixture).await, HelperResponse::Done);

        for dir in [paths.apps.join("web"), paths.build_cache.join("web")] {
            assert_eq!(mode_and_owner(&dir).0, 0o750, "{}", dir.display());
        }
    }

    #[tokio::test]
    async fn links_and_files_are_never_handed_over() {
        for (place, is_link) in [
            ("apps", true),
            ("apps", false),
            ("cache", true),
            ("cache", false),
        ] {
            let fixture = Fixture::new();
            fixture.passwd(&user_line("rakitra app web"));
            let paths = &fixture.system.paths;
            make_cache_root(&fixture);
            let target = fixture.dir.path().join("elsewhere");
            std::fs::create_dir(&target).unwrap();
            std::fs::set_permissions(&target, Permissions::from_mode(0o700)).unwrap();
            let path = if place == "apps" {
                paths.apps.join("web")
            } else {
                paths.build_cache.join("web")
            };
            if is_link {
                std::os::unix::fs::symlink(&target, &path).unwrap();
            } else {
                std::fs::write(&path, "").unwrap();
            }

            assert_eq!(
                create(&fixture).await,
                failed(HelperFailure::Io),
                "{place} {is_link}"
            );
            assert_eq!(mode_and_owner(&target).0, 0o700, "{place} {is_link}");
        }
    }

    #[tokio::test]
    async fn an_app_directory_of_someone_else_is_refused() {
        let mut fixture = Fixture::new();
        fixture.passwd(&user_line("rakitra app web"));
        let app_dir = fixture.system.paths.apps.join("web");
        std::fs::create_dir(&app_dir).unwrap();
        std::fs::write(app_dir.join("kept"), "").unwrap();
        std::fs::set_permissions(&app_dir, Permissions::from_mode(0o700)).unwrap();
        // The directory is the helper's, not rakitrad's, and holds something.
        fixture.system.rakitrad.uid = own().uid.wrapping_add(1);

        assert_eq!(create(&fixture).await, failed(HelperFailure::NotRakitra));
        assert_eq!(mode_and_owner(&app_dir).0, 0o700);
    }

    #[tokio::test]
    async fn an_empty_app_directory_of_the_helper_is_handed_to_rakitrad() {
        for made_before in [false, true] {
            let mut fixture = Fixture::new();
            fixture.passwd(&user_line("rakitra app web"));
            if made_before {
                // Left by a helper stopped before it handed the directory over.
                std::fs::create_dir(fixture.system.paths.apps.join("web")).unwrap();
            }
            // Given to another uid, which an unprivileged test is not allowed
            // to do: the owner check passed.
            fixture.system.rakitrad.uid = own().uid.wrapping_add(1);

            assert_eq!(
                create(&fixture).await,
                failed(HelperFailure::Io),
                "{made_before}"
            );
        }
    }

    #[tokio::test]
    async fn a_cache_root_is_opened_for_rakitrad_only_as_far_as_needed() {
        for (before, after) in [(0o700, 0o701), (0o711, 0o711), (0o750, 0o751)] {
            let fixture = Fixture::new();
            fixture.passwd(&user_line("rakitra app web"));
            let root = &fixture.system.paths.build_cache;
            std::fs::create_dir(root).unwrap();
            std::fs::set_permissions(root, Permissions::from_mode(before)).unwrap();

            assert_eq!(create(&fixture).await, HelperResponse::Done, "{before:o}");
            assert_eq!(mode_and_owner(root).0, after, "{before:o}");
        }
    }

    #[test]
    fn a_cache_directory_is_taken_from_its_user_or_the_helper_only() {
        let dir = tempfile::tempdir().unwrap();
        let opened = make_dir(dir.path(), 0o700).unwrap();
        let own = opened.metadata.uid();
        let other = own.wrapping_add(1);
        let check = |expected, helper| {
            check_owner(
                dir.path(),
                &opened,
                Owners {
                    expected,
                    helper,
                    helper_always: true,
                },
            )
            .is_ok()
        };

        assert!(check(own, other));
        assert!(check(other, own));
        assert!(!check(other, other));
    }

    #[test]
    fn an_app_directory_of_the_helper_is_taken_only_while_empty() {
        let dir = tempfile::tempdir().unwrap();
        let opened = make_dir(dir.path(), 0o700).unwrap();
        let own = opened.metadata.uid();
        let check = || {
            check_owner(
                dir.path(),
                &opened,
                Owners {
                    expected: own.wrapping_add(1),
                    helper: own,
                    helper_always: false,
                },
            )
        };

        assert!(check().is_ok());
        std::fs::write(dir.path().join("kept"), "").unwrap();
        assert_eq!(check().unwrap_err().reason, HelperFailure::NotRakitra);
    }

    #[tokio::test]
    async fn a_cache_root_others_can_change_is_refused() {
        for (owner_is_helper, mode) in [(true, 0o775), (true, 0o757), (false, 0o755)] {
            let mut fixture = Fixture::new();
            fixture.passwd(&user_line("rakitra app web"));
            let root = fixture.system.paths.build_cache.clone();
            std::fs::create_dir(&root).unwrap();
            std::fs::set_permissions(&root, Permissions::from_mode(mode)).unwrap();
            if !owner_is_helper {
                fixture.system.helper_uid = own().uid.wrapping_add(1);
            }

            assert_eq!(
                create(&fixture).await,
                failed(HelperFailure::NotRakitra),
                "{owner_is_helper} {mode:o}"
            );
            assert!(!root.join("web").exists(), "{mode:o}");
        }
    }

    #[test]
    fn the_open_flags_are_o_directory_and_o_nofollow() {
        assert_eq!(OPEN_FLAGS, libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }

    #[test]
    fn only_a_directory_already_there_is_opened_after_making_fails() {
        let dir = tempfile::tempdir().unwrap();
        let Err(failure) = make_dir(&dir.path().join("missing/web"), 0o750) else {
            panic!("a directory was made without its parent");
        };

        assert_eq!(failure.reason, HelperFailure::Io);
        assert!(
            failure.detail.starts_with("creating "),
            "{}",
            failure.detail
        );
        assert!(make_dir(dir.path(), 0o750).is_ok());
    }

    #[tokio::test]
    async fn a_directory_that_cannot_be_made_is_an_io_failure() {
        let fixture = Fixture::new();
        fixture.passwd(&user_line("rakitra app web"));
        std::fs::remove_dir(&fixture.system.paths.apps).unwrap();

        assert_eq!(create(&fixture).await, failed(HelperFailure::Io));
    }
}
