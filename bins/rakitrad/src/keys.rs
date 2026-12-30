//! Loading the master keys that seal env vars (ADR 0008).
//!
//! Under systemd the keys come from `LoadCredentialEncrypted=`: systemd
//! decrypts them into a private, read-only tmpfs (ramfs on older systems)
//! and points `$CREDENTIALS_DIRECTORY` there. `--key-dir` names another directory. Every file in it named
//! `master-<id>.key` is a key; other names are left alone.
//!
//! The directory, and every directory above it, must belong to root or
//! rakitrad and be closed to writes by others (unless sticky, above it), so
//! nobody else can add, swap or remove a key. Each key file must be a
//! regular file (not a link) of rakitrad or root that nobody else can read
//! or change, and hold exactly 32 bytes. One exception, in systemd's
//! credential directory only: a file of root and the root group may show
//! group read. On tmpfs systemd gives rakitrad read access with an ACL
//! entry, and the group bits then show the ACL mask. Anything else stops
//! the start: a key that might be wrong is worse than no start.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use rakitra_crypto::{KeyId, Keyring, MASTER_KEY_LEN, MasterKey};
use rakitra_db::{Database, DbError, Rekeyed};
use tracing::{info, warn};

use crate::socket::{ROOT_UID, SocketDir, check_ancestor};

/// Where systemd puts each system service's credentials, one directory per
/// unit.
const SYSTEMD_CREDENTIALS: &str = "/run/credentials";

/// How a key file is opened: `O_NONBLOCK | O_NOFOLLOW`, so without waiting
/// (even for a FIFO) and never through a link. The values are Linux's on
/// `x86_64` and `aarch64`, the targets Rakitra builds for
/// (docs/09-platform-support.md); `O_NOFOLLOW` differs between the two. std
/// does not name the flags, and libc is not a dependency. A test checks
/// each against its two flags.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) const OPEN_FLAGS: i32 = 0o404_000;

/// See the `x86_64` value.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) const OPEN_FLAGS: i32 = 0o104_000;

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
compile_error!("give OPEN_FLAGS's value for this system");

/// Where the keys are: an absolute path without `.` or `..`, and whether
/// it is systemd's credential directory for this unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyDir {
    path: PathBuf,
    systemd: bool,
}

impl KeyDir {
    /// The directory given with `--key-dir`.
    ///
    /// # Errors
    ///
    /// When the path is relative, contains `.` or `..`, or is `/`.
    pub(crate) fn given(path: &Path) -> Result<Self, &'static str> {
        Self::new(path, false)
    }

    /// The directory systemd gives in `$CREDENTIALS_DIRECTORY`. Only a
    /// directory right under `/run/credentials` is taken for systemd's own;
    /// any other is held to the rules of `--key-dir`.
    ///
    /// # Errors
    ///
    /// As for [`Self::given`].
    pub(crate) fn systemd(path: &Path) -> Result<Self, &'static str> {
        Self::new(path, true)
    }

    /// Paths follow the socket directory's rules.
    fn new(path: &Path, from_systemd: bool) -> Result<Self, &'static str> {
        SocketDir::new(path).map(|dir| {
            let path = dir.as_path().to_owned();
            let systemd = from_systemd && path.parent() == Some(Path::new(SYSTEMD_CREDENTIALS));
            Self { path, systemd }
        })
    }

    /// The checked path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// The start of a key file's name.
const PREFIX: &str = "master-";

/// The end of a key file's name.
const SUFFIX: &str = ".key";

/// The root group's id.
const ROOT_GID: u32 = 0;

/// Every mode bit but the owner's read and write: a key file is 0400 or
/// 0600.
const NOT_OWNER_RW: u32 = 0o7177;

/// Group read. On a file with an ACL the group bits are the ACL mask, and
/// systemd's credentials carry a mask of read: root grants rakitrad read
/// and nobody else anything.
const GROUP_READ: u32 = 0o040;

/// Write permission for group or others.
const SHARED_WRITE: u32 = 0o022;

/// What a directory entry's name says it is.
#[derive(Debug, PartialEq, Eq)]
enum Name {
    /// `master-<id>.key` with a valid id.
    Key(KeyId),
    /// `master-….key` whose id is not a whole number from 1 to 4294967295
    /// written without leading zeros.
    BadKey,
    /// Anything else, which is not a key.
    Other,
}

/// Reads an entry's name.
fn name(file_name: &OsStr) -> Name {
    let Some(id) = file_name
        .to_str()
        .and_then(|text| text.strip_prefix(PREFIX))
        .and_then(|rest| rest.strip_suffix(SUFFIX))
    else {
        return Name::Other;
    };
    let canonical = !id.starts_with('0') && id.bytes().all(|byte| byte.is_ascii_digit());
    match id.parse::<u32>().ok().and_then(KeyId::new) {
        Some(key) if canonical => Name::Key(key),
        _ => Name::BadKey,
    }
}

/// The directory must be one nobody else can change.
fn check_dir(path: &Path, meta: &Metadata, owner: u32) -> anyhow::Result<()> {
    ensure!(
        meta.file_type().is_dir(),
        "{} is not a directory (a link is not followed)",
        path.display()
    );
    ensure!(
        meta.uid() == ROOT_UID || meta.uid() == owner,
        "{} belongs to uid {}; the key directory must belong to root or rakitrad",
        path.display(),
        meta.uid()
    );
    ensure!(
        meta.mode() & SHARED_WRITE == 0,
        "{} is writable by group or others; only its owner may change the key directory",
        path.display()
    );
    Ok(())
}

/// The mode bits of a key file with `mode`, owned by `uid` and `gid`, past
/// its owner's read and write: none are allowed, except group read on a
/// file of root and the root group in systemd's credential directory (see
/// [`GROUP_READ`]). Elsewhere such a file may lack the ACL and open the key
/// to the whole root group, so it is refused.
fn too_open(mode: u32, uid: u32, gid: u32, systemd: bool) -> u32 {
    let allowed = if systemd && uid == ROOT_UID && gid == ROOT_GID {
        GROUP_READ
    } else {
        0
    };
    mode & NOT_OWNER_RW & !allowed
}

/// A key file must be rakitrad's or root's alone and hold one key.
fn check_file(path: &Path, meta: &Metadata, owner: u32, systemd: bool) -> anyhow::Result<()> {
    ensure!(
        meta.file_type().is_file(),
        "{} is not a regular file (a link is not followed)",
        path.display()
    );
    ensure!(
        meta.uid() == ROOT_UID || meta.uid() == owner,
        "{} belongs to uid {}; a key file must belong to root or rakitrad",
        path.display(),
        meta.uid()
    );
    ensure!(
        too_open(meta.mode(), meta.uid(), meta.gid(), systemd) == 0,
        "{} has mode {:o}; a key file must be 0400 or 0600 (systemd's own credentials may be 0440 root:root)",
        path.display(),
        meta.mode() & 0o7777
    );
    ensure!(
        meta.len() == u64::try_from(MASTER_KEY_LEN).unwrap_or(u64::MAX),
        "{} holds {} bytes; a key file holds exactly {MASTER_KEY_LEN}",
        path.display(),
        meta.len()
    );
    Ok(())
}

/// Opens `path` to read without waiting and without following a link: a
/// link swapped in for a key file after its check fails to open, so no
/// device behind it is ever opened, and a FIFO opens at once for the check
/// after opening to refuse.
fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_FLAGS)
        .open(path)
}

/// The file opened must be the one checked: not one swapped in between.
fn same_file(path: &Path, checked: &Metadata, opened: &Metadata) -> anyhow::Result<()> {
    ensure!(
        (opened.dev(), opened.ino()) == (checked.dev(), checked.ino()),
        "{} was replaced while it was read",
        path.display()
    );
    Ok(())
}

/// Reads key `id` from `path`, checked before and after it is opened: the
/// file read is the file checked.
fn read_key(path: &Path, id: KeyId, owner: u32, systemd: bool) -> anyhow::Result<MasterKey> {
    let checked =
        fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    check_file(path, &checked, owner, systemd)?;
    let (mut file, opened) = open(path)
        .and_then(|file| file.metadata().map(|meta| (file, meta)))
        .with_context(|| format!("opening {}", path.display()))?;
    same_file(path, &checked, &opened)?;
    check_file(path, &opened, owner, systemd)?;
    MasterKey::from_reader(id, &mut file)
        .with_context(|| format!("reading key {id} from {}", path.display()))
}

/// Loads every key in `dir`, as uid `owner`.
///
/// # Errors
///
/// When the directory, a directory above it or a key file breaks a rule
/// above, a name looks like a key's but has no valid id, two files hold the
/// same key id, a file cannot be read, or there is no key at all.
pub(crate) fn load(key_dir: &KeyDir, owner: u32) -> anyhow::Result<Keyring> {
    let dir = key_dir.path();
    for ancestor in dir.ancestors().skip(1) {
        let meta = fs::symlink_metadata(ancestor)
            .with_context(|| format!("reading {}", ancestor.display()))?;
        check_ancestor(ancestor, &meta, owner, "key directory")?;
    }
    let meta = fs::symlink_metadata(dir).with_context(|| format!("reading {}", dir.display()))?;
    check_dir(dir, &meta, owner)?;
    let mut keys = Vec::new();
    let entries = fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let path = entry.path();
        match name(&entry.file_name()) {
            Name::Other => {}
            Name::BadKey => bail!(
                "{} is not a valid key file name: use master-<id>.key, id from 1 to 4294967295 without leading zeros",
                path.display()
            ),
            Name::Key(id) => keys.push(read_key(&path, id, owner, key_dir.systemd)?),
        }
    }
    ensure!(
        !keys.is_empty(),
        "no encryption key in {}; give rakitrad a master-<id>.key (docs/04-security.md#secrets)",
        dir.display()
    );
    Keyring::new(keys).with_context(|| format!("loading the keys in {}", dir.display()))
}

/// Refuses to go on when a key `keyring` does not hold seals an env var, or
/// is newer than the active key (a rolled-back key directory), or when the
/// active key, held under its id, opens none of up to three env vars sealed
/// with it, or (with no env var on it to prove it right) none of up to
/// three TOTP secrets, Git tokens, webhook secrets or private keys of
/// certificates (a wrong key file restored, say): such values could never be opened, and new ones would
/// be sealed with that key. Better found at start than at deploy time. The
/// rest only warns, counting the users left without a recovery code: a
/// missing older key that seals none of the env vars, an older key that
/// opens none of its samples, and other secrets that do not open on an
/// active key env vars prove right. After a rotation a key may seal only
/// values changed outside Rakitra, those can be set again only while
/// rakitrad runs, a user whose TOTP secret does not open signs in with a
/// recovery code, or has root reset it (step 2.4), an app whose token
/// does not open deploys from Git again once it is set again, a webhook
/// whose secret does not open takes deliveries again once it is created
/// again, and a domain whose certificate's private key does not open needs
/// a new certificate.
///
/// Returns whether any of these is sealed with a key other than the active
/// one, so rotation has work to do.
///
/// # Errors
///
/// When a key is missing or the active key is wrong, naming them, or when
/// the secrets cannot be read.
pub(crate) async fn check_in_use(
    database: &Database,
    keyring: &Keyring,
    dir: &Path,
) -> anyhow::Result<bool> {
    let kinds = key_counts(database).await?;
    let active = keyring.active();
    let env_on_active = kinds
        .iter()
        .filter(|(what, _)| *what == ENV_VARS)
        .any(|(_, counts)| counts.iter().any(|(id, _)| *id == active));
    let missing = check_missing(database, keyring, dir, &kinds).await?;
    // Missing keys were reported above; these are keys held but wrong.
    let wrong = wrong_keys(database, keyring)
        .await?
        .into_iter()
        .filter(|(_, id)| !missing.contains(id));
    for (what, id) in wrong {
        // A wrong active key would seal new values no one could open
        // again: refuse. Env vars that open on it prove it right, so other
        // secrets that do not only warn; without that proof, they are all
        // there is.
        let proven = what != ENV_VARS && env_on_active;
        ensure!(
            id != active || proven,
            "master-{id}.key in {} opens none of the {what} sealed with that key id (up to three tried); restore the key file that sealed them, or, if it is right, those values were changed outside Rakitra: add a newer key so this one is no longer active (docs/04-security.md#memuat-master-key)",
            dir.display()
        );
        // How many users of it could not sign in now, for TOTP secrets.
        let stranded = if what == TOTP_SECRETS {
            stranded(database, id).await?
        } else {
            0
        };
        warn!(
            key = %id,
            what,
            stranded,
            "this key opens none of the secrets sampled for it: its key file may be wrong, or those values were changed outside Rakitra; keep the key, and set those secrets again"
        );
    }
    for (what, counts) in &kinds {
        for (id, count) in counts {
            info!(key = %id, what, count, "secrets sealed with this key");
        }
    }
    Ok(kinds
        .iter()
        .any(|(_, counts)| counts.iter().any(|(id, _)| *id != active)))
}

/// How many secrets of one kind each key seals.
type KindCounts = (&'static str, Vec<(KeyId, u64)>);

/// How many secrets of each kind each key seals.
async fn key_counts(database: &Database) -> anyhow::Result<[KindCounts; 9]> {
    let env = database
        .env_key_counts()
        .await
        .context("counting env vars per key")?;
    let totp = database
        .totp_key_counts()
        .await
        .context("counting TOTP secrets per key")?;
    let git = database
        .git_token_key_counts()
        .await
        .context("counting Git tokens per key")?;
    let hooks = database
        .git_webhook_key_counts()
        .await
        .context("counting webhook secrets per key")?;
    let certificates = database
        .certificate_key_counts()
        .await
        .context("counting certificate keys per key")?;
    let dns = database
        .dns_provider_key_counts()
        .await
        .context("counting DNS provider credentials per key")?;
    let items = database
        .server_item_key_counts()
        .await
        .context("counting secrets and configs per key")?;
    let passwords = database
        .database_key_counts()
        .await
        .context("counting database passwords per key")?;
    let storage = database
        .backup_target_key_counts()
        .await
        .context("counting the backup storage secret per key")?;
    Ok([
        (ENV_VARS, env),
        (TOTP_SECRETS, totp),
        (GIT_TOKENS, git),
        (WEBHOOK_SECRETS, hooks),
        (CERTIFICATE_KEYS, certificates),
        (DNS_PROVIDERS, dns),
        (SERVER_ITEMS, items),
        (DATABASE_PASSWORDS, passwords),
        (BACKUP_STORAGE, storage),
    ])
}

/// The keys that open none of up to three secrets of a kind sealed with
/// them, per kind.
async fn wrong_keys(
    database: &Database,
    keyring: &Keyring,
) -> anyhow::Result<Vec<(&'static str, KeyId)>> {
    let env = database
        .env_keys_that_fail(keyring)
        .await
        .context("opening up to three env vars per key")?;
    let totp = database
        .totp_keys_that_fail(keyring)
        .await
        .context("opening up to three TOTP secrets per key")?;
    let git = database
        .git_token_keys_that_fail(keyring)
        .await
        .context("opening up to three Git tokens per key")?;
    let hooks = database
        .git_webhook_keys_that_fail(keyring)
        .await
        .context("opening up to three webhook secrets per key")?;
    let certificates = database
        .certificate_keys_that_fail(keyring)
        .await
        .context("opening up to three certificate keys per key")?;
    let dns = database
        .dns_provider_keys_that_fail(keyring)
        .await
        .context("opening up to three DNS provider credentials per key")?;
    let items = database
        .server_item_keys_that_fail(keyring)
        .await
        .context("opening up to three secrets or configs per key")?;
    let passwords = database
        .database_keys_that_fail(keyring)
        .await
        .context("opening up to three database passwords per key")?;
    let storage = database
        .backup_target_keys_that_fail(keyring)
        .await
        .context("opening the backup storage secret")?;
    let kinds = [
        (ENV_VARS, env),
        (TOTP_SECRETS, totp),
        (GIT_TOKENS, git),
        (WEBHOOK_SECRETS, hooks),
        (CERTIFICATE_KEYS, certificates),
        (DNS_PROVIDERS, dns),
        (SERVER_ITEMS, items),
        (DATABASE_PASSWORDS, passwords),
        (BACKUP_STORAGE, storage),
    ];
    Ok(kinds
        .into_iter()
        .flat_map(|(what, ids)| ids.into_iter().map(move |id| (what, id)))
        .collect())
}

/// What a missing key seals: how many of each kind.
type Sealed = Vec<(&'static str, u64)>;

/// Refuses to go on when a key `keyring` does not hold seals an env var, a
/// secret or a config, or is newer than the active key, and warns about the rest; returns the
/// missing keys, which are not also checked for being wrong.
async fn check_missing(
    database: &Database,
    keyring: &Keyring,
    dir: &Path,
    kinds: &[KindCounts],
) -> anyhow::Result<BTreeSet<KeyId>> {
    // Each missing key once, with what it seals of each kind. One that
    // seals an env var stops the start: that value is gone for good. So
    // does one newer than the active key: the key directory was rolled
    // back, and an older, perhaps leaked, key would seal anew. One that
    // seals only older TOTP secrets warns: a refused start would lock
    // everyone out, while their users sign in with a recovery code, or
    // root resets their TOTP through the emergency path (step 2.4). Git
    // tokens and webhook secrets are like TOTP secrets: apps deploy again
    // once their token is set again, and webhooks take deliveries again
    // once they are created again. A new certificate is issued for a domain
    // whose private key is gone.
    let active = keyring.active();
    let mut missing: BTreeMap<KeyId, (bool, Sealed)> = BTreeMap::new();
    for (what, counts) in kinds {
        for (id, count) in counts {
            if keyring.ids().all(|held| held != *id) {
                let (fatal, sealed) = missing.entry(*id).or_default();
                *fatal |= *what == ENV_VARS
                    || *what == SERVER_ITEMS
                    || id.cmp(&active) == Ordering::Greater;
                sealed.push((*what, *count));
            }
        }
    }
    let fatal: Vec<String> = missing
        .iter()
        .filter(|(_, (fatal, _))| *fatal)
        .map(|(id, (_, sealed))| {
            let sealed: Vec<String> = sealed
                .iter()
                .map(|(what, count)| format!("{count} {what}"))
                .collect();
            format!("key {id} ({})", sealed.join(", "))
        })
        .collect();
    ensure!(
        fatal.is_empty(),
        "secrets are sealed with {}, not in {}; restore the missing master-<id>.key",
        fatal.join(", "),
        dir.display()
    );
    for (id, (_, sealed)) in missing.iter().filter(|(_, (fatal, _))| !*fatal) {
        for (what, count) in sealed {
            if *what == TOTP_SECRETS {
                let stranded = stranded(database, *id).await?;
                warn!(
                    key = %id,
                    stranded,
                    "TOTP secrets are sealed with a key that is not loaded; their users sign in with a recovery code and set TOTP again, and root resets TOTP for those with none left (stranded)"
                );
            } else if *what == GIT_TOKENS {
                warn!(
                    key = %id,
                    count,
                    "Git tokens are sealed with a key that is not loaded; their apps cannot deploy from Git until their tokens are set again"
                );
            } else if *what == CERTIFICATE_KEYS {
                warn!(
                    key = %id,
                    count,
                    "certificate keys are sealed with a key that is not loaded; rakitra-proxy keeps the certificates it already has, but these domains need new ones"
                );
            } else if *what == DNS_PROVIDERS {
                warn!(
                    key = %id,
                    count,
                    "DNS provider credentials are sealed with a key that is not loaded; wildcard and DNS-01 orders through them fail until the providers are added again"
                );
            } else if *what == DATABASE_PASSWORDS {
                warn!(
                    key = %id,
                    count,
                    "database passwords are sealed with a key that is not loaded; no app can be attached to these databases until they are made again"
                );
            } else if *what == BACKUP_STORAGE {
                warn!(
                    key = %id,
                    count,
                    "the secret of the backup storage is sealed with a key that is not loaded; no backup can be made or read until the storage is set again"
                );
            } else {
                warn!(
                    key = %id,
                    count,
                    "webhook secrets are sealed with a key that is not loaded; their webhooks refuse every delivery until they are created again"
                );
            }
        }
    }
    Ok(missing.into_keys().collect())
}

/// Whether every rotation in `outcomes` went through: no error, nothing
/// left for a later start, and no row passed.
pub(crate) fn rotated_fully(outcomes: &[&Result<Rekeyed, DbError>]) -> bool {
    outcomes.iter().all(|outcome| {
        outcome
            .as_ref()
            .is_ok_and(|rekeyed| rekeyed.complete && rekeyed.unopened == 0)
    })
}

/// How many users with a TOTP secret on `key` have no recovery code left:
/// until root resets their TOTP (step 2.4), they cannot sign in.
async fn stranded(database: &Database, key: KeyId) -> anyhow::Result<u64> {
    database
        .totp_users_without_recovery(key)
        .await
        .context("counting users without recovery codes")
}

/// The env vars of apps, in messages.
pub(crate) const ENV_VARS: &str = "env vars";

/// The TOTP secrets of users, in messages.
pub(crate) const TOTP_SECRETS: &str = "TOTP secrets";

/// The tokens of private Git repositories, in messages.
pub(crate) const GIT_TOKENS: &str = "Git tokens";

/// The secrets of Git webhooks, in messages.
pub(crate) const WEBHOOK_SECRETS: &str = "webhook secrets";

/// The private keys of certificates, in messages.
pub(crate) const CERTIFICATE_KEYS: &str = "certificate keys";

/// The credentials of DNS providers, in messages.
pub(crate) const DNS_PROVIDERS: &str = "DNS provider credentials";

/// Rakitra's own secrets and configs, in messages.
pub(crate) const SERVER_ITEMS: &str = "secrets and configs";

/// The passwords of managed databases, in messages.
pub(crate) const DATABASE_PASSWORDS: &str = "database passwords";

/// The secret of the storage backups go to, in messages.
pub(crate) const BACKUP_STORAGE: &str = "backup storage secrets";

/// Logs how a rotation of `what` ended: nothing when there was nothing to
/// do.
pub(crate) fn report_rekey(outcome: &Result<Rekeyed, DbError>, active: KeyId, what: &str) {
    let rekeyed = match outcome {
        Ok(rekeyed) => rekeyed,
        Err(error) => {
            warn!(
                what,
                error = crate::retention::chain(error),
                "re-sealing secrets with the active key failed; the next start tries again, so keep the old keys"
            );
            return;
        }
    };
    if !rekeyed.complete {
        warn!(
            what,
            resealed = rekeyed.resealed,
            key = %active,
            "re-sealing stopped at its limit; the rest is re-sealed at the next start, so keep the old keys until then"
        );
    } else if rekeyed.resealed > 0 {
        info!(
            what,
            resealed = rekeyed.resealed,
            key = %active,
            "re-sealed secrets with the active key"
        );
    }
    if rekeyed.unopened > 0 {
        warn!(
            what,
            unopened = rekeyed.unopened,
            "secrets that do not open with their key stay on it; keep the old keys, and set those secrets again"
        );
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
    use std::path::PathBuf;

    use rakitra_core::EnvVarName;
    use secrecy::SecretString;

    use super::*;
    use crate::server::tests::{PATIENCE, own_uid};

    /// Key `n` is 32 bytes of `n`.
    pub(crate) fn key_bytes(n: u8) -> [u8; MASTER_KEY_LEN] {
        [n; MASTER_KEY_LEN]
    }

    /// Writes key file `n` (mode 0600) into `dir`.
    pub(crate) fn write_key(dir: &Path, n: u8) -> PathBuf {
        let path = dir.join(format!("master-{n}.key"));
        fs::write(&path, key_bytes(n)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// A private `keys` directory in `parent` holding keys `ids`.
    pub(crate) fn key_dir(parent: &Path, ids: &[u8]) -> PathBuf {
        let dir = parent.join("keys");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        for &n in ids {
            write_key(&dir, n);
        }
        dir
    }

    /// `dir` as given with `--key-dir`.
    pub(crate) fn given(dir: &Path) -> KeyDir {
        KeyDir::given(dir).unwrap()
    }

    /// A keyring of keys `ids`, as [`key_dir`] writes them.
    pub(crate) fn keyring(ids: &[u8]) -> Keyring {
        Keyring::new(ids.iter().map(|&n| {
            let id = KeyId::new(u32::from(n)).unwrap();
            MasterKey::from_bytes(id, &key_bytes(n)).unwrap()
        }))
        .unwrap()
    }

    fn private() -> tempfile::TempDir {
        let parent = tempfile::tempdir().unwrap();
        fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o700)).unwrap();
        parent
    }

    fn id(n: u32) -> KeyId {
        KeyId::new(n).unwrap()
    }

    fn chain(error: &anyhow::Error) -> String {
        format!("{error:#}")
    }

    #[test]
    fn key_file_names_are_master_id_key_with_a_canonical_id() {
        let cases = [
            ("master-1.key", Name::Key(id(1))),
            ("master-42.key", Name::Key(id(42))),
            ("master-4294967295.key", Name::Key(id(u32::MAX))),
            ("master-0.key", Name::BadKey),
            ("master-01.key", Name::BadKey),
            ("master-4294967296.key", Name::BadKey),
            ("master-.key", Name::BadKey),
            ("master-+1.key", Name::BadKey),
            ("master--1.key", Name::BadKey),
            ("master-1a.key", Name::BadKey),
            ("master- 1.key", Name::BadKey),
            ("master-1.key.bak", Name::Other),
            ("Master-1.key", Name::Other),
            ("master-1.cred", Name::Other),
            ("key", Name::Other),
            (".master-1.key", Name::Other),
        ];
        for (text, expected) in cases {
            assert_eq!(name(OsStr::new(text)), expected, "{text}");
        }
        let not_utf8 = std::os::unix::ffi::OsStrExt::from_bytes(b"master-\xff.key");
        assert_eq!(name(not_utf8), Name::Other);
    }

    #[test]
    fn every_key_in_the_directory_is_loaded_and_the_highest_is_active() {
        let parent = private();
        let dir = key_dir(parent.path(), &[1, 3, 2]);
        fs::write(dir.join("README"), "not a key").unwrap();

        let ring = load(&given(&dir), own_uid()).unwrap();

        assert_eq!(ring.ids().collect::<Vec<_>>(), [id(1), id(2), id(3)]);
        assert_eq!(ring.active(), id(3));
    }

    #[test]
    fn a_file_read_only_by_its_owner_is_a_key() {
        let parent = private();
        let dir = key_dir(parent.path(), &[]);
        let path = write_key(&dir, 1);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();

        assert_eq!(load(&given(&dir), own_uid()).unwrap().active(), id(1));
    }

    #[test]
    fn a_directory_without_keys_is_refused() {
        let parent = private();
        let dir = key_dir(parent.path(), &[]);
        fs::write(dir.join("master-1.cred"), key_bytes(1)).unwrap();

        let error = load(&given(&dir), own_uid()).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "no encryption key in {}; give rakitrad a master-<id>.key (docs/04-security.md#secrets)",
                dir.display()
            )
        );
    }

    #[test]
    fn a_name_that_looks_like_a_key_but_is_not_one_is_refused() {
        let parent = private();
        let dir = key_dir(parent.path(), &[1]);
        fs::write(dir.join("master-01.key"), key_bytes(1)).unwrap();

        let error = load(&given(&dir), own_uid()).unwrap_err();

        assert!(
            chain(&error).contains("master-01.key is not a valid key file name"),
            "{error:#}"
        );
    }

    #[test]
    fn an_unsafe_directory_is_refused() {
        let parent = private();
        let dir = key_dir(parent.path(), &[1]);
        let link = parent.path().join("link");
        symlink(&dir, &link).unwrap();

        let linked = load(&given(&link), own_uid()).unwrap_err();
        let missing = load(&given(&parent.path().join("missing")), own_uid()).unwrap_err();
        let meta = fs::symlink_metadata(&dir).unwrap();
        let someone_else = check_dir(&dir, &meta, own_uid().wrapping_add(1)).unwrap_err();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o720)).unwrap();
        let group_writable = load(&given(&dir), own_uid()).unwrap_err();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o702)).unwrap();
        let others_writable = load(&given(&dir), own_uid()).unwrap_err();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let readable = load(&given(&dir), own_uid());

        assert!(chain(&linked).contains("is not a directory"), "{linked:#}");
        assert!(chain(&missing).starts_with("reading "), "{missing:#}");
        assert_eq!(
            chain(&someone_else),
            format!(
                "{} belongs to uid {}; the key directory must belong to root or rakitrad",
                dir.display(),
                own_uid()
            )
        );
        for error in [group_writable, others_writable] {
            assert!(
                chain(&error).contains("is writable by group or others"),
                "{error:#}"
            );
        }
        // Listing it is harmless: every file in it is still checked.
        assert!(readable.is_ok(), "{readable:?}");
    }

    /// Spoils key file `key` in `dir`.
    type Spoil = fn(&Path, &Path);

    #[test]
    fn an_unsafe_key_file_is_refused() {
        let cases: [(&str, Spoil); 7] = [
            ("is not a regular file", |dir, key| {
                fs::remove_file(key).unwrap();
                let real = dir.join("real");
                fs::write(&real, key_bytes(1)).unwrap();
                fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
                symlink(&real, key).unwrap();
            }),
            ("is not a regular file", |_, key| {
                fs::remove_file(key).unwrap();
                fs::create_dir(key).unwrap();
            }),
            ("has mode 640", |_, key| {
                fs::set_permissions(key, fs::Permissions::from_mode(0o640)).unwrap();
            }),
            // Group read is for root:root files only, not for rakitrad's.
            ("has mode 440", |_, key| {
                fs::set_permissions(key, fs::Permissions::from_mode(0o440)).unwrap();
            }),
            ("has mode 604", |_, key| {
                fs::set_permissions(key, fs::Permissions::from_mode(0o604)).unwrap();
            }),
            ("holds 31 bytes", |_, key| fs::write(key, [1; 31]).unwrap()),
            ("holds 33 bytes", |_, key| fs::write(key, [1; 33]).unwrap()),
        ];
        for (problem, spoil) in cases {
            let parent = private();
            let dir = key_dir(parent.path(), &[1]);
            spoil(&dir, &dir.join("master-1.key"));

            let error = load(&given(&dir), own_uid()).unwrap_err();

            assert!(chain(&error).contains(problem), "{problem}: {error:#}");
        }
    }

    #[test]
    fn only_a_root_root_file_from_systemd_may_show_group_read() {
        let user = 1000;
        for (mode, uid, gid, open) in [
            // A file of root and the root group: group read is the ACL
            // mask systemd's credentials carry, and nothing more is allowed.
            (0o100_440, ROOT_UID, ROOT_GID, 0),
            (0o100_400, ROOT_UID, ROOT_GID, 0),
            (0o100_460, ROOT_UID, ROOT_GID, 0o020),
            (0o100_450, ROOT_UID, ROOT_GID, 0o010),
            (0o100_444, ROOT_UID, ROOT_GID, 0o004),
            (0o100_442, ROOT_UID, ROOT_GID, 0o002),
            // Root's file in another group, or the root group's file of
            // another user, shares nothing.
            (0o100_440, ROOT_UID, user, 0o040),
            (0o100_440, user, ROOT_GID, 0o040),
            (0o100_440, user, user, 0o040),
            (0o100_600, user, user, 0),
            (0o100_677, user, user, 0o077),
            // Past group and others: execute, setuid, setgid and sticky.
            (0o100_700, user, user, 0o100),
            (0o104_600, user, user, 0o4000),
            (0o102_400, ROOT_UID, ROOT_GID, 0o2000),
            (0o101_440, ROOT_UID, ROOT_GID, 0o1000),
        ] {
            assert_eq!(too_open(mode, uid, gid, true), open, "{mode:o} {uid}:{gid}");
            // Outside systemd's directory nothing is shared.
            assert_eq!(
                too_open(mode, uid, gid, false),
                mode & 0o7177,
                "{mode:o} {uid}:{gid}"
            );
        }
    }

    #[test]
    fn a_key_dir_is_absolute_without_dot_or_dot_dot() {
        // `.` inside a path is dropped when it is read, like `//`.
        let given = KeyDir::given(Path::new("/srv//./keys/")).unwrap();
        let systemd = KeyDir::systemd(Path::new("/run/credentials/rakitrad.service")).unwrap();

        assert_eq!(
            (given.path(), given.systemd),
            (Path::new("/srv/keys"), false)
        );
        assert_eq!(
            (systemd.path(), systemd.systemd),
            (Path::new("/run/credentials/rakitrad.service"), true)
        );
        // Only a unit's directory in /run/credentials is systemd's own.
        for path in [
            "/srv/keys",
            "/run/credentials",
            "/run/credentials/a/b",
            "/run/credentialsx/a",
        ] {
            assert!(!KeyDir::systemd(Path::new(path)).unwrap().systemd, "{path}");
        }
        assert!(
            !KeyDir::given(Path::new("/run/credentials/rakitrad.service"))
                .unwrap()
                .systemd
        );
        for (path, problem) in [
            ("keys", "must be an absolute path"),
            ("", "must be an absolute path"),
            ("/srv/../keys", "must not contain `.` or `..`"),
            ("/", "must not be `/`"),
        ] {
            assert_eq!(KeyDir::given(Path::new(path)), Err(problem), "{path}");
            assert_eq!(KeyDir::systemd(Path::new(path)), Err(problem), "{path}");
        }
    }

    #[test]
    fn a_directory_or_file_of_root_passes_the_owner_check() {
        let stranger = own_uid().wrapping_add(1);
        let root_dir = fs::symlink_metadata("/").unwrap();
        let passwd = fs::symlink_metadata("/etc/passwd").unwrap();
        assert_eq!((root_dir.uid(), passwd.uid()), (ROOT_UID, ROOT_UID));

        check_dir(Path::new("/"), &root_dir, stranger).unwrap();
        let error = check_file(Path::new("/etc/passwd"), &passwd, stranger, false).unwrap_err();

        // Past the owner check, its mode is what is refused.
        assert!(
            chain(&error).starts_with("/etc/passwd has mode "),
            "{error:#}"
        );
    }

    #[test]
    fn a_key_file_swapped_after_its_check_is_refused() {
        let parent = private();
        let dir = key_dir(parent.path(), &[1, 2]);
        let one = fs::symlink_metadata(dir.join("master-1.key")).unwrap();
        let two = fs::symlink_metadata(dir.join("master-2.key")).unwrap();
        let path = dir.join("master-1.key");

        same_file(&path, &one, &one).unwrap();
        let error = same_file(&path, &one, &two).unwrap_err();

        assert_eq!(
            chain(&error),
            format!("{} was replaced while it was read", path.display())
        );
    }

    #[test]
    fn a_path_to_the_key_dir_that_cannot_be_read_is_refused() {
        let parent = private();
        let closed = parent.path().join("closed");
        let inner = closed.join("inner");
        fs::create_dir_all(&inner).unwrap();
        let dir = key_dir(&inner, &[1]);
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();

        let error = load(&given(&dir), own_uid()).unwrap_err();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();

        // `closed` itself can be read; the directories under it cannot,
        // and the nearest one above the key directory is read first.
        assert!(
            chain(&error).starts_with(&format!("reading {}: ", inner.display())),
            "{error:#}"
        );
    }

    #[test]
    fn the_open_flags_are_o_nonblock_and_o_nofollow() {
        const O_NONBLOCK: i32 = 0o4000;
        #[cfg(target_arch = "x86_64")]
        const O_NOFOLLOW: i32 = 0o400_000;
        #[cfg(target_arch = "aarch64")]
        const O_NOFOLLOW: i32 = 0o100_000;

        assert_eq!(OPEN_FLAGS, O_NONBLOCK | O_NOFOLLOW);
    }

    #[test]
    fn a_link_is_not_opened() {
        let parent = private();
        let dir = key_dir(parent.path(), &[1]);
        let link = dir.join("master-2.key");
        symlink(dir.join("master-1.key"), &link).unwrap();

        let error = open(&link).unwrap_err();

        // ELOOP: the link itself was not followed.
        assert_eq!(error.raw_os_error(), Some(40), "{error}");
        assert!(open(&dir.join("master-1.key")).is_ok());
    }

    #[test]
    fn a_fifo_opens_without_waiting_for_a_writer() {
        let parent = private();
        let fifo = parent.path().join("master-1.key");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let (sent, opened) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let is_fifo = open(&fifo)
                .and_then(|file| file.metadata())
                .is_ok_and(|meta| meta.file_type().is_fifo());
            sent.send(is_fifo)
        });

        assert!(opened.recv_timeout(PATIENCE).unwrap());
    }

    #[test]
    fn a_key_dir_under_a_directory_others_may_change_is_refused() {
        let parent = private();
        let open = parent.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        let dir = key_dir(&open, &[1]);

        let error = load(&given(&dir), own_uid()).unwrap_err();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o1777)).unwrap();
        let sticky = load(&given(&dir), own_uid());

        assert_eq!(
            chain(&error),
            format!(
                "{} is writable by group or others; every directory above the key directory must be changeable by its owner only",
                open.display()
            )
        );
        assert!(sticky.is_ok(), "{sticky:?}");
    }

    #[test]
    fn a_key_file_of_someone_else_or_all_zeros_is_refused() {
        let parent = private();
        let dir = key_dir(parent.path(), &[1]);
        let path = dir.join("master-1.key");

        let error = read_key(&path, id(1), own_uid().wrapping_add(1), false).unwrap_err();
        fs::write(&path, [0; 32]).unwrap();
        let zeros = read_key(&path, id(1), own_uid(), false).unwrap_err();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = read_key(&path, id(1), own_uid(), false).unwrap_err();

        assert!(
            chain(&error).contains("a key file must belong to root or rakitrad"),
            "{error:#}"
        );
        assert!(chain(&zeros).contains("must not be all zeros"), "{zeros:#}");
        assert!(chain(&unreadable).starts_with("opening "), "{unreadable:#}");
    }

    pub(crate) async fn database_with_env_var(parent: &Path, key: u8) -> Database {
        let (database, app) = database_with_app(parent).await;
        add_env_var(&database, &keyring(&[key]), app).await;
        database
    }

    /// Gives app `app` an env var sealed with `ring`'s active key.
    async fn add_env_var(database: &Database, ring: &Keyring, app: rakitra_core::AppId) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let name: EnvVarName = "TOKEN".parse().unwrap();
        let value = SecretString::from("v".to_owned());
        database
            .set_env_var(&actor, ring, app, &name, &value)
            .await
            .unwrap();
    }

    /// A database under `parent` with the app `web`, and its id.
    async fn database_with_app(parent: &Path) -> (Database, rakitra_core::AppId) {
        let database = Database::open(&parent.join("data")).unwrap();
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let server = database
            .add_server(
                &actor,
                &"main".parse().unwrap(),
                rakitra_db::ServerRole::Main,
            )
            .await
            .unwrap();
        let project = database
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = rakitra_db::NewApp {
            environment_id: environment.id,
            server_id: server.id,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = database.create_app(&actor, &new).await.unwrap();
        (database, app.id)
    }

    /// Gives app `app` a private Git source whose token is sealed with
    /// `ring`'s active key.
    async fn add_git_token(database: &Database, ring: &Keyring, app: rakitra_core::AppId) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let url = "https://git.example.com/shop/web.git".parse().unwrap();
        database
            .set_git_source(&actor, app, &url, &"main".parse().unwrap())
            .await
            .unwrap();
        database
            .set_git_token(
                &actor,
                ring,
                app,
                &url,
                &rakitra_core::GitUsername::default(),
                &"ghp_token".parse().unwrap(),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn git_tokens_are_checked_as_totp_secrets_are() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, app) = database_with_app(parent.path()).await;
        add_git_token(&database, &keyring(&[2]), app).await;
        let log = rakitra_testkit::log::capture();

        // An older key 2 that is gone only warns, and rotation has the
        // token to pass; a key 2 newer than the active one stops the start.
        let missing = check_in_use(&database, &keyring(&[3]), &dir).await;
        let older = check_in_use(&database, &keyring(&[2, 3]), &dir).await;
        let current = check_in_use(&database, &keyring(&[1, 2]), &dir).await;
        let newer = check_in_use(&database, &keyring(&[1]), &dir)
            .await
            .unwrap_err();
        // A wrong active key 2, with no env var to prove it right, stops
        // the start; a wrong older key 2 only warns.
        let wrong_active = check_in_use(&database, &Keyring::new([wrong_two()]).unwrap(), &dir)
            .await
            .unwrap_err();
        let wrong_older = check_in_use(
            &database,
            &Keyring::new([
                wrong_two(),
                MasterKey::from_bytes(id(3), &key_bytes(3)).unwrap(),
            ])
            .unwrap(),
            &dir,
        )
        .await;
        database.close().await.unwrap();

        assert!(missing.unwrap());
        assert!(older.unwrap());
        assert!(!current.unwrap());
        assert!(
            newer
                .to_string()
                .starts_with("secrets are sealed with key 2 (1 Git tokens), not in "),
            "{newer}"
        );
        assert!(
            wrong_active.to_string().starts_with("master-2.key in ")
                && wrong_active
                    .to_string()
                    .contains("opens none of the Git tokens"),
            "{wrong_active}"
        );
        assert!(wrong_older.unwrap());
        let text = log.text();
        assert!(
            text.contains("Git tokens are sealed with a key that is not loaded; their apps cannot deploy from Git until their tokens are set again key=2 count=1"),
            "{text}"
        );
        assert!(
            !text.contains("TOTP secrets are sealed with a key that is not loaded"),
            "{text}"
        );
        assert!(
            text.contains("set those secrets again key=2 what=\"Git tokens\" stranded=0"),
            "{text}"
        );
        assert!(
            text.contains("secrets sealed with this key key=2 what=\"Git tokens\" count=1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn env_vars_on_the_active_key_prove_it_right_for_git_tokens() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, app) = database_with_app(parent.path()).await;
        add_env_var(&database, &keyring(&[2]), app).await;
        add_git_token(&database, &Keyring::new([wrong_two()]).unwrap(), app).await;
        add_totp(&database, &keyring(&[1])).await;
        let log = rakitra_testkit::log::capture();

        // Missing key 1 seals a TOTP secret only: its warning, not a Git
        // token one.
        let warned = check_in_use(&database, &keyring(&[2]), &dir).await;
        database.close().await.unwrap();

        assert!(warned.unwrap(), "the TOTP secret on key 1 is rotated");
        let text = log.text();
        assert!(
            text.contains("set those secrets again key=2 what=\"Git tokens\""),
            "{text}"
        );
        assert!(
            text.contains("TOTP secrets are sealed with a key that is not loaded"),
            "{text}"
        );
        assert!(
            !text.contains("Git tokens are sealed with a key that is not loaded"),
            "{text}"
        );
    }

    /// Gives app `app` a Git source with a webhook whose secret is sealed
    /// with `ring`'s active key.
    async fn add_webhook(database: &Database, ring: &Keyring, app: rakitra_core::AppId) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let url = "https://git.example.com/shop/web.git".parse().unwrap();
        database
            .set_git_source(&actor, app, &url, &"main".parse().unwrap())
            .await
            .unwrap();
        let secret = rakitra_auth::WebhookSecret::generate().unwrap();
        database
            .set_git_webhook(&actor, ring, app, &secret)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn webhook_secrets_are_checked_as_git_tokens_are() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, app) = database_with_app(parent.path()).await;
        add_webhook(&database, &keyring(&[2]), app).await;
        let log = rakitra_testkit::log::capture();

        let missing = check_in_use(&database, &keyring(&[3]), &dir).await;
        let older = check_in_use(&database, &keyring(&[2, 3]), &dir).await;
        let current = check_in_use(&database, &keyring(&[1, 2]), &dir).await;
        let newer = check_in_use(&database, &keyring(&[1]), &dir)
            .await
            .unwrap_err();
        let wrong_active = check_in_use(&database, &Keyring::new([wrong_two()]).unwrap(), &dir)
            .await
            .unwrap_err();
        let wrong_older = check_in_use(
            &database,
            &Keyring::new([
                wrong_two(),
                MasterKey::from_bytes(id(3), &key_bytes(3)).unwrap(),
            ])
            .unwrap(),
            &dir,
        )
        .await;
        database.close().await.unwrap();

        assert!(missing.unwrap());
        assert!(older.unwrap());
        assert!(!current.unwrap());
        assert!(
            newer
                .to_string()
                .starts_with("secrets are sealed with key 2 (1 webhook secrets), not in "),
            "{newer}"
        );
        assert!(
            wrong_active.to_string().starts_with("master-2.key in ")
                && wrong_active
                    .to_string()
                    .contains("opens none of the webhook secrets"),
            "{wrong_active}"
        );
        assert!(wrong_older.unwrap());
        let text = log.text();
        assert!(
            text.contains("webhook secrets are sealed with a key that is not loaded; their webhooks refuse every delivery until they are created again key=2 count=1"),
            "{text}"
        );
        assert!(
            !text.contains("Git tokens are sealed with a key that is not loaded"),
            "{text}"
        );
        assert!(
            text.contains("set those secrets again key=2 what=\"webhook secrets\" stranded=0"),
            "{text}"
        );
        assert!(
            text.contains("secrets sealed with this key key=2 what=\"webhook secrets\" count=1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn env_vars_on_the_active_key_prove_it_right_for_webhook_secrets() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, app) = database_with_app(parent.path()).await;
        add_env_var(&database, &keyring(&[2]), app).await;
        add_webhook(&database, &Keyring::new([wrong_two()]).unwrap(), app).await;

        let warned = check_in_use(&database, &keyring(&[2]), &dir).await;
        database.close().await.unwrap();

        assert!(!warned.unwrap(), "everything is on the active key");
    }

    /// Gives app `app` a domain with a certificate whose private key is
    /// sealed with `ring`'s active key.
    async fn add_certificate(database: &Database, ring: &Keyring, app: rakitra_core::AppId) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let domain = database
            .add_domain(&actor, app, &"example.com".parse().unwrap())
            .await
            .unwrap();
        let new = rakitra_db::NewCertificate {
            id: rakitra_core::CertificateId::generate(),
            chain: "chain".to_owned(),
            key: "key".to_owned().into(),
            not_before_unix_ms: 1,
            not_after_unix_ms: 2,
        };
        database
            .set_certificate(&actor, ring, domain.id, &new)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn dns_provider_credentials_on_a_key_that_is_not_loaded_are_warned_about() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, _app) = database_with_app(parent.path()).await;
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        database
            .add_dns_provider(
                &actor,
                &keyring(&[2]),
                rakitra_db::NewDnsProvider {
                    id: rakitra_core::DnsProviderId::generate(),
                    name: "main".to_owned(),
                    kind: "cloudflare".to_owned(),
                    config: "{}".to_owned(),
                    credentials: zeroize::Zeroizing::new("a-token-long-enough".to_owned()),
                },
            )
            .await
            .unwrap();
        let log = rakitra_testkit::log::capture();

        let warned = check_in_use(&database, &keyring(&[3]), &dir).await;
        database.close().await.unwrap();

        assert!(warned.unwrap());
        let text = log.text();
        assert!(
            text.contains("DNS provider credentials are sealed with a key that is not loaded; wildcard and DNS-01 orders through them fail until the providers are added again key=2 count=1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn database_and_storage_secrets_on_a_key_that_is_not_loaded_are_warned_about() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, app) = database_with_app(parent.path()).await;
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let found = database.app(app).await.unwrap().unwrap();
        database
            .create_database(
                &actor,
                &keyring(&[2]),
                &rakitra_db::NewDatabase {
                    environment_id: found.environment_id,
                    server_id: found.server_id,
                    name: "main".parse().unwrap(),
                    engine: rakitra_core::DatabaseEngine::Postgres,
                    runtime: rakitra_core::DatabaseRuntime::Container,
                    memory: "256M".parse().unwrap(),
                },
            )
            .await
            .unwrap();
        let target = rakitra_db::BackupTarget {
            endpoint: "https://s3.example.com".parse().unwrap(),
            region: "auto".parse().unwrap(),
            bucket: "backups".parse().unwrap(),
            prefix: "".parse().unwrap(),
            access_key: "AKIAEXAMPLE".parse().unwrap(),
        };
        database
            .set_backup_target(&actor, &keyring(&[2]), &target, &SecretString::from("s"))
            .await
            .unwrap();
        let log = rakitra_testkit::log::capture();

        let warned = check_in_use(&database, &keyring(&[3]), &dir).await;
        database.close().await.unwrap();

        assert!(warned.unwrap());
        let text = log.text();
        assert!(
            text.contains("database passwords are sealed with a key that is not loaded"),
            "{text}"
        );
        assert!(
            text.contains("the secret of the backup storage is sealed with a key"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn certificate_keys_are_checked_as_webhook_secrets_are() {
        let parent = private();
        let dir = parent.path().join("keys");
        let (database, app) = database_with_app(parent.path()).await;
        add_certificate(&database, &keyring(&[2]), app).await;
        let log = rakitra_testkit::log::capture();

        let missing = check_in_use(&database, &keyring(&[3]), &dir).await;
        let current = check_in_use(&database, &keyring(&[1, 2]), &dir).await;
        let newer = check_in_use(&database, &keyring(&[1]), &dir)
            .await
            .unwrap_err();
        let wrong_ring = Keyring::new([wrong_two()]).unwrap();
        let wrong_active = check_in_use(&database, &wrong_ring, &dir)
            .await
            .unwrap_err();
        // An env var on key 2 proves it right, so the rest only warns.
        add_env_var(&database, &wrong_ring, app).await;
        let proven = check_in_use(&database, &wrong_ring, &dir).await;
        database.close().await.unwrap();

        assert!(missing.unwrap());
        assert!(!current.unwrap());
        assert!(
            newer
                .to_string()
                .starts_with("secrets are sealed with key 2 (1 certificate keys), not in "),
            "{newer}"
        );
        assert!(
            wrong_active
                .to_string()
                .contains("opens none of the certificate keys"),
            "{wrong_active}"
        );
        assert!(!proven.unwrap());
        let text = log.text();
        assert!(
            text.contains("certificate keys are sealed with a key that is not loaded; rakitra-proxy keeps the certificates it already has, but these domains need new ones key=2 count=1"),
            "{text}"
        );
        assert!(
            !text.contains("webhook secrets are sealed with a key that is not loaded"),
            "{text}"
        );
        assert!(
            text.contains("set those secrets again key=2 what=\"certificate keys\" stranded=0"),
            "{text}"
        );
        assert!(
            text.contains("secrets sealed with this key key=2 what=\"certificate keys\" count=1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn keys_in_use_must_be_loaded() {
        let parent = private();
        let database = database_with_env_var(parent.path(), 2).await;
        let dir = parent.path().join("keys");
        let log = rakitra_testkit::log::capture();
        // Key 2 under its id but with other bytes: a wrong file restored.
        let other = || MasterKey::from_bytes(KeyId::new(2).unwrap(), &key_bytes(9)).unwrap();
        let three = || MasterKey::from_bytes(KeyId::new(3).unwrap(), &key_bytes(3)).unwrap();

        let missing = check_in_use(&database, &keyring(&[1]), &dir)
            .await
            .unwrap_err();
        let current = check_in_use(&database, &keyring(&[1, 2]), &dir).await;
        let older = check_in_use(&database, &keyring(&[2, 3]), &dir).await;
        let wrong_active = check_in_use(&database, &Keyring::new([other()]).unwrap(), &dir)
            .await
            .unwrap_err();
        let wrong_older =
            check_in_use(&database, &Keyring::new([other(), three()]).unwrap(), &dir).await;
        database.close().await.unwrap();

        assert_eq!(
            missing.to_string(),
            format!(
                "secrets are sealed with key 2 (1 env vars), not in {}; restore the missing master-<id>.key",
                dir.display()
            )
        );
        // Rotation has work to do only when a key other than the active
        // one is in use.
        assert!(!current.unwrap());
        assert!(older.unwrap());
        assert_eq!(
            wrong_active.to_string(),
            format!(
                "master-2.key in {} opens none of the env vars sealed with that key id (up to three tried); restore the key file that sealed them, or, if it is right, those values were changed outside Rakitra: add a newer key so this one is no longer active (docs/04-security.md#memuat-master-key)",
                dir.display()
            )
        );
        assert!(wrong_older.unwrap());
        let text = log.text();
        assert!(
            text.contains("secrets sealed with this key key=2 what=\"env vars\" count=1"),
            "{text}"
        );
        assert_eq!(
            text.matches("this key opens none of the secrets sampled for it")
                .count(),
            1,
            "{text}"
        );
        assert!(
            text.contains("set those secrets again key=2 what=\"env vars\""),
            "{text}"
        );
    }

    /// Gives `database` the user `ops`, with a TOTP secret sealed with
    /// `ring`'s active key and ten recovery codes. Once per database.
    async fn add_totp(database: &Database, ring: &Keyring) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let user = database
            .create_user(
                &actor,
                &"ops".parse().unwrap(),
                rakitra_db::Role::Owner,
                &rakitra_auth::PasswordHash::dummy(),
            )
            .await
            .unwrap();
        let secret = rakitra_auth::TotpSecret::from_bytes(&[7; 20]).unwrap();
        database
            .set_totp(&actor, ring, user.id, &secret, None, None)
            .await
            .unwrap();
        let codes = rakitra_auth::generate_recovery_codes().unwrap();
        let hashes = std::array::from_fn(|at| codes[at].1.clone());
        database
            .set_recovery_codes(&actor, user.id, &hashes, None)
            .await
            .unwrap();
    }

    /// Key 2 under its id but with other bytes: a wrong file restored.
    fn wrong_two() -> MasterKey {
        MasterKey::from_bytes(KeyId::new(2).unwrap(), &key_bytes(9)).unwrap()
    }

    #[tokio::test]
    async fn an_older_key_that_seals_only_totp_secrets_may_be_missing() {
        let parent = private();
        let database = Database::open(&parent.path().join("data")).unwrap();
        add_totp(&database, &keyring(&[2])).await;
        let dir = parent.path().join("keys");
        let log = rakitra_testkit::log::capture();

        // Key 3 is active and key 2 is gone; the user has recovery codes.
        let missing = check_in_use(&database, &keyring(&[3]), &dir).await;
        let older = check_in_use(&database, &keyring(&[2, 3]), &dir).await;
        let current = check_in_use(&database, &keyring(&[1, 2]), &dir).await;
        // Key 2 newer than active key 1 is a rolled-back key directory.
        let newer = check_in_use(&database, &keyring(&[1]), &dir)
            .await
            .unwrap_err();
        database.close().await.unwrap();

        assert!(missing.unwrap(), "rotation has the unopened secret to pass");
        let text = log.text();
        assert!(
            text.contains(
                "TOTP secrets are sealed with a key that is not loaded; their users sign in with a recovery code and set TOTP again, and root resets TOTP for those with none left (stranded) key=2 stranded=0"
            ),
            "{text}"
        );
        assert_eq!(
            text.matches("this key opens none of the secrets sampled for it")
                .count(),
            0,
            "a missing key is not also called wrong: {text}"
        );
        assert!(older.unwrap(), "a TOTP secret on an older key is rotated");
        assert!(!current.unwrap());
        assert!(
            newer
                .to_string()
                .starts_with("secrets are sealed with key 2 (1 TOTP secrets), not in "),
            "{newer}"
        );
    }

    #[tokio::test]
    async fn an_older_key_that_seals_secrets_and_configs_may_not_be_missing() {
        let parent = private();
        let database = Database::open(&parent.path().join("data")).unwrap();
        let kinds = [(SERVER_ITEMS, vec![(KeyId::new(1).unwrap(), 2)])];

        let refused = check_missing(&database, &keyring(&[2]), parent.path(), &kinds)
            .await
            .unwrap_err();
        database.close().await.unwrap();

        let text = refused.to_string();
        assert!(
            text.starts_with("secrets are sealed with key 1 (2 secrets and configs), not in "),
            "{text}"
        );
    }

    /// Spends every recovery code of user `ops`.
    async fn spend_recovery_codes(database: &Database) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let ops = database
            .user_by_name(&"ops".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        for code in database.recovery_codes(ops.id).await.unwrap() {
            assert!(
                database
                    .use_recovery_code(&actor, ops.id, code.slot, &code.hash)
                    .await
                    .unwrap()
            );
        }
    }

    #[tokio::test]
    async fn users_left_without_a_way_in_are_counted_in_the_warnings() {
        let parent = private();
        let database = Database::open(&parent.path().join("data")).unwrap();
        add_totp(&database, &keyring(&[2])).await;
        spend_recovery_codes(&database).await;
        let dir = parent.path().join("keys");
        let wrong = || {
            Keyring::new([
                wrong_two(),
                MasterKey::from_bytes(id(3), &key_bytes(3)).unwrap(),
            ])
            .unwrap()
        };
        let log = rakitra_testkit::log::capture();

        // Key 2 missing, then key 2 held with other bytes: both start.
        let missing = check_in_use(&database, &keyring(&[3]), &dir).await;
        let held_wrong = check_in_use(&database, &wrong(), &dir).await;
        database.close().await.unwrap();

        assert!(missing.unwrap() && held_wrong.unwrap());
        let text = log.text();
        assert!(
            text.contains("set TOTP again, and root resets TOTP for those with none left (stranded) key=2 stranded=1"),
            "{text}"
        );
        assert!(
            text.contains("set those secrets again key=2 what=\"TOTP secrets\" stranded=1"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_missing_key_with_env_vars_too_is_named_once() {
        let parent = private();
        let database = database_with_env_var(parent.path(), 2).await;
        add_totp(&database, &keyring(&[2])).await;
        let dir = parent.path().join("keys");

        let together = check_in_use(&database, &keyring(&[1]), &dir)
            .await
            .unwrap_err();
        database.close().await.unwrap();

        assert!(
            together
                .to_string()
                .starts_with("secrets are sealed with key 2 (1 env vars, 1 TOTP secrets), not in "),
            "{together}"
        );
    }

    #[tokio::test]
    async fn a_wrong_active_key_is_refused_on_totp_alone_unless_env_vars_prove_it() {
        let parent = private();
        let dir = parent.path().join("keys");
        // Only TOTP secrets, all of them failing on active key 2.
        let alone = Database::open(&parent.path().join("data")).unwrap();
        add_totp(&alone, &keyring(&[2])).await;
        let refused = check_in_use(&alone, &Keyring::new([wrong_two()]).unwrap(), &dir)
            .await
            .unwrap_err();
        alone.close().await.unwrap();
        // An env var opens on key 2, so the key is right and the TOTP
        // secret, sealed with other bytes, only warns.
        fs::create_dir(parent.path().join("proven")).unwrap();
        let proven = database_with_env_var(&parent.path().join("proven"), 2).await;
        add_totp(&proven, &Keyring::new([wrong_two()]).unwrap()).await;
        let log = rakitra_testkit::log::capture();
        let warned = check_in_use(&proven, &keyring(&[2]), &dir).await;
        proven.close().await.unwrap();

        assert!(
            refused.to_string().starts_with("master-2.key in ")
                && refused
                    .to_string()
                    .contains("opens none of the TOTP secrets"),
            "{refused}"
        );
        assert!(!warned.unwrap());
        assert!(
            log.text()
                .contains("this key opens none of the secrets sampled for it")
                && log.text().contains("what=\"TOTP secrets\""),
            "{}",
            log.text()
        );
    }

    #[test]
    fn a_rotation_is_done_only_when_every_pass_went_all_the_way() {
        let rekeyed = |unopened, complete| -> Result<Rekeyed, DbError> {
            Ok(Rekeyed {
                resealed: 1,
                unopened,
                complete,
            })
        };
        let failed: Result<Rekeyed, DbError> = Err(DbError::Corrupt { what: "x" });

        assert!(rotated_fully(&[&rekeyed(0, true), &rekeyed(0, true)]));
        assert!(rotated_fully(&[]));
        assert!(!rotated_fully(&[&rekeyed(0, true), &rekeyed(0, false)]));
        assert!(!rotated_fully(&[&rekeyed(1, true), &rekeyed(0, true)]));
        assert!(!rotated_fully(&[&rekeyed(0, true), &failed]));
    }

    #[test]
    fn each_rotation_outcome_is_logged_as_it_deserves() {
        let log = rakitra_testkit::log::capture();
        let done = |resealed, unopened, complete| {
            Ok(Rekeyed {
                resealed,
                unopened,
                complete,
            })
        };

        report_rekey(&done(0, 0, true), id(2), ENV_VARS);
        assert_eq!(log.text(), "");
        report_rekey(&done(3, 0, true), id(2), ENV_VARS);
        report_rekey(&done(5, 0, false), id(2), ENV_VARS);
        report_rekey(&done(0, 4, true), id(2), TOTP_SECRETS);
        report_rekey(
            &Err(DbError::from(rakitra_crypto::CryptoError::UnknownKey {
                id: id(1),
            })),
            id(2),
            ENV_VARS,
        );

        let text = log.text();
        assert!(
            text.contains(
                "INFO rakitrad::keys: re-sealed secrets with the active key what=\"env vars\" resealed=3 key=2"
            ),
            "{text}"
        );
        assert!(
            text.contains("WARN rakitrad::keys: re-sealing stopped at its limit; the rest is re-sealed at the next start, so keep the old keys until then what=\"env vars\" resealed=5 key=2"),
            "{text}"
        );
        assert!(
            text.contains("WARN rakitrad::keys: secrets that do not open with their key stay on it; keep the old keys, and set those secrets again what=\"TOTP secrets\" unopened=4"),
            "{text}"
        );
        // Each outcome logs one line: 0 left none, 4 unopened only warns.
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(
            text.contains("WARN rakitrad::keys: re-sealing secrets with the active key failed; the next start tries again, so keep the old keys what=\"env vars\" error=\"sealing or opening a secret failed: encryption key 1 is not loaded\""),
            "{text}"
        );
    }

    /// Walks `check_in_use` over a database that fails its `n`th call, for
    /// every `n` it makes: a failed call is an error, never a pass.
    async fn walk_check(database: &Database, ring: &Keyring, dir: &Path, passes: bool) {
        let mut walked = false;
        for n in 0..200 {
            database.fail_call(n);

            let checked = check_in_use(database, ring, dir).await;

            if database.calls_made() <= n {
                assert_eq!(checked.is_ok(), passes, "{n}: {checked:?}");
                walked = true;
                break;
            }
            assert!(checked.is_err(), "{n}: a failed call let the check pass");
        }
        assert!(walked);
    }

    #[tokio::test]
    async fn a_database_call_that_fails_never_lets_the_check_of_the_keys_pass() {
        rakitra_testkit::log::init();
        let parent = private();
        let (database, app) = database_with_app(parent.path()).await;
        let ring = keyring(&[1]);
        add_env_var(&database, &ring, app).await;
        add_git_token(&database, &ring, app).await;
        add_webhook(&database, &ring, app).await;
        add_certificate(&database, &ring, app).await;
        add_totp(&database, &ring).await;
        let dir = parent.path().join("keys");

        walk_check(&database, &ring, &dir, true).await;

        database.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_database_call_that_fails_never_hides_the_users_a_missing_key_strands() {
        rakitra_testkit::log::init();
        let parent = private();
        let database = Database::open(&parent.path().join("data")).unwrap();
        add_totp(&database, &keyring(&[2])).await;
        let dir = parent.path().join("keys");

        // Key 2 is not held: only TOTP secrets are sealed with it, so the
        // start goes on and counts the users left without a way in.
        walk_check(&database, &keyring(&[3]), &dir, true).await;

        database.close().await.unwrap();
    }
}
