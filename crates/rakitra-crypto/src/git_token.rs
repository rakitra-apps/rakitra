//! Sealing and opening Git repository tokens (ADR 0008, amendment 3.5d),
//! in the same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 1024 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra git-token v1`, and
//! the associated data is `header ‖ "rakitra git-token v1" ‖ 0x00 ‖ app
//! id`: a sealed token opens only for its own app, and never as an env var
//! or a TOTP secret.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{AppId, GitToken, MAX_GIT_TOKEN_LEN, failpoint};
use zeroize::Zeroizing;

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, NONCE_LEN, TAG_LEN, header, split_header};
use crate::keyring::{GIT_TOKEN_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The length of a sealed token of one character.
pub const MIN_SEALED_GIT_TOKEN_LEN: usize = MIN_SEALED_LEN + 1;

/// The length of a sealed token of [`MAX_GIT_TOKEN_LEN`] characters.
pub const MAX_SEALED_GIT_TOKEN_LEN: usize = MIN_SEALED_LEN + MAX_GIT_TOKEN_LEN;

impl Keyring {
    /// Seals `token`, the repository token of `app`, with the active key
    /// and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the random source fails, and
    /// [`CryptoError::Encrypt`].
    pub fn seal_git_token(&self, app: AppId, token: &GitToken) -> Result<Vec<u8>, CryptoError> {
        let (id, cipher) = self.active_cipher(Purpose::GitToken);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the token.
        let mut body = Zeroizing::new(token.expose_secret().as_bytes().to_vec());
        let aad = associated_data(header, app);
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

    /// Opens `sealed`, the repository token of `app`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed token of
    /// version 1, or that open to something that is not a token,
    /// [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// app.
    pub fn open_git_token(&self, app: AppId, sealed: &[u8]) -> Result<GitToken, CryptoError> {
        // The size is checked before the key is looked up, as for env vars.
        if !(MIN_SEALED_GIT_TOKEN_LEN..=MAX_SEALED_GIT_TOKEN_LEN).contains(&sealed.len()) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, rest) = split_header(sealed)?;
        let (nonce, rest) = rest
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let (body, tag) = rest
            .split_last_chunk::<TAG_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let cipher = self.cipher(id, Purpose::GitToken)?;
        let aad = associated_data(*header, app);
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad,
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        // Authentic, so sealed from a `GitToken`; checked again all the
        // same. Visible ASCII is UTF-8, so the text needs no copy.
        std::str::from_utf8(&plain)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(CryptoError::Malformed)
    }
}

/// The associated data binding a sealed token to its header and app.
fn associated_data(header: [u8; HEADER_LEN], app: AppId) -> Vec<u8> {
    let app = app.to_string();
    [header.as_slice(), GIT_TOKEN_CONTEXT, &[0], app.as_bytes()].concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305};
    use rakitra_core::{EnvVarName, UserId};

    use super::*;
    use crate::keyring::tests::{counting, id};
    use crate::{KeyId, MasterKey};

    const APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04";
    const OTHER_APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e05";

    /// The token key of `counting(1)`, computed independently with Python's
    /// hmac and hashlib (RFC 5869, no salt, info "rakitra git-token v1").
    const GIT_TOKEN_KEY_1: &str =
        "3ef12fa81595a6fde958ea9246fc8222da412de8a44faa7e38d2e73f4d44cf63";

    const TOKEN: &str = "ghp_0123456789abcdefABCDEF0123456789abcd";

    fn app(text: &str) -> AppId {
        text.parse().unwrap()
    }

    fn token(text: &str) -> GitToken {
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
    fn by_hand(key_id: u32, for_app: &str, plain: &[u8]) -> Vec<u8> {
        let key_bytes = unhex(GIT_TOKEN_KEY_1);
        let key: &Key = key_bytes.as_slice().try_into().unwrap();
        let cipher = XChaCha20Poly1305::new(key);
        let nonce: [u8; 24] = std::array::from_fn(|at| u8::try_from(at).unwrap());
        let mut header = vec![1];
        header.extend_from_slice(&key_id.to_be_bytes());
        let mut aad = header.clone();
        aad.extend_from_slice(b"rakitra git-token v1\0");
        aad.extend_from_slice(for_app.as_bytes());
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .unwrap();
        [header, nonce.to_vec(), body, tag.to_vec()].concat()
    }

    fn opens(ring: &Keyring, sealed: &[u8]) -> Result<String, CryptoError> {
        ring.open_git_token(app(APP), sealed)
            .map(|token| token.expose_secret().to_owned())
    }

    #[test]
    fn a_token_sealed_as_the_amendment_says_opens() {
        let sealed = by_hand(1, APP, TOKEN.as_bytes());

        assert_eq!(opens(&ring(&[1]), &sealed).unwrap(), TOKEN);
        assert_eq!(sealed.len(), MIN_SEALED_LEN + TOKEN.len());
    }

    #[test]
    fn a_sealed_token_opens_back_with_a_fresh_nonce_each_time() {
        let ring = ring(&[1, 2]);
        let longest = "~".repeat(MAX_GIT_TOKEN_LEN);

        for text in [TOKEN, "x", longest.as_str()] {
            let one = ring.seal_git_token(app(APP), &token(text)).unwrap();
            let two = ring.seal_git_token(app(APP), &token(text)).unwrap();

            assert_ne!(one, two);
            assert_eq!(one.len(), MIN_SEALED_LEN + text.len());
            assert_eq!(&one[..5], &[1, 0, 0, 0, 2], "sealed with the active key");
            assert_eq!(opens(&ring, &one).unwrap(), text);
            assert_eq!(opens(&ring, &two).unwrap(), text);
        }
        assert_eq!(MIN_SEALED_GIT_TOKEN_LEN, 46);
        assert_eq!(MAX_SEALED_GIT_TOKEN_LEN, 1069);
    }

    #[test]
    fn a_token_opens_only_for_its_app_and_never_as_another_secret() {
        let ring = ring(&[1]);
        let sealed = ring.seal_git_token(app(APP), &token(TOKEN)).unwrap();
        let name: EnvVarName = "TOKEN".parse().unwrap();
        let user: UserId = APP.parse().unwrap();

        assert!(matches!(
            ring.open_git_token(app(OTHER_APP), &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_env(app(APP), &name, &sealed),
            Err(CryptoError::Tampered)
        ));
        // A TOTP secret's size is fixed: a 20-character token has it.
        let twenty = ring
            .seal_git_token(app(APP), &token(&"t".repeat(20)))
            .unwrap();
        assert!(matches!(
            ring.open_totp(user, &twenty),
            Err(CryptoError::Tampered)
        ));
        // And the other way round: an env var of a token's shape.
        let env = ring
            .seal_env(app(APP), &name, &secrecy::SecretString::from(TOKEN))
            .unwrap();
        assert!(matches!(
            ring.open_git_token(app(APP), &env),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn an_older_key_still_opens_and_a_missing_one_is_named() {
        let sealed = by_hand(1, APP, TOKEN.as_bytes());

        assert_eq!(opens(&ring(&[1, 2]), &sealed).unwrap(), TOKEN);
        assert!(matches!(
            ring(&[2]).open_git_token(app(APP), &sealed),
            Err(CryptoError::UnknownKey { id: found }) if found == id(1)
        ));
    }

    #[test]
    fn bytes_not_shaped_like_a_sealed_token_are_malformed() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, APP, TOKEN.as_bytes());
        let empty = by_hand(1, APP, b"");
        let too_long = by_hand(9, APP, &[b'a'; MAX_GIT_TOKEN_LEN + 1]);
        let mut other_version = sealed.clone();
        other_version[0] = 2;
        let mut key_zero = sealed.clone();
        key_zero[1..5].copy_from_slice(&[0; 4]);

        for bad in [
            &[][..],
            &sealed[..45],
            &empty[..],
            &too_long[..],
            &other_version[..],
            &key_zero[..],
        ] {
            assert!(
                matches!(
                    ring.open_git_token(app(APP), bad),
                    Err(CryptoError::Malformed)
                ),
                "{} bytes",
                bad.len()
            );
        }
        // A well-shaped token naming a key that is not held.
        let mut key_nine = sealed.clone();
        key_nine[1..5].copy_from_slice(&9_u32.to_be_bytes());
        assert!(matches!(
            ring.open_git_token(app(APP), &key_nine),
            Err(CryptoError::UnknownKey { .. })
        ));
    }

    #[test]
    fn authentic_bytes_that_are_not_a_token_are_malformed() {
        let ring = ring(&[1]);
        for plain in [&b"has space"[..], b"tab\t", b"\xff\xfe", "tökén".as_bytes()] {
            let sealed = by_hand(1, APP, plain);
            assert!(
                matches!(
                    ring.open_git_token(app(APP), &sealed),
                    Err(CryptoError::Malformed)
                ),
                "{plain:?}"
            );
        }
    }

    #[test]
    fn every_changed_byte_is_caught() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, APP, TOKEN.as_bytes());

        for at in 5..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 0x01;
            assert!(
                matches!(
                    ring.open_git_token(app(APP), &changed),
                    Err(CryptoError::Tampered)
                ),
                "byte {at}"
            );
        }
    }

    #[test]
    fn the_token_key_is_hkdf_of_the_master_key_with_its_own_info() {
        let key =
            MasterKey::from_bytes(KeyId::new(1).unwrap(), &(1..=32).collect::<Vec<u8>>()).unwrap();
        let (mut okm, mut env, mut totp) = ([0_u8; 32], [0_u8; 32], [0_u8; 32]);

        key.derive_key(Purpose::GitToken, &mut okm).unwrap();
        key.derive_key(Purpose::Env, &mut env).unwrap();
        key.derive_key(Purpose::Totp, &mut totp).unwrap();

        assert_eq!(okm.to_vec(), unhex(GIT_TOKEN_KEY_1));
        assert_ne!(okm, env);
        assert_ne!(okm, totp);
    }
}
