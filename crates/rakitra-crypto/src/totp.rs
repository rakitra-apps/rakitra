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

use rakitra_core::UserId;
use secrecy::SecretBox;

use crate::fixed::sealed_len;
use crate::keyring::Purpose;
use crate::{CryptoError, Keyring};

/// A TOTP secret's length: 160 bits (RFC 4226).
pub const TOTP_SECRET_LEN: usize = 20;

/// The length of a sealed TOTP secret.
pub const SEALED_TOTP_LEN: usize = sealed_len(TOTP_SECRET_LEN);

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
        secret: &[u8; TOTP_SECRET_LEN],
    ) -> Result<Vec<u8>, CryptoError> {
        self.seal_fixed(Purpose::Totp, &user.to_string(), secret)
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
        self.open_fixed(Purpose::Totp, &user.to_string(), sealed)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use chacha20poly1305::{AeadInOut, Key, KeyInit, XChaCha20Poly1305, XNonce};
    use rakitra_core::{AppId, EnvVarName};
    use secrecy::ExposeSecret;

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

        let one = ring.seal_totp(user(USER), SECRET).unwrap();
        let two = ring.seal_totp(user(USER), SECRET).unwrap();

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
        let sealed = ring.seal_totp(user(USER), SECRET).unwrap();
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
