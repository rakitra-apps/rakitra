//! The data directory and database file: private to the process from the
//! moment they exist.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rakitra_core::failpoint;

use crate::DbError;

/// The database's file name inside the data directory.
pub(crate) const DB_FILE: &str = "rakitra.db";

/// The lock held while a process uses the data directory.
pub(crate) const LOCK_FILE: &str = "rakitra.lock";

/// The data directory's mode: the owner only.
const DIR_MODE: u32 = 0o700;

/// The mode of every file Rakitra creates there: the owner only.
pub(crate) const FILE_MODE: u32 = 0o600;

/// Any permission for group or others.
const SHARED: u32 = 0o077;

/// The error a failpoint stands in for an I/O failure with.
fn injected() -> io::Error {
    io::Error::other("injected failure")
}

/// The uid this process runs as, read from its own `/proc` entry.
pub(crate) fn own_uid() -> Result<u32, DbError> {
    let proc = Path::new("/proc/self");
    Ok(
        failpoint::inject("db.files.proc", fs::metadata(proc), injected)
            .map_err(DbError::io("reading", proc))?
            .uid(),
    )
}

/// The checked data directory, held for one process.
#[derive(Debug)]
pub(crate) struct Prepared {
    /// The database file.
    pub(crate) database: PathBuf,
    /// The locked lock file: another process cannot prepare `dir` while
    /// this is open.
    pub(crate) lock: File,
}

/// Creates or checks `dir`, the database file and the lock file in it, and
/// locks the directory for this process.
///
/// Everything must belong to `owner`, be closed to everyone else, and be
/// what it claims: a real directory and regular files. No part of the path
/// may be a link, since SQLite refuses those too.
pub(crate) fn prepare(dir: &Path, owner: u32) -> Result<Prepared, DbError> {
    // UTF-8, because the copy made before a migration names a path in it
    // to SQLite as text.
    if !dir.is_absolute() || dir.to_str().is_none() {
        return Err(DbError::Invalid {
            what: "data directory",
            rule: "must be an absolute UTF-8 path",
        });
    }
    // Checked before creating `dir`, so nothing is made through a link.
    if let Some(parent) = dir.parent() {
        real_path(parent)?;
    }
    match DirBuilder::new().mode(DIR_MODE).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(DbError::io("creating", dir)(error)),
    }
    let meta = failpoint::inject("db.files.dir", fs::symlink_metadata(dir), injected)
        .map_err(DbError::io("reading", dir))?;
    check(dir, &meta, owner, Kind::Directory)?;
    real_path(dir)?;
    // Only this user can add entries to `dir` now, so nobody else can plant
    // a link under the names below.
    let lock = lock(&dir.join(LOCK_FILE), owner)?;

    let file = dir.join(DB_FILE);
    // O_EXCL: never follows a link and never opens someone else's file.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(&file)
    {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(DbError::io("creating", &file)(error)),
    }
    let meta = failpoint::inject("db.files.file", fs::symlink_metadata(&file), injected)
        .map_err(DbError::io("reading", &file))?;
    check(&file, &meta, owner, Kind::File)?;
    Ok(Prepared {
        database: file,
        lock,
    })
}

/// `path` must be its own real path: no link on the way and no `..`.
/// (`.` components and a trailing `/` compare equal and are harmless.)
fn real_path(path: &Path) -> Result<(), DbError> {
    let real = fs::canonicalize(path).map_err(DbError::io("resolving", path))?;
    if real == path {
        return Ok(());
    }
    Err(DbError::UnsafePath {
        path: path.to_owned(),
        problem: format!(
            "is reached through a link or holds '..'; give its real path {}",
            real.display()
        ),
    })
}

/// Creates or checks the lock file, and takes its exclusive lock without
/// waiting. Never follows a link and never opens anything but a regular
/// file, so a FIFO cannot make it hang.
fn lock(path: &Path, owner: u32) -> Result<File, DbError> {
    let file = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(path)
            .map_err(DbError::io("creating", path))?,
        Err(error) => return Err(DbError::io("reading", path)(error)),
        Ok(seen) => {
            check(path, &seen, owner, Kind::File)?;
            let file = OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(DbError::io("opening", path))?;
            let opened = failpoint::inject("db.files.lock_metadata", file.metadata(), injected)
                .map_err(DbError::io("reading", path))?;
            if (opened.dev(), opened.ino()) != (seen.dev(), seen.ino()) {
                return Err(DbError::UnsafePath {
                    path: path.to_owned(),
                    problem: "changed while it was being opened".to_owned(),
                });
            }
            file
        }
    };
    let meta = failpoint::inject("db.files.lock_metadata", file.metadata(), injected)
        .map_err(DbError::io("reading", path))?;
    check(path, &meta, owner, Kind::File)?;
    let locked = failpoint::inject("db.files.lock", file.try_lock(), || {
        TryLockError::Error(injected())
    });
    match locked {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(DbError::Locked {
            path: path.to_owned(),
        }),
        Err(TryLockError::Error(error)) => Err(DbError::io("locking", path)(error)),
    }
}

/// What a path must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Directory,
    File,
}

/// A path must be of `kind`, belong to `owner`, and be closed to others.
pub(crate) fn check(path: &Path, meta: &Metadata, owner: u32, kind: Kind) -> Result<(), DbError> {
    let unsafe_path = |problem: String| DbError::UnsafePath {
        path: path.to_owned(),
        problem,
    };
    let (right_kind, name) = match kind {
        Kind::Directory => (meta.file_type().is_dir(), "a directory"),
        Kind::File => (meta.file_type().is_file(), "a regular file"),
    };
    if !right_kind {
        return Err(unsafe_path(format!(
            "is not {name}; links are not followed"
        )));
    }
    if meta.uid() != owner {
        return Err(unsafe_path(format!(
            "belongs to uid {}, not to this process (uid {owner})",
            meta.uid()
        )));
    }
    if meta.mode() & SHARED != 0 {
        return Err(unsafe_path(format!(
            "has mode {:o}; only its owner may use it (0700 for the directory, 0600 for files)",
            meta.mode() & 0o7777
        )));
    }
    Ok(())
}

/// Creates `path` empty with mode `0600`; it must not exist yet.
pub(crate) fn create_private(path: &Path) -> Result<(), DbError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .map(drop)
        .map_err(DbError::io("creating", path))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn own() -> u32 {
        own_uid().unwrap()
    }

    /// Tests run unprivileged, so this uid owns none of their files.
    fn stranger() -> u32 {
        own().wrapping_add(1)
    }

    fn problem(error: DbError) -> String {
        match error {
            DbError::UnsafePath { problem, .. } => problem,
            other => panic!("not an unsafe path: {other:?}"),
        }
    }

    #[test]
    fn new_directory_and_file_are_private() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");

        let file = prepare(&dir, own()).unwrap().database;

        assert_eq!(file, dir.join("rakitra.db"));
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(fs::metadata(&file).unwrap().len(), 0);
    }

    #[test]
    fn the_root_directory_is_refused_as_the_data_directory() {
        // `/` has no parent to check first; it is refused as not ours.
        let error = prepare(Path::new("/"), own()).unwrap_err();

        assert_eq!(
            problem(error),
            format!("belongs to uid 0, not to this process (uid {})", own())
        );
    }

    #[test]
    fn existing_private_directory_and_file_are_kept() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let file = prepare(&dir, own()).unwrap().database;
        fs::write(&file, "kept").unwrap();

        assert_eq!(prepare(&dir, own()).unwrap().database, file);
        assert_eq!(fs::read_to_string(&file).unwrap(), "kept");
    }

    #[test]
    fn directory_open_to_others_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        for open in [0o750, 0o705, 0o701, 0o770] {
            fs::create_dir_all(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(open)).unwrap();

            let error = prepare(&dir, own()).unwrap_err();

            assert_eq!(
                problem(error),
                format!(
                    "has mode {open:o}; only its owner may use it (0700 for the directory, 0600 for files)"
                )
            );
        }
    }

    #[test]
    fn database_file_open_to_others_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let file = prepare(&dir, own()).unwrap().database;
        fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert!(problem(error).starts_with("has mode 640;"));
    }

    #[test]
    fn symlinked_directory_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let real = parent.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o700)).unwrap();
        let dir = parent.path().join("data");
        symlink(&real, &dir).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert_eq!(problem(error), "is not a directory; links are not followed");
        assert!(!real.join("rakitra.db").exists());
    }

    #[test]
    fn symlinked_database_file_is_refused_and_its_target_untouched() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        let target = parent.path().join("elsewhere");
        fs::write(&target, "secret").unwrap();
        symlink(&target, dir.join("rakitra.db")).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert_eq!(
            problem(error),
            "is not a regular file; links are not followed"
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "secret");
    }

    #[test]
    fn directory_in_place_of_the_database_file_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(dir.join("rakitra.db")).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert_eq!(
            problem(error),
            "is not a regular file; links are not followed"
        );
    }

    #[test]
    fn directory_of_another_user_is_refused() {
        let parent = tempfile::tempdir().unwrap();

        let error = prepare(&parent.path().join("data"), stranger()).unwrap_err();

        assert_eq!(
            problem(error),
            format!(
                "belongs to uid {}, not to this process (uid {})",
                own(),
                stranger()
            )
        );
    }

    #[test]
    fn file_of_another_user_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let file = prepare(&parent.path().join("data"), own())
            .unwrap()
            .database;
        let meta = fs::symlink_metadata(&file).unwrap();

        let error = check(&file, &meta, stranger(), Kind::File).unwrap_err();

        assert!(problem(error).starts_with("belongs to uid "));
    }

    #[test]
    fn relative_directory_is_refused() {
        let error = prepare(Path::new("data"), own()).unwrap_err();

        assert!(matches!(
            error,
            DbError::Invalid {
                what: "data directory",
                rule: "must be an absolute UTF-8 path"
            }
        ));
    }

    #[test]
    fn directory_that_cannot_be_created_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o500)).unwrap();

        let error = prepare(&parent.path().join("data"), own()).unwrap_err();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o700)).unwrap();

        assert!(
            matches!(&error, DbError::Io { action: "creating", path, .. } if path.ends_with("data")),
            "{error:?}"
        );
    }

    #[test]
    fn a_missing_parent_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();

        let error = prepare(&parent.path().join("missing/data"), own()).unwrap_err();

        assert!(
            matches!(&error, DbError::Io { action: "resolving", path, .. } if path.ends_with("missing")),
            "{error:?}"
        );
    }

    #[test]
    fn database_file_that_cannot_be_created_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        create_private(&dir.join(LOCK_FILE)).unwrap();
        // Private but read-only: the checks pass, creating the file fails.
        fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();

        let error = prepare(&dir, own()).unwrap_err();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

        assert!(
            matches!(&error, DbError::Io { action: "creating", path, .. } if path.ends_with("rakitra.db")),
            "{error:?}"
        );
    }

    #[test]
    fn private_files_are_new_and_0600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copy.db");

        create_private(&path).unwrap();

        assert_eq!(mode(&path), 0o600);
        assert!(matches!(
            create_private(&path),
            Err(DbError::Io {
                action: "creating",
                ..
            })
        ));
    }

    #[test]
    fn io_errors_name_the_action_and_path() {
        let error = DbError::io("reading", Path::new("/x"))(std::io::Error::other("boom"));

        assert_eq!(error.to_string(), "reading /x");
        assert_eq!(
            std::error::Error::source(&error).unwrap().to_string(),
            "boom"
        );
    }

    #[test]
    fn a_link_above_the_directory_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let real = parent.path().join("real");
        fs::create_dir(&real).unwrap();
        let via = parent.path().join("via");
        symlink(&real, &via).unwrap();

        let error = prepare(&via.join("data"), own()).unwrap_err();

        assert!(!real.join("data").exists(), "created through the link");

        assert_eq!(
            problem(error),
            format!(
                "is reached through a link or holds '..'; give its real path {}",
                real.display()
            )
        );
    }

    #[test]
    fn dot_dot_in_the_directory_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        fs::create_dir(parent.path().join("x")).unwrap();

        let error = prepare(&parent.path().join("x/../data"), own()).unwrap_err();

        assert!(problem(error).starts_with("is reached through a link or holds"));
    }

    #[test]
    fn the_directory_is_locked_while_prepared() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let held = prepare(&dir, own()).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert!(matches!(&error, DbError::Locked { path } if *path == dir.join(LOCK_FILE)));
        assert_eq!(mode(&dir.join(LOCK_FILE)), 0o600);
        drop(held);
        assert!(prepare(&dir, own()).is_ok());
    }

    #[test]
    fn a_linked_lock_file_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        let target = parent.path().join("elsewhere");
        fs::write(&target, "").unwrap();
        symlink(&target, dir.join(LOCK_FILE)).unwrap();
        let dangling = parent.path().join("never");

        let error = prepare(&dir, own()).unwrap_err();

        assert_eq!(
            problem(error),
            "is not a regular file; links are not followed"
        );
        fs::remove_file(dir.join(LOCK_FILE)).unwrap();
        symlink(&dangling, dir.join(LOCK_FILE)).unwrap();
        let error = prepare(&dir, own()).unwrap_err();
        assert_eq!(
            problem(error),
            "is not a regular file; links are not followed"
        );
        assert!(!dangling.exists(), "created through the link");
    }

    #[test]
    fn a_lock_file_that_cannot_be_opened_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();

        let error = prepare(&dir, own()).unwrap_err();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

        assert!(
            matches!(&error, DbError::Io { action: "creating", path, .. } if path.ends_with(LOCK_FILE)),
            "{error:?}"
        );
    }

    #[test]
    fn a_lock_file_that_cannot_be_written_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        drop(prepare(&dir, own()).unwrap());
        fs::set_permissions(dir.join(LOCK_FILE), Permissions::from_mode(0o400)).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert!(
            matches!(&error, DbError::Io { action: "opening", path, .. } if path.ends_with(LOCK_FILE)),
            "{error:?}"
        );
    }

    #[test]
    fn a_special_file_in_place_of_the_lock_file_is_refused_before_opening() {
        // A socket stands in for a FIFO, which open() would wait on: the
        // same lstat check refuses both before any open. (Making a FIFO
        // needs a child process, whose fork would briefly share the locks
        // other tests hold.)
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        drop(prepare(&dir, own()).unwrap());
        fs::remove_file(dir.join(LOCK_FILE)).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(dir.join(LOCK_FILE)).unwrap();
        fs::set_permissions(dir.join(LOCK_FILE), Permissions::from_mode(0o600)).unwrap();

        let error = prepare(&dir, own()).unwrap_err();

        assert_eq!(
            problem(error),
            "is not a regular file; links are not followed"
        );
    }

    #[test]
    fn a_lock_file_that_cannot_be_looked_at_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        // Private, but without search permission: lstat inside fails.
        fs::set_permissions(&dir, Permissions::from_mode(0o600)).unwrap();

        let error = prepare(&dir, own()).unwrap_err();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

        assert!(
            matches!(&error, DbError::Io { action: "reading", path, .. } if path.ends_with(LOCK_FILE)),
            "{error:?}"
        );
    }

    #[test]
    fn a_directory_that_is_not_utf8_is_refused() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join(OsStr::from_bytes(b"data\xff"));

        let error = prepare(&dir, own()).unwrap_err();

        assert!(matches!(
            error,
            DbError::Invalid {
                what: "data directory",
                rule: "must be an absolute UTF-8 path"
            }
        ));
        assert!(!dir.exists());
    }

    #[test]
    fn dot_components_and_a_trailing_slash_are_the_same_path() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");

        let prepared = prepare(&parent.path().join("./data/"), own()).unwrap();

        assert_eq!(prepared.database, dir.join(DB_FILE));
    }
}
