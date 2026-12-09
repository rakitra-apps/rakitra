//! The data directory and database file: private to the process from the
//! moment they exist.

use std::fs::{self, DirBuilder, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::DbError;

/// The database's file name inside the data directory.
pub(crate) const DB_FILE: &str = "rakitra.db";

/// The data directory's mode: the owner only.
const DIR_MODE: u32 = 0o700;

/// The mode of every file Rakitra creates there: the owner only.
pub(crate) const FILE_MODE: u32 = 0o600;

/// Any permission for group or others.
const SHARED: u32 = 0o077;

/// The uid this process runs as, read from its own `/proc` entry.
pub(crate) fn own_uid() -> Result<u32, DbError> {
    let proc = Path::new("/proc/self");
    Ok(fs::metadata(proc)
        .map_err(DbError::io("reading", proc))?
        .uid())
}

/// Creates or checks `dir` and the database file in it, and returns the
/// file's path. Both must belong to `owner`, be closed to everyone else,
/// and be what they claim: a real directory and a regular file, not links.
pub(crate) fn prepare(dir: &Path, owner: u32) -> Result<PathBuf, DbError> {
    if !dir.is_absolute() {
        return Err(DbError::Invalid {
            what: "data directory",
            rule: "must be an absolute path",
        });
    }
    match DirBuilder::new().mode(DIR_MODE).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(DbError::io("creating", dir)(error)),
    }
    let meta = fs::symlink_metadata(dir).map_err(DbError::io("reading", dir))?;
    check(dir, &meta, owner, Kind::Directory)?;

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
    let meta = fs::symlink_metadata(&file).map_err(DbError::io("reading", &file))?;
    check(&file, &meta, owner, Kind::File)?;
    Ok(file)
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

        let file = prepare(&dir, own()).unwrap();

        assert_eq!(file, dir.join("rakitra.db"));
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(fs::metadata(&file).unwrap().len(), 0);
    }

    #[test]
    fn existing_private_directory_and_file_are_kept() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let file = prepare(&dir, own()).unwrap();
        fs::write(&file, "kept").unwrap();

        assert_eq!(prepare(&dir, own()).unwrap(), file);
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
        let file = prepare(&dir, own()).unwrap();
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
        let file = prepare(&parent.path().join("data"), own()).unwrap();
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
                rule: "must be an absolute path"
            }
        ));
    }

    #[test]
    fn directory_that_cannot_be_created_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();

        let error = prepare(&parent.path().join("missing/data"), own()).unwrap_err();

        assert!(
            matches!(&error, DbError::Io { action: "creating", path, .. } if path.ends_with("missing/data")),
            "{error:?}"
        );
    }

    #[test]
    fn database_file_that_cannot_be_created_is_an_io_error() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        // Private but read-only: the check passes, creating the file fails.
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
}
