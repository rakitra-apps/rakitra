//! Copying a tree the app's user wrote into a directory `rakitrad` owns:
//! a finished build into its release (ADR 0012), or a fetched repository
//! into a deployment's source (ADR 0011, amendment 3.5c).
//!
//! The build or fetch ran as the app's user, so the tree it leaves is the app's to
//! shape: it could hold a symlink to `rakitrad`'s database, or a hard link
//! to a file the app does not own. `rakitrad` copies it into a release it
//! owns, so that the app cannot change its own release later, and copies
//! only what the app's user made:
//!
//! - every entry must belong to the owner of the build directory, which
//!   leaves out hard links to anyone else's files;
//! - files are opened without following symlinks and checked to be the
//!   entry that was looked at;
//! - symlinks are copied as symlinks, and only when they stay inside the
//!   release (the rule in the archive module); anything else is refused;
//! - bytes and entries are bounded.
//!
//! Nothing writes the tree while it is copied: the build or fetch unit
//! has stopped, and the app's own units cannot write there.

use std::fs::{self, File, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use crate::tree::{file_mode, new_dir, symlink_stays_inside};

/// The limits of a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyLimits {
    /// The most bytes of file content copied.
    pub max_bytes: u64,
    /// The most entries copied, of every kind.
    pub max_entries: u64,
}

/// What a copy wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Copied {
    /// The entries copied.
    pub entries: u64,
    /// The bytes of file content copied.
    pub bytes: u64,
}

/// Why a tree (a build, or a fetched repository) was not copied. The
/// messages never name a path from the tree; the caller says which it was.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CopyError {
    /// Reading the tree failed.
    #[error("reading the tree failed")]
    Read(#[source] io::Error),
    /// Writing the copy failed, for instance because it already exists.
    #[error("writing the copy failed")]
    Write(#[source] io::Error),
    /// An entry does not belong to the tree's user.
    #[error("the tree has an entry that its user does not own")]
    NotOwned,
    /// A symlink whose target could point outside the copy.
    #[error("a symlink in the tree points outside it")]
    SymlinkOutside,
    /// An entry of a kind that is never copied.
    #[error("the tree has a {0}, which is never copied")]
    Unsupported(&'static str),
    /// A file changed between being looked at and being opened.
    #[error("the tree changed while it was copied")]
    Changed,
    /// The tree holds more bytes than allowed.
    #[error("the tree holds more than {limit} bytes")]
    TooLarge {
        /// The limit.
        limit: u64,
    },
    /// The tree has more entries than allowed.
    #[error("the tree has more than {limit} entries")]
    TooManyEntries {
        /// The limit.
        limit: u64,
    },
}

/// Copies the tree in `from` into the new directory `to`.
///
/// # Errors
///
/// [`CopyError`]: an entry breaks a rule in the module docs or a limit,
/// `to` already exists, or reading or writing failed. What was copied so
/// far stays, for the caller to remove.
pub fn copy_release(from: &Path, to: &Path, limits: &CopyLimits) -> Result<Copied, CopyError> {
    let root = fs::symlink_metadata(from).map_err(CopyError::Read)?;
    if !root.file_type().is_dir() {
        return Err(CopyError::Unsupported("root that is not a directory"));
    }
    let owner = root.uid();
    new_dir(to).map_err(CopyError::Write)?;
    let mut copy = Copy {
        from,
        to,
        owner,
        limits,
        done: Copied::default(),
    };
    let mut pending = vec![(PathBuf::new(), 0_usize)];
    while let Some((dir, depth)) = pending.pop() {
        let entries = fs::read_dir(from.join(&dir)).map_err(CopyError::Read)?;
        for entry in entries {
            let name = entry.map_err(CopyError::Read)?.file_name();
            let rel = dir.join(name);
            if copy.entry(&rel, depth)? {
                pending.push((rel, depth.saturating_add(1)));
            }
        }
    }
    Ok(copy.done)
}

/// One copy under way.
struct Copy<'a> {
    from: &'a Path,
    to: &'a Path,
    owner: u32,
    limits: &'a CopyLimits,
    done: Copied,
}

impl Copy<'_> {
    /// Copies the entry `rel`, `depth` directories down; `true` for a
    /// directory, whose entries come next.
    fn entry(&mut self, rel: &Path, depth: usize) -> Result<bool, CopyError> {
        self.done.entries = self.done.entries.saturating_add(1);
        if self.done.entries > self.limits.max_entries {
            return Err(CopyError::TooManyEntries {
                limit: self.limits.max_entries,
            });
        }
        let source = self.from.join(rel);
        let meta = fs::symlink_metadata(&source).map_err(CopyError::Read)?;
        if meta.uid() != self.owner {
            return Err(CopyError::NotOwned);
        }
        let kind = meta.file_type();
        let target = self.to.join(rel);
        if kind.is_dir() {
            new_dir(&target).map_err(CopyError::Write)?;
            return Ok(true);
        }
        if kind.is_file() {
            self.file(&source, &meta, &target)?;
            return Ok(false);
        }
        if kind.is_symlink() {
            let link = fs::read_link(&source).map_err(CopyError::Read)?;
            let link = link.to_str().ok_or(CopyError::SymlinkOutside)?;
            if !symlink_stays_inside(depth, link) {
                return Err(CopyError::SymlinkOutside);
            }
            symlink(link, &target).map_err(CopyError::Write)?;
            return Ok(false);
        }
        Err(CopyError::Unsupported("special file"))
    }

    fn file(&mut self, source: &Path, seen: &fs::Metadata, target: &Path) -> Result<(), CopyError> {
        let file = File::options()
            .read(true)
            // Never through a symlink. Only a regular file gets here (it was
            // looked at first), so the open cannot wait on a FIFO.
            .custom_flags(libc::O_NOFOLLOW)
            .open(source)
            .map_err(CopyError::Read)?;
        let opened = file.metadata().map_err(CopyError::Read)?;
        if opened.dev() != seen.dev() || opened.ino() != seen.ino() || !opened.is_file() {
            return Err(CopyError::Changed);
        }
        let mode = file_mode(opened.mode());
        let mut out = File::options()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(target)
            .map_err(CopyError::Write)?;
        out.set_permissions(Permissions::from_mode(mode))
            .map_err(CopyError::Write)?;
        let limit = self.limits.max_bytes;
        let left = limit.saturating_sub(self.done.bytes);
        let copied =
            io::copy(&mut file.take(left.saturating_add(1)), &mut out).map_err(CopyError::Read)?;
        if copied > left {
            return Err(CopyError::TooLarge { limit });
        }
        self.done.bytes = self.done.bytes.saturating_add(copied);
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    const LIMITS: CopyLimits = CopyLimits {
        max_bytes: 1024,
        max_entries: 100,
    };

    fn build(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, text).unwrap();
        }
        dir
    }

    fn copy(from: &Path, limits: &CopyLimits) -> (tempfile::TempDir, Result<Copied, CopyError>) {
        let out = tempfile::tempdir().unwrap();
        let result = copy_release(from, &out.path().join("release"), limits);
        (out, result)
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn a_build_is_copied_with_plain_modes_and_inside_symlinks() {
        let from = build(&[
            ("server.js", "app"),
            ("node_modules/x/bin/cli.js", "cli"),
            (".rakitra/app", "binary"),
        ]);
        fs::set_permissions(
            from.path().join(".rakitra/app"),
            Permissions::from_mode(0o4750),
        )
        .unwrap();
        fs::create_dir(from.path().join("node_modules/.bin")).unwrap();
        symlink("../x/bin/cli.js", from.path().join("node_modules/.bin/x")).unwrap();
        let (out, result) = copy(from.path(), &LIMITS);
        let done = result.unwrap();
        assert_eq!(done.bytes, 12);
        assert_eq!(done.entries, 9);
        let release = out.path().join("release");
        assert_eq!(
            fs::read(release.join("server.js")).ok().as_deref(),
            Some(&b"app"[..])
        );
        assert_eq!(mode(&release.join("server.js")), 0o644);
        assert_eq!(mode(&release.join(".rakitra/app")), 0o755);
        assert_eq!(mode(&release.join(".rakitra")), 0o755);
        assert_eq!(mode(&release), 0o755);
        assert_eq!(
            fs::read(release.join("node_modules/.bin/x"))
                .ok()
                .as_deref(),
            Some(&b"cli"[..])
        );
    }

    #[test]
    fn symlinks_that_leave_the_release_are_refused() {
        for (at, target) in [
            ("link", "/var/lib/rakitra/rakitra.db"),
            ("link", "../outside"),
            ("dir/link", "../../outside"),
            ("dir/link", "x/../../.."),
        ] {
            let from = build(&[("dir/file", "")]);
            symlink(target, from.path().join(at)).unwrap();
            let (_out, result) = copy(from.path(), &LIMITS);
            assert!(
                matches!(result, Err(CopyError::SymlinkOutside)),
                "{target}: {result:?}"
            );
        }
    }

    #[test]
    fn special_files_and_non_directories_are_refused() {
        let from = build(&[]);
        let _socket = UnixListener::bind(from.path().join("sock")).unwrap();
        let (_out, result) = copy(from.path(), &LIMITS);
        assert!(matches!(
            result,
            Err(CopyError::Unsupported("special file"))
        ));
        let file = build(&[("f", "")]);
        let (_out, result) = copy(&file.path().join("f"), &LIMITS);
        assert!(matches!(result, Err(CopyError::Unsupported(_))));
        let (_out, result) = copy(&file.path().join("missing"), &LIMITS);
        assert!(matches!(result, Err(CopyError::Read(_))));
    }

    #[test]
    fn limits_hold_exactly() {
        let from = build(&[("a", "12345"), ("b", "67890")]);
        let exact = CopyLimits {
            max_bytes: 10,
            max_entries: 2,
        };
        assert!(copy(from.path(), &exact).1.is_ok());
        let (_out, result) = copy(
            from.path(),
            &CopyLimits {
                max_bytes: 9,
                ..exact
            },
        );
        assert!(matches!(result, Err(CopyError::TooLarge { limit: 9 })));
        let (_out, result) = copy(
            from.path(),
            &CopyLimits {
                max_entries: 1,
                ..exact
            },
        );
        assert!(matches!(
            result,
            Err(CopyError::TooManyEntries { limit: 1 })
        ));
    }

    #[test]
    fn an_existing_release_is_never_written_into() {
        let from = build(&[("a", "")]);
        let out = tempfile::tempdir().unwrap();
        let result = copy_release(from.path(), out.path(), &LIMITS);
        assert!(matches!(result, Err(CopyError::Write(_))));
    }

    #[test]
    fn entries_of_another_owner_are_refused() {
        // Only root can make a file of another owner; /proc/1 belongs to
        // root, and the tests never run as root.
        let mut copy = Copy {
            from: Path::new("/proc/1"),
            to: Path::new("/nonexistent"),
            owner: u32::MAX,
            limits: &LIMITS,
            done: Copied::default(),
        };
        assert!(matches!(
            copy.entry(Path::new("comm"), 0),
            Err(CopyError::NotOwned)
        ));
    }

    #[test]
    fn a_file_swapped_after_it_was_looked_at_is_refused() {
        let from = build(&[("a", "first"), ("b", "second")]);
        let seen = fs::symlink_metadata(from.path().join("a")).unwrap();
        let out = tempfile::tempdir().unwrap();
        let mut copy = Copy {
            from: from.path(),
            to: out.path(),
            owner: seen.uid(),
            limits: &LIMITS,
            done: Copied::default(),
        };
        let result = copy.file(&from.path().join("b"), &seen, &out.path().join("b"));
        assert!(matches!(result, Err(CopyError::Changed)));
        let result = copy.file(&from.path().join("a"), &seen, &out.path().join("missing/a"));
        assert!(matches!(result, Err(CopyError::Write(_))));
        // A symlink swapped in is not even opened.
        symlink(from.path().join("a"), from.path().join("link")).unwrap();
        let result = copy.file(&from.path().join("link"), &seen, &out.path().join("link"));
        assert!(
            matches!(result, Err(CopyError::Read(ref e)) if e.raw_os_error() == Some(libc::ELOOP)),
            "{result:?}"
        );
        let result = copy.file(&from.path().join("a"), &seen, &out.path().join("missing/a"));
        assert!(matches!(result, Err(CopyError::Write(_))));
    }

    #[test]
    fn messages_name_no_path() {
        for error in [
            CopyError::NotOwned,
            CopyError::SymlinkOutside,
            CopyError::Changed,
            CopyError::Unsupported("special file"),
        ] {
            assert!(!error.to_string().contains('/'));
        }
    }
}
