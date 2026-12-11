//! Sealing and opening TOTP secrets (ADR 0008, amendment 2.1b), in the
//! same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (20 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra totp v1`, and the
//! associated data is `header ‖ "rakitra totp v1" ‖ 0x00 ‖ user id`: a
//! sealed secret opens only for its own user, and never as an env var.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{UserId, failpoint};
use secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};

use crate::env::{HEADER_LEN, NONCE_LEN, TAG_LEN, header, split_header};
use crate::keyring::{Purpose, TOTP_CONTEXT, fill_random};
use crate::{CryptoError, Keyring};

/// A TOTP secret's length: 160 bits (RFC 4226).
pub const TOTP_SECRET_LEN: usize = 20;

/// The length of a sealed TOTP secret.
pub const SEALED_TOTP_LEN: usize = HEADER_LEN + NONCE_LEN + TOTP_SECRET_LEN + TAG_LEN;

/// Where the ciphertext starts in a sealed secret.
const BODY_AT: usize = HEADER_LEN + NONCE_LEN;

impl Keyring {
    /// Seals `secret`, the TOTP secret of `user`, with the active key and a
    /// fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the random source fails, and
    /// [`CryptoError::Encrypt`].
    pub fn seal_totp(
        &self,
        user: UserId,
        secret: &SecretBox<[u8; TOTP_SECRET_LEN]>,
    ) -> Result<Vec<u8>, CryptoError> {
        let (id, cipher) = self.active_cipher(Purpose::Totp);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place, in a buffer that wipes itself if encrypting
        // fails while it still holds the secret. Copied straight into the
        // heap, so no copy is left on the stack.
        let mut body = SecretBox::new(Box::new([0_u8; TOTP_SECRET_LEN]));
        body.expose_secret_mut()
            .copy_from_slice(secret.expose_secret());
        let aad = associated_data(header, user);
        let tag = cipher.encrypt_inout_detached(
            &nonce,
            &aad,
            body.expose_secret_mut().as_mut_slice().into(),
        );
        let tag = failpoint::inject("crypto.encrypt", tag, || chacha20poly1305::Error)
            .map_err(|_| CryptoError::Encrypt)?;
        let mut sealed = Vec::with_capacity(SEALED_TOTP_LEN);
        sealed.extend_from_slice(&header);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(body.expose_secret());
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    /// Opens `sealed`, the TOTP secret of `user`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed TOTP
    /// secret of version 1, [`CryptoError::UnknownKey`] when its key is not
    /// held, and [`CryptoError::Tampered`] when it was changed or belongs to
    /// another user.
    pub fn open_totp(
        &self,
        user: UserId,
        sealed: &[u8],
    ) -> Result<SecretBox<[u8; TOTP_SECRET_LEN]>, CryptoError> {
        // The size is checked before the key is looked up, as for env vars;
        // past it every part has its place.
        let sealed: &[u8; SEALED_TOTP_LEN] =
            sealed.try_into().map_err(|_| CryptoError::Malformed)?;
        let (id, header, _) = split_header(sealed)?;
        let part = |at: usize| sealed.get(at).copied().unwrap_or_default();
        let nonce: [u8; NONCE_LEN] = std::array::from_fn(|at| part(HEADER_LEN.wrapping_add(at)));
        let tag: [u8; TAG_LEN] =
            std::array::from_fn(|at| part(BODY_AT.wrapping_add(TOTP_SECRET_LEN).wrapping_add(at)));
        let cipher = self.cipher(id, Purpose::Totp)?;
        let aad = associated_data(*header, user);
        // Decrypted in place, in a buffer that wipes itself.
        let mut plain = SecretBox::new(Box::new([0_u8; TOTP_SECRET_LEN]));
        for (at, byte) in plain.expose_secret_mut().iter_mut().enumerate() {
            *byte = part(BODY_AT.wrapping_add(at));
        }
        cipher
            .decrypt_inout_detached(
                &XNonce::from(nonce),
                &aad,
                plain.expose_secret_mut().as_mut_slice().into(),
                &Tag::from(tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        Ok(plain)
    }
}

/// The associated data binding a sealed secret to its header and user.
fn associated_data(header: [u8; HEADER_LEN], user: UserId) -> Vec<u8> {
    let user = user.to_string();
    [header.as_slice(), TOTP_CONTEXT, &[0], user.as_bytes()].concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305};
    use rakitra_core::{AppId, EnvVarName};

    use super::*;
    use crate::keyring::tests::{counting, id};
    use crate::{KeyId, MasterKey};

    const USER: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e06";
    const OTHER_USER: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e07";

    /// The TOTP key of `counting(1)`, computed independently with Python's
    /// hmac and hashlib (RFC 5869, no salt, info "rakitra totp v1").
    const TOTP_KEY_1: &str = "70992957d2448c017efb4df9531ff92853a90490fe54b035a4fd96f3acd7f00d";

    /// RFC 6238's SHA-1 test secret.
    const SECRET: &[u8; 20] = b"12345678901234567890";

    fn user(text: &str) -> UserId {
        text.parse().unwrap()
    }

    fn secret() -> SecretBox<[u8; TOTP_SECRET_LEN]> {
        SecretBox::new(Box::new(*SECRET))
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
    /// amendment describes, with nonce 0, 1, …, 23.
    fn by_hand(key_id: u32, for_user: &str, plain: &[u8; 20]) -> Vec<u8> {
        let key_bytes = unhex(TOTP_KEY_1);
        let key: &Key = key_bytes.as_slice().try_into().unwrap();
        let cipher = XChaCha20Poly1305::new(key);
        let nonce: [u8; 24] = std::array::from_fn(|at| u8::try_from(at).unwrap());
        let mut header = vec![1];
        header.extend_from_slice(&key_id.to_be_bytes());
        let mut aad = header.clone();
        aad.extend_from_slice(b"rakitra totp v1\0");
        aad.extend_from_slice(for_user.as_bytes());
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .unwrap();
        [header, nonce.to_vec(), body, tag.to_vec()].concat()
    }

    #[test]
    fn a_secret_sealed_as_the_amendment_says_opens() {
        let sealed = by_hand(1, USER, SECRET);

        let opened = ring(&[1]).open_totp(user(USER), &sealed).unwrap();

        assert_eq!(sealed.len(), SEALED_TOTP_LEN);
        assert_eq!(opened.expose_secret(), SECRET);
    }

    #[test]
    fn a_sealed_secret_opens_back_with_a_fresh_nonce_each_time() {
        let ring = ring(&[1, 2]);

        let one = ring.seal_totp(user(USER), &secret()).unwrap();
        let two = ring.seal_totp(user(USER), &secret()).unwrap();

        assert_ne!(one, two);
        assert_eq!(one.len(), SEALED_TOTP_LEN);
        assert_eq!(&one[..5], &[1, 0, 0, 0, 2], "sealed with the active key");
        for sealed in [one, two] {
            let opened = ring.open_totp(user(USER), &sealed).unwrap();
            assert_eq!(opened.expose_secret(), SECRET);
        }
    }

    #[test]
    fn a_secret_opens_only_for_its_user_and_never_as_an_env_var() {
        let ring = ring(&[1]);
        let sealed = ring.seal_totp(user(USER), &secret()).unwrap();
        let app: AppId = USER.parse().unwrap();
        let name: EnvVarName = "TOTP".parse().unwrap();

        assert!(matches!(
            ring.open_totp(user(OTHER_USER), &sealed),
            Err(CryptoError::Tampered)
        ));
        // Same bytes, read as an env var: another key and other data.
        assert!(matches!(
            ring.open_env(app, &name, &sealed),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn an_older_key_still_opens_and_a_missing_one_is_named() {
        let sealed = by_hand(1, USER, SECRET);

        let rotated = ring(&[1, 2]).open_totp(user(USER), &sealed).unwrap();
        let missing = ring(&[2]).open_totp(user(USER), &sealed);

        assert_eq!(rotated.expose_secret(), SECRET);
        assert!(matches!(
            missing,
            Err(CryptoError::UnknownKey { id: found }) if found == id(1)
        ));
    }

    #[test]
    fn bytes_not_shaped_like_a_sealed_secret_are_malformed() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, USER, SECRET);
        let mut other_version = sealed.clone();
        other_version[0] = 2;
        let mut key_zero = sealed.clone();
        key_zero[1..5].copy_from_slice(&[0; 4]);
        let mut key_nine = sealed.clone();
        key_nine[1..5].copy_from_slice(&9_u32.to_be_bytes());

        for bad in [
            &sealed[..64],
            &[sealed.as_slice(), &[0]].concat()[..],
            &[],
            &other_version[..],
            &key_zero[..],
        ] {
            assert!(
                matches!(ring.open_totp(user(USER), bad), Err(CryptoError::Malformed)),
                "{} bytes",
                bad.len()
            );
        }
        // A well-shaped secret naming a key that is not held.
        assert!(matches!(
            ring.open_totp(user(USER), &key_nine),
            Err(CryptoError::UnknownKey { .. })
        ));
    }

    #[test]
    fn every_changed_byte_is_caught() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, USER, SECRET);

        for at in 5..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 0x01;
            assert!(
                matches!(
                    ring.open_totp(user(USER), &changed),
                    Err(CryptoError::Tampered)
                ),
                "byte {at}"
            );
        }
    }

    #[test]
    fn the_totp_key_is_hkdf_of_the_master_key_with_its_own_info() {
        // The env key of the same master key differs: one purpose per key.
        let key =
            MasterKey::from_bytes(KeyId::new(1).unwrap(), &(1..=32).collect::<Vec<u8>>()).unwrap();
        let mut okm = [0_u8; 32];
        let mut env = [0_u8; 32];

        key.derive_key(Purpose::Totp, &mut okm).unwrap();
        key.derive_key(Purpose::Env, &mut env).unwrap();

        assert_eq!(okm.to_vec(), unhex(TOTP_KEY_1));
        assert_ne!(okm, env);
    }
}
