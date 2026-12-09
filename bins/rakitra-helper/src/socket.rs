//! The helper's socket directory and listening socket.
//!
//! Access is limited twice: the directory is `0750` and owned by this
//! process and the `rakitrad` group, so other users cannot reach the socket
//! at all, and every connection's uid is checked again (`SO_PEERCRED`).

use std::fs::{self, DirBuilder, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tokio::net::UnixListener;

/// The socket's file name inside the socket directory.
pub const SOCKET_NAME: &str = "helper.sock";

/// The directory's mode: owner (the helper) full, group (`rakitrad`) enter
/// and read, nobody else anything.
const DIR_MODE: u32 = 0o750;

/// The socket's mode: owner and group may connect.
const SOCKET_MODE: u32 = 0o660;

/// The listening socket, removed again when the helper stops.
#[derive(Debug)]
pub struct Bound {
    listener: UnixListener,
    path: PathBuf,
}

impl Bound {
    /// The listener to accept connections on.
    #[must_use]
    pub const fn listener(&self) -> &UnixListener {
        &self.listener
    }

    /// Where the socket lives.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stops listening and removes the socket file.
    ///
    /// # Errors
    ///
    /// When the socket file cannot be removed.
    pub fn close(self) -> Result<()> {
        drop(self.listener);
        fs::remove_file(&self.path).with_context(failed("removing", &self.path))
    }
}

/// The error context "`action` `path`", built only when an error happens.
fn failed<'a>(action: &'a str, path: &'a Path) -> impl FnOnce() -> String + 'a {
    move || format!("{action} {}", path.display())
}

/// The uid this process runs as, read from its own `/proc` entry.
fn own_uid() -> Result<u32> {
    Ok(fs::metadata("/proc/self")
        .with_context(failed("reading", Path::new("/proc/self")))?
        .uid())
}

/// Creates or checks the socket directory and gives it to group `gid`.
///
/// The parent must exist and be writable by its owner only, otherwise
/// another user could swap the directory. An existing directory must be a
/// real directory (not a symlink) owned by this process.
///
/// # Errors
///
/// When any of those conditions does not hold or the file system refuses.
pub fn prepare_dir(dir: &Path, gid: u32) -> Result<()> {
    let parent = dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_meta = fs::metadata(parent).with_context(failed("reading", parent))?;
    ensure!(
        parent_meta.mode() & 0o022 == 0,
        "{} is writable by group or others; the socket directory needs a parent only its owner can change",
        parent.display()
    );

    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_dir(),
                "{} exists and is not a directory",
                dir.display()
            );
            ensure!(
                meta.uid() == own_uid()?,
                "{} belongs to uid {}, not to the helper",
                dir.display(),
                meta.uid()
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(DIR_MODE)
                .create(dir)
                .with_context(failed("creating", dir))?;
        }
        Err(error) => return Err(error).with_context(failed("reading", dir)),
    }
    std::os::unix::fs::chown(dir, None, Some(gid))
        .with_context(failed("changing the group of", dir))?;
    fs::set_permissions(dir, Permissions::from_mode(DIR_MODE))
        .with_context(failed("setting the mode of", dir))
}

/// Binds the helper socket in a prepared directory.
///
/// A socket left behind by an earlier run is replaced; any other file at
/// that path is an error, so the helper never deletes something it did not
/// create.
///
/// # Errors
///
/// When the path holds something that is not a socket, or binding fails.
pub fn bind(dir: &Path, gid: u32) -> Result<Bound> {
    let path = dir.join(SOCKET_NAME);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => {
            fs::remove_file(&path).with_context(failed("removing the old socket", &path))?;
        }
        Ok(_) => bail!("{} exists and is not a socket", path.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(failed("reading", &path)),
    }
    let listener = UnixListener::bind(&path).with_context(failed("binding", &path))?;
    let bound = Bound { listener, path };
    std::os::unix::fs::chown(&bound.path, None, Some(gid))
        .with_context(failed("changing the group of", &bound.path))?;
    fs::set_permissions(&bound.path, Permissions::from_mode(SOCKET_MODE))
        .with_context(failed("setting the mode of", &bound.path))?;
    Ok(bound)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    /// A private parent directory and this process's own group.
    fn parent() -> (tempfile::TempDir, u32) {
        let dir = tempfile::tempdir().unwrap();
        // The umask decides tempdir's mode; the helper needs a private parent.
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        let gid = fs::metadata(dir.path()).unwrap().gid();
        (dir, gid)
    }

    #[test]
    fn missing_directory_is_created_with_mode_0750() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");

        prepare_dir(&dir, gid).unwrap();

        assert_eq!(mode(&dir), 0o750);
        assert_eq!(fs::metadata(&dir).unwrap().gid(), gid);
    }

    #[test]
    fn existing_directory_gets_its_mode_corrected() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();

        prepare_dir(&dir, gid).unwrap();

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

        let error = prepare_dir(&dir, gid).unwrap_err();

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
    fn file_in_place_of_the_directory_is_refused() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        fs::write(&dir, "x").unwrap();

        let error = prepare_dir(&dir, gid).unwrap_err();

        assert!(
            error.to_string().ends_with("exists and is not a directory"),
            "{error}"
        );
    }

    #[test]
    fn parent_writable_by_others_is_refused() {
        let (parent, gid) = parent();
        for unsafe_mode in [0o777, 0o770, 0o702] {
            fs::set_permissions(parent.path(), Permissions::from_mode(unsafe_mode)).unwrap();

            let error = prepare_dir(&parent.path().join("helper"), gid).unwrap_err();

            assert!(
                error.to_string().contains("is writable by group or others"),
                "{unsafe_mode:o}: {error}"
            );
        }
    }

    #[test]
    fn unreadable_directory_path_is_reported_not_created() {
        let (parent, gid) = parent();
        let file = parent.path().join("file");
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();

        // file/helper cannot be read: a path component is not a directory.
        let error = prepare_dir(&file.join("helper"), gid).unwrap_err();

        assert!(error.to_string().starts_with("reading "), "{error}");
    }

    #[tokio::test]
    async fn unreadable_socket_path_is_reported_not_bound() {
        let (parent, gid) = parent();
        let file = parent.path().join("file");
        fs::write(&file, "x").unwrap();

        let error = bind(&file, gid).unwrap_err();

        assert!(error.to_string().starts_with("reading "), "{error}");
    }

    #[test]
    fn missing_parent_is_an_error() {
        let (parent, gid) = parent();

        let error = prepare_dir(&parent.path().join("missing/helper"), gid).unwrap_err();

        assert!(error.to_string().starts_with("reading "), "{error}");
    }

    /// Tests run unprivileged (locally and in CI), so gid 0 is foreign.
    #[test]
    fn foreign_group_is_refused() {
        let (parent, _) = parent();

        let error = prepare_dir(&parent.path().join("helper"), 0).unwrap_err();

        assert!(
            error.to_string().starts_with("changing the group of "),
            "{error}"
        );
    }

    #[tokio::test]
    async fn socket_is_bound_with_mode_0660_and_removed_on_close() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        prepare_dir(&dir, gid).unwrap();

        let bound = bind(&dir, gid).unwrap();
        let path = bound.path().to_owned();

        assert_eq!(path, dir.join("helper.sock"));
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        assert_eq!(mode(&path), 0o660);
        assert_eq!(fs::metadata(&path).unwrap().gid(), gid);
        bound.close().unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn stale_socket_is_replaced() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        prepare_dir(&dir, gid).unwrap();
        let stale = std::os::unix::net::UnixListener::bind(dir.join(SOCKET_NAME)).unwrap();
        drop(stale);

        let bound = bind(&dir, gid).unwrap();

        assert!(tokio::net::UnixStream::connect(bound.path()).await.is_ok());
    }

    #[tokio::test]
    async fn other_files_at_the_socket_path_are_left_alone() {
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        prepare_dir(&dir, gid).unwrap();
        let path = dir.join(SOCKET_NAME);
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
        let (parent, gid) = parent();
        let dir = parent.path().join("helper");
        prepare_dir(&dir, gid).unwrap();
        let target = parent.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, dir.join(SOCKET_NAME)).unwrap();

        assert!(bind(&dir, gid).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    }
}
