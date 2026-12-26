//! Files in the proxy's own directories, read and written with care: the
//! route table and the certificates (ADR 0017, ADR 0018).
//!
//! The directories are the proxy's alone (`0700`), so nobody else can put a
//! link or another file in the way between a check and the use of it.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use tracing::error;
use zeroize::Zeroizing;

use crate::socket::{create_private, failed};

/// The mode of every file: the proxy only.
const FILE_MODE: u32 = 0o600;

/// Any permission for group or others.
const SHARED: u32 = 0o077;

/// Creates the directory `path` (mode `0700`) when it is missing, and checks
/// it; `what` names it in messages.
///
/// # Errors
///
/// When it is not a real directory of `owner`'s that only `owner` may use,
/// or the file system refuses.
pub(crate) fn private_dir(path: &Path, owner: u32, what: &str) -> Result<()> {
    create_private(path)?;
    let meta = fs::symlink_metadata(path).with_context(failed("reading", path))?;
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
        mode & SHARED == 0,
        "{} has mode {mode:o}; the {what} must be private to rakitra-proxy (0700)",
        path.display()
    );
    Ok(())
}

/// Reads the file at `path`, or `None` when there is none. What was read is
/// cleared from memory when it is dropped: it may hold a private key.
///
/// # Errors
///
/// When it is not a regular file of `owner`'s, is larger than `limit` bytes,
/// or cannot be read. The file is left as it is, to be looked at.
pub(crate) fn read(path: &Path, owner: u32, limit: usize) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(failed("reading", path)),
    };
    ensure!(
        meta.file_type().is_file(),
        "{} is not a regular file; links are not followed",
        path.display()
    );
    ensure!(
        meta.uid() == owner,
        "{} belongs to uid {}, not to rakitra-proxy (uid {owner})",
        path.display(),
        meta.uid()
    );
    // The entry checked above is the one opened here. The read stops one
    // byte past the limit, so a file that grew meanwhile is still caught.
    let most = limit.saturating_add(1);
    // Room for all of it from the start: growing would leave copies behind.
    let expected = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    let mut bytes = Zeroizing::new(Vec::with_capacity(expected.saturating_add(1).min(most)));
    File::open(path)
        .and_then(|file| {
            file.take(u64::try_from(most).unwrap_or(u64::MAX))
                .read_to_end(&mut bytes)
        })
        .with_context(failed("reading", path))?;
    ensure!(
        bytes.len() <= limit,
        "{} is larger than {limit} bytes",
        path.display()
    );
    Ok(Some(bytes))
}

/// Puts a file with `bytes` at `name` in `dir`, in place of the one there,
/// so that it survives a crash or a power cut at any point: under the name
/// `temp` first, synced, then renamed, and the directory synced.
///
/// # Errors
///
/// When any step fails. Unless only the last one did, the old file is still
/// in place, whole, and what was written of the new one is removed.
pub(crate) fn replace(dir: &Path, temp: &str, name: &str, bytes: &[u8]) -> Result<()> {
    let temp = dir.join(temp);
    // Left over from a write that was cut short.
    remove(&temp)?;
    write_new(&temp, bytes)
        .and_then(|()| {
            let target = dir.join(name);
            fs::rename(&temp, &target)
                .with_context(|| format!("renaming {} to {}", temp.display(), target.display()))
        })
        .inspect_err(|_| discard(&temp))?;
    sync_dir(dir)
}

/// Removes the unfinished file at `path`, if there is one: it may hold a
/// private key. A failure is only logged, as the next write tries again.
pub(crate) fn discard(path: &Path) {
    if let Err(failure) = remove(path) {
        error!(
            error = format!("{failure:#}"),
            "an unfinished file stays on disk; it may hold a private key"
        );
    }
}

/// Writes `bytes` to a new file at `path`, and syncs it.
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .with_context(failed("creating", path))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .with_context(failed("writing", path))
}

/// Removes the file at `path`, if there is one. Removing a link removes the
/// link itself, never what it points to.
///
/// # Errors
///
/// When the file system refuses, or `path` is a directory.
pub(crate) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(failed("removing", path)),
    }
}

/// Makes a rename or a removal in `dir` durable.
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .with_context(failed("syncing", dir))
}

// Most of what is here is tested through the route table, in `state`.
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::socket::tests::{fixture, message, own};

    #[test]
    fn a_directory_that_cannot_be_opened_cannot_be_synced() {
        let (_parent, dir) = fixture();

        let text = message(sync_dir(dir.as_path()));

        assert!(text.starts_with("syncing "), "{text}");
        fs::create_dir(dir.as_path()).unwrap();
        sync_dir(dir.as_path()).unwrap();
    }

    #[test]
    fn a_file_is_read_into_one_allocation() {
        let (parent, _dir) = fixture();
        let path = parent.path().join("file");
        for len in [0, 1, 31, 32, 33, 8192, 100_000] {
            fs::write(&path, vec![b'a'; len]).unwrap();

            let bytes = read(&path, own(), 100_000).unwrap().unwrap();

            assert_eq!(bytes.len(), len);
            // A buffer that had grown would be larger than asked for.
            assert!(
                bytes.capacity() <= len + 8,
                "{} for {len}",
                bytes.capacity()
            );
        }
    }
}
