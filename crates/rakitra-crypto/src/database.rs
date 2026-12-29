//! The passwords of managed databases (ADR 0062): how they are made, sealed
//! and opened, in the same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (64 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra database v1`, and
//! the associated data is `header ‖ "rakitra database v1" ‖ 0x00 ‖ database
//! id`: a sealed password opens only for its own database.

use std::fmt::Write as _;

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{DatabaseId, failpoint};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, header, split_sealed};
use crate::keyring::{DATABASE_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The random bytes of a password.
const PASSWORD_BYTES: usize = 32;

/// The length of a password, in characters: its bytes in hex, so that it
/// needs no escaping in a URL, an env file or SQL.
pub const DATABASE_PASSWORD_LEN: usize = PASSWORD_BYTES * 2;

/// The length of a sealed password.
pub const SEALED_DATABASE_PASSWORD_LEN: usize = MIN_SEALED_LEN + DATABASE_PASSWORD_LEN;

/// A new password of 256 random bits.
///
/// # Errors
///
/// [`CryptoError::Random`] when the random source fails.
pub fn generate_database_password() -> Result<SecretString, CryptoError> {
    let mut bytes = Zeroizing::new([0_u8; PASSWORD_BYTES]);
    fill_random(bytes.as_mut_slice())?;
    // Sized up front, so that no copy of the password is left behind.
    let mut text = String::with_capacity(DATABASE_PASSWORD_LEN);
    for byte in bytes.iter() {
        // Writing to a `String` does not fail.
        let _ = write!(text, "{byte:02x}");
    }
    Ok(SecretString::from(text))
}

impl Keyring {
    /// Seals `password`, the password of `database`, with the active key and
    /// a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidDatabasePassword`] for a password of another
    /// length, [`CryptoError::Random`] when the random source fails, and
    /// [`CryptoError::Encrypt`].
    pub fn seal_database_password(
        &self,
        database: DatabaseId,
        password: &SecretString,
    ) -> Result<Vec<u8>, CryptoError> {
        let plain = password.expose_secret().as_bytes();
        if plain.len() != DATABASE_PASSWORD_LEN {
            return Err(CryptoError::InvalidDatabasePassword);
        }
        let (id, cipher) = self.active_cipher(Purpose::Database);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        let mut body = Zeroizing::new(plain.to_vec());
        let aad = associated_data(header, database);
        let tag = cipher.encrypt_inout_detached(&nonce, &aad, body.as_mut_slice().into());
        let tag = failpoint::inject("crypto.encrypt", tag, || chacha20poly1305::Error)
            .map_err(|_| CryptoError::Encrypt)?;
        let mut sealed = Vec::with_capacity(SEALED_DATABASE_PASSWORD_LEN);
        sealed.extend_from_slice(&header);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&body);
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    /// Opens `sealed`, the password of `database`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed password of
    /// version 1, [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// database.
    pub fn open_database_password(
        &self,
        database: DatabaseId,
        sealed: &[u8],
    ) -> Result<SecretString, CryptoError> {
        if sealed.len() != SEALED_DATABASE_PASSWORD_LEN {
            return Err(CryptoError::Malformed);
        }
        let (id, header, nonce, body, tag) = split_sealed(sealed)?;
        let cipher = self.cipher(id, Purpose::Database)?;
        let aad = associated_data(*header, database);
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad,
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        std::str::from_utf8(&plain)
            .map(|text| SecretString::from(text.to_owned()))
            .map_err(|_| CryptoError::Malformed)
    }
}

/// The associated data binding a sealed password to its header and database.
fn associated_data(header: [u8; HEADER_LEN], database: DatabaseId) -> Vec<u8> {
    let database = database.to_string();
    [
        header.as_slice(),
        DATABASE_CONTEXT,
        &[0],
        database.as_bytes(),
    ]
    .concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use secrecy::{ExposeSecret, SecretString};

    use super::*;
    use crate::keyring::tests::counting;

    const DATABASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04";
    const OTHER: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e05";

    fn id(text: &str) -> DatabaseId {
        text.parse().unwrap()
    }

    #[test]
    fn a_password_is_64_hex_characters_and_new_each_time() {
        let first = generate_database_password().unwrap();
        let second = generate_database_password().unwrap();

        assert_eq!(first.expose_secret().len(), DATABASE_PASSWORD_LEN);
        assert!(
            first
                .expose_secret()
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
        assert_ne!(first.expose_secret(), second.expose_secret());
    }

    #[test]
    fn a_password_opens_only_for_its_database() {
        let keyring = Keyring::new([counting(1)]).unwrap();
        let password = generate_database_password().unwrap();
        let sealed = keyring
            .seal_database_password(id(DATABASE), &password)
            .unwrap();

        assert_eq!(sealed.len(), SEALED_DATABASE_PASSWORD_LEN);
        let opened = keyring
            .open_database_password(id(DATABASE), &sealed)
            .unwrap();
        assert_eq!(opened.expose_secret(), password.expose_secret());
        assert!(matches!(
            keyring.open_database_password(id(OTHER), &sealed),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn a_wrong_length_is_refused() {
        let keyring = Keyring::new([counting(1)]).unwrap();
        for length in [0, DATABASE_PASSWORD_LEN - 1, DATABASE_PASSWORD_LEN + 1] {
            let password = SecretString::from("a".repeat(length));
            assert!(matches!(
                keyring.seal_database_password(id(DATABASE), &password),
                Err(CryptoError::InvalidDatabasePassword)
            ));
        }
        assert!(matches!(
            keyring.open_database_password(id(DATABASE), &[1; SEALED_DATABASE_PASSWORD_LEN - 1]),
            Err(CryptoError::Malformed)
        ));
    }
}
