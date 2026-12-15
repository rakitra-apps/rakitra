//! The CLI's config file: the session token of each remote ([ADR 0016]).
//!
//! It lives at `$XDG_CONFIG_HOME/rakitra/config.json`
//! (`~/.config/rakitra/config.json` by default) and holds tokens in the
//! clear, like an SSH key without a passphrase, so:
//!
//! - its directory is made `0700` and the file `0600`, written to a new
//!   file beside it, synced, and renamed over the old one;
//! - a file that is a symlink, not a regular file, not the user's own, or
//!   open to the group or others is refused with how to fix it, never
//!   fixed silently;
//! - it is at most [`MAX_CONFIG`] bytes, and a field it does not know is
//!   refused.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#sesi-dan-file-config

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rakitra_client::SessionToken;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

/// The largest config file read, in bytes.
pub const MAX_CONFIG: usize = 64 * 1024;

/// The remote that always exists: rakitrad's socket on this machine.
pub const LOCAL: &str = "local";

/// The CLI's config.
#[derive(Debug, Default)]
pub struct Config {
    /// The token of each remote signed in to, by remote name.
    tokens: BTreeMap<String, SessionToken>,
}

impl Config {
    /// Parses a config file's bytes.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] when they are not a config: not JSON, a field this
    /// build does not know, a remote it does not know, or a token that is
    /// not a session token.
    pub fn parse(bytes: &[u8]) -> Result<Self, ConfigError> {
        let file: FileFormat = serde_json::from_slice(bytes)
            .map_err(|error| ConfigError::new(format!("it is not a config: {error}")))?;
        let mut tokens = BTreeMap::new();
        for (name, remote) in file.remotes {
            if name != LOCAL {
                return Err(ConfigError::new(format!(
                    "it names a remote other than `{LOCAL}`"
                )));
            }
            if let Some(token) = remote.token {
                let token = SessionToken::new(SecretString::from(token)).map_err(|_| {
                    ConfigError::new(format!("the token of `{LOCAL}` is not a session token"))
                })?;
                tokens.insert(name, token);
            }
        }
        Ok(Self { tokens })
    }

    /// The config as the bytes of its file.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let file = FileFormat {
            remotes: self
                .tokens
                .iter()
                .map(|(name, token)| {
                    (
                        name.clone(),
                        RemoteFormat {
                            token: Some(token.expose().to_owned()),
                        },
                    )
                })
                .collect(),
        };
        // Strings in maps always serialize.
        let mut bytes = serde_json::to_vec_pretty(&file).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }

    /// The token of `remote`, when signed in to it.
    #[must_use]
    pub fn token(&self, remote: &str) -> Option<&SessionToken> {
        self.tokens.get(remote)
    }

    /// Keeps `token` as the token of `remote`, or forgets it with `None`.
    pub fn set_token(&mut self, remote: &str, token: Option<SessionToken>) {
        match token {
            Some(token) => self.tokens.insert(remote.to_owned(), token),
            None => self.tokens.remove(remote),
        };
    }
}

/// The file's shape.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileFormat {
    #[serde(default)]
    remotes: BTreeMap<String, RemoteFormat>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteFormat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

/// Why the config cannot be used, said to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    fn new(message: String) -> Self {
        Self { message }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// Where the config file is: under `xdg_config_home` when it is an absolute
/// path, else under `home`/.config. `None` when neither is set.
#[must_use]
pub fn default_path(xdg_config_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let base = xdg_config_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })?;
    Some(base.join("rakitra").join("config.json"))
}

/// Reads the config at `path`; an empty config when there is no file.
///
/// # Errors
///
/// [`ConfigError`] when the file cannot be read, is not safe to read
/// ([`vet`]), is larger than [`MAX_CONFIG`] bytes, or is not a config.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let shown = path.display();
    let before = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(ConfigError::new(format!("cannot read {shown}: {error}"))),
    };
    vet(&before, current_uid()?, path)?;
    let file = File::open(path)
        .map_err(|error| ConfigError::new(format!("cannot read {shown}: {error}")))?;
    let opened = file
        .metadata()
        .map_err(|error| ConfigError::new(format!("cannot read {shown}: {error}")))?;
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err(ConfigError::new(format!(
            "{shown} was replaced while it was read"
        )));
    }
    let mut bytes = Vec::new();
    file.take(
        u64::try_from(MAX_CONFIG)
            .unwrap_or(u64::MAX)
            .saturating_add(1),
    )
    .read_to_end(&mut bytes)
    .map_err(|error| ConfigError::new(format!("cannot read {shown}: {error}")))?;
    if bytes.len() > MAX_CONFIG {
        return Err(ConfigError::new(format!(
            "{shown} is larger than {MAX_CONFIG} bytes"
        )));
    }
    Config::parse(&bytes).map_err(|error| ConfigError::new(format!("{shown}: {error}")))
}

/// Refuses a file with `meta` at `path` as the config of the user `uid`
/// when it is not safe to read, saying how to fix it.
///
/// # Errors
///
/// [`ConfigError`] for a symlink, anything but a regular file, a file of
/// another user, and a file open to the group or others.
pub fn vet(meta: &Metadata, uid: u32, path: &Path) -> Result<(), ConfigError> {
    let shown = path.display();
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Err(ConfigError::new(format!(
            "{shown} is a symbolic link; put the file itself there"
        )));
    }
    if !kind.is_file() {
        return Err(ConfigError::new(format!("{shown} is not a regular file")));
    }
    if meta.uid() != uid {
        return Err(ConfigError::new(format!(
            "{shown} belongs to user {}, not to you ({uid}); remove it or change its owner",
            meta.uid()
        )));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(ConfigError::new(format!(
            "{shown} is open to the group or others; fix it with: chmod 600 {shown}"
        )));
    }
    Ok(())
}

/// The user this process runs as: the owner of `/proc/self`.
fn current_uid() -> Result<u32, ConfigError> {
    fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .map_err(|error| ConfigError::new(format!("cannot tell which user runs rakitra: {error}")))
}

/// Writes `config` to `path`: a new `0600` file beside it, synced and
/// renamed over the old one. The directory is made `0700` when missing.
///
/// # Errors
///
/// [`ConfigError`] when the directory, the new file or the rename fails;
/// the new file is removed then. Syncing the directory after the rename
/// is best effort.
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    let shown = path.display();
    let fail = |error: io::Error| ConfigError::new(format!("cannot write {shown}: {error}"));
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ConfigError::new(format!(
            "cannot write {shown}: not a file path"
        )));
    };
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(fail)?;
    let mut staged = OsString::from(".");
    staged.push(name);
    staged.push(format!(".{}.tmp", std::process::id()));
    let staged = dir.join(staged);
    let written = write_new(&staged, &config.to_bytes()).and_then(|()| fs::rename(&staged, path));
    if let Err(error) = written {
        // The rename did not happen; a leftover is only clutter.
        let _ = fs::remove_file(&staged);
        return Err(fail(error));
    }
    // The file is in place: syncing the directory only makes the rename
    // survive a crash, so a directory that cannot be synced is no failure.
    let _ = File::open(dir).and_then(|dir| dir.sync_all());
    Ok(())
}

/// Creates `path`, which must not exist, as `0600` with `bytes`, synced.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
