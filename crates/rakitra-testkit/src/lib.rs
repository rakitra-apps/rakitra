//! Shared test support for Rakitra crates (docs/dev/testing.md).
//!
//! - [`PATIENCE`], [`private_dir`] and [`own_uid`]: what every test that
//!   touches files, sockets or processes needs.
//! - [`process::Process`]: runs a binary and reads its log with deadlines.
//! - [`log::capture`]: captures what the code under test logs.
//! - [`strategy`]: proptest strategies for the weird-input catalogue.
//!
//! This crate is a dev-dependency only; `just deny` fails when anything
//! depends on it otherwise. Nothing here panics: failures come back as
//! errors, so the tests that call it decide how to fail.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

pub mod log;
pub mod process;
pub mod strategy;

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

/// How long a test waits for anything: a line in a log, an answer, an exit.
/// A broken component fails the test after this instead of hanging it.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// A temporary directory only its owner can use (`0700`), removed when
/// dropped, with the uid and gid it was created with.
#[derive(Debug)]
pub struct PrivateDir {
    dir: tempfile::TempDir,
    uid: u32,
    gid: u32,
}

impl PrivateDir {
    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The uid that owns the directory: the test process's.
    #[must_use]
    pub const fn uid(&self) -> u32 {
        self.uid
    }

    /// The gid that owns the directory.
    #[must_use]
    pub const fn gid(&self) -> u32 {
        self.gid
    }
}

/// Creates a [`PrivateDir`].
///
/// # Errors
///
/// When the directory cannot be created, closed to others or read back.
pub fn private_dir() -> io::Result<PrivateDir> {
    let dir = tempfile::tempdir()?;
    fs::set_permissions(dir.path(), Permissions::from_mode(0o700))?;
    let meta = fs::metadata(dir.path())?;
    Ok(PrivateDir {
        uid: meta.uid(),
        gid: meta.gid(),
        dir,
    })
}

/// The uid the test process runs as, read from its own `/proc` entry.
///
/// # Errors
///
/// When `/proc/self` cannot be read.
pub fn own_uid() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_private_dir_is_closed_to_others_and_removed_on_drop() {
        let dir = private_dir().unwrap();
        let meta = fs::metadata(dir.path()).unwrap();

        assert!(meta.is_dir());
        assert_eq!(meta.mode() & 0o7777, 0o700);
        assert_eq!((dir.uid(), dir.gid()), (meta.uid(), meta.gid()));

        let path = dir.path().to_owned();
        drop(dir);
        assert!(!path.exists());
    }

    #[test]
    fn own_uid_owns_what_the_test_creates() {
        let dir = private_dir().unwrap();
        let file = dir.path().join("mine");
        fs::write(&file, "").unwrap();

        assert_eq!(own_uid().unwrap(), fs::metadata(&file).unwrap().uid());
    }
}
