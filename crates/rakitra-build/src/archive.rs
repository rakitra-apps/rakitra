//! Extracting `.tar.gz` archives that may be hostile (ADR 0012).
//!
//! Toolchain archives are checked against a pinned SHA-256 before they get
//! here, but uploaded artifacts (step 3.5) are not, so every entry is
//! checked as if it came from an attacker:
//!
//! - its path is relative, of ordinary names (no `..`), and never written
//!   through a symlink an earlier entry made;
//! - only regular files, directories and, when allowed, symlinks that stay
//!   inside the destination are made; hard links, devices and FIFOs are
//!   refused;
//! - modes keep only whether a file runs: no setuid, setgid or sticky bit;
//! - the bytes written, the entries and the decompressed stream itself are
//!   bounded, so a gzip bomb stops at the limit, and the metadata entries
//!   (long names, pax headers) are read with a small cap of their own.
//!
//! Entries are read raw: the `tar` crate would otherwise read a pax header
//! or a GNU long name of any size into memory before this code saw it.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;
use std::rc::Rc;

use flate2::read::MultiGzDecoder;
use rakitra_core::ReleasePath;
use tar::{EntryType, PaxExtensions};

use crate::tree::{file_mode, make_dir, symlink_stays_inside};

/// The largest long name, long link or pax header read.
const MAX_META: u64 = 64 * 1024;

/// What the decompressed stream may hold beyond the files' own bytes, per
/// entry: a header, its padding, and room for a pax header now and then.
const STREAM_OVERHEAD_PER_ENTRY: u64 = 2 * 1024;

/// The size of a tar block: headers and padded data.
const BLOCK: u64 = 512;

/// What to do with the symlinks in an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Symlinks {
    /// Every symlink is refused.
    Refuse,
    /// Symlinks that stay inside the destination are made
    /// (see the module docs); any other is refused.
    Inside,
}

/// How to extract an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extract {
    /// The most bytes of file content written in all.
    pub max_bytes: u64,
    /// The most entries read, of every kind.
    pub max_entries: u64,
    /// How many leading directories to drop from every path, such as the
    /// `go/` that every entry of a Go archive starts with.
    pub strip: usize,
    /// What to do with symlinks.
    pub symlinks: Symlinks,
}

/// What an extraction wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Extracted {
    /// The entries read.
    pub entries: u64,
    /// The bytes of file content written.
    pub bytes: u64,
}

/// Why an archive was not extracted. What was written so far stays, for
/// the caller to remove with its temporary directory. The messages never
/// repeat a path or a name from the archive.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ArchiveError {
    /// The archive is not a valid `.tar.gz`, or reading it failed.
    #[error("reading the archive failed")]
    Read(#[source] io::Error),
    /// Writing what the archive holds failed, for instance because two
    /// entries have the same path.
    #[error("writing an entry of the archive failed")]
    Write(#[source] io::Error),
    /// The files hold more bytes than allowed, or the decompressed stream
    /// grew past what they could explain.
    #[error("the archive holds more than {limit} bytes")]
    TooLarge {
        /// The limit on the files' bytes.
        limit: u64,
    },
    /// The archive has more entries than allowed.
    #[error("the archive has more than {limit} entries")]
    TooManyEntries {
        /// The limit.
        limit: u64,
    },
    /// An entry's path is absolute, has `..`, is not UTF-8, or is too long.
    #[error("an entry's path is not a plain relative path")]
    BadPath,
    /// An entry would be written through a symlink.
    #[error("an entry's path goes through a symlink")]
    ThroughSymlink,
    /// A symlink, where symlinks are refused.
    #[error("the archive has a symlink, which is not allowed here")]
    SymlinkRefused,
    /// A symlink whose target could point outside the destination.
    #[error("a symlink in the archive points outside it")]
    SymlinkOutside,
    /// An entry of a kind that is never extracted.
    #[error("the archive has a {0}, which is never extracted")]
    Unsupported(&'static str),
    /// A long name, long link or pax header larger than 64 KiB.
    #[error("the archive has a metadata entry larger than 64 KiB")]
    MetaTooLarge,
    /// Data other than zeros follows the end of the tar archive, such as
    /// a second archive: none of it would be extracted.
    #[error("data follows the end of the archive")]
    TrailingData,
    /// The archive ends without its end-of-archive block, so entries
    /// may be missing: a cut between gzip members is otherwise valid.
    #[error("the archive ends without its end marker")]
    Truncated,
}

/// Reads `rest`, what follows the end of a tar archive, to its end: tar
/// pads with zeros, and anything else would be left unextracted. Every
/// gzip member and its checksum are read on the way.
fn only_zeros<R: Read>(mut rest: R) -> Result<(), ArchiveError> {
    let mut sink = Zeros { other: false };
    match io::copy(&mut rest, &mut sink) {
        Ok(_) => Ok(()),
        Err(_) if sink.other => Err(ArchiveError::TrailingData),
        Err(error) => Err(ArchiveError::Read(error)),
    }
}

/// A sink that takes only zero bytes, and says so in `other` when it
/// refuses any other.
struct Zeros {
    other: bool,
}

impl Write for Zeros {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.iter().any(|&byte| byte != 0) {
            self.other = true;
            return Err(io::Error::other("data follows the end of the archive"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Extracts the `.tar.gz` read from `reader` into the existing, empty
/// directory `dest`, following `options`.
///
/// # Errors
///
/// [`ArchiveError`]: the archive is not valid, breaks a rule in the module
/// docs or a limit in `options`, or writing failed.
pub fn extract_tar_gz<R: Read>(
    reader: R,
    dest: &Path,
    options: &Extract,
) -> Result<Extracted, ArchiveError> {
    let stream_limit = options.max_bytes.saturating_add(
        options
            .max_entries
            .saturating_add(1)
            .saturating_mul(STREAM_OVERHEAD_PER_ENTRY),
    );
    // One instance of the code below, whatever the reader.
    let mut reader = reader;
    let reader: &mut dyn Read = &mut reader;
    let exceeded = Rc::new(Cell::new(false));
    let consumed = Rc::new(Cell::new(0));
    let stream = Bounded {
        inner: MultiGzDecoder::new(reader),
        left: stream_limit,
        exceeded: Rc::clone(&exceeded),
        consumed: Rc::clone(&consumed),
    };
    let mut extraction = Extraction {
        dest,
        options,
        done: Extracted::default(),
        symlinks: HashSet::new(),
        long_path: None,
        long_link: None,
    };
    let outcome = extraction.run(stream, &consumed);
    if exceeded.get() {
        return Err(ArchiveError::TooLarge {
            limit: options.max_bytes,
        });
    }
    outcome.map(|()| extraction.done)
}

/// A reader that fails once more than `left` bytes went through it, and
/// says so in `exceeded`. `consumed` counts the bytes that went through.
struct Bounded<R> {
    inner: R,
    left: u64,
    exceeded: Rc<Cell<bool>>,
    consumed: Rc<Cell<u64>>,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        let read_u64 = u64::try_from(read).unwrap_or(u64::MAX);
        let Some(left) = self.left.checked_sub(read_u64) else {
            self.exceeded.set(true);
            return Err(io::Error::other("the decompressed archive is too large"));
        };
        self.left = left;
        self.consumed
            .set(self.consumed.get().saturating_add(read_u64));
        Ok(read)
    }
}

/// One extraction under way.
struct Extraction<'a> {
    dest: &'a Path,
    options: &'a Extract,
    done: Extracted,
    /// The symlinks made so far, by path: nothing is written through them.
    symlinks: HashSet<String>,
    /// The path a GNU long name or pax header gave the next entry.
    long_path: Option<Vec<u8>>,
    /// The link target a GNU long link or pax header gave the next entry.
    long_link: Option<Vec<u8>>,
}

impl Extraction<'_> {
    /// Extracts every entry of `stream`, which counts what it read in
    /// `consumed`.
    fn run<R: Read>(&mut self, stream: R, consumed: &Cell<u64>) -> Result<(), ArchiveError> {
        let mut archive = tar::Archive::new(stream);
        let entries = archive.entries().map_err(ArchiveError::Read)?.raw(true);
        // Where the last entry's data ends: the tar iterator also stops,
        // with no error, when the stream ends right there.
        let mut data_end: u64 = 0;
        for entry in entries {
            let mut entry = entry.map_err(ArchiveError::Read)?;
            let size = entry.header().entry_size().map_err(ArchiveError::Read)?;
            data_end = entry
                .raw_header_position()
                .saturating_add(BLOCK)
                .saturating_add(size.checked_next_multiple_of(BLOCK).unwrap_or(u64::MAX));
            self.done.entries = self.done.entries.saturating_add(1);
            if self.done.entries > self.options.max_entries {
                return Err(ArchiveError::TooManyEntries {
                    limit: self.options.max_entries,
                });
            }
            self.entry(&mut entry)?;
        }
        // The iterator stopped on a zero block only if it read one.
        if consumed.get() < data_end.saturating_add(BLOCK) {
            return Err(ArchiveError::Truncated);
        }
        only_zeros(archive.into_inner())
    }

    fn entry<R: Read>(&mut self, entry: &mut tar::Entry<'_, R>) -> Result<(), ArchiveError> {
        let kind = entry.header().entry_type();
        match kind {
            EntryType::GNULongName => {
                self.long_path = Some(trim_nul(read_meta(entry)?));
                return Ok(());
            }
            EntryType::GNULongLink => {
                self.long_link = Some(trim_nul(read_meta(entry)?));
                return Ok(());
            }
            EntryType::XHeader => return self.pax(&read_meta(entry)?),
            // Global pax headers set defaults, such as a comment; none
            // of them changes where or what an entry is written as.
            EntryType::XGlobalHeader => return read_meta(entry).map(drop),
            _ => {}
        }
        let raw_path = match self.long_path.take() {
            Some(path) => path,
            None => entry.header().path_bytes().into_owned(),
        };
        let link = self.long_link.take();
        let Some(path) = self.entry_path(&raw_path, kind == EntryType::Directory)? else {
            return Ok(());
        };
        self.check_parents(&path)?;
        match kind {
            EntryType::Regular | EntryType::Continuous => self.file(entry, &path),
            EntryType::Directory => {
                make_dir(&self.dest.join(path.as_str())).map_err(ArchiveError::Write)
            }
            EntryType::Symlink => {
                let target = match link {
                    Some(target) => target,
                    None => entry
                        .header()
                        .link_name_bytes()
                        .map_or_else(Vec::new, std::borrow::Cow::into_owned),
                };
                self.symlink(&path, &target)
            }
            EntryType::Link => Err(ArchiveError::Unsupported("hard link")),
            EntryType::Char | EntryType::Block => Err(ArchiveError::Unsupported("device")),
            EntryType::Fifo => Err(ArchiveError::Unsupported("FIFO")),
            EntryType::GNUSparse => Err(ArchiveError::Unsupported("sparse file")),
            _ => Err(ArchiveError::Unsupported("entry of an unknown kind")),
        }
    }

    /// Takes `path` and `linkpath` from a pax header. A pax `size` would
    /// change how much of the stream the next entry holds, which raw
    /// entries do not follow, so it is refused: no file Rakitra extracts
    /// is large enough to need one.
    fn pax(&mut self, data: &[u8]) -> Result<(), ArchiveError> {
        for extension in PaxExtensions::new(data) {
            let extension = extension.map_err(ArchiveError::Read)?;
            match extension.key_bytes() {
                b"path" => self.long_path = Some(extension.value_bytes().to_vec()),
                b"linkpath" => self.long_link = Some(extension.value_bytes().to_vec()),
                b"size" => return Err(ArchiveError::Unsupported("pax size")),
                _ => {}
            }
        }
        Ok(())
    }

    /// The path an entry is written to, with the leading directories
    /// dropped, or `None` for a directory those directories hold.
    fn entry_path(&self, raw: &[u8], is_dir: bool) -> Result<Option<ReleasePath>, ArchiveError> {
        let text = std::str::from_utf8(raw).map_err(|_| ArchiveError::BadPath)?;
        let mut text = text;
        while let Some(rest) = text.strip_prefix("./") {
            text = rest;
        }
        let text = text.strip_suffix('/').unwrap_or(text);
        if text.is_empty() || text == "." {
            return if is_dir {
                Ok(None)
            } else {
                Err(ArchiveError::BadPath)
            };
        }
        let whole: ReleasePath = text.parse().map_err(|_| ArchiveError::BadPath)?;
        let mut parts = whole
            .as_str()
            .splitn(self.options.strip.saturating_add(1), '/');
        let kept = parts.nth(self.options.strip);
        match kept {
            Some(kept) => kept.parse().map(Some).map_err(|_| ArchiveError::BadPath),
            None if is_dir => Ok(None),
            None => Err(ArchiveError::BadPath),
        }
    }

    /// Makes the directories above `path`, none of which may be a symlink
    /// an earlier entry made.
    fn check_parents(&self, path: &ReleasePath) -> Result<(), ArchiveError> {
        let text = path.as_str();
        let mut end = 0;
        for part in text.split('/') {
            if end > 0 {
                let parent = text.get(..end).unwrap_or_default();
                if self.symlinks.contains(parent) {
                    return Err(ArchiveError::ThroughSymlink);
                }
                make_dir(&self.dest.join(parent)).map_err(ArchiveError::Write)?;
                end = end.saturating_add(1);
            }
            end = end.saturating_add(part.len());
        }
        if self.symlinks.contains(text) {
            return Err(ArchiveError::ThroughSymlink);
        }
        Ok(())
    }

    fn file<R: Read>(
        &mut self,
        entry: &mut tar::Entry<'_, R>,
        path: &ReleasePath,
    ) -> Result<(), ArchiveError> {
        let limit = self.options.max_bytes;
        let left = limit.saturating_sub(self.done.bytes);
        let mode = file_mode(entry.header().mode().map_err(ArchiveError::Read)?);
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.dest.join(path.as_str()))
            .map_err(ArchiveError::Write)?;
        file.set_permissions(Permissions::from_mode(mode))
            .map_err(ArchiveError::Write)?;
        let written = io::copy(&mut entry.take(left.saturating_add(1)), &mut file)
            .map_err(ArchiveError::Read)?;
        if written > left {
            return Err(ArchiveError::TooLarge { limit });
        }
        self.done.bytes = self.done.bytes.saturating_add(written);
        Ok(())
    }

    fn symlink(&mut self, path: &ReleasePath, target: &[u8]) -> Result<(), ArchiveError> {
        if self.options.symlinks == Symlinks::Refuse {
            return Err(ArchiveError::SymlinkRefused);
        }
        let depth = path.as_str().matches('/').count();
        let target = std::str::from_utf8(target).map_err(|_| ArchiveError::SymlinkOutside)?;
        if !symlink_stays_inside(depth, target) {
            return Err(ArchiveError::SymlinkOutside);
        }
        symlink(target, self.dest.join(path.as_str())).map_err(ArchiveError::Write)?;
        self.symlinks.insert(path.as_str().to_owned());
        Ok(())
    }
}

/// Reads a metadata entry whole, refusing one over [`MAX_META`].
fn read_meta<R: Read>(entry: &mut tar::Entry<'_, R>) -> Result<Vec<u8>, ArchiveError> {
    if entry.header().entry_size().map_err(ArchiveError::Read)? > MAX_META {
        return Err(ArchiveError::MetaTooLarge);
    }
    let mut data = Vec::new();
    entry
        .take(MAX_META)
        .read_to_end(&mut data)
        .map_err(ArchiveError::Read)?;
    Ok(data)
}

/// A GNU long name without the NULs that end it.
fn trim_nul(mut name: Vec<u8>) -> Vec<u8> {
    while name.last() == Some(&0) {
        name.pop();
    }
    name
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
