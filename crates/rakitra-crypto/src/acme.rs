//! Sealing and opening the credentials of ACME accounts (ADR 0019), in the
//! same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 16384 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra acme-account
//! v1`, and the associated data is `header ‖ "rakitra acme-account v1" ‖
//! 0x00 ‖ directory URL`: credentials open only for the CA directory they
//! were made for, and never as another kind of secret.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::failpoint;
use zeroize::{Zeroize, Zeroizing};

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, NONCE_LEN, TAG_LEN, header, split_header};
use crate::keyring::{ACME_ACCOUNT_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The longest credentials text, as JSON, in bytes.
pub const MAX_ACME_ACCOUNT_LEN: usize = 16 * 1024;

/// The length of sealed credentials of one byte.
pub const MIN_SEALED_ACME_ACCOUNT_LEN: usize = MIN_SEALED_LEN + 1;

/// The length of sealed credentials of [`MAX_ACME_ACCOUNT_LEN`] bytes.
pub const MAX_SEALED_ACME_ACCOUNT_LEN: usize = MIN_SEALED_LEN + MAX_ACME_ACCOUNT_LEN;

impl Keyring {
    /// Seals `json`, the credentials of the ACME account at `directory`, with the
    /// active key and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidAcmeAccount`] for an empty text or one over
    /// [`MAX_ACME_ACCOUNT_LEN`] bytes, [`CryptoError::Random`] when the
    /// random source fails, and [`CryptoError::Encrypt`].
    pub fn seal_acme_account(
        &self,
        directory: &str,
        json: &Zeroizing<String>,
    ) -> Result<Vec<u8>, CryptoError> {
        if !(1..=MAX_ACME_ACCOUNT_LEN).contains(&json.len()) {
            return Err(CryptoError::InvalidAcmeAccount);
        }
        let (id, cipher) = self.active_cipher(Purpose::AcmeAccount);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the credentials.
        let mut body = Zeroizing::new(json.as_bytes().to_vec());
        let aad = associated_data(header, directory);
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

    /// Opens `sealed`, the credentials of the ACME account at `directory`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not sealed credentials
    /// of version 1, or that open to something that is not text,
    /// [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// directory.
    pub fn open_acme_account(
        &self,
        directory: &str,
        sealed: &[u8],
    ) -> Result<Zeroizing<String>, CryptoError> {
        // The size is checked before the key is looked up, as for env vars.
        if !(MIN_SEALED_ACME_ACCOUNT_LEN..=MAX_SEALED_ACME_ACCOUNT_LEN).contains(&sealed.len()) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, rest) = split_header(sealed)?;
        let (nonce, rest) = rest
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let (body, tag) = rest
            .split_last_chunk::<TAG_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let cipher = self.cipher(id, Purpose::AcmeAccount)?;
        let aad = associated_data(*header, directory);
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

/// The associated data binding sealed credentials to their header and
/// CA directory.
fn associated_data(header: [u8; HEADER_LEN], directory: &str) -> Vec<u8> {
    [
        header.as_slice(),
        ACME_ACCOUNT_CONTEXT,
        &[0],
        directory.as_bytes(),
    ]
    .concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305};
    use rakitra_core::{AppId, EnvVarName};
    use secrecy::SecretString;

    use super::*;
    use crate::keyring::tests::{counting, id};

    const DIRECTORY: &str = "https://acme.example/directory";
    const OTHER_DIRECTORY: &str = "https://acme.example/other";

    /// The account key of `counting(1)`, computed independently with
    /// Python's hmac and hashlib (RFC 5869, no salt, info "rakitra
    /// acme-account v1").
    const ACME_ACCOUNT_KEY_1: &str =
        "363706275dda92d0a064d2c820686b2b90a26a63a22fa0b933d8d5bec777e963";

    /// Any text will do: this crate does not read the credentials.
    const JSON: &str = "{\"account\":\"credentials\"}";

    fn json(text: &str) -> Zeroizing<String> {
        Zeroizing::new(text.to_owned())
    }

    fn ring(ids: &[u32]) -> Keyring {
        Keyring::new(ids.iter().map(|&n| counting(n))).unwrap()
    }

    fn unhex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    /// Seals `plain` by hand with the independently computed key, as the
    /// module describes, with nonce 0, 1, …, 23.
    fn by_hand(key_id: u32, for_directory: &str, plain: &[u8]) -> Vec<u8> {
        let key_bytes = unhex(ACME_ACCOUNT_KEY_1);
        let key: &Key = key_bytes.as_slice().try_into().unwrap();
        let cipher = XChaCha20Poly1305::new(key);
        let nonce: [u8; 24] = std::array::from_fn(|at| u8::try_from(at).unwrap());
        let mut header = vec![1];
        header.extend_from_slice(&key_id.to_be_bytes());
        let mut aad = header.clone();
        aad.extend_from_slice(b"rakitra acme-account v1\0");
        aad.extend_from_slice(for_directory.as_bytes());
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .unwrap();
        [header, nonce.to_vec(), body, tag.to_vec()].concat()
    }

    fn opens(ring: &Keyring, sealed: &[u8]) -> Result<String, CryptoError> {
        ring.open_acme_account(DIRECTORY, sealed)
            .map(|json| json.to_string())
    }

    #[test]
    fn credentials_sealed_as_documented_open() {
        let sealed = by_hand(1, DIRECTORY, JSON.as_bytes());

        assert_eq!(opens(&ring(&[1]), &sealed).unwrap(), JSON);
    }

    #[test]
    fn sealed_credentials_open_back_with_a_fresh_nonce_each_time() {
        let ring = ring(&[1, 2]);
        let longest = "k".repeat(MAX_ACME_ACCOUNT_LEN);

        for text in [JSON, "x", longest.as_str()] {
            let one = ring.seal_acme_account(DIRECTORY, &json(text)).unwrap();
            let two = ring.seal_acme_account(DIRECTORY, &json(text)).unwrap();

            assert_ne!(one, two);
            assert_eq!(one.len(), MIN_SEALED_LEN + text.len());
            assert_eq!(&one[..5], &[1, 0, 0, 0, 2], "sealed with the active key");
            assert_eq!(opens(&ring, &one).unwrap(), text);
            assert_eq!(opens(&ring, &two).unwrap(), text);
        }
        assert_eq!(MIN_SEALED_ACME_ACCOUNT_LEN, 46);
        assert_eq!(MAX_SEALED_ACME_ACCOUNT_LEN, 16_429);
    }

    #[test]
    fn empty_or_too_long_credentials_are_not_sealed() {
        let ring = ring(&[1]);

        for text in [String::new(), "k".repeat(MAX_ACME_ACCOUNT_LEN + 1)] {
            let error = ring.seal_acme_account(DIRECTORY, &json(&text)).unwrap_err();
            assert!(
                matches!(error, CryptoError::InvalidAcmeAccount),
                "{error:?}"
            );
        }
    }

    #[test]
    fn credentials_open_only_for_their_directory_and_never_as_another_secret() {
        let ring = ring(&[1]);
        let sealed = ring.seal_acme_account(DIRECTORY, &json("token")).unwrap();
        let name: EnvVarName = "TOKEN".parse().unwrap();
        let app: AppId = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04".parse().unwrap();

        assert!(matches!(
            ring.open_acme_account(OTHER_DIRECTORY, &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_env(app, &name, &sealed),
            Err(CryptoError::Tampered)
        ));
        // And the other way round.
        let env = ring
            .seal_env(app, &name, &SecretString::from(JSON))
            .unwrap();
        let token = ring.seal_git_token(app, &"token".parse().unwrap()).unwrap();
        for other in [env, token] {
            assert!(matches!(
                ring.open_acme_account(DIRECTORY, &other),
                Err(CryptoError::Tampered)
            ));
        }
    }

    #[test]
    fn an_older_key_still_opens_and_a_missing_one_is_named() {
        let sealed = by_hand(1, DIRECTORY, JSON.as_bytes());

        assert_eq!(opens(&ring(&[1, 2]), &sealed).unwrap(), JSON);
        assert!(matches!(
            ring(&[2]).open_acme_account(DIRECTORY, &sealed),
            Err(CryptoError::UnknownKey { id: found }) if found == id(1)
        ));
    }

    #[test]
    fn bytes_not_shaped_like_sealed_credentials_are_malformed() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, DIRECTORY, JSON.as_bytes());
        let empty = by_hand(1, DIRECTORY, b"");
        // Key 9 is not held: the size is refused before it is looked up.
        let too_long = by_hand(9, DIRECTORY, &vec![b'a'; MAX_ACME_ACCOUNT_LEN + 1]);
        let mut other_version = sealed.clone();
        other_version[0] = 2;
        let mut key_zero = sealed.clone();
        key_zero[1..5].copy_from_slice(&[0; 4]);
        let not_text = by_hand(1, DIRECTORY, b"\xff\xfe");

        for bad in [
            &[][..],
            &sealed[..45],
            &empty[..],
            &too_long[..],
            &other_version[..],
            &key_zero[..],
            &not_text[..],
        ] {
            assert!(
                matches!(
                    ring.open_acme_account(DIRECTORY, bad),
                    Err(CryptoError::Malformed)
                ),
                "{} bytes",
                bad.len()
            );
        }
    }

    #[test]
    fn every_changed_byte_is_caught() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, DIRECTORY, JSON.as_bytes());

        for at in 5..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 0x01;
            assert!(
                matches!(
                    ring.open_acme_account(DIRECTORY, &changed),
                    Err(CryptoError::Tampered)
                ),
                "byte {at}"
            );
        }
    }

    #[test]
    fn the_key_is_hkdf_of_the_master_key_with_its_own_info() {
        let mut okm = [0_u8; 32];

        counting(1)
            .derive_key(Purpose::AcmeAccount, &mut okm)
            .unwrap();

        assert_eq!(okm.to_vec(), unhex(ACME_ACCOUNT_KEY_1));
    }
}
