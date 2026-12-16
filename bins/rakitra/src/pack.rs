//! The `.tar.gz` that `rakitra deploy --dir` makes of a directory
//! ([ADR 0016]).
//!
//! - The tree is looked at before anything is sent ([`scan`]): only
//!   regular files it can read, directories and symlinks that stay
//!   inside the tree, each with a path rakitrad takes, and at least one
//!   of them. Anything else is refused there, so a mistake costs no
//!   upload. `.git` is skipped wherever it is.
//! - The archive is written while it is sent ([`write`]), compressed, and
//!   never whole in memory. Each entry is looked at again as it is
//!   written: one that is no longer of the kind it was, or a file that got
//!   shorter, stops the upload. A file that grew is cut at the length it
//!   had when opened.
//! - A file is opened by its path and then checked to be the very file
//!   that path named (same device and inode), so a symlink put in its
//!   place in between is not followed out of the tree. The directories
//!   above it are walked by path: one swapped for a symlink while the
//!   archive is made is followed. Closing that, and a FIFO swapped in
//!   that would block the open (in [`scan`], which opens each file to see
//!   it can be read, as in [`write`]), needs `openat` with `O_NOFOLLOW` and
//!   `O_NONBLOCK`, which std does not offer.
//! - Headers carry the path, the kind, the size and whether a file runs:
//!   no owner, group or times, which rakitrad keeps none of. Symlink
//!   targets are sent as they are.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#upload-dari-direktori

use std::ffi::OsString;
use std::fs::{self, File, FileType, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use rakitra_core::ReleasePath;
use tar::{Builder, EntryType, Header, HeaderMode};

use crate::sanitize;

/// The name skipped wherever it is: a Git repository's own data.
const GIT_DIR: &str = ".git";

/// A directory as [`scan`] found it.
#[derive(Debug)]
pub(crate) struct Tree {
    root: PathBuf,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    path: ReleasePath,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Directory,
    Symlink,
}

/// Looks at the directory `root` and everything under it, without
/// following symlinks below it.
///
/// # Errors
///
/// What is wrong, to be shown as is: `root` is not a directory, cannot be
/// read, or holds an entry that rakitrad would refuse.
pub(crate) fn scan(root: &Path) -> Result<Tree, String> {
    let metadata =
        fs::metadata(root).map_err(|error| format!("cannot read the directory: {error}"))?;
    if !metadata.is_dir() {
        return Err("not a directory".to_owned());
    }
    let mut entries = Vec::new();
    walk(root, None, &mut entries)?;
    if entries.is_empty() {
        return Err("the directory is empty".to_owned());
    }
    Ok(Tree {
        root: root.to_owned(),
        entries,
    })
}

/// Adds what the directory `under` of `root` holds to `entries`, by
/// name, each directory before what it holds.
fn walk(root: &Path, under: Option<&ReleasePath>, entries: &mut Vec<Entry>) -> Result<(), String> {
    let dir = under.map_or_else(|| root.to_owned(), |under| root.join(under.as_str()));
    let names = names(&dir).map_err(|error| {
        format!(
            "cannot read {}: {error}",
            sanitize(&dir.display().to_string())
        )
    })?;
    for name in names {
        let local = dir.join(&name);
        let shown = || sanitize(&local.display().to_string());
        let name = name
            .to_str()
            .ok_or_else(|| format!("{}: the name is not UTF-8", shown()))?;
        if name == GIT_DIR {
            continue;
        }
        let text = under.map_or_else(
            || name.to_owned(),
            |under| format!("{}/{name}", under.as_str()),
        );
        let path: ReleasePath = text
            .parse()
            .map_err(|error| format!("{}: {error}", shown()))?;
        let kind = fs::symlink_metadata(&local)
            .map_err(|error| format!("cannot read {}: {error}", shown()))?
            .file_type();
        let kind = if kind.is_file() {
            // Opened now, so a file that cannot be read costs no upload. Only
            // a regular file is opened: a FIFO would block.
            File::open(&local).map_err(|error| format!("cannot read {}: {error}", shown()))?;
            Kind::File
        } else if kind.is_dir() {
            Kind::Directory
        } else if kind.is_symlink() {
            let target = fs::read_link(&local)
                .map_err(|error| format!("cannot read {}: {error}", shown()))?;
            let Some(target) = target.to_str() else {
                return Err(format!("{}: the symlink target is not UTF-8", shown()));
            };
            if !stays_inside(depth(&path), target) {
                return Err(format!(
                    "{} leads out of the directory, which rakitrad does not take",
                    shown()
                ));
            }
            Kind::Symlink
        } else {
            return Err(format!(
                "{} is {}, which rakitrad does not take",
                shown(),
                special(kind)
            ));
        };
        entries.push(Entry {
            path: path.clone(),
            kind,
        });
        if kind == Kind::Directory {
            walk(root, Some(&path), entries)?;
        }
    }
    Ok(())
}

/// How many directories down from the root `path` is.
fn depth(path: &ReleasePath) -> usize {
    path.as_str().matches('/').count()
}

/// Whether a symlink `depth` directories down, to `target`, stays inside
/// the tree: the rule rakitrad unpacks uploads with
/// (`symlink_stays_inside` in rakitra-build), kept the same so the two
/// agree. Leading `..` may climb no higher than the root, and every other
/// component is a plain name.
fn stays_inside(depth: usize, target: &str) -> bool {
    if target.starts_with('/') || target.len() > 1024 || target.chars().any(char::is_control) {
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

/// The names in `dir`, sorted.
fn names(dir: &Path) -> io::Result<Vec<OsString>> {
    let mut names = fs::read_dir(dir)?
        .map(|found| found.map(|found| found.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// What a file of `kind`, which is none of a regular file, a directory or
/// a symlink, is called.
fn special(kind: FileType) -> &'static str {
    if kind.is_fifo() {
        "a FIFO"
    } else if kind.is_socket() {
        "a socket"
    } else {
        "a device"
    }
}

/// Writes `tree` as a `.tar.gz` to `out`.
///
/// # Errors
///
/// Reading an entry failed, an entry changed since [`scan`] (see the
/// module docs), or writing to `out` failed.
pub(crate) fn write(tree: &Tree, out: &mut dyn Write) -> io::Result<()> {
    let mut archive = Builder::new(GzEncoder::new(out, Compression::default()));
    for entry in &tree.entries {
        let local = tree.root.join(entry.path.as_str());
        let shown = || sanitize(entry.path.as_str());
        let changed =
            || io::Error::other(format!("{} changed while the archive was made", shown()));
        let at = |error: io::Error| io::Error::new(error.kind(), format!("{}: {error}", shown()));
        let seen = fs::symlink_metadata(&local).map_err(at)?;
        let mut header = Header::new_gnu();
        match entry.kind {
            Kind::File => {
                let Some((file, opened)) = open(&local, &seen).map_err(at)? else {
                    return Err(changed());
                };
                header.set_metadata_in_mode(&opened, HeaderMode::Deterministic);
                let content = Exact {
                    file,
                    changed: &changed,
                }
                .take(opened.len());
                archive.append_data(&mut header, entry.path.as_str(), content)?;
            }
            Kind::Directory => {
                if !seen.is_dir() {
                    return Err(changed());
                }
                header.set_metadata_in_mode(&seen, HeaderMode::Deterministic);
                header.set_entry_type(EntryType::Directory);
                archive.append_data(&mut header, entry.path.as_str(), io::empty())?;
            }
            Kind::Symlink => {
                if !seen.is_symlink() {
                    return Err(changed());
                }
                let target = fs::read_link(&local).map_err(at)?;
                if !target
                    .to_str()
                    .is_some_and(|target| stays_inside(depth(&entry.path), target))
                {
                    return Err(changed());
                }
                header.set_metadata_in_mode(&seen, HeaderMode::Deterministic);
                header.set_size(0);
                archive.append_link(&mut header, entry.path.as_str(), target)?;
            }
        }
    }
    archive.into_inner()?.finish()?.flush()
}

/// The file at `local`, opened, with what it is now, if it is the regular
/// file `seen` describes; `None` if it is not.
fn open(local: &Path, seen: &Metadata) -> io::Result<Option<(File, Metadata)>> {
    if !seen.is_file() {
        return Ok(None);
    }
    let file = File::open(local)?;
    let opened = file.metadata()?;
    let same = seen.dev() == opened.dev() && seen.ino() == opened.ino();
    Ok(same.then_some((file, opened)))
}

/// A file that may not end: read through [`Read::take`] with the length
/// its header says, so a file that grew is cut there, and one that ends
/// sooner fails instead of leaving the archive broken.
struct Exact<'a, F: Fn() -> io::Error> {
    file: File,
    changed: &'a F,
}

impl<F: Fn() -> io::Error> Read for Exact<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let read = self.file.read(buf)?;
        if read == 0 {
            // Shorter than its header says: the archive would be broken.
            return Err((self.changed)());
        }
        Ok(read)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
