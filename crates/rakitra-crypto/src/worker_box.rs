//! Sealing a secret to one worker's public key (ADR 0029).
//!
//! The worker keeps a long-lived X25519 key that it makes itself and uses
//! for nothing else; main knows only its public half. To seal, main makes
//! a fresh X25519 key, agrees on a secret with the worker's public key, and
//! derives the cipher key with HKDF-SHA256, salted with both public keys
//! and with its own `info`, `rakitra worker-box v1`. The value is encrypted
//! with XChaCha20-Poly1305:
//!
//! ```text
//! version (0x01) ‖ ephemeral public key (32 bytes) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 65536 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The associated data is `version ‖ context`, where the context says what
//! the value is for (the app and variable name, chosen by the caller): a
//! sealed value moved elsewhere does not open. Only the worker's private
//! key opens it, so a copy of main's database or a message meant for
//! another worker is of no use.

use std::fmt::Write as _;

use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey, X25519};
use aws_lc_rs::encoding::{AsBigEndian, Curve25519SeedBin};
use chacha20poly1305::{AeadInOut, Key, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rakitra_core::failpoint;
use secrecy::{ExposeSecret, SecretString};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::CryptoError;
use crate::env::{MAX_ENV_VALUE_LEN, NONCE_LEN, TAG_LEN};
use crate::keyring::fill_random;

/// The length of an X25519 key, public or private, in bytes.
pub const BOX_KEY_LEN: usize = 32;

/// What the cipher key is derived for.
const INFO: &[u8] = b"rakitra worker-box v1";

/// The format version byte.
const VERSION: u8 = 1;

/// The length of a sealed value of one byte.
pub const MIN_SEALED_BOX_LEN: usize = 1 + BOX_KEY_LEN + NONCE_LEN + 1 + TAG_LEN;

/// The length of a sealed value of [`MAX_ENV_VALUE_LEN`] bytes.
pub const MAX_SEALED_BOX_LEN: usize = 1 + BOX_KEY_LEN + NONCE_LEN + MAX_ENV_VALUE_LEN + TAG_LEN;

/// The public half of a worker's key: what main seals to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerPublicKey([u8; BOX_KEY_LEN]);

/// The private half, which never leaves the worker.
pub struct WorkerSecretKey(Zeroizing<[u8; BOX_KEY_LEN]>);

impl std::fmt::Debug for WorkerSecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkerSecretKey(..)")
    }
}

/// The public key that goes with `private`: the private key times the base
/// point (u = 9), which an agreement with the base point computes.
fn public_of(private: &PrivateKey) -> Result<[u8; BOX_KEY_LEN], CryptoError> {
    let mut base = [0_u8; BOX_KEY_LEN];
    base[0] = 9;
    agreement::agree(
        private,
        UnparsedPublicKey::new(&X25519, base),
        CryptoError::Derive,
        |bytes| <[u8; BOX_KEY_LEN]>::try_from(bytes).map_err(|_| CryptoError::Derive),
    )
}

/// Agrees on a secret and derives the cipher from it.
fn cipher(
    private: &PrivateKey,
    peer: &[u8; BOX_KEY_LEN],
    ephemeral: &[u8; BOX_KEY_LEN],
    recipient: &[u8; BOX_KEY_LEN],
) -> Result<XChaCha20Poly1305, CryptoError> {
    agreement::agree(
        private,
        UnparsedPublicKey::new(&X25519, peer),
        CryptoError::Derive,
        |shared| {
            let salt = [ephemeral.as_slice(), recipient.as_slice()].concat();
            let mut key = Zeroizing::new([0_u8; BOX_KEY_LEN]);
            Hkdf::<Sha256>::new(Some(&salt), shared)
                .expand(INFO, key.as_mut_slice())
                .map_err(|_| CryptoError::Derive)?;
            let view: &Key = (&*key).into();
            Ok(XChaCha20Poly1305::new(view))
        },
    )
}

/// The context a worker's secret is sealed under: the worker, the app and
/// the variable, so a value moved to another worker, app or name does not
/// open. Main and the worker both build it, each from what it knows.
#[must_use]
pub fn secret_context(server: &str, app: &str, name: &str) -> Vec<u8> {
    ["rakitra worker-secret v1", server, app, name]
        .join("\0")
        .into_bytes()
}

/// The context a container's secret or config is sealed under for a worker
/// (ADR 0052): the container, the kind and the name, so a value moved to
/// another of them does not open. The worker's key binds the worker.
#[must_use]
pub fn item_context(container: &str, kind: &str, name: &str) -> Vec<u8> {
    ["rakitra worker-item v1", container, kind, name]
        .join("\0")
        .into_bytes()
}

fn decode_hex(text: &str) -> Result<[u8; BOX_KEY_LEN], CryptoError> {
    if text.len() != BOX_KEY_LEN.saturating_mul(2)
        || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CryptoError::KeyLength);
    }
    // Every byte is a lowercase hex digit, checked above.
    let value = |digit: u8| match digit {
        b'0'..=b'9' => digit.wrapping_sub(b'0'),
        _ => digit.wrapping_sub(b'a').wrapping_add(10),
    };
    let mut bytes = [0_u8; BOX_KEY_LEN];
    for (byte, [high, low]) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = value(*high).wrapping_mul(16).wrapping_add(value(*low));
    }
    Ok(bytes)
}

fn aad(context: &[u8]) -> Vec<u8> {
    [&[VERSION][..], context].concat()
}

impl WorkerPublicKey {
    /// A public key from its 32 bytes.
    ///
    /// # Errors
    ///
    /// [`CryptoError::KeyLength`] unless there are exactly 32 bytes, and
    /// [`CryptoError::WeakKey`] for all zeros.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let bytes = <[u8; BOX_KEY_LEN]>::try_from(bytes).map_err(|_| CryptoError::KeyLength)?;
        if bytes == [0; BOX_KEY_LEN] {
            return Err(CryptoError::WeakKey);
        }
        Ok(Self(bytes))
    }

    /// A public key from 64 lowercase hex digits.
    ///
    /// # Errors
    ///
    /// [`CryptoError::KeyLength`] for anything but 64 lowercase hex digits,
    /// and [`CryptoError::WeakKey`] for all zeros.
    pub fn from_hex(text: &str) -> Result<Self, CryptoError> {
        let bytes = decode_hex(text)?;
        Self::from_bytes(&bytes)
    }

    /// The key as 64 lowercase hex digits.
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.0.iter().fold(
            String::with_capacity(BOX_KEY_LEN.saturating_mul(2)),
            |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        )
    }

    /// The 32 bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; BOX_KEY_LEN] {
        &self.0
    }

    /// Seals `plaintext` so that only the worker that holds the private key
    /// opens it, and only with the same `context`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidValue`] for a value of 0 or more than 64 KiB,
    /// [`CryptoError::Random`], [`CryptoError::Derive`] (also for a public
    /// key of low order) and [`CryptoError::Encrypt`].
    pub fn seal(&self, plaintext: &SecretString, context: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let text = plaintext.expose_secret().as_bytes();
        if text.is_empty() || text.len() > MAX_ENV_VALUE_LEN {
            return Err(CryptoError::InvalidValue);
        }
        let ephemeral = PrivateKey::generate(&X25519).map_err(|_| CryptoError::Derive)?;
        let ephemeral_public = public_of(&ephemeral)?;
        let cipher = cipher(&ephemeral, &self.0, &ephemeral_public, &self.0)?;
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        let mut body = Zeroizing::new(text.to_vec());
        let tag = cipher.encrypt_inout_detached(&nonce, &aad(context), body.as_mut_slice().into());
        let tag = failpoint::inject("crypto.encrypt", tag, || chacha20poly1305::Error)
            .map_err(|_| CryptoError::Encrypt)?;
        let mut sealed = Vec::with_capacity(MIN_SEALED_BOX_LEN.saturating_add(body.len()));
        sealed.push(VERSION);
        sealed.extend_from_slice(&ephemeral_public);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&body);
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }
}

impl WorkerSecretKey {
    /// A new random key.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Derive`] when the system cannot make a key.
    pub fn generate() -> Result<Self, CryptoError> {
        let private = PrivateKey::generate(&X25519).map_err(|_| CryptoError::Derive)?;
        Self::from_private(&private)
    }

    fn from_private(private: &PrivateKey) -> Result<Self, CryptoError> {
        let seed: Curve25519SeedBin<'_> = private.as_be_bytes().map_err(|_| CryptoError::Derive)?;
        Self::from_bytes(seed.as_ref())
    }

    /// A key from 64 lowercase hex digits, as stored in the worker's
    /// `box.key` file. The decoded bytes are wiped when dropped.
    ///
    /// # Errors
    ///
    /// [`CryptoError::KeyLength`] for anything but 64 lowercase hex digits,
    /// and [`CryptoError::WeakKey`] for all zeros.
    pub fn from_hex(text: &str) -> Result<Self, CryptoError> {
        let bytes = Zeroizing::new(decode_hex(text)?);
        Self::from_bytes(bytes.as_slice())
    }

    /// A key from its 32 bytes, as [`WorkerSecretKey::to_bytes`] gave them.
    ///
    /// # Errors
    ///
    /// [`CryptoError::KeyLength`] unless there are exactly 32 bytes, and
    /// [`CryptoError::WeakKey`] for all zeros.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let bytes = <[u8; BOX_KEY_LEN]>::try_from(bytes).map_err(|_| CryptoError::KeyLength)?;
        if bytes == [0; BOX_KEY_LEN] {
            return Err(CryptoError::WeakKey);
        }
        Ok(Self(Zeroizing::new(bytes)))
    }

    /// The 32 bytes, to be stored private and wiped after use.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<[u8; BOX_KEY_LEN]> {
        self.0.clone()
    }

    fn private(&self) -> Result<PrivateKey, CryptoError> {
        PrivateKey::from_private_key(&X25519, self.0.as_slice()).map_err(|_| CryptoError::KeyLength)
    }

    /// The public half.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Derive`] when the system cannot compute it.
    pub fn public(&self) -> Result<WorkerPublicKey, CryptoError> {
        Ok(WorkerPublicKey(public_of(&self.private()?)?))
    }

    /// Opens a value sealed to this key's public half with the same
    /// `context`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed value of
    /// version 1 or of the wrong size, and [`CryptoError::Tampered`] when
    /// it was changed, sealed to another key, or made for another context.
    pub fn open(&self, sealed: &[u8], context: &[u8]) -> Result<SecretString, CryptoError> {
        if !(MIN_SEALED_BOX_LEN..=MAX_SEALED_BOX_LEN).contains(&sealed.len()) {
            return Err(CryptoError::Malformed);
        }
        let (version, rest) = sealed.split_first().ok_or(CryptoError::Malformed)?;
        if *version != VERSION {
            return Err(CryptoError::Malformed);
        }
        let (ephemeral, rest) = rest
            .split_first_chunk::<BOX_KEY_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let (nonce, rest) = rest
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let (body, tag) = rest
            .split_last_chunk::<TAG_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let private = self.private()?;
        let mine = public_of(&private)?;
        let cipher =
            cipher(&private, ephemeral, ephemeral, &mine).map_err(|_| CryptoError::Tampered)?;
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad(context),
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        let text = std::str::from_utf8(&plain).map_err(|_| CryptoError::Malformed)?;
        Ok(SecretString::from(text.to_owned()))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
    }

    #[test]
    fn a_value_sealed_to_a_worker_opens_for_that_worker() {
        let key = WorkerSecretKey::generate().unwrap();
        let sealed = key
            .public()
            .unwrap()
            .seal(&secret("postgres://u:p@h/db"), b"app\0DATABASE_URL")
            .unwrap();

        let opened = key.open(&sealed, b"app\0DATABASE_URL").unwrap();

        assert_eq!(opened.expose_secret(), "postgres://u:p@h/db");
    }

    #[test]
    fn the_key_survives_a_round_trip_through_its_bytes() {
        let key = WorkerSecretKey::generate().unwrap();
        let again = WorkerSecretKey::from_bytes(key.to_bytes().as_slice()).unwrap();
        let sealed = key.public().unwrap().seal(&secret("v"), b"c").unwrap();

        assert_eq!(again.public().unwrap(), key.public().unwrap());
        assert_eq!(again.open(&sealed, b"c").unwrap().expose_secret(), "v");
    }

    #[test]
    fn another_worker_cannot_open_it() {
        let key = WorkerSecretKey::generate().unwrap();
        let other = WorkerSecretKey::generate().unwrap();
        let sealed = key.public().unwrap().seal(&secret("v"), b"c").unwrap();

        assert!(matches!(
            other.open(&sealed, b"c"),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn another_context_cannot_open_it() {
        let key = WorkerSecretKey::generate().unwrap();
        let sealed = key.public().unwrap().seal(&secret("v"), b"app-1").unwrap();

        assert!(matches!(
            key.open(&sealed, b"app-2"),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn every_changed_byte_is_refused() {
        let key = WorkerSecretKey::generate().unwrap();
        let sealed = key.public().unwrap().seal(&secret("value"), b"c").unwrap();
        for at in 1..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert!(key.open(&changed, b"c").is_err(), "byte {at}");
        }
    }

    #[test]
    fn sealing_twice_gives_different_bytes() {
        let key = WorkerSecretKey::generate().unwrap();
        let public = key.public().unwrap();

        assert_ne!(
            public.seal(&secret("v"), b"c").unwrap(),
            public.seal(&secret("v"), b"c").unwrap()
        );
    }

    #[test]
    fn a_sealed_value_is_exactly_as_long_as_the_format_says() {
        let public = WorkerSecretKey::generate().unwrap().public().unwrap();
        // Version, ephemeral key, nonce, the value, tag.
        let fixed = 1 + 32 + 24 + 16;

        assert_eq!(MIN_SEALED_BOX_LEN, fixed + 1);
        assert_eq!(MAX_SEALED_BOX_LEN, fixed + MAX_ENV_VALUE_LEN);
        assert_eq!(public.seal(&secret("v"), b"c").unwrap().len(), 74);
        assert_eq!(public.seal(&secret("vv"), b"c").unwrap().len(), 75);
    }

    #[test]
    fn sizes_and_versions_outside_the_format_are_malformed() {
        let key = WorkerSecretKey::generate().unwrap();
        let sealed = key.public().unwrap().seal(&secret("v"), b"c").unwrap();
        let mut version = sealed.clone();
        version[0] = 2;

        assert!(matches!(key.open(&[], b"c"), Err(CryptoError::Malformed)));
        assert!(matches!(
            key.open(&sealed[..MIN_SEALED_BOX_LEN - 1], b"c"),
            Err(CryptoError::Malformed)
        ));
        assert!(matches!(
            key.open(&vec![1; MAX_SEALED_BOX_LEN + 1], b"c"),
            Err(CryptoError::Malformed)
        ));
        assert!(matches!(
            key.open(&version, b"c"),
            Err(CryptoError::Malformed)
        ));
    }

    #[test]
    fn values_of_the_limits_seal_and_empty_or_oversized_ones_do_not() {
        let key = WorkerSecretKey::generate().unwrap();
        let public = key.public().unwrap();
        let biggest = "a".repeat(MAX_ENV_VALUE_LEN);

        let sealed = public.seal(&secret(&biggest), b"c").unwrap();
        assert_eq!(sealed.len(), MAX_SEALED_BOX_LEN);
        assert_eq!(key.open(&sealed, b"c").unwrap().expose_secret(), biggest);
        assert!(matches!(
            public.seal(&secret(""), b"c"),
            Err(CryptoError::InvalidValue)
        ));
        assert!(matches!(
            public.seal(&secret(&format!("{biggest}a")), b"c"),
            Err(CryptoError::InvalidValue)
        ));
    }

    #[test]
    fn keys_of_the_wrong_size_or_all_zeros_are_refused() {
        assert!(matches!(
            WorkerPublicKey::from_bytes(&[1; 31]),
            Err(CryptoError::KeyLength)
        ));
        assert!(matches!(
            WorkerPublicKey::from_bytes(&[0; 32]),
            Err(CryptoError::WeakKey)
        ));
        assert!(matches!(
            WorkerSecretKey::from_bytes(&[1; 33]),
            Err(CryptoError::KeyLength)
        ));
        assert!(matches!(
            WorkerSecretKey::from_bytes(&[0; 32]),
            Err(CryptoError::WeakKey)
        ));
    }

    #[test]
    fn a_public_key_of_low_order_is_refused() {
        // The point of order 1 makes the agreement all zeros.
        let mut point = [0_u8; BOX_KEY_LEN];
        point[0] = 1;
        let low = WorkerPublicKey::from_bytes(&point).unwrap();

        assert!(low.seal(&secret("v"), b"c").is_err());
    }

    #[test]
    fn the_public_key_matches_the_rfc_7748_vector() {
        // RFC 7748 section 6.1, Alice.
        let private = unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let public = unhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");

        let key = WorkerSecretKey::from_bytes(&private).unwrap();

        assert_eq!(key.public().unwrap().as_bytes().as_slice(), public);
    }

    fn unhex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn hex_round_trips_and_only_lowercase_of_the_right_length_parses() {
        let key = WorkerSecretKey::generate().unwrap().public().unwrap();
        let hex = key.to_hex();

        assert_eq!(hex.len(), 64);
        assert_eq!(WorkerPublicKey::from_hex(&hex).unwrap(), key);
        assert!(WorkerPublicKey::from_hex(&hex.to_uppercase()).is_err());
        assert!(WorkerPublicKey::from_hex(&hex[..62]).is_err());
        assert!(WorkerPublicKey::from_hex(&format!("{hex}0")).is_err());
        assert!(WorkerPublicKey::from_hex(&"g".repeat(64)).is_err());
        assert!(WorkerPublicKey::from_hex(&"0".repeat(64)).is_err());
        assert!(WorkerPublicKey::from_hex(&"é".repeat(32)).is_err());
    }

    #[test]
    fn the_context_separates_worker_app_and_name() {
        let base = secret_context("w", "a", "N");

        assert_ne!(base, secret_context("x", "a", "N"));
        assert_ne!(base, secret_context("w", "b", "N"));
        assert_ne!(base, secret_context("w", "a", "M"));
        // Fields do not run into each other.
        assert_ne!(
            secret_context("w", "ab", "N"),
            secret_context("wa", "b", "N")
        );
    }

    #[test]
    fn the_secret_key_does_not_print() {
        let key = WorkerSecretKey::generate().unwrap();

        assert_eq!(format!("{key:?}"), "WorkerSecretKey(..)");
    }

    #[test]
    fn a_secret_key_reads_back_from_hex() {
        let key = WorkerSecretKey::generate().unwrap();
        let hex = key.to_bytes().iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        let again = WorkerSecretKey::from_hex(&hex).unwrap();
        assert_eq!(again.to_bytes().as_slice(), key.to_bytes().as_slice());
        assert!(matches!(
            WorkerSecretKey::from_hex(&hex[1..]),
            Err(CryptoError::KeyLength)
        ));
        assert!(matches!(
            WorkerSecretKey::from_hex(&hex.to_uppercase()),
            Err(CryptoError::KeyLength)
        ));
        assert!(matches!(
            WorkerSecretKey::from_hex(&"0".repeat(64)),
            Err(CryptoError::WeakKey)
        ));
    }
}
