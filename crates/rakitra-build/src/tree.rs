//! What extracting an archive and copying a release share: the rule for
//! symlinks and making directories.

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

/// The mode of every directory written: readable by the app's user, which
/// runs what is inside.
pub(crate) const DIR_MODE: u32 = 0o755;

/// The mode of a file, from the mode it had: executable for everyone when
/// anyone could run it, otherwise readable for everyone. Nothing else of the
/// old mode is kept: no setuid, setgid, sticky or group/other write bits.
pub(crate) fn file_mode(mode: u32) -> u32 {
    if mode & 0o111 == 0 { 0o644 } else { 0o755 }
}

/// Makes the new directory `path` with [`DIR_MODE`], whatever the umask;
/// an existing one is an error.
pub(crate) fn new_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(DIR_MODE).create(path)?;
    fs::set_permissions(path, Permissions::from_mode(DIR_MODE))
}

/// Makes the directory `path` with [`DIR_MODE`], whatever the umask. An
/// existing directory is fine; a symlink or anything else there is not.
pub(crate) fn make_dir(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(DIR_MODE).create(path) {
        Ok(()) => fs::set_permissions(path, Permissions::from_mode(DIR_MODE)),
        // Already there: fine when it is a directory, not a symlink to one.
        Err(error) => match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_dir() => Ok(()),
            _ => Err(error),
        },
    }
}

/// Whether a symlink `depth` directories below the root, pointing at
/// `target`, stays inside the root however the target is resolved.
///
/// The target must be relative: some `../` first, no more of them than
/// `depth`, then ordinary names. A `..` after a name is refused even when
/// it would stay inside on paper, because the name may itself be a symlink
/// and `..` then climbs from where that one points. With the `..` only at
/// the front, they climb through real directories (no entry is ever
/// written through a symlink), and every name after them is a real entry
/// or another symlink held to the same rule.
pub(crate) fn symlink_stays_inside(depth: usize, target: &str) -> bool {
    // An empty target is refused below, as an empty component.
    if target.starts_with('/') || target.len() > 1024 {
        return false;
    }
    if target.chars().any(char::is_control) {
        return false;
    }
    let mut climbing = true;
    let mut ups = 0_usize;
    for part in target.split('/') {
        match part {
            ".." if climbing => ups = ups.saturating_add(1),
            "" | "." | ".." => return false,
            _ => climbing = false,
        }
    }
    ups <= depth && !climbing
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;

    #[test]
    fn symlink_targets_that_stay_inside() {
        for (depth, target, inside) in [
            (1, "../lib/node_modules/npm/bin/npm-cli.js", true),
            (0, "lib/x", true),
            (0, "x", true),
            (2, "../../a", true),
            (1, "../../a", false),
            (0, "../a", false),
            (3, "a/../b", false),
            (3, "a/./b", false),
            (3, "./a", false),
            (3, "a//b", false),
            (3, "a/", false),
            (3, "..", false),
            (3, "../..", false),
            (3, "/etc/passwd", false),
            (3, "", false),
            (3, "a\nb", false),
        ] {
            assert_eq!(
                symlink_stays_inside(depth, target),
                inside,
                "{depth} {target:?}"
            );
        }
        assert!(!symlink_stays_inside(9, &"a".repeat(1025)));
        assert!(symlink_stays_inside(9, &"a".repeat(1024)));
    }

    #[test]
    fn file_modes_keep_only_whether_it_runs() {
        assert_eq!(file_mode(0o4755), 0o755);
        assert_eq!(file_mode(0o777), 0o755);
        assert_eq!(file_mode(0o100), 0o755);
        assert_eq!(file_mode(0o001), 0o755);
        assert_eq!(file_mode(0o666), 0o644);
        assert_eq!(file_mode(0o2600), 0o644);
    }

    #[test]
    fn make_dir_sets_its_mode_and_refuses_what_is_not_a_directory() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("d");
        make_dir(&dir).unwrap();
        let mode = fs::metadata(&dir).map(|m| m.mode() & 0o7777).ok();
        assert_eq!(mode, Some(DIR_MODE));
        make_dir(&dir).expect("again");
        symlink(&dir, root.path().join("link")).unwrap();
        assert!(make_dir(&root.path().join("link")).is_err());
        fs::write(root.path().join("file"), "").unwrap();
        assert!(make_dir(&root.path().join("file")).is_err());
        assert!(make_dir(&root.path().join("missing/d")).is_err());
    }
}
