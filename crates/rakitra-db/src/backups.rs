//! Rotation of the copies made before a migration (ADR 0007).
//!
//! After a migration succeeds, the copy it made and the newest others stay,
//! [`KEEP_UPGRADE_BACKUPS`] in all; the copy just made is never removed,
//! even when older ones carry later times from a clock that was ahead. A file counts only when its name is exactly
//! `rakitra-v<digits>-<digits>.db` and it is a regular file of this
//! process, closed to others: anything else in the directory is never
//! touched. Problems are collected, not raised, so a copy that cannot be
//! removed never keeps the database from opening.

use std::fs;
use std::path::{Path, PathBuf};

use crate::DbError;
use crate::files::{self, Kind};

/// The pre-migration copies kept after a successful migration.
pub(crate) const KEEP_UPGRADE_BACKUPS: usize = 3;

/// The name of the copy of a version `version` database made at `unix_ms`.
pub(crate) fn upgrade_backup_name(version: i64, unix_ms: i64) -> String {
    format!("rakitra-v{version}-{unix_ms}.db")
}

/// Keeps `fresh`, the copy just made, and the newest others up to `keep`
/// copies in all, and removes the rest from `dir`. `fresh` always stays,
/// even when older copies carry later times from a clock that was ahead.
/// Returns what went wrong: listing the directory, a file named like a copy
/// that is not one of ours, or a removal that failed.
pub(crate) fn rotate(dir: &Path, owner: u32, keep: usize, fresh: &Path) -> Vec<DbError> {
    let entries = match fs::read_dir(dir).and_then(Iterator::collect::<Result<Vec<_>, _>>) {
        Ok(entries) => entries,
        Err(error) => return vec![DbError::io("listing", dir)(error)],
    };
    let mut problems = Vec::new();
    let mut copies: Vec<((u64, u64), PathBuf)> = Vec::new();
    for entry in entries {
        let Some(stamp) = entry.file_name().to_str().and_then(stamp) else {
            continue;
        };
        let path = entry.path();
        if path == fresh {
            continue;
        }
        let ours = fs::symlink_metadata(&path)
            .map_err(DbError::io("inspecting", &path))
            .and_then(|meta| files::check(&path, &meta, owner, Kind::File));
        match ours {
            Ok(()) => copies.push((stamp, path)),
            Err(error) => problems.push(error),
        }
    }
    // Newest first: by time, then by version for copies made the same
    // millisecond.
    copies.sort_unstable_by_key(|(stamp, _)| std::cmp::Reverse(*stamp));
    for (_, path) in copies.into_iter().skip(keep.saturating_sub(1)) {
        if let Err(error) = fs::remove_file(&path) {
            problems.push(DbError::io("removing", &path)(error));
        }
    }
    problems
}

/// `(unix ms, version)` from a name `rakitra-v<version>-<unix ms>.db`.
fn stamp(name: &str) -> Option<(u64, u64)> {
    let rest = name.strip_prefix("rakitra-v")?.strip_suffix(".db")?;
    let (version, unix_ms) = rest.split_once('-')?;
    Some((number(unix_ms)?, number(version)?))
}

/// A run of 1 to 19 ASCII digits.
fn number(text: &str) -> Option<u64> {
    // Empty text passes this and fails to parse.
    if text.len() > 19 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    fn private_dir() -> (tempfile::TempDir, PathBuf) {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        (parent, dir)
    }

    fn copy(dir: &Path, version: i64, unix_ms: i64) -> PathBuf {
        let path = dir.join(upgrade_backup_name(version, unix_ms));
        files::create_private(&path).unwrap();
        path
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn own() -> u32 {
        files::own_uid().unwrap()
    }

    #[test]
    fn names_are_read_only_in_their_exact_form() {
        assert_eq!(
            stamp("rakitra-v2-1700000000000.db"),
            Some((1_700_000_000_000, 2))
        );
        assert_eq!(stamp(&upgrade_backup_name(7, 0)), Some((0, 7)));
        let longest = "9".repeat(19);
        assert_eq!(
            stamp(&format!("rakitra-v{longest}-{longest}.db")),
            Some((9_999_999_999_999_999_999, 9_999_999_999_999_999_999))
        );
        for name in [
            "rakitra.db",
            "rakitra-v2-17.db-wal",
            "rakitra-v2-17.db.bak",
            "xrakitra-v2-17.db",
            "rakitra-v-17.db",
            "rakitra-v2-.db",
            "rakitra-v2.db",
            "rakitra-v2-1-7.db",
            "rakitra-v+2-17.db",
            "rakitra-v2-17 .db",
            "rakitra-v２-17.db",
            "rakitra-V2-17.db",
            &format!("rakitra-v1-{}.db", "9".repeat(20)),
            &format!("rakitra-v{}-1.db", "9".repeat(20)),
        ] {
            assert_eq!(stamp(name), None, "{name}");
        }
        // 20 digits are refused even when their value is small.
        assert_eq!(number("00000000000000000001"), None);
        assert_eq!(number("0000000000000000001"), Some(1));
        assert_eq!(number(""), None);
        assert_eq!(number(&"9".repeat(19)), Some(9_999_999_999_999_999_999));
    }

    #[test]
    fn the_newest_copies_stay_and_the_rest_go() {
        let (_parent, dir) = private_dir();
        for (version, unix_ms) in [(1, 10), (2, 40), (3, 30), (4, 20)] {
            copy(&dir, version, unix_ms);
        }
        let fresh = copy(&dir, 5, 50);

        assert!(rotate(&dir, own(), 3, &fresh).is_empty());

        assert_eq!(
            names(&dir),
            ["rakitra-v2-40.db", "rakitra-v3-30.db", "rakitra-v5-50.db"]
        );
    }

    #[test]
    fn the_fresh_copy_stays_even_behind_copies_from_a_clock_that_was_ahead() {
        let (_parent, dir) = private_dir();
        copy(&dir, 1, 9_999_999_999_999);
        copy(&dir, 2, 9_999_999_999_998);
        copy(&dir, 3, 9_999_999_999_997);
        let fresh = copy(&dir, 3, 1_765_000_000_000);

        assert!(rotate(&dir, own(), 3, &fresh).is_empty());

        assert_eq!(
            names(&dir),
            [
                "rakitra-v1-9999999999999.db",
                "rakitra-v2-9999999999998.db",
                "rakitra-v3-1765000000000.db"
            ]
        );
    }

    #[test]
    fn keeping_one_keeps_only_the_fresh_copy() {
        let (_parent, dir) = private_dir();
        copy(&dir, 1, 5);
        let fresh = copy(&dir, 2, 1);

        assert!(rotate(&dir, own(), 1, &fresh).is_empty());

        assert_eq!(names(&dir), ["rakitra-v2-1.db"]);
    }

    #[test]
    fn copies_made_the_same_millisecond_are_ordered_by_version() {
        let (_parent, dir) = private_dir();
        let fresh = copy(&dir, 3, 99);
        for version in [1, 2] {
            copy(&dir, version, 99);
        }

        assert!(rotate(&dir, own(), 2, &fresh).is_empty());

        assert_eq!(names(&dir), ["rakitra-v2-99.db", "rakitra-v3-99.db"]);
    }

    #[test]
    fn up_to_keep_copies_are_all_kept() {
        let (_parent, dir) = private_dir();
        let fresh = dir.join(upgrade_backup_name(3, 3));
        assert!(rotate(&dir, own(), 3, &fresh).is_empty());
        copy(&dir, 1, 1);
        copy(&dir, 2, 2);
        copy(&dir, 3, 3);

        assert!(rotate(&dir, own(), 3, &fresh).is_empty());

        assert_eq!(names(&dir).len(), 3);
    }

    #[test]
    fn other_files_are_never_touched() {
        let (_parent, dir) = private_dir();
        for name in [
            "rakitra.db",
            "rakitra.lock",
            "rakitra-v1-5.db.wal",
            "notes.txt",
        ] {
            files::create_private(&dir.join(name)).unwrap();
        }
        fs::create_dir(dir.join("rakitra-v9-9.db.d")).unwrap();
        let before = names(&dir);

        let fresh = dir.join(upgrade_backup_name(9, 99));
        assert!(rotate(&dir, own(), 1, &fresh).is_empty());

        assert_eq!(names(&dir), before);
    }

    #[test]
    fn something_named_like_a_copy_that_is_not_ours_is_reported_and_kept() {
        let (parent, dir) = private_dir();
        let outside = parent.path().join("outside.db");
        files::create_private(&outside).unwrap();
        let link = dir.join(upgrade_backup_name(1, 1));
        symlink(&outside, &link).unwrap();
        let folder = dir.join(upgrade_backup_name(2, 2));
        fs::create_dir(&folder).unwrap();
        let open = copy(&dir, 3, 3);
        fs::set_permissions(&open, Permissions::from_mode(0o644)).unwrap();
        copy(&dir, 4, 4);
        let fresh = copy(&dir, 5, 5);

        let problems = rotate(&dir, own(), 1, &fresh);

        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(
            problems
                .iter()
                .all(|problem| matches!(problem, DbError::UnsafePath { .. })),
            "{problems:?}"
        );
        // Only the older of our own two copies went.
        assert_eq!(
            names(&dir),
            [
                "rakitra-v1-1.db",
                "rakitra-v2-2.db",
                "rakitra-v3-3.db",
                "rakitra-v5-5.db"
            ]
        );
        assert!(outside.exists());
    }

    #[test]
    fn copies_of_another_user_are_reported_not_removed() {
        let (_parent, dir) = private_dir();
        copy(&dir, 1, 1);
        copy(&dir, 2, 2);

        let fresh = dir.join(upgrade_backup_name(3, 3));
        let problems = rotate(&dir, own().wrapping_add(1), 1, &fresh);

        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(names(&dir).len(), 2);
    }

    #[test]
    fn a_copy_that_cannot_be_removed_is_reported() {
        let (_parent, dir) = private_dir();
        copy(&dir, 1, 1);
        let fresh = copy(&dir, 2, 2);
        fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();

        let problems = rotate(&dir, own(), 1, &fresh);
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

        assert!(
            matches!(
                problems.as_slice(),
                [DbError::Io {
                    action: "removing",
                    ..
                }]
            ),
            "{problems:?}"
        );
        assert_eq!(names(&dir).len(), 2);
    }

    #[test]
    fn a_directory_that_cannot_be_listed_is_reported() {
        let (_parent, dir) = private_dir();

        let missing = dir.join("missing");
        let problems = rotate(&missing, own(), 1, &missing.join("rakitra-v1-1.db"));

        assert!(
            matches!(
                problems.as_slice(),
                [DbError::Io {
                    action: "listing",
                    ..
                }]
            ),
            "{problems:?}"
        );
    }
}
