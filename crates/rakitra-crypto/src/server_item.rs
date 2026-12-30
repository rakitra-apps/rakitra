//! Sealing and opening Rakitra's own secrets and configs (ADR 0052), in the
//! same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 32768 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra server-item v1`,
//! and the associated data is `header ‖ "rakitra server-item v1" ‖ 0x00 ‖
//! server id/kind/name`: a value opens only as the item it was made for.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{ServerItem, failpoint};
use secrecy::{ExposeSecret, SecretString};
use zeroize::{Zeroize, Zeroizing};

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, header, split_sealed};
use crate::keyring::{Purpose, SERVER_ITEM_CONTEXT, fill_random};
use crate::{CryptoError, Keyring};

/// The longest value, in bytes: what fits in one API request with room to
/// spare for the escapes of JSON.
pub const MAX_SERVER_ITEM_LEN: usize = 32 * 1024;

/// The length of a sealed value of one byte.
pub const MIN_SEALED_SERVER_ITEM_LEN: usize = MIN_SEALED_LEN + 1;

/// The length of a sealed value of [`MAX_SERVER_ITEM_LEN`] bytes.
pub const MAX_SEALED_SERVER_ITEM_LEN: usize = MIN_SEALED_LEN + MAX_SERVER_ITEM_LEN;

impl Keyring {
    /// Seals `value` as `item`, with the active key and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidServerItem`] for an empty value or one over
    /// [`MAX_SERVER_ITEM_LEN`] bytes, [`CryptoError::Random`] when the random
    /// source fails, and [`CryptoError::Encrypt`].
    pub fn seal_server_item(
        &self,
        item: &ServerItem,
        value: &SecretString,
    ) -> Result<Vec<u8>, CryptoError> {
        let plain = value.expose_secret().as_bytes();
        if !(1..=MAX_SERVER_ITEM_LEN).contains(&plain.len()) {
            return Err(CryptoError::InvalidServerItem);
        }
        let (id, cipher) = self.active_cipher(Purpose::ServerItem);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the value.
        let mut body = Zeroizing::new(plain.to_vec());
        let aad = associated_data(header, item);
        let tag = cipher.encrypt_inout_detached(&nonce, &aad, body.as_mut_slice().into());
        let tag = failpoint::inject("crypto.encrypt", tag, || chacha20poly1305::Error)
            .map_err(|_| CryptoError::Encrypt)?;
        let mut sealed = Vec::with_capacity(MIN_SEALED_LEN.saturating_add(body.len()));
        sealed.extend_from_slice(&header);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&body);
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    /// Opens `sealed`, the value of `item`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed value of
    /// version 1, or that open to something that is not text,
    /// [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// item.
    pub fn open_server_item(
        &self,
        item: &ServerItem,
        sealed: &[u8],
    ) -> Result<SecretString, CryptoError> {
        // The size is checked before the key is looked up, as for env vars.
        if !(MIN_SEALED_SERVER_ITEM_LEN..=MAX_SEALED_SERVER_ITEM_LEN).contains(&sealed.len()) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, nonce, body, tag) = split_sealed(sealed)?;
        let cipher = self.cipher(id, Purpose::ServerItem)?;
        let aad = associated_data(*header, item);
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad,
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        match String::from_utf8(std::mem::take(&mut *plain)) {
            Ok(value) => Ok(SecretString::from(value)),
            Err(error) => {
                error.into_bytes().zeroize();
                Err(CryptoError::Malformed)
            }
        }
    }
}

/// The associated data binding a sealed value to its header and item.
fn associated_data(header: [u8; HEADER_LEN], item: &ServerItem) -> Vec<u8> {
    let item = item.to_string();
    [&header[..], SERVER_ITEM_CONTEXT, &[0], item.as_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use rakitra_core::ServerItem;
    use secrecy::{ExposeSecret, SecretString};

    use super::MAX_SERVER_ITEM_LEN;
    use crate::{
        CryptoError, KeyId, Keyring, MASTER_KEY_LEN, MAX_SEALED_SERVER_ITEM_LEN,
        MIN_SEALED_SERVER_ITEM_LEN, MasterKey,
    };

    fn keyring() -> Keyring {
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[7; MASTER_KEY_LEN]).unwrap();
        Keyring::new([key]).unwrap()
    }

    fn item(kind: &str, name: &str) -> ServerItem {
        format!("01890a5d-ac96-774b-bcce-b302099a8057/{kind}/{name}")
            .parse()
            .unwrap()
    }

    #[test]
    fn a_value_opens_only_as_the_item_it_was_sealed_for() {
        let keyring = keyring();
        let value = SecretString::from("s3cret\n");
        let sealed = keyring
            .seal_server_item(&item("secret", "db"), &value)
            .unwrap();
        let opened = keyring
            .open_server_item(&item("secret", "db"), &sealed)
            .unwrap();
        assert_eq!(opened.expose_secret(), "s3cret\n");
        for other in [item("config", "db"), item("secret", "db2")] {
            assert!(matches!(
                keyring.open_server_item(&other, &sealed),
                Err(CryptoError::Tampered)
            ));
        }
    }

    #[test]
    fn bytes_of_no_sealed_size_are_malformed() {
        let keyring = keyring();
        let item = item("config", "a");
        for length in [
            0,
            MIN_SEALED_SERVER_ITEM_LEN - 1,
            MAX_SEALED_SERVER_ITEM_LEN + 1,
        ] {
            assert!(matches!(
                keyring.open_server_item(&item, &vec![0; length]),
                Err(CryptoError::Malformed)
            ));
        }
    }

    #[test]
    fn a_value_has_one_byte_to_the_limit() {
        let keyring = keyring();
        let item = item("config", "a");
        for (len, fits) in [
            (0, false),
            (1, true),
            (MAX_SERVER_ITEM_LEN, true),
            (MAX_SERVER_ITEM_LEN + 1, false),
        ] {
            let value = SecretString::from("x".repeat(len));
            assert_eq!(
                keyring.seal_server_item(&item, &value).is_ok(),
                fits,
                "{len}"
            );
        }
    }
}
