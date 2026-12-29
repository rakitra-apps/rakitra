//! Master keys and the keyring of keys derived from them.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read};
use std::num::NonZeroU32;

use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305};
use hkdf::Hkdf;
use rakitra_core::failpoint;
use secrecy::{ExposeSecret, SecretBox};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use crate::CryptoError;

/// The length of a master key in bytes.
pub const MASTER_KEY_LEN: usize = 32;

/// The HKDF `info` for env var keys, also the start of their associated
/// data: a key derived for one purpose is never used for another.
pub(crate) const ENV_CONTEXT: &[u8] = b"rakitra env-var v1";

/// The HKDF `info` for TOTP secret keys, also the start of their associated
/// data (ADR 0008, amendment 2.1b).
pub(crate) const TOTP_CONTEXT: &[u8] = b"rakitra totp v1";

/// The HKDF `info` for Git repository token keys, also the start of their
/// associated data (ADR 0008, amendment 3.5d).
pub(crate) const GIT_TOKEN_CONTEXT: &[u8] = b"rakitra git-token v1";

/// The HKDF `info` for webhook secret keys, also the start of their
/// associated data (ADR 0014).
pub(crate) const WEBHOOK_CONTEXT: &[u8] = b"rakitra webhook v1";

/// The HKDF `info` for the keys that seal certificates' private keys, also
/// the start of their associated data (ADR 0018).
pub(crate) const CERTIFICATE_KEY_CONTEXT: &[u8] = b"rakitra certificate-key v1";

/// The HKDF `info` for the keys that seal ACME account credentials, also
/// the start of their associated data (ADR 0019).
pub(crate) const ACME_ACCOUNT_CONTEXT: &[u8] = b"rakitra acme-account v1";

/// The HKDF `info` for the key that seals the internal CA's private key,
/// also the start of its associated data (ADR 0026).
pub(crate) const CA_KEY_CONTEXT: &[u8] = b"rakitra ca-key v1";

/// The HKDF `info` for the key that seals the credentials of DNS providers,
/// also the start of their associated data (ADR 0042).
pub(crate) const DNS_PROVIDER_CONTEXT: &[u8] = b"rakitra dns-provider v1";

/// The HKDF `info` for the key that seals Rakitra's own secrets and
/// configs, also the start of their associated data (ADR 0052).
pub(crate) const SERVER_ITEM_CONTEXT: &[u8] = b"rakitra server-item v1";

/// HKDF `info` of the key that seals the passwords of managed databases,
/// also the start of their associated data (ADR 0062).
pub(crate) const DATABASE_CONTEXT: &[u8] = b"rakitra database v1";

/// HKDF `info` of the key the key of each backup file is derived from
/// (ADR 0063).
pub(crate) const BACKUP_CONTEXT: &[u8] = b"rakitra backup v1";

/// HKDF `info` of the key that seals the secret key of the backup storage,
/// also the start of its associated data (ADR 0063).
pub(crate) const BACKUP_TARGET_CONTEXT: &[u8] = b"rakitra backup-target v1";

/// What a derived key seals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Env var values.
    Env,
    /// TOTP secrets.
    Totp,
    /// Git repository tokens.
    GitToken,
    /// Webhook secrets.
    Webhook,
    /// Private keys of certificates.
    CertificateKey,
    /// Credentials of ACME accounts.
    AcmeAccount,
    /// The private key of the internal CA.
    CaKey,
    /// Credentials of DNS providers.
    DnsProvider,
    /// Secrets and configs of servers.
    ServerItem,
    /// Passwords of managed databases.
    Database,
    /// The key backup files get their keys from.
    Backup,
    /// The secret key of the backup storage.
    BackupTarget,
}

impl Purpose {
    /// The HKDF `info`, and the start of the associated data.
    pub(crate) const fn context(self) -> &'static [u8] {
        match self {
            Self::Env => ENV_CONTEXT,
            Self::Totp => TOTP_CONTEXT,
            Self::GitToken => GIT_TOKEN_CONTEXT,
            Self::Webhook => WEBHOOK_CONTEXT,
            Self::CertificateKey => CERTIFICATE_KEY_CONTEXT,
            Self::AcmeAccount => ACME_ACCOUNT_CONTEXT,
            Self::CaKey => CA_KEY_CONTEXT,
            Self::DnsProvider => DNS_PROVIDER_CONTEXT,
            Self::ServerItem => SERVER_ITEM_CONTEXT,
            Self::Database => DATABASE_CONTEXT,
            Self::Backup => BACKUP_CONTEXT,
            Self::BackupTarget => BACKUP_TARGET_CONTEXT,
        }
    }
}

/// The ciphers derived from one master key, one per purpose, each on the
/// heap so that moving them moves pointers, never a copy of a key.
struct Ciphers {
    env: Box<XChaCha20Poly1305>,
    totp: Box<XChaCha20Poly1305>,
    git_token: Box<XChaCha20Poly1305>,
    webhook: Box<XChaCha20Poly1305>,
    certificate_key: Box<XChaCha20Poly1305>,
    acme_account: Box<XChaCha20Poly1305>,
    ca_key: Box<XChaCha20Poly1305>,
    dns_provider: Box<XChaCha20Poly1305>,
    server_item: Box<XChaCha20Poly1305>,
    database: Box<XChaCha20Poly1305>,
    backup_target: Box<XChaCha20Poly1305>,
    /// Not a cipher: the key of each backup file is derived from it.
    backup: Box<Zeroizing<[u8; MASTER_KEY_LEN]>>,
}

impl Ciphers {
    /// Derives every purpose's cipher from `key`.
    fn of(key: &MasterKey) -> Result<Self, CryptoError> {
        let mut backup = Box::new(Zeroizing::new([0_u8; MASTER_KEY_LEN]));
        key.derive_key(Purpose::Backup, &mut backup)?;
        Ok(Self {
            backup,
            backup_target: key.cipher(Purpose::BackupTarget)?,
            env: key.cipher(Purpose::Env)?,
            totp: key.cipher(Purpose::Totp)?,
            git_token: key.cipher(Purpose::GitToken)?,
            webhook: key.cipher(Purpose::Webhook)?,
            certificate_key: key.cipher(Purpose::CertificateKey)?,
            acme_account: key.cipher(Purpose::AcmeAccount)?,
            ca_key: key.cipher(Purpose::CaKey)?,
            dns_provider: key.cipher(Purpose::DnsProvider)?,
            server_item: key.cipher(Purpose::ServerItem)?,
            database: key.cipher(Purpose::Database)?,
        })
    }

    /// The cipher for `purpose`.
    fn get(&self, purpose: Purpose) -> &XChaCha20Poly1305 {
        match purpose {
            Purpose::Env => &self.env,
            Purpose::Totp => &self.totp,
            Purpose::GitToken => &self.git_token,
            Purpose::Webhook => &self.webhook,
            Purpose::CertificateKey => &self.certificate_key,
            Purpose::AcmeAccount => &self.acme_account,
            Purpose::CaKey => &self.ca_key,
            Purpose::DnsProvider => &self.dns_provider,
            Purpose::ServerItem => &self.server_item,
            Purpose::Database => &self.database,
            // `Backup` derives keys and never encrypts.
            Purpose::Backup | Purpose::BackupTarget => &self.backup_target,
        }
    }
}

/// The number of a master key: 1, 2, 3, … in the order they were made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyId(NonZeroU32);

impl KeyId {
    /// The id `n`; there is no key 0.
    #[must_use]
    pub const fn new(n: u32) -> Option<Self> {
        match NonZeroU32::new(n) {
            Some(n) => Some(Self(n)),
            None => None,
        }
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A 32-byte master key and its id. The bytes are wiped when it is
/// dropped, never cloned, and never shown by `Debug`.
pub struct MasterKey {
    id: KeyId,
    bytes: SecretBox<[u8; MASTER_KEY_LEN]>,
}

impl MasterKey {
    /// The key `bytes`, numbered `id`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::KeyLength`] unless `bytes` is exactly 32 bytes long,
    /// and [`CryptoError::WeakKey`] when they are all zeros.
    pub fn from_bytes(id: KeyId, bytes: &[u8]) -> Result<Self, CryptoError> {
        let bytes: &[u8; MASTER_KEY_LEN] = bytes.try_into().map_err(|_| CryptoError::KeyLength)?;
        if bytes.iter().all(|&byte| byte == 0) {
            return Err(CryptoError::WeakKey);
        }
        Ok(Self {
            id,
            bytes: SecretBox::init_with_mut(|key: &mut [u8; MASTER_KEY_LEN]| {
                key.copy_from_slice(bytes);
            }),
        })
    }

    /// The key numbered `id` that `reader` holds: exactly 32 bytes, such as
    /// a key file. The bytes only pass through buffers that are wiped.
    ///
    /// # Errors
    ///
    /// [`CryptoError::KeyLength`] unless `reader` holds exactly 32 bytes,
    /// [`CryptoError::WeakKey`] when they are all zeros, and
    /// [`CryptoError::Read`] when reading fails.
    pub fn from_reader(id: KeyId, reader: &mut impl Read) -> Result<Self, CryptoError> {
        let mut bytes = Zeroizing::new([0_u8; MASTER_KEY_LEN]);
        reader
            .read_exact(bytes.as_mut_slice())
            .map_err(|error| match error.kind() {
                io::ErrorKind::UnexpectedEof => CryptoError::KeyLength,
                _ => CryptoError::Read(error),
            })?;
        // Nothing may follow the key. A read cut short by a signal is tried
        // again, as read_exact does.
        let mut more = [0_u8; 1];
        let extra = loop {
            match reader.read(&mut more) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                other => break other,
            }
        };
        more.zeroize();
        match extra {
            Ok(0) => Self::from_bytes(id, bytes.as_slice()),
            Ok(_) => Err(CryptoError::KeyLength),
            Err(error) => Err(CryptoError::Read(error)),
        }
    }

    /// A new key numbered `id`, from the system's random source.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the random source fails.
    pub fn generate(id: KeyId) -> Result<Self, CryptoError> {
        let mut bytes = Zeroizing::new([0_u8; MASTER_KEY_LEN]);
        fill_random(bytes.as_mut_slice())?;
        Self::from_bytes(id, bytes.as_slice())
    }

    /// The key's id.
    #[must_use]
    pub const fn id(&self) -> KeyId {
        self.id
    }

    /// The key's bytes, for storing it where it belongs (a systemd
    /// credential). Never log or send them.
    #[must_use]
    pub fn expose_secret(&self) -> &[u8; MASTER_KEY_LEN] {
        self.bytes.expose_secret()
    }

    /// Writes `purpose`'s key into `okm`: HKDF-SHA256 of this key, without
    /// salt, with the purpose's context as `info`. The caller owns the
    /// buffer, so the key is never returned by value and left behind in a
    /// moved-from slot.
    pub(crate) fn derive_key(
        &self,
        purpose: Purpose,
        okm: &mut [u8; MASTER_KEY_LEN],
    ) -> Result<(), CryptoError> {
        let derived = Hkdf::<Sha256>::new(None, self.expose_secret())
            .expand(purpose.context(), okm.as_mut_slice());
        failpoint::inject("crypto.derive", derived, || hkdf::InvalidLength)
            .map_err(|_| CryptoError::Derive)
    }

    /// `purpose`'s cipher derived from this key, on the heap so moving it
    /// moves a pointer, never a copy of the key. The cipher wipes its key
    /// when dropped.
    fn cipher(&self, purpose: Purpose) -> Result<Box<XChaCha20Poly1305>, CryptoError> {
        let mut okm = Zeroizing::new([0_u8; MASTER_KEY_LEN]);
        self.derive_key(purpose, &mut okm)?;
        // A view of `okm`, not a copy, so nothing is left unwiped.
        let key: &Key = (&*okm).into();
        Ok(Box::new(XChaCha20Poly1305::new(key)))
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasterKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The keys `rakitrad` holds: per master key, one cipher for each purpose
/// (env vars, TOTP secrets, Git tokens, webhook secrets, private keys of
/// certificates). The newest key (highest id) is the active one: every new
/// value is sealed with it. Not `Clone`, and `Debug` shows only ids.
pub struct Keyring {
    /// The newest key, kept apart so a keyring always has one.
    active: (KeyId, Ciphers),
    /// The older keys, still used to open what they sealed.
    older: BTreeMap<KeyId, Ciphers>,
}

impl Keyring {
    /// A keyring of `keys`, which are dropped (and so wiped) once the
    /// ciphers are derived.
    ///
    /// # Errors
    ///
    /// [`CryptoError::NoKey`] for no keys, [`CryptoError::DuplicateKey`]
    /// for two keys with one id, and [`CryptoError::Derive`].
    pub fn new(keys: impl IntoIterator<Item = MasterKey>) -> Result<Self, CryptoError> {
        let mut older = BTreeMap::new();
        for key in keys {
            let id = key.id();
            if older.contains_key(&id) {
                return Err(CryptoError::DuplicateKey { id });
            }
            older.insert(id, Ciphers::of(&key)?);
        }
        let active = older.pop_last().ok_or(CryptoError::NoKey)?;
        Ok(Self { active, older })
    }

    /// The key new values are sealed with: the highest id.
    #[must_use]
    pub const fn active(&self) -> KeyId {
        self.active.0
    }

    /// Every key held, lowest id first.
    pub fn ids(&self) -> impl Iterator<Item = KeyId> + '_ {
        self.older
            .keys()
            .copied()
            .chain(std::iter::once(self.active.0))
    }

    /// The active key and its cipher for `purpose`.
    pub(crate) fn active_cipher(&self, purpose: Purpose) -> (KeyId, &XChaCha20Poly1305) {
        (self.active.0, self.active.1.get(purpose))
    }

    /// The key of `id` that the keys of backup files are derived from.
    pub(crate) fn backup_key(&self, id: KeyId) -> Result<&[u8; MASTER_KEY_LEN], CryptoError> {
        let ciphers = if id == self.active.0 {
            &self.active.1
        } else {
            self.older.get(&id).ok_or(CryptoError::UnknownKey { id })?
        };
        Ok(&ciphers.backup)
    }

    /// The cipher for `purpose` of key `id`.
    pub(crate) fn cipher(
        &self,
        id: KeyId,
        purpose: Purpose,
    ) -> Result<&XChaCha20Poly1305, CryptoError> {
        if id == self.active.0 {
            return Ok(self.active.1.get(purpose));
        }
        self.older
            .get(&id)
            .map(|ciphers| ciphers.get(purpose))
            .ok_or(CryptoError::UnknownKey { id })
    }
}

impl fmt::Debug for Keyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keyring")
            .field("ids", &self.ids().collect::<Vec<_>>())
            .field("active", &self.active.0)
            .finish_non_exhaustive()
    }
}

/// Fills `buffer` from the system's random source.
pub(crate) fn fill_random(buffer: &mut [u8]) -> Result<(), CryptoError> {
    let filled = getrandom::fill(buffer);
    failpoint::inject("crypto.random", filled, || getrandom::Error::UNEXPECTED)
        .map_err(CryptoError::Random)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn id(n: u32) -> KeyId {
        KeyId::new(n).unwrap()
    }

    /// Bytes 1, 2, …, 32, numbered `n`.
    pub(crate) fn counting(n: u32) -> MasterKey {
        let bytes: Vec<u8> = (1..=32).collect();
        MasterKey::from_bytes(id(n), &bytes).unwrap()
    }

    #[test]
    fn key_ids_start_at_one() {
        assert_eq!(KeyId::new(0), None);
        assert_eq!(id(1).get(), 1);
        assert_eq!(id(u32::MAX).get(), u32::MAX);
        assert_eq!(id(7).to_string(), "7");
        assert!(id(1) < id(2));
    }

    #[test]
    fn a_master_key_is_exactly_32_bytes_not_all_zero() {
        for len in [0, 1, 31, 33, 64] {
            let error = MasterKey::from_bytes(id(1), &vec![7; len]).unwrap_err();
            assert!(matches!(error, CryptoError::KeyLength), "{len}: {error:?}");
        }
        let error = MasterKey::from_bytes(id(1), &[0; 32]).unwrap_err();
        assert!(matches!(error, CryptoError::WeakKey), "{error:?}");
        let mut one = [0; 32];
        one[31] = 1;
        let key = MasterKey::from_bytes(id(3), &one).unwrap();
        assert_eq!(key.expose_secret(), &one);
        assert_eq!(key.id(), id(3));
    }

    #[test]
    fn generated_keys_are_random() {
        let a = MasterKey::generate(id(1)).unwrap();
        let b = MasterKey::generate(id(2)).unwrap();

        assert_ne!(a.expose_secret(), b.expose_secret());
        assert_ne!(a.expose_secret(), &[0; 32]);
        assert_eq!((a.id(), b.id()), (id(1), id(2)));
    }

    #[test]
    fn a_key_is_read_from_exactly_32_bytes_and_nothing_more() {
        let bytes: Vec<u8> = (1..=32).collect();

        let key = MasterKey::from_reader(id(4), &mut bytes.as_slice()).unwrap();

        assert_eq!(key.expose_secret().as_slice(), bytes.as_slice());
        assert_eq!(key.id(), id(4));
        for len in [0, 1, 31, 33, 64] {
            let data = vec![7; len];
            let error = MasterKey::from_reader(id(1), &mut data.as_slice()).unwrap_err();
            assert!(matches!(error, CryptoError::KeyLength), "{len}: {error:?}");
        }
        let zeros = MasterKey::from_reader(id(1), &mut [0_u8; 32].as_slice()).unwrap_err();
        assert!(matches!(zeros, CryptoError::WeakKey), "{zeros:?}");
    }

    /// Gives `data` one byte at a time, each after a read cut short by a
    /// signal; then the end, or an error when `fails`. Reading on after
    /// that error is a bug, and panics rather than loop for ever.
    struct Interrupted {
        data: Vec<u8>,
        cut: bool,
        fails: bool,
        failed: bool,
    }

    impl Interrupted {
        fn new(data: Vec<u8>, fails: bool) -> Self {
            Self {
                data,
                cut: false,
                fails,
                failed: false,
            }
        }
    }

    impl Read for Interrupted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(!self.failed, "read again after a failed read");
            self.cut = !self.cut;
            if self.cut {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.data.is_empty() && self.fails {
                self.failed = true;
                return Err(io::Error::other("disk gone"));
            }
            if self.data.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.data.remove(0);
            Ok(1)
        }
    }

    #[test]
    fn a_read_cut_short_by_a_signal_is_tried_again() {
        let key = MasterKey::from_reader(id(1), &mut Interrupted::new(vec![5; 32], false)).unwrap();
        let long =
            MasterKey::from_reader(id(1), &mut Interrupted::new(vec![5; 33], false)).unwrap_err();

        assert_eq!(key.expose_secret().as_slice(), [5; 32].as_slice());
        assert!(matches!(long, CryptoError::KeyLength), "{long:?}");
    }

    #[test]
    fn a_failing_read_is_reported_with_its_cause() {
        // Before any byte, in the middle of the key, and right after it.
        for good in [0, 10, 32] {
            let error = MasterKey::from_reader(id(1), &mut Interrupted::new(vec![1; good], true))
                .unwrap_err();

            assert!(matches!(error, CryptoError::Read(_)), "{good}: {error:?}");
            assert_eq!(error.to_string(), "reading an encryption key failed");
            let source = std::error::Error::source(&error).unwrap().to_string();
            assert_eq!(source, "disk gone");
        }
    }

    #[test]
    fn the_env_key_is_hkdf_sha256_of_the_master_key() {
        // Computed independently with Python's hmac and hashlib (RFC 5869,
        // no salt, info "rakitra env-var v1").
        let expected = "3cc9aa5a42f3d9b1f37c6166479196ff270db37d46878a8b68ce3a62cbd39592";

        let mut key = [0_u8; MASTER_KEY_LEN];
        counting(1).derive_key(Purpose::Env, &mut key).unwrap();

        let hex = key.iter().fold(String::new(), |mut text, byte| {
            std::fmt::Write::write_fmt(&mut text, format_args!("{byte:02x}")).unwrap();
            text
        });
        assert_eq!(hex, expected);
    }

    #[test]
    fn debug_shows_ids_never_key_bytes() {
        let key = counting(1);
        assert_eq!(format!("{key:?}"), "MasterKey { id: KeyId(1), .. }");

        let ring = Keyring::new([counting(2), counting(1)]).unwrap();
        let shown = format!("{ring:?}");

        assert_eq!(
            shown,
            "Keyring { ids: [KeyId(1), KeyId(2)], active: KeyId(2), .. }"
        );
    }

    #[test]
    fn a_keyring_needs_one_key_per_id() {
        let error = Keyring::new([]).unwrap_err();
        assert!(matches!(error, CryptoError::NoKey), "{error:?}");

        let error = Keyring::new([counting(1), counting(2), counting(1)]).unwrap_err();
        assert!(
            matches!(error, CryptoError::DuplicateKey { id: found } if found == id(1)),
            "{error:?}"
        );
    }

    #[test]
    fn the_newest_key_is_active_in_any_order() {
        let ring = Keyring::new([counting(3), counting(9), counting(1)]).unwrap();

        assert_eq!(ring.active(), id(9));
        assert_eq!(ring.ids().collect::<Vec<_>>(), [id(1), id(3), id(9)]);
        assert!(ring.cipher(id(3), Purpose::Env).is_ok());
        assert!(ring.cipher(id(9), Purpose::Totp).is_ok());
        assert!(matches!(
            ring.cipher(id(2), Purpose::Env),
            Err(CryptoError::UnknownKey { id: found }) if found == id(2)
        ));

        let single = Keyring::new([counting(4)]).unwrap();
        assert_eq!(single.active(), id(4));
        assert_eq!(single.ids().collect::<Vec<_>>(), [id(4)]);
        assert_eq!(single.active_cipher(Purpose::Totp).0, id(4));
    }
}
