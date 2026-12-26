//! Sealing and opening webhook secrets (ADR 0014), in the same format
//! version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (32 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra webhook v1`, and
//! the associated data is `header ‖ "rakitra webhook v1" ‖ 0x00 ‖ app id`:
//! a sealed secret opens only for its own app, and never as another kind
//! of secret.

use rakitra_core::AppId;
use secrecy::SecretBox;

use crate::fixed::sealed_len;
use crate::keyring::Purpose;
use crate::{CryptoError, Keyring};

/// A webhook secret's length: 256 bits.
pub const WEBHOOK_SECRET_LEN: usize = 32;

/// The length of a sealed webhook secret.
pub const SEALED_WEBHOOK_SECRET_LEN: usize = sealed_len(WEBHOOK_SECRET_LEN);

impl Keyring {
    /// Seals `secret`, the webhook secret of `app`, with the active key and
    /// a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the random source fails, and
    /// [`CryptoError::Encrypt`].
    pub fn seal_webhook_secret(
        &self,
        app: AppId,
        secret: &[u8; WEBHOOK_SECRET_LEN],
    ) -> Result<Vec<u8>, CryptoError> {
        self.seal_fixed(Purpose::Webhook, &app.to_string(), secret)
    }

    /// Opens `sealed`, the webhook secret of `app`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed webhook
    /// secret of version 1, [`CryptoError::UnknownKey`] when its key is not
    /// held, and [`CryptoError::Tampered`] when it was changed or belongs to
    /// another app.
    pub fn open_webhook_secret(
        &self,
        app: AppId,
        sealed: &[u8],
    ) -> Result<SecretBox<[u8; WEBHOOK_SECRET_LEN]>, CryptoError> {
        self.open_fixed(Purpose::Webhook, &app.to_string(), sealed)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use chacha20poly1305::{AeadInOut, Key, KeyInit, XChaCha20Poly1305, XNonce};
    use rakitra_core::{EnvVarName, UserId};
    use secrecy::ExposeSecret;

    use super::*;
    use crate::keyring::tests::{counting, id};

    const APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e08";
    const OTHER_APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e09";

    /// The webhook key of `counting(1)`, computed independently with
    /// Python's hmac and hashlib (RFC 5869, no salt, info "rakitra webhook
    /// v1").
    const WEBHOOK_KEY_1: &str = "71292bc25f2f556e8871c4bf34a590b9c201c201b13d4b35d5a8c05c0be7bb5b";

    const SECRET: &[u8; 32] = b"0123456789abcdef0123456789abcdef";

    fn app(text: &str) -> AppId {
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
    /// ADR describes, with nonce 0, 1, …, 23.
    fn by_hand(key_id: u32, for_app: &str, plain: &[u8; 32]) -> Vec<u8> {
        let key_bytes = unhex(WEBHOOK_KEY_1);
        let key: &Key = key_bytes.as_slice().try_into().unwrap();
        let cipher = XChaCha20Poly1305::new(key);
        let nonce: [u8; 24] = std::array::from_fn(|at| u8::try_from(at).unwrap());
        let mut header = vec![1];
        header.extend_from_slice(&key_id.to_be_bytes());
        let mut aad = header.clone();
        aad.extend_from_slice(b"rakitra webhook v1\0");
        aad.extend_from_slice(for_app.as_bytes());
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .unwrap();
        [header, nonce.to_vec(), body, tag.to_vec()].concat()
    }

    #[test]
    fn a_secret_sealed_as_the_adr_says_opens() {
        let sealed = by_hand(1, APP, SECRET);

        let opened = ring(&[1]).open_webhook_secret(app(APP), &sealed).unwrap();

        assert_eq!(sealed.len(), SEALED_WEBHOOK_SECRET_LEN);
        assert_eq!(SEALED_WEBHOOK_SECRET_LEN, 77);
        assert_eq!(opened.expose_secret(), SECRET);
    }

    #[test]
    fn a_sealed_secret_opens_back_with_a_fresh_nonce_each_time() {
        let ring = ring(&[1, 2]);

        let one = ring.seal_webhook_secret(app(APP), SECRET).unwrap();
        let two = ring.seal_webhook_secret(app(APP), SECRET).unwrap();

        assert_ne!(one, two);
        assert_eq!(one.len(), SEALED_WEBHOOK_SECRET_LEN);
        assert_eq!(&one[..5], &[1, 0, 0, 0, 2], "sealed with the active key");
        for sealed in [one, two] {
            let opened = ring.open_webhook_secret(app(APP), &sealed).unwrap();
            assert_eq!(opened.expose_secret(), SECRET);
        }
    }

    #[test]
    fn a_secret_opens_only_for_its_app_and_never_as_another_secret() {
        let ring = ring(&[1]);
        let sealed = ring.seal_webhook_secret(app(APP), SECRET).unwrap();
        let name: EnvVarName = "SECRET".parse().unwrap();
        let user: UserId = APP.parse().unwrap();

        assert!(matches!(
            ring.open_webhook_secret(app(OTHER_APP), &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_env(app(APP), &name, &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_git_token(app(APP), &sealed),
            Err(CryptoError::Tampered)
        ));
        // A TOTP secret is shorter: the same bytes are not even its shape.
        assert!(matches!(
            ring.open_totp(user, &sealed),
            Err(CryptoError::Malformed)
        ));
        // And the other way round: a TOTP secret's AAD and key are not ours.
        let totp = ring.seal_totp(user, &[7; 20]).unwrap();
        assert!(matches!(
            ring.open_webhook_secret(app(APP), &totp),
            Err(CryptoError::Malformed)
        ));
    }

    #[test]
    fn an_older_key_still_opens_and_a_missing_one_is_named() {
        let sealed = by_hand(1, APP, SECRET);

        let rotated = ring(&[1, 2])
            .open_webhook_secret(app(APP), &sealed)
            .unwrap();
        let missing = ring(&[2]).open_webhook_secret(app(APP), &sealed);

        assert_eq!(rotated.expose_secret(), SECRET);
        assert!(matches!(
            missing,
            Err(CryptoError::UnknownKey { id: found }) if found == id(1)
        ));
    }

    #[test]
    fn bytes_not_shaped_like_a_sealed_secret_are_malformed() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, APP, SECRET);
        let mut other_version = sealed.clone();
        other_version[0] = 2;
        let mut key_zero = sealed.clone();
        key_zero[1..5].copy_from_slice(&[0; 4]);

        for bad in [
            &sealed[..76],
            &[sealed.as_slice(), &[0]].concat()[..],
            &[],
            &other_version[..],
            &key_zero[..],
        ] {
            assert!(
                matches!(
                    ring.open_webhook_secret(app(APP), bad),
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
        let sealed = by_hand(1, APP, SECRET);

        for at in 5..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 0x01;
            assert!(
                matches!(
                    ring.open_webhook_secret(app(APP), &changed),
                    Err(CryptoError::Tampered)
                ),
                "byte {at}"
            );
        }
    }
}
