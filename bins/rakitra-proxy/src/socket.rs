//! The proxy's socket directory and control socket (ADR 0017).
//!
//! The installer creates `/run/rakitra/proxy` for the proxy with mode `2750`
//! and group `rakitrad`; `/run/rakitra` belongs to root, so the proxy could
//! not create it there anyway. The setgid bit gives the socket the
//! directory's group, so rakitrad may connect without the proxy being one of
//! its group. A directory the proxy creates itself, for development, is
//! private (`0700`). The proxy never loosens or repairs the directory: if
//! others may use it, its group may change it, or its group may use it
//! without setgid, the proxy refuses to start.
//!
//! Every directory above it must belong to root or the proxy and be closed
//! to writes by others (unless sticky), so nobody else can rename or swap
//! anything on the path. Inside, only the proxy can create files, so the
//! lock file and the socket cannot be replaced by links.
//!
//! This is rakitrad's `socket.rs` with the proxy's names: the binaries keep
//! their own copies rather than share a crate, because a shared crate would
//! have to trade `anyhow` for `thiserror` errors.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tokio::net::UnixListener;

/// The socket's file name inside the socket directory.
pub(crate) const SOCKET_NAME: &str = "proxy.sock";

/// The lock file that keeps a second proxy off the same socket.
pub(crate) const LOCK_NAME: &str = "proxy.lock";

/// The mode of a directory the proxy creates itself: the proxy only.
const DIR_MODE: u32 = 0o700;

/// The socket's mode: the proxy and the directory's group, which the
/// directory decides.
const SOCKET_MODE: u32 = 0o660;

/// The lock file's mode: the proxy only.
const LOCK_MODE: u32 = 0o600;

/// What the socket directory may not allow: any use by others, or changes
/// by its group.
const DIR_FORBIDDEN: u32 = 0o027;

/// Any permission for the group.
const GROUP: u32 = 0o070;

/// The setgid bit: a file made in such a directory takes its group.
const SETGID: u32 = 0o2000;

/// Write permission for group or others.
const SHARED_WRITE: u32 = 0o022;

/// The sticky bit: in such a directory only an entry's owner may rename or
/// remove it.
const STICKY: u32 = 0o1000;

/// The uid of root.
pub(crate) const ROOT_UID: u32 = 0;

/// The group the socket is shared with: rakitrad's (ADR 0017).
pub(crate) const SOCKET_GROUP: &str = "rakitrad";

/// A directory path: absolute, without `.` or `..`, and not `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanDir(PathBuf);

impl CleanDir {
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
                | Component::Prefix(_) => return Err("must not contain `.` or `..`"),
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

/// The listening socket, removed again when the proxy stops.
#[derive(Debug)]
pub(crate) struct Bound {
    listener: UnixListener,
    path: PathBuf,
    /// Device and inode of the socket file, so `close` removes only it.
    identity: (u64, u64),
    /// Held while the proxy serves; released when this is dropped.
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
    /// this proxy bound.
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
pub(crate) fn failed<'a>(action: &'a str, path: &'a Path) -> impl FnOnce() -> String + 'a {
    move || format!("{action} {}", path.display())
}

/// The uid this process runs as, read from its own `/proc` entry.
///
/// The kernel shows a non-dumpable process's `/proc/self` as owned by root.
/// The proxy is started as its own user, never changes uids and never
/// clears the dumpable flag, so it stays dumpable. Should that change, this
/// reads 0 and the proxy refuses to start as if it ran as root: it fails
/// closed instead of serving with the wrong identity.
///
/// # Errors
///
/// When `/proc/self` cannot be read.
pub(crate) fn own_uid() -> Result<u32> {
    let read = rakitra_core::failpoint::inject("proxy.proc", fs::metadata("/proc/self"), || {
        std::io::Error::other("injected failure")
    });
    Ok(read
        .with_context(failed("reading", Path::new("/proc/self")))?
        .uid())
}

/// Checks the path to the socket directory and the directory itself,
/// creating it (mode `0700`) when it is missing. `group` finds the gid of
/// the group `rakitrad`, if there is one: only that group may be given the
/// socket. It is asked only when the directory gives its group access.
///
/// # Errors
///
/// When a directory on the way is a link, belongs to someone other than
/// root or `owner`, or can be changed by others; when the socket directory
/// is not `owner`'s, others may use it, or a group other than `group` may;
/// or when the file system refuses.
pub(crate) fn prepare_dir(
    dir: &CleanDir,
    owner: u32,
    group: impl FnOnce() -> Result<Option<u32>>,
) -> Result<()> {
    let dir = dir.as_path();
    check_ancestors(dir, owner, "socket directory")?;
    create_private(dir)?;
    let meta = fs::symlink_metadata(dir).with_context(failed("reading", dir))?;
    check_socket_dir(dir, &meta, owner, group)
}

/// Checks every directory above `dir` with [`check_ancestor`].
///
/// # Errors
///
/// When one cannot be read or fails the check.
pub(crate) fn check_ancestors(dir: &Path, owner: u32, of: &str) -> Result<()> {
    for ancestor in dir.ancestors().skip(1) {
        let meta = fs::symlink_metadata(ancestor).with_context(failed("reading", ancestor))?;
        check_ancestor(ancestor, &meta, owner, of)?;
    }
    Ok(())
}

/// Creates `dir` with mode `0700` unless something is there already.
///
/// mkdir never follows a symlink: one in the way is "already exists", and
/// the caller's check of the directory then refuses it.
///
/// # Errors
///
/// When the file system refuses for any other reason.
pub(crate) fn create_private(dir: &Path) -> Result<()> {
    match DirBuilder::new().mode(DIR_MODE).create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).with_context(failed("creating", dir)),
    }
}

/// The gid of the group `name` in `group_file` (the `/etc/group` format),
/// or `None` when it has no such group or there is no such file. Groups
/// from other sources (LDAP, sssd) are not seen: the installer makes
/// `rakitrad` a local system group.
///
/// # Errors
///
/// When the file exists but cannot be read, or the group's gid is not a
/// number.
pub(crate) fn group_id(name: &str, group_file: &Path) -> Result<Option<u32>> {
    let text = match fs::read_to_string(group_file) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(failed("reading", group_file)),
    };
    let found = text.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next() == Some(name)).then(|| fields.nth(1))
    });
    let Some(gid) = found else {
        return Ok(None);
    };
    let gid = gid.unwrap_or_default();
    gid.parse().map(Some).with_context(|| {
        format!(
            "the group {name} in {} has no numeric gid",
            group_file.display()
        )
    })
}

/// A directory above `of` (the socket or the state directory) must be one
/// nobody else can change.
fn check_ancestor(path: &Path, meta: &Metadata, owner: u32, of: &str) -> Result<()> {
    ensure!(
        meta.file_type().is_dir(),
        "{} is not a directory; the path to the {of} must not contain links",
        path.display()
    );
    ensure!(
        meta.uid() == ROOT_UID || meta.uid() == owner,
        "{} belongs to uid {}; every directory above the {of} must belong to root or rakitra-proxy",
        path.display(),
        meta.uid()
    );
    ensure!(
        meta.mode() & SHARED_WRITE == 0 || meta.mode() & STICKY != 0,
        "{} is writable by group or others; every directory above the {of} must be changeable by its owner only",
        path.display()
    );
    Ok(())
}

/// The socket directory must be a real directory of the proxy's that
/// others cannot use and its group cannot change; a group that may use it
/// needs the setgid bit, or the socket would not take that group.
fn check_socket_dir(
    path: &Path,
    meta: &Metadata,
    owner: u32,
    group: impl FnOnce() -> Result<Option<u32>>,
) -> Result<()> {
    ensure!(
        meta.file_type().is_dir(),
        "{} is not a directory; links are not followed",
        path.display()
    );
    ensure!(
        meta.uid() == owner,
        "{} belongs to uid {}, not to rakitra-proxy (uid {owner})",
        path.display(),
        meta.uid()
    );
    let mode = meta.mode() & 0o7777;
    ensure!(
        mode & DIR_FORBIDDEN == 0,
        "{} has mode {mode:o}; others may not use it and its group may not change it (2750, or 0700)",
        path.display(),
    );
    if mode & GROUP == 0 {
        return Ok(());
    }
    ensure!(
        mode & SETGID != 0,
        "{} has mode {mode:o}; a group that may use it needs the setgid bit, so the socket takes that group (2750)",
        path.display(),
    );
    let group = group()?;
    ensure!(
        group == Some(meta.gid()),
        "{} belongs to group {}; only the group {SOCKET_GROUP} may be given the socket{}",
        path.display(),
        meta.gid(),
        group.map_or_else(
            || format!(", and there is no group {SOCKET_GROUP}"),
            |gid| format!(" (gid {gid})")
        ),
    );
    Ok(())
}

/// Binds the control socket in a prepared directory.
///
/// A lock file keeps a second proxy from taking over a live one's socket.
/// A socket left behind by an earlier run is replaced; any other file at
/// that path is an error, so the proxy never deletes something it did not
/// create.
///
/// # Errors
///
/// When another proxy holds the lock, the path holds something that is not
/// a socket, or binding fails.
pub(crate) fn bind(dir: &CleanDir) -> Result<Bound> {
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
    // Linux has no lchmod, so this follows a link. Nobody can put one here:
    // only the proxy may change the directory.
    let identity = fs::set_permissions(&path, Permissions::from_mode(SOCKET_MODE))
        .with_context(failed("setting the mode of", &path))
        .and_then(|()| fs::symlink_metadata(&path).with_context(failed("reading", &path)));
    match identity {
        Ok(meta) => Ok(Bound {
            listener,
            path,
            identity: (meta.dev(), meta.ino()),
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
///
/// Only a regular file is opened: a link could point the lock anywhere,
/// and opening a FIFO for writing would block until someone reads it. The
/// directory is the proxy's to change only, so nobody else can swap the
/// entry between this check and the open.
fn lock(dir: &Path) -> Result<File> {
    let path = dir.join(LOCK_NAME);
    // Any error here other than "not found" makes the open below fail too,
    // with its own message.
    if let Ok(meta) = fs::symlink_metadata(&path) {
        ensure!(
            meta.file_type().is_file(),
            "{} exists and is not a regular file",
            path.display()
        );
    }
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
            bail!("another rakitra-proxy is already serving {}", dir.display())
        }
        Err(TryLockError::Error(error)) => Err(error).with_context(failed("locking", &path)),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener as StdListener;

    use super::*;

    pub(crate) fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    pub(crate) fn own() -> u32 {
        own_uid().unwrap()
    }

    /// The group lookup for a system without the `rakitra` group.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "matches the lookup prepare_dir takes"
    )]
    fn no_group() -> Result<Option<u32>> {
        Ok(None)
    }

    /// A uid that owns none of the test's files. Tests run unprivileged
    /// (locally and in CI), so neither root nor the test's own uid.
    pub(crate) fn stranger() -> u32 {
        own().wrapping_add(1)
    }

    /// A private temporary parent and a directory path inside it.
    pub(crate) fn fixture() -> (tempfile::TempDir, CleanDir) {
        let parent = tempfile::tempdir().unwrap();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o700)).unwrap();
        let dir = CleanDir::new(&parent.path().join("proxy")).unwrap();
        (parent, dir)
    }

    pub(crate) fn message(result: Result<impl std::fmt::Debug>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn a_dir_must_be_absolute_and_clean() {
        let cases = [
            ("relative", "must be an absolute path"),
            ("", "must be an absolute path"),
            ("/run/../etc", "must not contain `.` or `..`"),
            ("/", "must not be `/`"),
            ("//", "must not be `/`"),
        ];
        for (text, expected) in cases {
            assert_eq!(CleanDir::new(Path::new(text)), Err(expected), "{text:?}");
        }
        // Repeated slashes, a trailing slash and an inner `.` name the
        // same directory; Rust's path parsing drops them.
        for same in ["//run//rakitra/proxy/", "/run/./rakitra/proxy"] {
            assert_eq!(
                CleanDir::new(Path::new(same)).unwrap().as_path(),
                Path::new("/run/rakitra/proxy"),
                "{same}"
            );
        }
    }

    #[test]
    fn a_missing_socket_dir_is_created_private() {
        let (_parent, dir) = fixture();

        prepare_dir(&dir, own(), no_group).unwrap();

        assert_eq!(mode(dir.as_path()), 0o700);
    }

    #[test]
    fn an_existing_private_dir_is_accepted_as_it_is() {
        let (_parent, dir) = fixture();
        fs::create_dir(dir.as_path()).unwrap();
        fs::set_permissions(dir.as_path(), Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.as_path().join("keep"), "x").unwrap();

        prepare_dir(&dir, own(), no_group).unwrap();
        prepare_dir(&dir, own(), no_group).unwrap();

        assert!(dir.as_path().join("keep").exists());
    }

    #[test]
    fn a_socket_dir_open_to_others_or_to_group_writes_is_refused_and_left_alone() {
        for open in [0o705, 0o701, 0o704, 0o770, 0o720, 0o2770, 0o2751, 0o2754] {
            let (_parent, dir) = fixture();
            fs::create_dir(dir.as_path()).unwrap();
            fs::set_permissions(dir.as_path(), Permissions::from_mode(open)).unwrap();

            let text = message(prepare_dir(&dir, own(), no_group));

            assert!(
                text.ends_with(&format!(
                    "has mode {open:o}; others may not use it and its group may not change it (2750, or 0700)"
                )),
                "{text}"
            );
            assert_eq!(mode(dir.as_path()), open);
        }
    }

    #[test]
    fn a_socket_dir_its_group_may_use_needs_setgid() {
        for open in [0o750, 0o710, 0o740] {
            let (_parent, dir) = fixture();
            fs::create_dir(dir.as_path()).unwrap();
            fs::set_permissions(dir.as_path(), Permissions::from_mode(open)).unwrap();

            let text = message(prepare_dir(&dir, own(), no_group));

            assert!(
                text.ends_with(&format!(
                    "has mode {open:o}; a group that may use it needs the setgid bit, so the socket takes that group (2750)"
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn a_socket_dir_shared_with_another_group_is_refused() {
        let (_parent, dir) = fixture();
        fs::create_dir(dir.as_path()).unwrap();
        fs::set_permissions(dir.as_path(), Permissions::from_mode(0o2750)).unwrap();
        let gid = fs::symlink_metadata(dir.as_path()).unwrap().gid();
        let other = gid.wrapping_add(1);

        let wrong = message(prepare_dir(&dir, own(), || Ok(Some(other))));
        let none = message(prepare_dir(&dir, own(), no_group));
        let unreadable = message(prepare_dir(&dir, own(), || bail!("no groups")));
        // A private directory needs no group at all, and does not look.
        fs::set_permissions(dir.as_path(), Permissions::from_mode(0o2700)).unwrap();
        prepare_dir(&dir, own(), || panic!("looked for the group")).unwrap();
        assert_eq!(unreadable, "no groups");

        assert!(
            wrong.ends_with(&format!(
                "belongs to group {gid}; only the group rakitrad may be given the socket (gid {other})"
            )),
            "{wrong}"
        );
        assert!(
            none.ends_with(&format!(
                "belongs to group {gid}; only the group rakitrad may be given the socket, and there is no group rakitrad"
            )),
            "{none}"
        );
    }

    #[test]
    fn the_group_is_found_by_name_in_a_group_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("group");
        fs::write(
            &file,
            "root:x:0:\nrakitrad-old:x:7:\nrakitrad:x:998:ops,dev\nbroken\n",
        )
        .unwrap();

        assert_eq!(group_id("rakitrad", &file).unwrap(), Some(998));
        assert_eq!(group_id("root", &file).unwrap(), Some(0));
        assert_eq!(group_id("users", &file).unwrap(), None);
        assert_eq!(group_id("broken", &file).ok(), None);
        assert_eq!(
            group_id("rakitrad", &dir.path().join("missing")).unwrap(),
            None
        );
        fs::write(&file, "rakitrad:x:nope:\n").unwrap();
        let text = message(group_id("rakitrad", &file));
        assert!(text.contains("has no numeric gid: invalid digit"), "{text}");
        let unreadable = message(group_id("rakitrad", dir.path()));
        assert!(unreadable.starts_with("reading "), "{unreadable}");
    }

    #[tokio::test]
    async fn a_shared_socket_dir_with_setgid_is_accepted() {
        for shared in [0o2750, 0o2710, 0o2700] {
            let (_parent, dir) = fixture();
            fs::create_dir(dir.as_path()).unwrap();
            fs::set_permissions(dir.as_path(), Permissions::from_mode(shared)).unwrap();
            let group = fs::symlink_metadata(dir.as_path()).unwrap().gid();
            prepare_dir(&dir, own(), || Ok(Some(group))).unwrap();

            let bound = bind(&dir).unwrap();

            let socket = dir.as_path().join(SOCKET_NAME);
            assert_eq!(mode(&socket), 0o660);
            assert_eq!(mode(&dir.as_path().join(LOCK_NAME)), 0o600);
            bound.close().unwrap();
        }
    }

    #[test]
    fn a_socket_dir_of_another_user_is_refused() {
        let (_parent, dir) = fixture();
        fs::create_dir(dir.as_path()).unwrap();
        fs::set_permissions(dir.as_path(), Permissions::from_mode(0o700)).unwrap();

        // The directory belongs to the test's uid; claim to run as another.
        let error = check_socket_dir(
            dir.as_path(),
            &fs::symlink_metadata(dir.as_path()).unwrap(),
            stranger(),
            no_group,
        );

        assert!(message(error).ends_with(&format!(
            "belongs to uid {}, not to rakitra-proxy (uid {})",
            own(),
            stranger()
        )));
    }

    #[test]
    fn a_link_or_a_file_in_place_of_the_socket_dir_is_refused() {
        let (parent, dir) = fixture();
        let real = parent.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o700)).unwrap();
        symlink(&real, dir.as_path()).unwrap();
        assert!(
            message(prepare_dir(&dir, own(), no_group))
                .ends_with("is not a directory; links are not followed")
        );

        let (_parent, dir) = fixture();
        fs::write(dir.as_path(), "").unwrap();
        assert!(
            message(prepare_dir(&dir, own(), no_group))
                .ends_with("is not a directory; links are not followed")
        );
    }

    #[test]
    fn a_link_above_the_socket_dir_is_refused_and_nothing_is_created() {
        let (parent, _) = fixture();
        let real = parent.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = parent.path().join("link");
        symlink(&real, &link).unwrap();
        let dir = CleanDir::new(&link.join("proxy")).unwrap();

        let text = message(prepare_dir(&dir, own(), no_group));

        assert!(
            text.ends_with(
                "is not a directory; the path to the socket directory must not contain links"
            ),
            "{text}"
        );
        assert!(!real.join("proxy").exists());
    }

    #[test]
    fn an_ancestor_others_may_change_is_refused_unless_sticky() {
        let (parent, dir) = fixture();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o777)).unwrap();
        let text = message(prepare_dir(&dir, own(), no_group));
        assert!(
            text.ends_with("must be changeable by its owner only"),
            "{text}"
        );
        assert!(!dir.as_path().exists());

        for writable in [0o770, 0o702] {
            fs::set_permissions(parent.path(), Permissions::from_mode(writable)).unwrap();
            assert!(prepare_dir(&dir, own(), no_group).is_err(), "{writable:o}");
        }

        fs::set_permissions(parent.path(), Permissions::from_mode(0o1777)).unwrap();
        prepare_dir(&dir, own(), no_group).unwrap();
    }

    #[test]
    fn an_ancestor_of_another_user_is_refused() {
        let (parent, _) = fixture();
        let meta = fs::symlink_metadata(parent.path()).unwrap();

        let text = message(check_ancestor(
            parent.path(),
            &meta,
            stranger(),
            "socket directory",
        ));

        assert!(
            text.ends_with(&format!(
                "belongs to uid {}; every directory above the socket directory must belong to root or rakitra-proxy",
                own()
            )),
            "{text}"
        );
        // Root's directories are fine whoever the proxy is.
        let root = fs::symlink_metadata("/").unwrap();
        assert_eq!(root.uid(), ROOT_UID);
        check_ancestor(Path::new("/"), &root, stranger(), "socket directory").unwrap();
    }

    #[test]
    fn unreadable_or_uncreatable_paths_are_errors() {
        let (parent, dir) = fixture();
        let missing = CleanDir::new(&parent.path().join("missing/proxy")).unwrap();
        assert!(message(prepare_dir(&missing, own(), no_group)).starts_with("reading "));

        fs::set_permissions(parent.path(), Permissions::from_mode(0o500)).unwrap();
        let text = message(prepare_dir(&dir, own(), no_group));
        fs::set_permissions(parent.path(), Permissions::from_mode(0o700)).unwrap();
        assert!(text.starts_with("creating "), "{text}");
    }

    #[tokio::test]
    async fn bind_creates_a_private_socket_and_close_removes_it() {
        let (_parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();

        let bound = bind(&dir).unwrap();

        let socket = dir.as_path().join(SOCKET_NAME);
        assert_eq!(bound.path(), socket);
        assert_eq!(mode(&socket), 0o660);
        assert_eq!(mode(&dir.as_path().join(LOCK_NAME)), 0o600);
        tokio::net::UnixStream::connect(&socket).await.unwrap();
        bound.close().unwrap();
        assert!(!socket.exists());
        assert!(dir.as_path().join(LOCK_NAME).exists());
    }

    #[tokio::test]
    async fn a_second_proxy_cannot_take_over_a_live_socket() {
        let (_parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();
        let first = bind(&dir).unwrap();

        let text = message(bind(&dir));

        assert_eq!(
            text,
            format!(
                "another rakitra-proxy is already serving {}",
                dir.as_path().display()
            )
        );
        assert!(first.path().exists());
        first.close().unwrap();
        bind(&dir).unwrap().close().unwrap();
    }

    #[tokio::test]
    async fn a_socket_left_by_an_earlier_run_is_replaced() {
        let (_parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();
        let socket = dir.as_path().join(SOCKET_NAME);
        drop(StdListener::bind(&socket).unwrap());
        // Nobody listens on the stale socket.
        assert!(tokio::net::UnixStream::connect(&socket).await.is_err());

        let bound = bind(&dir).unwrap();

        tokio::net::UnixStream::connect(&socket).await.unwrap();
        bound.close().unwrap();
    }

    #[tokio::test]
    async fn anything_but_a_socket_at_the_socket_path_is_left_alone() {
        let (parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();
        let socket = dir.as_path().join(SOCKET_NAME);
        let target = parent.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, &socket).unwrap();
        assert!(message(bind(&dir)).ends_with("exists and is not a socket"));
        fs::remove_file(&socket).unwrap();
        fs::write(&socket, "keep").unwrap();

        assert!(message(bind(&dir)).ends_with("exists and is not a socket"));

        assert_eq!(fs::read_to_string(&socket).unwrap(), "keep");
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    }

    #[tokio::test]
    async fn close_leaves_a_replaced_or_missing_socket_alone() {
        let (_parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();
        let bound = bind(&dir).unwrap();
        let socket = bound.path().to_owned();
        fs::remove_file(&socket).unwrap();
        fs::write(&socket, "someone else's").unwrap();

        let text = message(bound.close());

        assert!(
            text.ends_with("was replaced by another file; leaving it in place"),
            "{text}"
        );
        assert_eq!(fs::read_to_string(&socket).unwrap(), "someone else's");

        let bound = {
            fs::remove_file(&socket).unwrap();
            bind(&dir).unwrap()
        };
        fs::remove_file(&socket).unwrap();
        assert!(message(bound.close()).starts_with("reading "));
    }

    #[tokio::test]
    async fn anything_but_a_regular_file_at_the_lock_path_is_left_alone() {
        let (parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();
        let lock = dir.as_path().join(LOCK_NAME);
        let target = parent.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, &lock).unwrap();

        assert!(message(bind(&dir)).ends_with("exists and is not a regular file"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");

        fs::remove_file(&lock).unwrap();
        let _listener = StdListener::bind(&lock).unwrap();

        assert!(message(bind(&dir)).ends_with("exists and is not a regular file"));
        assert!(fs::symlink_metadata(&lock).unwrap().file_type().is_socket());
        assert!(!dir.as_path().join(SOCKET_NAME).exists());
    }

    #[test]
    fn an_unopenable_lock_or_directory_is_an_error() {
        let (_parent, dir) = fixture();
        prepare_dir(&dir, own(), no_group).unwrap();
        let lock = dir.as_path().join(LOCK_NAME);
        fs::write(&lock, "").unwrap();
        fs::set_permissions(&lock, Permissions::from_mode(0o400)).unwrap();
        assert!(message(bind(&dir)).starts_with("opening "));
        fs::remove_file(&lock).unwrap();

        fs::set_permissions(dir.as_path(), Permissions::from_mode(0o500)).unwrap();
        let text = message(bind(&dir));
        fs::set_permissions(dir.as_path(), Permissions::from_mode(0o700)).unwrap();
        assert!(text.starts_with("opening "), "{text}");
    }
}
