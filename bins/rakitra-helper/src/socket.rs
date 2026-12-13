//! The helper's socket directory and listening socket.
//!
//! Access is limited twice: the directory is `0750` and owned by this
//! process and the `rakitrad` group, so other users cannot reach the socket
//! at all, and every connection's uid is checked again (`SO_PEERCRED`).
//!
//! The helper runs as root and changes owners and modes, so it must never be
//! tricked into doing that to another file. Every directory above the socket
//! directory must belong to root (or the helper) and be closed to writes by
//! others, so nobody else can rename or replace anything on the path. On top
//! of that, the directory's group and mode are changed through a handle that
//! is checked to be the directory that was inspected.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tokio::net::UnixListener;

/// The socket's file name inside the socket directory.
pub(crate) const SOCKET_NAME: &str = "helper.sock";

/// The lock file that keeps a second helper off the same directory.
pub(crate) const LOCK_NAME: &str = "helper.lock";

/// The directory's mode: owner (the helper) full, group (`rakitrad`) enter
/// and read, nobody else anything.
const DIR_MODE: u32 = 0o750;

/// The socket's mode: owner and group may connect.
const SOCKET_MODE: u32 = 0o660;

/// The lock file's mode: only the helper needs it.
const LOCK_MODE: u32 = 0o600;

/// Write permission for group or others.
const SHARED_WRITE: u32 = 0o022;

/// The sticky bit: in such a directory only an entry's owner may rename or
/// remove it.
const STICKY: u32 = 0o1000;

/// The uid of root, which may own the directories above the socket directory.
const ROOT_UID: u32 = 0;

/// A socket directory path: absolute, without `.` or `..`, and not `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SocketDir(PathBuf);

impl SocketDir {
    /// Checks `path` and drops repeated and trailing slashes.
    ///
    /// # Errors
    ///
    /// When the path is relative, contains `.` or `..`, or is `/`.
    pub(crate) fn new(path: &Path) -> Result<Self, &'static str> {
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err("must be an absolute path");
        }
        let mut clean = PathBuf::from("/");
        for component in components {
            match component {
                Component::Normal(name) => clean.push(name),
                Component::CurDir
                | Component::ParentDir
                | Component::RootDir
                | Component::Prefix(_) => {
                    return Err("must not contain `.` or `..`");
                }
            }
        }
        if clean.parent().is_none() {
            return Err("must not be `/`");
        }
        Ok(Self(clean))
    }

    /// The checked path.
    pub(crate) fn as_path(&self) -> &Path {
        &self.0
    }
}

impl Default for SocketDir {
    /// `/run/rakitra/helper`.
    fn default() -> Self {
        Self(PathBuf::from(crate::DEFAULT_SOCKET_DIR))
    }
}

/// The listening socket, removed again when the helper stops.
#[derive(Debug)]
pub(crate) struct Bound {
    listener: UnixListener,
    path: PathBuf,
    /// Device and inode of the socket file, so `close` removes only it.
    identity: (u64, u64),
    /// Held while the helper serves; released when this is dropped.
    _lock: File,
}

impl Bound {
    /// The listener to accept connections on.
    pub(crate) const fn listener(&self) -> &UnixListener {
        &self.listener
    }

    /// Where the socket lives.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Stops listening and removes the socket file, if it is still the one
    /// this helper bound.
    ///
    /// # Errors
    ///
    /// When the socket file is gone, was replaced, or cannot be removed.
    pub(crate) fn close(self) -> Result<()> {
        drop(self.listener);
        let meta = fs::symlink_metadata(&self.path).with_context(failed("reading", &self.path))?;
        ensure!(
            (meta.dev(), meta.ino()) == self.identity,
            "{} was replaced by another file; leaving it in place",
            self.path.display()
        );
        fs::remove_file(&self.path).with_context(failed("removing", &self.path))
    }
}

/// The error context "`action` `path`", built only when an error happens.
fn failed<'a>(action: &'a str, path: &'a Path) -> impl FnOnce() -> String + 'a {
    move || format!("{action} {}", path.display())
}

/// The uid this process runs as, read from its own `/proc` entry.
///
/// Without `/proc` this fails, which stops the helper. A non-dumpable
/// process's entry belongs to root, which is the helper's real uid anyway.
pub(crate) fn own_uid() -> Result<u32> {
    Ok(fs::metadata("/proc/self")
        .with_context(failed("reading", Path::new("/proc/self")))?
        .uid())
}

/// Creates or checks the socket directory and gives it to group `gid`.
///
/// Every directory above it must be a real directory owned by root or the
/// helper and not writable by group or others (unless sticky). The socket
/// directory itself must be a real directory owned by the helper.
///
/// # Errors
///
/// When any of those conditions does not hold or the file system refuses.
pub(crate) fn prepare_dir(dir: &SocketDir, gid: u32) -> Result<()> {
    prepare_dir_for(dir.as_path(), gid, own_uid()?)
}

/// [`prepare_dir`] for a helper running as `owner`.
fn prepare_dir_for(dir: &Path, gid: u32, owner: u32) -> Result<()> {
    for ancestor in dir.ancestors().skip(1) {
        let meta = fs::symlink_metadata(ancestor).with_context(failed("reading", ancestor))?;
        check_ancestor(ancestor, &meta, owner)?;
    }
    // mkdir never follows a symlink: one in the way is "already exists".
    match DirBuilder::new().mode(DIR_MODE).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(failed("creating", dir)),
    }
    let meta = fs::symlink_metadata(dir).with_context(failed("reading", dir))?;
    check_socket_dir(dir, &meta, owner)?;
    let handle = open_checked(dir, &meta)?;
    std::os::unix::fs::fchown(&handle, None, Some(gid))
        .with_context(failed("changing the group of", dir))?;
    handle
        .set_permissions(Permissions::from_mode(DIR_MODE))
        .with_context(failed("setting the mode of", dir))
}

/// A directory above the socket directory must be one nobody else can change.
fn check_ancestor(path: &Path, meta: &Metadata, owner: u32) -> Result<()> {
    ensure!(
        meta.file_type().is_dir(),
        "{} is not a directory; the path to the socket directory must not contain symlinks",
        path.display()
    );
    ensure!(
        meta.uid() == ROOT_UID || meta.uid() == owner,
        "{} belongs to uid {}; every directory above the socket directory must belong to root or the helper",
        path.display(),
        meta.uid()
    );
    ensure!(
        meta.mode() & SHARED_WRITE == 0 || meta.mode() & STICKY != 0,
        "{} is writable by group or others; every directory above the socket directory must be changeable by its owner only",
        path.display()
    );
    Ok(())
}

/// The socket directory must be a real directory that the helper owns.
fn check_socket_dir(path: &Path, meta: &Metadata, owner: u32) -> Result<()> {
    ensure!(
        meta.file_type().is_dir(),
        "{} exists and is not a directory",
        path.display()
    );
    ensure!(
        meta.uid() == owner,
        "{} belongs to uid {}, not to the helper",
        path.display(),
        meta.uid()
    );
    Ok(())
}

/// Opens `dir` and checks that the handle is the directory described by
/// `checked`, not something swapped in after the check.
fn open_checked(dir: &Path, checked: &Metadata) -> Result<File> {
    let handle = File::open(dir).with_context(failed("opening", dir))?;
    let opened = handle.metadata().with_context(failed("reading", dir))?;
    ensure!(
        opened.dev() == checked.dev() && opened.ino() == checked.ino(),
        "{} changed while it was being checked",
        dir.display()
    );
    Ok(handle)
}

/// Binds the helper socket in a prepared directory.
///
/// A lock file keeps a second helper from taking over a live one's socket.
/// A socket left behind by an earlier run is replaced; any other file at
/// that path is an error, so the helper never deletes something it did not
/// create.
///
/// # Errors
///
/// When another helper holds the lock, the path holds something that is not
/// a socket, or binding fails.
pub(crate) fn bind(dir: &SocketDir, gid: u32) -> Result<Bound> {
    let dir = dir.as_path();
    let lock = lock(dir)?;
    let path = dir.join(SOCKET_NAME);
    // Any error here other than "not found" makes the bind below fail too,
    // with its own message.
    if let Ok(meta) = fs::symlink_metadata(&path) {
        ensure!(
            meta.file_type().is_socket(),
            "{} exists and is not a socket",
            path.display()
        );
        fs::remove_file(&path).with_context(failed("removing the old socket", &path))?;
    }
    let listener = UnixListener::bind(&path).with_context(failed("binding", &path))?;
    match restrict(&path, gid) {
        Ok(identity) => Ok(Bound {
            listener,
            path,
            identity,
            _lock: lock,
        }),
        Err(error) => {
            // The socket was just created by this call; the error that
            // matters is the one above, not a failed cleanup.
            let _ = fs::remove_file(&path);
            Err(error)
        }
    }
}

/// Takes the directory's lock file.
fn lock(dir: &Path) -> Result<File> {
    let path = dir.join(LOCK_NAME);
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(LOCK_MODE)
        .open(&path)
        .with_context(failed("opening", &path))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            bail!(
                "another rakitra-helper is already serving {}",
                dir.display()
            )
        }
        Err(TryLockError::Error(error)) => Err(error).with_context(failed("locking", &path)),
    }
}

/// Gives a freshly bound socket to group `gid` with mode `0660` and returns
/// its identity.
fn restrict(path: &Path, gid: u32) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path).with_context(failed("reading", path))?;
    std::os::unix::fs::lchown(path, None, Some(gid))
        .with_context(failed("changing the group of", path))?;
    // Linux has no lchmod, so this follows a symlink. Nobody can put one
    // here: the directory is the helper's and closed to writes by others.
    fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE))
        .with_context(failed("setting the mode of", path))?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn own() -> u32 {
        own_uid().unwrap()
    }

    /// A uid that owns none of the test's files. Tests run unprivileged
    /// (locally and in CI), so neither root nor the test's own uid.
    fn stranger() -> u32 {
        own().wrapping_add(1)
    }

    #[test]
    fn a_directory_swapped_after_its_check_is_refused() {
        let (dir, _) = parent();
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();

        // Another inode on the same device, and another device.
        for checked in [other.as_path(), Path::new("/proc")] {
            let error = open_checked(dir.path(), &fs::metadata(checked).unwrap()).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!(
                    "{} changed while it was being checked",
                    dir.path().display()
                ),
                "{checked:?}"
            );
        }
        assert!(open_checked(dir.path(), &fs::metadata(dir.path()).unwrap()).is_ok());
    }

    /// A private parent directory and this process's own group.
    fn parent() -> (rakitra_testkit::PrivateDir, u32) {
        let dir = rakitra_testkit::private_dir().unwrap();
        let gid = dir.gid();
        (dir, gid)
    }

    fn socket_dir(path: &Path) -> SocketDir {
        SocketDir::new(path).unwrap()
    }

    /// A prepared socket directory.
    fn prepared() -> (rakitra_testkit::PrivateDir, SocketDir, u32) {
        let (parent, gid) = parent();
        let dir = socket_dir(&parent.path().join("helper"));
        prepare_dir(&dir, gid).unwrap();
        (parent, dir, gid)
    }

    #[test]
    fn socket_dir_accepts_absolute_clean_paths() {
        for (given, expected) in [
            ("/run/rakitra/helper", "/run/rakitra/helper"),
            ("/run//rakitra/helper/", "/run/rakitra/helper"),
            ("/run/./rakitra", "/run/rakitra"),
            ("/x", "/x"),
        ] {
            assert_eq!(
                SocketDir::new(Path::new(given)).unwrap().as_path(),
                Path::new(expected),
                "{given}"
            );
        }
    }

    #[test]
    fn default_socket_dir_is_a_valid_one() {
        assert_eq!(
            SocketDir::new(Path::new(crate::DEFAULT_SOCKET_DIR)),
            Ok(SocketDir::default())
        );
        assert_eq!(
            SocketDir::default().as_path(),
            Path::new("/run/rakitra/helper")
        );
    }

    #[test]
    fn socket_dir_refuses_relative_dotted_and_root_paths() {
        for (given, reason) in [
            ("run/rakitra", "must be an absolute path"),
            ("./helper", "must be an absolute path"),
            ("", "must be an absolute path"),
            ("/etc/ssl/..", "must not contain `.` or `..`"),
            ("/run/../etc", "must not contain `.` or `..`"),
            ("/", "must not be `/`"),
            ("//", "must not be `/`"),
        ] {
            assert_eq!(SocketDir::new(Path::new(given)), Err(reason), "{given}");
        }
    }

    #[test]
    fn missing_directory_is_created_with_mode_0750() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");

        prepare_dir(&socket_dir(&dir), gid).unwrap();

        assert_eq!(mode(&dir), 0o750);
        assert_eq!(fs::metadata(&dir).unwrap().gid(), gid);
    }

    #[test]
    fn existing_directory_gets_its_mode_corrected() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();

        prepare_dir(&socket_dir(&dir), gid).unwrap();

        assert_eq!(mode(&dir), 0o750);
    }

    #[test]
    fn symlinked_directory_is_refused() {
        let (parent, gid) = parent();
        let target = parent.path().join("elsewhere");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, Permissions::from_mode(0o700)).unwrap();
        let dir = parent.path().join("helper");
        symlink(&target, &dir).unwrap();

        let error = prepare_dir(&socket_dir(&dir), gid).unwrap_err();

        assert!(
            error.to_string().ends_with("exists and is not a directory"),
            "{error}"
        );
        assert_eq!(
            mode(&target),
            0o700,
            "the symlink target must not be touched"
        );
    }

    #[test]
    fn symlink_above_the_directory_is_refused() {
        let (parent, gid) = parent();
        let real = parent.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o700)).unwrap();
        symlink(&real, parent.path().join("link")).unwrap();

        let error = prepare_dir(&socket_dir(&parent.path().join("link/helper")), gid).unwrap_err();

        assert!(
            error.to_string().contains("must not contain symlinks"),
            "{error}"
        );
        assert!(!real.join("helper").exists());
    }

    #[test]
    fn file_in_place_of_the_directory_is_refused() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        fs::write(&dir, "x").unwrap();

        let error = prepare_dir(&socket_dir(&dir), gid).unwrap_err();

        assert!(
            error.to_string().ends_with("exists and is not a directory"),
            "{error}"
        );
    }

    #[test]
    fn file_above_the_directory_is_refused() {
        let (parent, gid) = parent();
        let file = parent.path().join("file");
        fs::write(&file, "x").unwrap();

        let error = prepare_dir(&socket_dir(&file.join("helper")), gid).unwrap_err();

        assert!(error.to_string().contains("is not a directory"), "{error}");
    }

    #[test]
    fn parent_writable_by_others_is_refused() {
        let (parent, gid) = parent();
        for unsafe_mode in [0o777, 0o770, 0o702, 0o720] {
            fs::set_permissions(parent.path(), Permissions::from_mode(unsafe_mode)).unwrap();

            let error = prepare_dir(&socket_dir(&parent.path().join("helper")), gid).unwrap_err();

            assert!(
                error.to_string().contains("is writable by group or others"),
                "{unsafe_mode:o}: {error}"
            );
            assert!(!parent.path().join("helper").exists());
        }
    }

    #[test]
    fn sticky_parent_writable_by_others_is_accepted() {
        let (parent, gid) = parent();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o1777)).unwrap();

        prepare_dir(&socket_dir(&parent.path().join("helper")), gid).unwrap();
    }

    #[test]
    fn parent_owned_by_another_user_is_refused() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");

        // As a helper running as `stranger`, this test's own parent is foreign.
        let error = prepare_dir_for(&dir, gid, stranger()).unwrap_err();

        assert!(
            error.to_string().ends_with(
                "every directory above the socket directory must belong to root or the helper"
            ),
            "{error}"
        );
        assert!(
            !dir.exists(),
            "nothing may be created under a foreign parent"
        );
    }

    #[test]
    fn ancestors_owned_by_root_or_the_helper_pass() {
        let root_owned = fs::symlink_metadata("/").unwrap();
        let (parent, _) = parent();
        let own_dir = fs::symlink_metadata(parent.path()).unwrap();

        check_ancestor(Path::new("/"), &root_owned, stranger()).unwrap();
        check_ancestor(parent.path(), &own_dir, own()).unwrap();
        assert!(check_ancestor(parent.path(), &own_dir, stranger()).is_err());
    }

    #[test]
    fn directory_owned_by_another_user_is_refused() {
        let (parent, _) = parent();
        let meta = fs::symlink_metadata(parent.path()).unwrap();

        let error = check_socket_dir(parent.path(), &meta, stranger()).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "{} belongs to uid {}, not to the helper",
                parent.path().display(),
                own()
            )
        );
        check_socket_dir(parent.path(), &meta, own()).unwrap();
    }

    #[test]
    fn a_directory_swapped_after_the_check_is_refused() {
        let (parent, _) = parent();
        let checked = parent.path().join("checked");
        let swapped = parent.path().join("swapped");
        fs::create_dir(&checked).unwrap();
        fs::create_dir(&swapped).unwrap();
        let meta = fs::symlink_metadata(&checked).unwrap();

        // Same device, other inode: what a rename between check and use gives.
        let error = open_checked(&swapped, &meta).unwrap_err();

        assert!(
            error
                .to_string()
                .ends_with("changed while it was being checked"),
            "{error}"
        );
        open_checked(&checked, &meta).unwrap();
    }

    #[test]
    fn missing_parent_is_an_error() {
        let (parent, gid) = parent();

        let error =
            prepare_dir(&socket_dir(&parent.path().join("missing/helper")), gid).unwrap_err();

        assert!(error.to_string().starts_with("reading "), "{error}");
    }

    #[test]
    fn unopenable_directory_is_an_error() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o000)).unwrap();

        let error = prepare_dir(&socket_dir(&dir), gid).unwrap_err();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

        assert!(error.to_string().starts_with("opening "), "{error}");
    }

    #[test]
    fn directory_that_cannot_be_created_is_an_error() {
        let (parent, gid) = parent();
        // The parent stays safe (not writable by others) but is read-only.
        fs::set_permissions(parent.path(), Permissions::from_mode(0o500)).unwrap();

        let error = prepare_dir(&socket_dir(&parent.path().join("helper")), gid).unwrap_err();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o700)).unwrap();

        assert!(error.to_string().starts_with("creating "), "{error}");
    }

    #[test]
    fn foreign_group_is_refused() {
        let (parent, _) = parent();

        let error = prepare_dir(&socket_dir(&parent.path().join("helper")), ROOT_UID).unwrap_err();

        assert!(
            error.to_string().starts_with("changing the group of "),
            "{error}"
        );
    }

    #[tokio::test]
    async fn socket_is_bound_with_mode_0660_and_removed_on_close() {
        let (_parent, dir, gid) = prepared();

        let bound = bind(&dir, gid).unwrap();
        let path = bound.path().to_owned();

        assert_eq!(path, dir.as_path().join("helper.sock"));
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        assert_eq!(mode(&path), 0o660);
        assert_eq!(fs::metadata(&path).unwrap().gid(), gid);
        assert_eq!(mode(&dir.as_path().join(LOCK_NAME)), 0o600);
        bound.close().unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn stale_socket_is_replaced() {
        let (_parent, dir, gid) = prepared();
        let stale =
            std::os::unix::net::UnixListener::bind(dir.as_path().join(SOCKET_NAME)).unwrap();
        drop(stale);

        let bound = bind(&dir, gid).unwrap();

        assert!(tokio::net::UnixStream::connect(bound.path()).await.is_ok());
    }

    #[tokio::test]
    async fn a_second_helper_cannot_take_over_a_live_socket() {
        let (_parent, dir, gid) = prepared();
        let first = bind(&dir, gid).unwrap();

        let error = bind(&dir, gid).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "another rakitra-helper is already serving {}",
                dir.as_path().display()
            )
        );
        assert!(tokio::net::UnixStream::connect(first.path()).await.is_ok());
        first.close().unwrap();
        bind(&dir, gid).unwrap().close().unwrap();
    }

    #[tokio::test]
    async fn close_leaves_a_replaced_socket_alone() {
        let (_parent, dir, gid) = prepared();
        let bound = bind(&dir, gid).unwrap();
        let path = bound.path().to_owned();
        fs::remove_file(&path).unwrap();
        let _other = std::os::unix::net::UnixListener::bind(&path).unwrap();

        let error = bound.close().unwrap_err();

        assert!(
            error
                .to_string()
                .ends_with("was replaced by another file; leaving it in place"),
            "{error}"
        );
        assert!(path.exists());
    }

    #[tokio::test]
    async fn close_reports_a_socket_that_is_already_gone() {
        let (_parent, dir, gid) = prepared();
        let bound = bind(&dir, gid).unwrap();
        fs::remove_file(bound.path()).unwrap();

        let error = bound.close().unwrap_err();

        assert!(error.to_string().starts_with("reading "), "{error}");
    }

    #[tokio::test]
    async fn a_socket_that_cannot_be_restricted_is_removed() {
        let (_parent, dir, gid) = prepared();

        let error = bind(&dir, ROOT_UID).unwrap_err();

        assert!(
            error.to_string().starts_with("changing the group of "),
            "{error}"
        );
        assert!(!dir.as_path().join(SOCKET_NAME).exists());
        // The lock went with the failed attempt.
        bind(&dir, gid).unwrap().close().unwrap();
    }

    #[tokio::test]
    async fn unwritable_lock_file_is_an_error() {
        let (_parent, dir, gid) = prepared();
        let lock = dir.as_path().join(LOCK_NAME);
        fs::write(&lock, "").unwrap();
        fs::set_permissions(&lock, Permissions::from_mode(0o400)).unwrap();

        let error = bind(&dir, gid).unwrap_err();

        assert!(error.to_string().starts_with("opening "), "{error}");
    }

    #[tokio::test]
    async fn other_files_at_the_socket_path_are_left_alone() {
        let (_parent, dir, gid) = prepared();
        let path = dir.as_path().join(SOCKET_NAME);
        fs::write(&path, "important").unwrap();

        let error = bind(&dir, gid).unwrap_err();

        assert!(
            error.to_string().ends_with("exists and is not a socket"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "important");
    }

    #[tokio::test]
    async fn symlink_at_the_socket_path_is_left_alone() {
        let (parent, dir, gid) = prepared();
        let target = parent.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, dir.as_path().join(SOCKET_NAME)).unwrap();

        assert!(bind(&dir, gid).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    }
}
