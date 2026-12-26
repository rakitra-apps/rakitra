//! Sealing and opening env var values (ADR 0008, format version 1):
//!
//! ```text
//! version (1 byte, 0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext ‖ tag (16 bytes)
//! ```
//!
//! The associated data is `header ‖ "rakitra env-var v1" ‖ 0x00 ‖ app id ‖
//! 0x00 ‖ name`, so the header, the app and the name are all authenticated.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{AppId, EnvVarName, failpoint};
use secrecy::{ExposeSecret, SecretString};
use zeroize::{Zeroize, Zeroizing};

use crate::keyring::{ENV_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, KeyId, Keyring};

/// The format version this build writes and reads.
const VERSION: u8 = 1;

/// Version byte and key id.
pub(crate) const HEADER_LEN: usize = 5;

/// The nonce of `XChaCha20`.
pub(crate) const NONCE_LEN: usize = 24;

/// The tag of `Poly1305`.
pub(crate) const TAG_LEN: usize = 16;

/// The longest env var value, in bytes. Linux allows 128 KiB per string.
pub const MAX_ENV_VALUE_LEN: usize = 65_536;

/// The length of a sealed empty value: header, nonce and tag.
pub const MIN_SEALED_LEN: usize = HEADER_LEN + NONCE_LEN + TAG_LEN;

/// The length of a sealed value of [`MAX_ENV_VALUE_LEN`] bytes.
pub const MAX_SEALED_LEN: usize = MIN_SEALED_LEN + MAX_ENV_VALUE_LEN;

impl Keyring {
    /// Seals `value`, the env var `name` of `app`, with the active key.
    /// Each call draws a new random nonce, so sealing one value twice gives
    /// two different results.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidValue`] for a value with NUL or over
    /// [`MAX_ENV_VALUE_LEN`] bytes, [`CryptoError::Random`] when the random
    /// source fails, and [`CryptoError::Encrypt`].
    pub fn seal_env(
        &self,
        app: AppId,
        name: &EnvVarName,
        value: &SecretString,
    ) -> Result<Vec<u8>, CryptoError> {
        let plain = value.expose_secret().as_bytes();
        if plain.len() > MAX_ENV_VALUE_LEN || plain.contains(&0) {
            return Err(CryptoError::InvalidValue);
        }
        let (id, cipher) = self.active_cipher(Purpose::Env);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the plaintext.
        let mut body = Zeroizing::new(plain.to_vec());
        let aad = associated_data(header, app, name);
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

    /// Opens `sealed`, the env var `name` of `app`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a version 1 sealed
    /// value, [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// app or name.
    pub fn open_env(
        &self,
        app: AppId,
        name: &EnvVarName,
        sealed: &[u8],
    ) -> Result<SecretString, CryptoError> {
        // Every size is checked before the key is looked up, so bytes that
        // cannot be a sealed value are `Malformed` whatever key they name.
        let (id, header, nonce, body, tag) = split_sealed(sealed)?;
        if body.len() > MAX_ENV_VALUE_LEN {
            return Err(CryptoError::Malformed);
        }
        let cipher = self.cipher(id, Purpose::Env)?;
        let aad = associated_data(*header, app, name);
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad,
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        // Authentic, so sealed by a keyring with these rules; checked again
        // all the same.
        if plain.contains(&0) {
            return Err(CryptoError::Malformed);
        }
        match String::from_utf8(std::mem::take(&mut *plain)) {
            Ok(text) => Ok(SecretString::from(text)),
            Err(error) => {
                error.into_bytes().zeroize();
                Err(CryptoError::Malformed)
            }
        }
    }
}

/// The id of the key that sealed `sealed`, read from its header without
/// opening it. Rotation uses this to find values sealed with an old key.
///
/// # Errors
///
/// [`CryptoError::Malformed`] for bytes that do not start with a version 1
/// header naming a key.
pub fn sealed_key_id(sealed: &[u8]) -> Result<KeyId, CryptoError> {
    split_header(sealed).map(|(id, _, _)| id)
}

/// The header for key `id`.
pub(crate) fn header(id: KeyId) -> [u8; HEADER_LEN] {
    let [a, b, c, d] = id.get().to_be_bytes();
    [VERSION, a, b, c, d]
}

/// The key id, the header and what follows it.
pub(crate) fn split_header(
    sealed: &[u8],
) -> Result<(KeyId, &[u8; HEADER_LEN], &[u8]), CryptoError> {
    let (header, rest) = sealed
        .split_first_chunk::<HEADER_LEN>()
        .ok_or(CryptoError::Malformed)?;
    let [version, a, b, c, d] = *header;
    if version != VERSION {
        return Err(CryptoError::Malformed);
    }
    let id = KeyId::new(u32::from_be_bytes([a, b, c, d])).ok_or(CryptoError::Malformed)?;
    Ok((id, header, rest))
}

/// A sealed value cut into key id, header, nonce, body and tag.
pub(crate) type Sealed<'a> = (
    KeyId,
    &'a [u8; HEADER_LEN],
    &'a [u8; NONCE_LEN],
    &'a [u8],
    &'a [u8; TAG_LEN],
);

/// Cuts a sealed value into its parts.
///
/// # Errors
///
/// [`CryptoError::Malformed`] for a header that is not ours or a value too
/// short to hold a nonce and a tag.
pub(crate) fn split_sealed(sealed: &[u8]) -> Result<Sealed<'_>, CryptoError> {
    let (id, header, rest) = split_header(sealed)?;
    let (nonce, rest) = rest
        .split_first_chunk::<NONCE_LEN>()
        .ok_or(CryptoError::Malformed)?;
    let (body, tag) = rest
        .split_last_chunk::<TAG_LEN>()
        .ok_or(CryptoError::Malformed)?;
    Ok((id, header, nonce, body, tag))
}

/// The associated data binding a sealed value to its header, app and name.
fn associated_data(header: [u8; HEADER_LEN], app: AppId, name: &EnvVarName) -> Vec<u8> {
    let app = app.to_string();
    [
        header.as_slice(),
        ENV_CONTEXT,
        &[0],
        app.as_bytes(),
        &[0],
        name.as_str().as_bytes(),
    ]
    .concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305};
    use proptest::prelude::*;

    use super::*;
    use crate::keyring::tests::{counting, id};

    const APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04";
    const OTHER_APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e05";

    /// The env var key of `counting(1)`, computed with Python (see the
    /// keyring tests).
    const ENV_KEY_1: &str = "3cc9aa5a42f3d9b1f37c6166479196ff270db37d46878a8b68ce3a62cbd39592";

    /// A value sealed by format version 1: key 1 (`counting`), nonce
    /// 0, 1, …, 23, app `APP`, name `DATABASE_URL`, value
    /// `postgres://u:p@db/app`. Changing the format breaks this test; a new
    /// format gets a new version instead.
    const SEALED_V1: &str = "0100000001000102030405060708090a0b0c0d0e0f10111213141516176676d3393b261bcf21913f27193d7bf8ad32dad2e240fa0eb938eaeff7bf4f7d8eebb60509";

    fn app() -> AppId {
        APP.parse().unwrap()
    }

    fn name(text: &str) -> EnvVarName {
        text.parse().unwrap()
    }

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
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

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().fold(String::new(), |mut text, byte| {
            std::fmt::Write::write_fmt(&mut text, format_args!("{byte:02x}")).unwrap();
            text
        })
    }

    /// `a + b`, for sizes in tests (the crate denies unchecked arithmetic).
    fn plus(a: usize, b: usize) -> usize {
        a.checked_add(b).unwrap()
    }

    /// `plain` sealed the way format 1 says, built here from its parts with
    /// the bare cipher, not through `seal_env`.
    fn by_hand(key_id: u32, nonce: [u8; 24], app: &str, name: &str, plain: &[u8]) -> Vec<u8> {
        let key_bytes = unhex(ENV_KEY_1);
        let key: &Key = key_bytes.as_slice().try_into().unwrap();
        let cipher = XChaCha20Poly1305::new(key);
        let mut header = vec![1];
        header.extend_from_slice(&key_id.to_be_bytes());
        let mut aad = header.clone();
        aad.extend_from_slice(b"rakitra env-var v1\0");
        aad.extend_from_slice(app.as_bytes());
        aad.push(0);
        aad.extend_from_slice(name.as_bytes());
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .unwrap();
        [header, nonce.to_vec(), body, tag.to_vec()].concat()
    }

    fn open(ring: &Keyring, sealed: &[u8]) -> Result<String, CryptoError> {
        ring.open_env(app(), &name("DATABASE_URL"), sealed)
            .map(|value| value.expose_secret().to_owned())
    }

    fn counting_nonce() -> [u8; 24] {
        std::array::from_fn(|at| u8::try_from(at).unwrap())
    }

    #[test]
    fn version_1_is_as_written_and_still_opens() {
        let sealed = by_hand(
            1,
            counting_nonce(),
            APP,
            "DATABASE_URL",
            b"postgres://u:p@db/app",
        );

        assert_eq!(hex(&sealed), SEALED_V1);
        assert_eq!(open(&ring(&[1]), &sealed).unwrap(), "postgres://u:p@db/app");
        assert_eq!(sealed_key_id(&sealed).unwrap(), id(1));
    }

    #[test]
    fn values_round_trip_through_seal_and_open() {
        let ring = ring(&[1]);
        let long = "x".repeat(MAX_ENV_VALUE_LEN);
        for value in [
            "",
            "a",
            "postgres://u:p@db/app",
            "ünïcødé 🔑 ‍",
            long.as_str(),
        ] {
            let sealed = ring
                .seal_env(app(), &name("DATABASE_URL"), &secret(value))
                .unwrap();
            assert_eq!(sealed.len(), plus(MIN_SEALED_LEN, value.len()));
            assert_eq!(open(&ring, &sealed).unwrap(), value);
        }
        assert_eq!(MIN_SEALED_LEN, 45);
        assert_eq!(MAX_SEALED_LEN, 65_581);
    }

    #[test]
    fn a_sealed_value_starts_with_version_and_active_key() {
        let ring = ring(&[1, 258]);

        let sealed = ring.seal_env(app(), &name("A"), &secret("v")).unwrap();

        assert_eq!(sealed.get(..5).unwrap(), [1, 0, 0, 1, 2]);
        assert_eq!(sealed_key_id(&sealed).unwrap(), id(258));
    }

    #[test]
    fn sealing_twice_gives_different_bytes() {
        let ring = ring(&[1]);
        let a = ring.seal_env(app(), &name("A"), &secret("same")).unwrap();
        let b = ring.seal_env(app(), &name("A"), &secret("same")).unwrap();

        assert_ne!(a, b);
        assert_ne!(a.get(5..29), b.get(5..29), "fresh nonce");
    }

    #[test]
    fn values_too_long_or_with_nul_are_refused() {
        let ring = ring(&[1]);
        let too_long = "x".repeat(plus(MAX_ENV_VALUE_LEN, 1));
        for value in [too_long.as_str(), "a\0b", "\0", "end\0"] {
            let error = ring
                .seal_env(app(), &name("A"), &secret(value))
                .unwrap_err();
            assert!(matches!(error, CryptoError::InvalidValue), "{error:?}");
        }
    }

    #[test]
    fn a_value_moved_to_another_app_or_name_does_not_open() {
        let ring = ring(&[1]);
        let sealed = ring
            .seal_env(app(), &name("DATABASE_URL"), &secret("secret"))
            .unwrap();

        let elsewhere = [
            (OTHER_APP.parse().unwrap(), name("DATABASE_URL")),
            (app(), name("DATABASE_URI")),
            (app(), name("DATABASE_URL_")),
            (app(), name("database_url")),
        ];
        for (other_app, other_name) in elsewhere {
            let error = ring.open_env(other_app, &other_name, &sealed).unwrap_err();
            assert!(
                matches!(error, CryptoError::Tampered),
                "{other_name}: {error:?}"
            );
        }
    }

    #[test]
    fn every_changed_byte_is_caught() {
        let ring = ring(&[1]);
        let sealed = ring
            .seal_env(
                app(),
                &name("DATABASE_URL"),
                &secret("postgres://u:p@db/app"),
            )
            .unwrap();

        for at in 0..sealed.len() {
            for flip in [0x01_u8, 0x80] {
                let mut changed = sealed.clone();
                *changed.get_mut(at).unwrap() ^= flip;
                let error = open(&ring, &changed).unwrap_err();
                let expected = match at {
                    // The version byte.
                    0 => matches!(error, CryptoError::Malformed),
                    // The key id is now 0, which is no key, or names a
                    // key not held.
                    1..=4 if changed.get(1..5) == Some(&[0, 0, 0, 0][..]) => {
                        matches!(error, CryptoError::Malformed)
                    }
                    1..=4 => matches!(error, CryptoError::UnknownKey { .. }),
                    // Nonce, ciphertext and tag.
                    _ => matches!(error, CryptoError::Tampered),
                };
                assert!(expected, "byte {at} ^ {flip:#x}: {error:?}");
            }
        }
    }

    #[test]
    fn a_value_is_cut_into_its_parts_or_refused() {
        let mut bytes = vec![VERSION, 0, 0, 0, 1];
        bytes.extend_from_slice(&[7; NONCE_LEN]);
        bytes.extend_from_slice(b"body");
        bytes.extend_from_slice(&[9; TAG_LEN]);
        let (id, header, nonce, body, tag) = split_sealed(&bytes).unwrap();
        assert_eq!(id.get(), 1);
        assert_eq!(header, &[VERSION, 0, 0, 0, 1]);
        assert_eq!(nonce, &[7; NONCE_LEN]);
        assert_eq!(body, b"body");
        assert_eq!(tag, &[9; TAG_LEN]);
        // A header only, a header and part of a nonce, and a nonce without a tag.
        for len in [
            HEADER_LEN,
            HEADER_LEN + 5,
            HEADER_LEN + NONCE_LEN + TAG_LEN - 1,
        ] {
            assert!(
                matches!(split_sealed(&bytes[..len]), Err(CryptoError::Malformed)),
                "{len}"
            );
        }
    }

    #[test]
    fn short_or_oversized_bytes_are_malformed() {
        let ring = ring(&[1]);
        let sealed = ring
            .seal_env(app(), &name("DATABASE_URL"), &secret(""))
            .unwrap();
        for len in 0..MIN_SEALED_LEN {
            let error = open(&ring, sealed.get(..len).unwrap()).unwrap_err();
            assert!(matches!(error, CryptoError::Malformed), "{len}: {error:?}");
        }
        let mut oversized = vec![0; plus(MAX_SEALED_LEN, 1)];
        oversized.splice(..5, [1, 0, 0, 0, 1]);
        let error = open(&ring, &oversized).unwrap_err();
        assert!(matches!(error, CryptoError::Malformed), "{error:?}");
        // One byte less is the largest size that may be authentic: it is
        // tried, and fails as tampered.
        oversized.pop();
        let error = open(&ring, &oversized).unwrap_err();
        assert!(matches!(error, CryptoError::Tampered), "{error:?}");
    }

    #[test]
    fn other_versions_and_key_zero_are_malformed() {
        let ring = ring(&[1]);
        let mut sealed = ring
            .seal_env(app(), &name("DATABASE_URL"), &secret("v"))
            .unwrap();
        for version in [0, 2, 0xff] {
            *sealed.first_mut().unwrap() = version;
            assert!(matches!(open(&ring, &sealed), Err(CryptoError::Malformed)));
            assert!(matches!(
                sealed_key_id(&sealed),
                Err(CryptoError::Malformed)
            ));
        }
        let zero = [1, 0, 0, 0, 0];
        assert!(matches!(sealed_key_id(&zero), Err(CryptoError::Malformed)));
        assert!(matches!(
            sealed_key_id(&[1, 0, 0]),
            Err(CryptoError::Malformed)
        ));
        assert_eq!(sealed_key_id(&[1, 0, 0, 0, 7]).unwrap(), id(7));
    }

    #[test]
    fn a_wrong_size_is_malformed_even_for_an_unknown_key() {
        let ring = ring(&[1]);
        let mut oversized = vec![0; plus(MAX_SEALED_LEN, 1)];
        oversized.splice(..5, [1, 0, 0, 0, 9]);

        for sealed in [&[1, 0, 0, 0, 9][..], &[1, 0, 0, 0, 9, 0, 0], &oversized] {
            let error = open(&ring, sealed).unwrap_err();
            assert!(matches!(error, CryptoError::Malformed), "{error:?}");
        }
    }

    #[test]
    fn a_value_needs_the_key_that_sealed_it() {
        let sealed = ring(&[1])
            .seal_env(app(), &name("DATABASE_URL"), &secret("v"))
            .unwrap();

        let error = open(&ring(&[2]), &sealed).unwrap_err();

        assert!(
            matches!(error, CryptoError::UnknownKey { id: found } if found == id(1)),
            "{error:?}"
        );
        assert_eq!(error.to_string(), "encryption key 1 is not loaded");
    }

    #[test]
    fn after_rotation_old_values_open_and_new_ones_use_the_new_key() {
        let old = ring(&[1])
            .seal_env(app(), &name("DATABASE_URL"), &secret("old"))
            .unwrap();
        let rotated = ring(&[1, 2]);

        assert_eq!(open(&rotated, &old).unwrap(), "old");
        let new = rotated
            .seal_env(app(), &name("DATABASE_URL"), &secret("new"))
            .unwrap();
        assert_eq!(sealed_key_id(&new).unwrap(), id(2));
        assert_eq!(open(&rotated, &new).unwrap(), "new");
    }

    #[test]
    fn keys_with_other_bytes_do_not_open_each_others_values() {
        let mut other = [9_u8; 32];
        other[0] = 1;
        let sealed = ring(&[1])
            .seal_env(app(), &name("DATABASE_URL"), &secret("v"))
            .unwrap();
        let impostor =
            Keyring::new([crate::MasterKey::from_bytes(id(1), &other).unwrap()]).unwrap();

        assert!(matches!(
            open(&impostor, &sealed),
            Err(CryptoError::Tampered)
        ));
    }

    #[test]
    fn authentic_bytes_that_are_not_a_value_are_malformed() {
        // Only a key holder could make these; the checks hold all the same.
        let ring = ring(&[1]);
        for plain in [&b"a\0b"[..], &[0xff, 0xfe], &[0xc3]] {
            let sealed = by_hand(1, counting_nonce(), APP, "DATABASE_URL", plain);
            assert!(
                matches!(open(&ring, &sealed), Err(CryptoError::Malformed)),
                "{plain:?}"
            );
        }
    }

    #[test]
    fn errors_name_the_problem_never_the_data() {
        let cases = [
            (CryptoError::NoKey, "no encryption key was given"),
            (
                CryptoError::DuplicateKey { id: id(3) },
                "encryption key 3 was given twice",
            ),
            (
                CryptoError::KeyLength,
                "an encryption key must be exactly 32 bytes",
            ),
            (
                CryptoError::WeakKey,
                "an encryption key must not be all zeros",
            ),
            (
                CryptoError::UnknownKey { id: id(4) },
                "encryption key 4 is not loaded",
            ),
            (CryptoError::Malformed, "the sealed value is malformed"),
            (
                CryptoError::Tampered,
                "the sealed value does not match its app and name, or was changed",
            ),
            (
                CryptoError::InvalidValue,
                "an env var value must be UTF-8 without NUL, at most 65536 bytes",
            ),
            (
                CryptoError::Random(getrandom::Error::UNEXPECTED),
                "the system random source failed",
            ),
            (CryptoError::Derive, "deriving an encryption key failed"),
            (CryptoError::Encrypt, "encrypting failed"),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
        let random = CryptoError::Random(getrandom::Error::UNEXPECTED);
        assert!(std::error::Error::source(&random).is_some());
    }

    proptest! {
        #[test]
        fn any_value_without_nul_round_trips(value in "[^\\x00]{0,300}") {
            let ring = ring(&[1, 2]);
            let sealed = ring.seal_env(app(), &name("VALUE"), &secret(&value)).unwrap();
            let opened = ring.open_env(app(), &name("VALUE"), &sealed).unwrap();
            prop_assert_eq!(opened.expose_secret(), value.as_str());
        }

        #[test]
        fn any_bytes_open_to_an_error_not_a_panic(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            prop_assert!(open(&ring(&[1]), &bytes).is_err());
        }
    }
}
