//! The installed toolchains under `/srv/rakitra/toolchains` (ADR 0012).
//!
//! A toolchain is downloaded into `.download/`, checked against its pinned
//! SHA-256, extracted into a directory beside it and only then renamed to
//! `<name>@<version>`. A directory with that name is therefore always
//! whole, and a crash leaves only the `.download/` leftovers, which the
//! next install of the same toolchain clears.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::archive::{ArchiveError, Extract, Symlinks, extract_tar_gz};
use crate::fetch::{Curl, FetchError};
use crate::toolchain::{Arch, Artifact, Toolchain};
use crate::tree::{make_dir, new_dir};

/// Where toolchains are installed.
pub const TOOLCHAINS_DIR: &str = "/srv/rakitra/toolchains";

/// The largest toolchain archive downloaded: today's are under 80 MiB.
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;

/// What a toolchain may hold once extracted: Go is about 250 MiB.
const EXTRACT: Extract = Extract {
    max_bytes: 2 * 1024 * 1024 * 1024,
    max_entries: 100_000,
    strip: 0,
    symlinks: Symlinks::Inside,
};

/// Why a toolchain could not be installed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ToolchainError {
    /// Reading or writing the toolchains directory failed.
    #[error("{what} failed")]
    Io {
        /// What was being done.
        what: &'static str,
        /// What went wrong.
        #[source]
        source: io::Error,
    },
    /// Downloading the archive failed.
    #[error("downloading the toolchain failed")]
    Download(#[source] FetchError),
    /// The archive is not the one pinned.
    #[error("the downloaded toolchain does not match its pinned SHA-256")]
    Checksum,
    /// Extracting the archive failed.
    #[error("extracting the toolchain failed")]
    Archive(#[source] ArchiveError),
    /// Something other than a directory has a toolchain's name.
    #[error("{0} in the toolchains directory is not a directory")]
    NotADirectory(String),
}

/// The toolchains directory.
#[derive(Debug)]
pub struct Toolchains {
    root: PathBuf,
    arch: Arch,
    curl: Curl,
    /// One install at a time: two would write the same `.download/` files.
    installing: Mutex<()>,
}

impl Toolchains {
    /// The toolchains in `root`, downloaded for `arch` with `curl`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, arch: Arch, curl: Curl) -> Self {
        Self {
            root: root.into(),
            arch,
            curl,
            installing: Mutex::new(()),
        }
    }

    /// The toolchains directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of `toolchain`, installed first if it is not yet.
    ///
    /// # Errors
    ///
    /// [`ToolchainError`]: the download, the checksum, the extraction or
    /// the file work failed. Nothing is left under the toolchain's name.
    pub async fn ensure(&self, toolchain: Toolchain) -> Result<PathBuf, ToolchainError> {
        self.install(&toolchain.dir_name(), toolchain.artifact(self.arch))
            .await
    }

    async fn install(&self, name: &str, artifact: Artifact) -> Result<PathBuf, ToolchainError> {
        let _installing = self.installing.lock().await;
        let dir = self.root.join(name);
        if installed(&dir, name)? {
            return Ok(dir);
        }
        let downloads = self.root.join(".download");
        let archive = downloads.join(format!("{name}.tar.gz"));
        let partial = downloads.join(format!("{name}.partial"));
        let (root, downloads_dir) = (self.root.clone(), downloads.clone());
        let (archive_path, partial_path) = (archive.clone(), partial.clone());
        blocking(move || {
            make_dir(&root).map_err(io_error("making the toolchains directory"))?;
            make_dir(&downloads_dir).map_err(io_error("making the download directory"))?;
            remove_file(&archive_path)?;
            remove_tree(&partial_path)
        })
        .await?;
        let downloaded = self
            .curl
            .download(artifact.url, MAX_ARCHIVE, &archive)
            .await
            .map_err(ToolchainError::Download);
        let sha256 = artifact.sha256;
        let (target, strip) = (dir.clone(), artifact.strip);
        blocking(move || {
            let outcome = downloaded.and_then(|()| {
                if hash_file(&archive)? != sha256 {
                    return Err(ToolchainError::Checksum);
                }
                new_dir(&partial).map_err(io_error("making the extraction directory"))?;
                let file = File::open(&archive).map_err(io_error("opening the download"))?;
                extract_tar_gz(file, &partial, &Extract { strip, ..EXTRACT })
                    .map_err(ToolchainError::Archive)?;
                fs::rename(&partial, &target).map_err(io_error("installing the toolchain"))
            });
            // The leftovers go whatever happened; failing to remove them
            // only costs disk until the next install clears them.
            let _ = remove_file(&archive);
            let _ = remove_tree(&partial);
            outcome
        })
        .await?;
        Ok(dir)
    }
}

/// Whether `dir` holds an installed toolchain.
fn installed(dir: &Path, name: &str) -> Result<bool, ToolchainError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(true),
        Ok(_) => Err(ToolchainError::NotADirectory(name.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(ToolchainError::Io {
            what: "looking for the toolchain",
            source,
        }),
    }
}

/// The lowercase hex SHA-256 of the file at `path`.
fn hash_file(path: &Path) -> Result<String, ToolchainError> {
    let mut file = File::open(path).map_err(io_error("opening the download"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(io_error("reading the download"))?;
        let Some(bytes) = buf.get(..read).filter(|bytes| !bytes.is_empty()) else {
            break;
        };
        hasher.update(bytes);
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn io_error(what: &'static str) -> impl Fn(io::Error) -> ToolchainError {
    move |source| ToolchainError::Io { what, source }
}

fn remove_file(path: &Path) -> Result<(), ToolchainError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(io_error("removing an old download")(error))
        }
        _ => Ok(()),
    }
}

fn remove_tree(path: &Path) -> Result<(), ToolchainError> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(io_error("removing an old extraction")(error))
        }
        _ => Ok(()),
    }
}

/// Runs file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ToolchainError> + Send + 'static,
) -> Result<T, ToolchainError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|join| {
            Err(ToolchainError::Io {
                what: "file work",
                source: io::Error::other(join.to_string()),
            })
        })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
