//! Errors of keys and sealed values. None of them carries a key, a value
//! or a sealed byte, so all are safe to log.

use crate::KeyId;

/// What went wrong with a key or a sealed value.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CryptoError {
    /// A keyring needs at least one master key.
    #[error("no encryption key was given")]
    NoKey,
    /// Two master keys had the same id.
    #[error("encryption key {id} was given twice")]
    DuplicateKey {
        /// The id given twice.
        id: KeyId,
    },
    /// A master key is not exactly 32 bytes.
    #[error("an encryption key must be exactly 32 bytes")]
    KeyLength,
    /// A master key is all zeros, the mark of a key that was never filled.
    #[error("an encryption key must not be all zeros")]
    WeakKey,
    /// A sealed value names a key the keyring does not hold.
    #[error("encryption key {id} is not loaded")]
    UnknownKey {
        /// The id the sealed value names.
        id: KeyId,
    },
    /// The bytes are not a sealed value of a version this build knows.
    #[error("the sealed value is malformed")]
    Malformed,
    /// The sealed value was changed, or belongs to another app or name.
    #[error("the sealed value does not match its app and name, or was changed")]
    Tampered,
    /// An env var value must be UTF-8 without NUL, at most 64 KiB.
    #[error("an env var value must be UTF-8 without NUL, at most 65536 bytes")]
    InvalidValue,
    /// A certificate's private key must hold 1 byte to 16 KiB.
    #[error("the private key of a certificate must be 1 to 16384 bytes")]
    InvalidCertificateKey,
    /// The credentials of an ACME account must hold 1 byte to 16 KiB.
    #[error("the credentials of an ACME account must be 1 to 16384 bytes")]
    InvalidAcmeAccount,
    /// The credentials of a DNS provider must hold 1 byte to 4 KiB.
    #[error("the credentials of a DNS provider must be 1 to 4096 bytes")]
    InvalidDnsProvider,
    /// A secret or config must hold 1 byte to 32 KiB.
    #[error("a secret or config must be 1 to 32768 bytes")]
    InvalidServerItem,
    /// The password of a database is 64 characters.
    #[error("a database password must be 64 characters")]
    InvalidDatabasePassword,
    /// The secret key of a backup storage holds 1 byte to 256 bytes.
    #[error("the secret key of the backup storage must be 1 to 256 bytes")]
    InvalidBackupSecret,
    /// The private key of the CA must hold 1 byte to 16 KiB.
    #[error("the private key of the CA must be 1 to 16384 bytes")]
    InvalidCaKey,
    /// Reading a key failed.
    #[error("reading an encryption key failed")]
    Read(#[source] std::io::Error),
    /// The system's random source failed.
    #[error("the system random source failed")]
    Random(#[source] getrandom::Error),
    /// Deriving a key failed; HKDF only fails for outputs far longer than
    /// the 32 bytes asked for.
    #[error("deriving an encryption key failed")]
    Derive,
    /// Encrypting failed; XChaCha20-Poly1305 only fails for messages far
    /// longer than an env var value may be.
    #[error("encrypting failed")]
    Encrypt,
}
