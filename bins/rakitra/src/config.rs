//! The CLI's config file: the remotes, their session tokens, and the
//! default remote ([ADR 0016]).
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
//!   refused, as is a remote name or address that is not valid.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#sesi-dan-file-config

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rakitra_client::SessionToken;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

pub use crate::remote::LOCAL;
use crate::remote::{Address, RemoteName};

/// The largest config file read, in bytes.
pub const MAX_CONFIG: usize = 64 * 1024;

/// The CLI's config.
#[derive(Debug, Default)]
pub struct Config {
    /// The remote used without `--remote`; `None` for `local`.
    current: Option<RemoteName>,
    /// Every remote but `local`, and `local` when signed in to it.
    remotes: BTreeMap<RemoteName, Remote>,
}

/// One remote: where it is, and the token of its session.
#[derive(Debug, Clone)]
pub struct Remote {
    /// Where the remote is.
    pub address: Address,
    /// The token of the session, when signed in.
    pub token: Option<SessionToken>,
}

impl Config {
    /// Parses a config file's bytes.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] when they are not a config: not JSON, a field this
    /// build does not know, a remote name or address that is not valid,
    /// `local` with an address, another remote without an `ssh://` or `https://` one, a
    /// token that is not a session token, or a default remote that is not
    /// in the list.
    pub fn parse(bytes: &[u8]) -> Result<Self, ConfigError> {
        let file: FileFormat = serde_json::from_slice(bytes)
            .map_err(|error| ConfigError::new(format!("it is not a config: {error}")))?;
        let mut remotes = BTreeMap::new();
        for (name, remote) in file.remotes {
            let name: RemoteName = name.parse().map_err(|error| {
                ConfigError::new(format!(
                    "it lists a remote with a name that is not valid: {error}"
                ))
            })?;
            let address = match (name.is_local(), remote.address) {
                (true, None) => Address::Local,
                (true, Some(_)) => {
                    return Err(ConfigError::new(format!(
                        "`{LOCAL}` has an address; it is always this machine's socket"
                    )));
                }
                (false, Some(text)) => match text.parse() {
                    Ok(address @ (Address::Ssh(_) | Address::Https(_))) => address,
                    Ok(Address::Local) => {
                        return Err(ConfigError::new(format!(
                            "`{name}` has the address of `{LOCAL}`; only `{LOCAL}` has it"
                        )));
                    }
                    Err(error) => {
                        return Err(ConfigError::new(format!(
                            "the address of `{name}`: {error}"
                        )));
                    }
                },
                (false, None) => {
                    return Err(ConfigError::new(format!("`{name}` has no address")));
                }
            };
            let token = remote
                .token
                .map(|token| {
                    SessionToken::new(SecretString::from(token)).map_err(|_| {
                        ConfigError::new(format!("the token of `{name}` is not a session token"))
                    })
                })
                .transpose()?;
            remotes.insert(name, Remote { address, token });
        }
        let mut config = Self {
            current: None,
            remotes,
        };
        if let Some(current) = file.current {
            let current: RemoteName = current.parse().map_err(|error| {
                ConfigError::new(format!(
                    "the default remote has a name that is not valid: {error}"
                ))
            })?;
            if config.remote(current.as_str()).is_none() {
                return Err(ConfigError::new(format!(
                    "the default remote `{current}` is not in the list of remotes"
                )));
            }
            config.set_current(current);
        }
        config
            .remotes
            .retain(|name, remote| !name.is_local() || remote.token.is_some());
        Ok(config)
    }

    /// The config as the bytes of its file.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let file = FileFormat {
            current: self.current.as_ref().map(ToString::to_string),
            remotes: self
                .remotes
                .iter()
                .map(|(name, remote)| {
                    (
                        name.to_string(),
                        RemoteFormat {
                            address: match &remote.address {
                                Address::Local => None,
                                address @ (Address::Ssh(_) | Address::Https(_)) => {
                                    Some(address.to_string())
                                }
                            },
                            token: remote.token.as_ref().map(|token| token.expose().to_owned()),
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

    /// The remote called `name`: `local` always exists.
    #[must_use]
    pub fn remote(&self, name: &str) -> Option<Remote> {
        match self.remotes.get(name) {
            Some(remote) => Some(remote.clone()),
            None if name == LOCAL => Some(Remote {
                address: Address::Local,
                token: None,
            }),
            None => None,
        }
    }

    /// Every remote, `local` first, then by name.
    #[must_use]
    pub fn remotes(&self) -> Vec<(RemoteName, Remote)> {
        let mut all = Vec::with_capacity(self.remotes.len().saturating_add(1));
        all.extend(
            self.remote(LOCAL)
                .map(|remote| (RemoteName::local(), remote)),
        );
        all.extend(
            self.remotes
                .iter()
                .filter(|(name, _)| !name.is_local())
                .map(|(name, remote)| (name.clone(), remote.clone())),
        );
        all
    }

    /// The token of `remote`, when signed in to it.
    #[must_use]
    pub fn token(&self, remote: &str) -> Option<&SessionToken> {
        self.remotes
            .get(remote)
            .and_then(|remote| remote.token.as_ref())
    }

    /// Keeps `remote` at `address`, without a token: a new remote, or one
    /// whose address changed, starts signed out.
    pub fn add(&mut self, name: RemoteName, address: Address) {
        self.remotes.insert(
            name,
            Remote {
                address,
                token: None,
            },
        );
    }

    /// Keeps `token` as the token of `remote`, or forgets it with `None`.
    /// A remote that is not in the list is left out.
    pub fn set_token(&mut self, remote: &str, token: Option<SessionToken>) {
        if remote == LOCAL {
            match token {
                Some(token) => {
                    self.remotes.insert(
                        RemoteName::local(),
                        Remote {
                            address: Address::Local,
                            token: Some(token),
                        },
                    );
                }
                None => {
                    self.remotes.remove(remote);
                }
            }
        } else if let Some(entry) = self.remotes.get_mut(remote) {
            entry.token = token;
        }
    }

    /// Forgets `remote`, and makes `local` the default when it was. `local`
    /// itself only loses its token.
    pub fn remove(&mut self, remote: &str) -> Option<Remote> {
        let removed = self.remotes.remove(remote);
        if self.current.as_ref().map(RemoteName::as_str) == Some(remote) {
            self.current = None;
        }
        removed
    }

    /// The remote used without `--remote`.
    #[must_use]
    pub fn current(&self) -> RemoteName {
        self.current.clone().unwrap_or_else(RemoteName::local)
    }

    /// Makes `remote` the one used without `--remote`.
    pub fn set_current(&mut self, remote: RemoteName) {
        self.current = (!remote.is_local()).then_some(remote);
    }
}

/// The file's shape.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileFormat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current: Option<String>,
    #[serde(default)]
    remotes: BTreeMap<String, RemoteFormat>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteFormat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<String>,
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
    let unreadable = |error: io::Error| ConfigError::new(format!("cannot read {shown}: {error}"));
    let before = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(unreadable(error)),
    };
    vet(&before, current_uid()?, path)?;
    let file = File::open(path).map_err(unreadable)?;
    let opened = file.metadata().map_err(unreadable)?;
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
    .map_err(unreadable)?;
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
    if meta.uid() != uid && uid == 0 {
        // sudo that keeps HOME: the file is the config of whoever ran
        // sudo, not root's.
        return Err(ConfigError::new(format!(
            "{shown} belongs to user {}, not to root; run rakitra as root with root's own \
             home, such as with sudo -i",
            meta.uid()
        )));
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

/// Refuses, for root (`uid` 0), to write in `dir` when the nearest part
/// of it that exists belongs to another user: sudo that keeps `HOME` would
/// leave root's files in that user's home, which they could not change.
/// A symbolic link there is judged by its own owner, who can point it
/// elsewhere.
///
/// # Errors
///
/// [`ConfigError`] when it belongs to another user, or cannot be read.
pub fn owned_by_root(dir: &Path, uid: u32) -> Result<(), ConfigError> {
    if uid != 0 {
        return Ok(());
    }
    let mut part = Some(dir);
    while let Some(here) = part {
        match fs::symlink_metadata(here) {
            Ok(meta) if meta.uid() == 0 => return Ok(()),
            Ok(meta) => {
                return Err(ConfigError::new(format!(
                    "{} belongs to user {}, not to root; run rakitra as root with root's own \
                     home, such as with sudo -i",
                    here.display(),
                    meta.uid()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => part = here.parent(),
            Err(error) => {
                return Err(ConfigError::new(format!(
                    "cannot read {}: {error}",
                    here.display()
                )));
            }
        }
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
    owned_by_root(dir, current_uid()?)?;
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

/// An exclusive hold on the config, kept by a run that changes it from
/// before it reads the config until after it saves it, so that two runs
/// cannot overwrite each other's changes. Let go when dropped, or when
/// the run ends in any way.
#[derive(Debug)]
pub struct ConfigLock {
    /// `None` when there was no directory to lock, and so no config.
    _dir: Option<File>,
}

/// How often a busy lock is tried again while [`lock`] waits for it.
const LOCK_POLL: Duration = Duration::from_millis(10);

/// Takes the lock on the directory of `path`, waiting at most `wait` for
/// another run to let it go. A missing directory is made `0700` when
/// `create`, else there is no config to change and nothing is locked. `None` when that
/// run still holds it: it is not waited for longer, since it may be
/// waiting for a password.
///
/// # Errors
///
/// [`ConfigError`] when the directory cannot be made, opened or locked.
pub fn lock(path: &Path, wait: Duration, create: bool) -> Result<Option<ConfigLock>, ConfigError> {
    let shown = path.display();
    let fail = |error: io::Error| ConfigError::new(format!("cannot lock {shown}: {error}"));
    let Some(dir) = path.parent() else {
        return Err(ConfigError::new(format!(
            "cannot lock {shown}: not a file path"
        )));
    };
    if create {
        owned_by_root(dir, current_uid()?)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(fail)?;
    }
    let dir = match File::open(dir) {
        Ok(dir) => dir,
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(ConfigLock { _dir: None }));
        }
        Err(error) => return Err(fail(error)),
    };
    let taken = retry_until(wait, || match dir.try_lock() {
        Ok(()) => Ok(Some(())),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    })
    .map_err(fail)?;
    Ok(taken.map(|()| ConfigLock { _dir: Some(dir) }))
}

/// Runs `attempt` until it gives a value or an error, every [`LOCK_POLL`],
/// and at least once; `None` when it gave neither within `wait`.
///
/// A lock let go is not always free at once: a child forked by another
/// thread holds a copy of the lock's descriptor until it runs its program.
fn retry_until<T>(
    wait: Duration,
    mut attempt: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let start = Instant::now();
    loop {
        if let Some(value) = attempt()? {
            return Ok(Some(value));
        }
        let left = wait.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(LOCK_POLL));
    }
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
