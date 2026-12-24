//! Sealing and opening the private key of the internal CA's private key (ADR 0026), in the
//! same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 16384 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra ca-key
//! v1`, and the associated data is `header ‖ "rakitra ca-key v1" ‖
//! 0x00 ‖ name URL`: private key open only for the CA name they
//! were made for, and never as another kind of secret.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::failpoint;
use zeroize::{Zeroize, Zeroizing};

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, header, split_sealed};
use crate::keyring::{CA_KEY_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The longest private key text, as JSON, in bytes.
pub const MAX_CA_KEY_LEN: usize = 16 * 1024;

/// The length of sealed private key of one byte.
pub const MIN_SEALED_CA_KEY_LEN: usize = MIN_SEALED_LEN + 1;

/// The length of sealed private key of [`MAX_CA_KEY_LEN`] bytes.
pub const MAX_SEALED_CA_KEY_LEN: usize = MIN_SEALED_LEN + MAX_CA_KEY_LEN;

impl Keyring {
    /// Seals `pem`, the private key of the CA called `name`, with the
    /// active key and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidCaKey`] for an empty text or one over
    /// [`MAX_CA_KEY_LEN`] bytes, [`CryptoError::Random`] when the
    /// random source fails, and [`CryptoError::Encrypt`].
    pub fn seal_ca_key(&self, name: &str, pem: &Zeroizing<String>) -> Result<Vec<u8>, CryptoError> {
        if !(1..=MAX_CA_KEY_LEN).contains(&pem.len()) {
            return Err(CryptoError::InvalidCaKey);
        }
        let (id, cipher) = self.active_cipher(Purpose::CaKey);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the private key.
        let mut body = Zeroizing::new(pem.as_bytes().to_vec());
        let aad = associated_data(header, name);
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

    /// Opens `sealed`, the private key of the CA called `name`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not sealed private key
    /// of version 1, or that open to something that is not text,
    /// [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// name.
    pub fn open_ca_key(&self, name: &str, sealed: &[u8]) -> Result<Zeroizing<String>, CryptoError> {
        // The size is checked before the key is looked up, as for env vars.
        if !(MIN_SEALED_CA_KEY_LEN..=MAX_SEALED_CA_KEY_LEN).contains(&sealed.len()) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, nonce, body, tag) = split_sealed(sealed)?;
        let cipher = self.cipher(id, Purpose::CaKey)?;
        let aad = associated_data(*header, name);
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad,
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        // Authentic, so sealed from text; checked again all the same. The
        // buffer itself becomes the text, so there is no copy to wipe.
        match String::from_utf8(std::mem::take(&mut *plain)) {
            Ok(pem) => Ok(Zeroizing::new(pem)),
            Err(error) => {
                error.into_bytes().zeroize();
                Err(CryptoError::Malformed)
            }
        }
    }
}

/// The associated data binding sealed private key to their header and
/// CA name.
fn associated_data(header: [u8; HEADER_LEN], name: &str) -> Vec<u8> {
    [header.as_slice(), CA_KEY_CONTEXT, &[0], name.as_bytes()].concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::keyring::tests::counting;

    fn keyring_of_one() -> Keyring {
        Keyring::new([counting(1)]).unwrap()
    }

    fn pem() -> Zeroizing<String> {
        Zeroizing::new("-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----\n".to_owned())
    }

    #[test]
    fn a_ca_key_opens_for_its_own_name_only() {
        let keyring = keyring_of_one();

        let sealed = keyring.seal_ca_key("rakitra", &pem()).unwrap();

        assert_eq!(*keyring.open_ca_key("rakitra", &sealed).unwrap(), *pem());
        assert!(matches!(
            keyring.open_ca_key("other", &sealed),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn a_sealed_ca_key_is_exactly_as_long_as_the_format_says() {
        let keyring = keyring_of_one();
        // Header, nonce and tag around the key.
        let fixed = 5 + 24 + 16;

        assert_eq!(MAX_CA_KEY_LEN, 16_384);
        assert_eq!(MIN_SEALED_CA_KEY_LEN, fixed + 1);
        assert_eq!(MAX_SEALED_CA_KEY_LEN, fixed + 16_384);
        let one = Zeroizing::new("a".to_owned());
        assert_eq!(keyring.seal_ca_key("rakitra", &one).unwrap().len(), 46);
        let biggest = Zeroizing::new("a".repeat(MAX_CA_KEY_LEN));
        let sealed = keyring.seal_ca_key("rakitra", &biggest).unwrap();
        assert_eq!(sealed.len(), 16_384 + 45);
        assert_eq!(*keyring.open_ca_key("rakitra", &sealed).unwrap(), *biggest);
    }

    #[test]
    fn a_ca_key_of_no_bytes_or_too_many_is_refused() {
        let keyring = keyring_of_one();

        assert!(matches!(
            keyring.seal_ca_key("rakitra", &Zeroizing::new(String::new())),
            Err(CryptoError::InvalidCaKey)
        ));
        let big = Zeroizing::new("a".repeat(MAX_CA_KEY_LEN + 1));
        assert!(matches!(
            keyring.seal_ca_key("rakitra", &big),
            Err(CryptoError::InvalidCaKey)
        ));
    }

    #[test]
    fn a_changed_or_short_sealed_ca_key_does_not_open() {
        let keyring = keyring_of_one();
        let mut sealed = keyring.seal_ca_key("rakitra", &pem()).unwrap();

        sealed[40] ^= 1;
        assert!(matches!(
            keyring.open_ca_key("rakitra", &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            keyring.open_ca_key("rakitra", &sealed[..10]),
            Err(CryptoError::Malformed)
        ));
    }

    #[test]
    fn a_ca_key_does_not_open_as_an_acme_account() {
        let keyring = keyring_of_one();
        let sealed = keyring.seal_ca_key("rakitra", &pem()).unwrap();

        assert!(keyring.open_acme_account("rakitra", &sealed).is_err());
    }
}
