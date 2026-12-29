//! The credentials of a private repository, for one clone (ADR 0011,
//! amendment 3.5d).
//!
//! A unit property can be read by every local user with `systemctl show`,
//! so the token never becomes one. The helper writes it into an env file
//! only root reads, which systemd reads as root through `EnvironmentFile=`:
//! the token reaches git's environment, the unit's properties name only
//! the path.
//!
//! The file holds the one `GIT_CONFIG_*` pair that makes git send
//! `Authorization: Basic <base64(username:token)>`. It lives on `/run`, a
//! tmpfs, for as long as the clone runs: it is removed once the unit is
//! over, whatever the outcome, and every file left there by a helper that
//! stopped is removed when the helper starts.

use std::fs::{DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rakitra_core::AppName;
use rakitra_ipc::helper::{GitAuth, HelperFailure};
use tracing::warn;
use zeroize::Zeroizing;

use crate::runner::Runner;
use crate::system::{Failure, System, blocking, remove_if_present};

/// Where the credentials of a clone are written: root's, mode `0700`, as is
/// its parent.
pub(crate) const DIR: &str = "/run/rakitra-helper/git";

/// The index of the `GIT_CONFIG_*` pair the file sets: right after the
/// helper's own configuration.
pub(crate) const CONFIG_INDEX: usize = crate::fetch::GIT_CONFIG.len();

/// The env file that holds the credentials for the clone of `app`.
pub(crate) fn file_path(dir: &Path, app: &AppName) -> PathBuf {
    dir.join(format!("{app}.env"))
}

/// The base64 alphabet of RFC 4648, with padding: none of its characters
/// is read differently by systemd's env file parser, quoted.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The character for the low six bits of `bits`.
fn sextet(bits: u8) -> char {
    // `& 63` keeps the index inside the alphabet.
    char::from(
        ALPHABET
            .get(usize::from(bits & 63))
            .copied()
            .unwrap_or(b'A'),
    )
}

/// Appends `bytes` in base64 to `out`, which must have room for them:
/// growing would leave a copy behind that is never wiped.
pub(crate) fn encode_base64(bytes: &[u8], out: &mut String) {
    for chunk in bytes.chunks(3) {
        let (a, b, c) = match *chunk {
            [a] => (a, 0, 0),
            [a, b] => (a, b, 0),
            [a, b, c, ..] => (a, b, c),
            [] => continue,
        };
        out.push(sextet(a >> 2));
        out.push(sextet(((a & 0b11) << 4) | (b >> 4)));
        if chunk.len() > 1 {
            out.push(sextet(((b & 0b1111) << 2) | (c >> 6)));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(sextet(c));
        } else {
            out.push('=');
        }
    }
}

/// The env file's text: the key and value of the `GIT_CONFIG_*` pair that
/// makes git send the credentials. Every copy of the secret is wiped when
/// dropped.
pub(crate) fn contents(auth: &GitAuth) -> Zeroizing<String> {
    let username = auth.username.as_str().as_bytes();
    let token = auth.token.expose_secret().as_bytes();
    let mut plain = Zeroizing::new(Vec::with_capacity(
        username.len().saturating_add(1).saturating_add(token.len()),
    ));
    plain.extend_from_slice(username);
    plain.push(b':');
    plain.extend_from_slice(token);
    let head = format!(
        "GIT_CONFIG_KEY_{CONFIG_INDEX}=http.extraHeader\nGIT_CONFIG_VALUE_{CONFIG_INDEX}=\"Authorization: Basic "
    );
    let tail = "\"\n";
    let encoded = plain.len().div_ceil(3).saturating_mul(4);
    let mut text = Zeroizing::new(String::with_capacity(
        head.len()
            .saturating_add(encoded)
            .saturating_add(tail.len()),
    ));
    text.push_str(&head);
    encode_base64(&plain, &mut text);
    text.push_str(tail);
    text
}

/// Makes `dir` if it is missing, then checks it is a directory, not a
/// symlink, owned by `uid` and closed to everyone else.
pub(crate) fn ensure_dir(dir: &Path, uid: u32) -> Result<(), Failure> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Failure::io("creating", dir, &error)),
    }
    if is_closed_dir(dir, uid)? {
        return Ok(());
    }
    Err(Failure::new(
        HelperFailure::Io,
        format!(
            "{} is not a directory only the helper may enter",
            dir.display()
        ),
    ))
}

/// Whether `dir` is a directory, not a symlink, owned by `uid`, mode
/// `0700`. One that does not exist is not.
fn is_closed_dir(dir: &Path, uid: u32) -> Result<bool, Failure> {
    let metadata = match std::fs::symlink_metadata(dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Failure::io("looking at", dir, &error)),
    };
    Ok(metadata.file_type().is_dir() && metadata.uid() == uid && metadata.mode() & 0o7777 == 0o700)
}

/// Removes the credentials file once dropped: when the clone is over, and
/// when the fetch is cut short or fails at any step. Removing a file on a
/// tmpfs does not wait on a disk.
#[derive(Debug)]
pub(crate) struct Credentials {
    path: PathBuf,
}

impl Credentials {
    /// The file systemd reads.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Credentials {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            // Root's alone, and removed when the helper starts again.
            Err(error) => warn!(
                path = %self.path.display(),
                %error,
                "removing a repository's credentials failed"
            ),
        }
    }
}

/// Writes the credentials for the clone of `app` into a new root `0600`
/// file, replacing one a previous clone left.
pub(crate) async fn write<R: Runner>(
    system: &System<R>,
    app: &AppName,
    auth: &GitAuth,
) -> Result<Credentials, Failure> {
    let dir = system.paths.git_auth.clone();
    let path = file_path(&dir, app);
    let uid = system.helper_uid;
    let text = contents(auth);
    blocking(move || {
        if let Some(parent) = dir.parent() {
            ensure_dir(parent, uid)?;
        }
        ensure_dir(&dir, uid)?;
        remove_if_present(&path)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(Failure::io_with("creating", &path))?;
        // From here on the guard removes the file, written or not.
        let credentials = Credentials { path };
        file.write_all(text.as_bytes())
            .map_err(Failure::io_with("writing", credentials.path()))?;
        Ok(credentials)
    })
    .await
}

/// Removes every file left in the credentials directory: only a helper
/// that stopped during a clone leaves one. A directory that is missing, or
/// that is not one only the helper may enter, is left alone; the next
/// clone with credentials fails on it.
pub(crate) fn remove_left(dir: &Path, uid: u32) -> Result<(), Failure> {
    let closed = |dir: &Path| is_closed_dir(dir, uid);
    if !dir.parent().map_or(Ok(true), closed)? || !closed(dir)? {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir).map_err(Failure::io_with("listing", dir))?;
    // One entry that cannot go keeps none of the others.
    let mut first = Ok(());
    for entry in entries {
        let removed = entry
            .map_err(Failure::io_with("listing", dir))
            .and_then(|entry| remove_if_present(&entry.path()));
        if first.is_ok() {
            first = removed;
        }
    }
    first
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
