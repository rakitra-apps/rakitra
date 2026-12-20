//! Sealing and opening the private keys of certificates (ADR 0018), in the
//! same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 16384 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra certificate-key
//! v1`, and the associated data is `header ‖ "rakitra certificate-key v1" ‖
//! 0x00 ‖ domain id`: a sealed private key opens only for its own domain,
//! and never as another kind of secret.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{DomainId, failpoint};
use zeroize::{Zeroize, Zeroizing};

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, NONCE_LEN, TAG_LEN, header, split_header};
use crate::keyring::{CERTIFICATE_KEY_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The longest private key, as PEM, in bytes.
pub const MAX_CERTIFICATE_KEY_LEN: usize = 16 * 1024;

/// The length of a sealed private key of one byte.
pub const MIN_SEALED_CERTIFICATE_KEY_LEN: usize = MIN_SEALED_LEN + 1;

/// The length of a sealed private key of [`MAX_CERTIFICATE_KEY_LEN`] bytes.
pub const MAX_SEALED_CERTIFICATE_KEY_LEN: usize = MIN_SEALED_LEN + MAX_CERTIFICATE_KEY_LEN;

impl Keyring {
    /// Seals `pem`, the private key of a certificate of `domain`, with the
    /// active key and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidCertificateKey`] for an empty text or one over
    /// [`MAX_CERTIFICATE_KEY_LEN`] bytes, [`CryptoError::Random`] when the
    /// random source fails, and [`CryptoError::Encrypt`].
    pub fn seal_certificate_key(
        &self,
        domain: DomainId,
        pem: &Zeroizing<String>,
    ) -> Result<Vec<u8>, CryptoError> {
        if !(1..=MAX_CERTIFICATE_KEY_LEN).contains(&pem.len()) {
            return Err(CryptoError::InvalidCertificateKey);
        }
        let (id, cipher) = self.active_cipher(Purpose::CertificateKey);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the private key.
        let mut body = Zeroizing::new(pem.as_bytes().to_vec());
        let aad = associated_data(header, domain);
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

    /// Opens `sealed`, the private key of a certificate of `domain`, as PEM.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed private
    /// key of version 1, or that open to something that is not text,
    /// [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed or belongs to another
    /// domain.
    pub fn open_certificate_key(
        &self,
        domain: DomainId,
        sealed: &[u8],
    ) -> Result<Zeroizing<String>, CryptoError> {
        // The size is checked before the key is looked up, as for env vars.
        if !(MIN_SEALED_CERTIFICATE_KEY_LEN..=MAX_SEALED_CERTIFICATE_KEY_LEN)
            .contains(&sealed.len())
        {
            return Err(CryptoError::Malformed);
        }
        let (id, header, rest) = split_header(sealed)?;
        let (nonce, rest) = rest
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let (body, tag) = rest
            .split_last_chunk::<TAG_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let cipher = self.cipher(id, Purpose::CertificateKey)?;
        let aad = associated_data(*header, domain);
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

/// The associated data binding a sealed private key to its header and
/// domain.
fn associated_data(header: [u8; HEADER_LEN], domain: DomainId) -> Vec<u8> {
    let domain = domain.to_string();
    [
        header.as_slice(),
        CERTIFICATE_KEY_CONTEXT,
        &[0],
        domain.as_bytes(),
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

    const DOMAIN: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04";
    const OTHER_DOMAIN: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e05";

    /// The certificate key of `counting(1)`, computed independently with
    /// Python's hmac and hashlib (RFC 5869, no salt, info "rakitra
    /// certificate-key v1").
    const CERTIFICATE_KEY_1: &str =
        "81933ac120d87981b14f38703f78061397e3a4238ea2adc6549f4beed7bd2f73";

    /// Any text will do: this crate does not read PEM.
    const PEM: &str = "the private key\nas text\n";

    fn domain(text: &str) -> DomainId {
        text.parse().unwrap()
    }

    fn pem(text: &str) -> Zeroizing<String> {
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
    fn by_hand(key_id: u32, for_domain: &str, plain: &[u8]) -> Vec<u8> {
        let key_bytes = unhex(CERTIFICATE_KEY_1);
        let key: &Key = key_bytes.as_slice().try_into().unwrap();
        let cipher = XChaCha20Poly1305::new(key);
        let nonce: [u8; 24] = std::array::from_fn(|at| u8::try_from(at).unwrap());
        let mut header = vec![1];
        header.extend_from_slice(&key_id.to_be_bytes());
        let mut aad = header.clone();
        aad.extend_from_slice(b"rakitra certificate-key v1\0");
        aad.extend_from_slice(for_domain.as_bytes());
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_inout_detached(&XNonce::from(nonce), &aad, body.as_mut_slice().into())
            .unwrap();
        [header, nonce.to_vec(), body, tag.to_vec()].concat()
    }

    fn opens(ring: &Keyring, sealed: &[u8]) -> Result<String, CryptoError> {
        ring.open_certificate_key(domain(DOMAIN), sealed)
            .map(|pem| pem.to_string())
    }

    #[test]
    fn a_key_sealed_as_documented_opens() {
        let sealed = by_hand(1, DOMAIN, PEM.as_bytes());

        assert_eq!(opens(&ring(&[1]), &sealed).unwrap(), PEM);
    }

    #[test]
    fn a_sealed_key_opens_back_with_a_fresh_nonce_each_time() {
        let ring = ring(&[1, 2]);
        let longest = "k".repeat(MAX_CERTIFICATE_KEY_LEN);

        for text in [PEM, "x", longest.as_str()] {
            let one = ring
                .seal_certificate_key(domain(DOMAIN), &pem(text))
                .unwrap();
            let two = ring
                .seal_certificate_key(domain(DOMAIN), &pem(text))
                .unwrap();

            assert_ne!(one, two);
            assert_eq!(one.len(), MIN_SEALED_LEN + text.len());
            assert_eq!(&one[..5], &[1, 0, 0, 0, 2], "sealed with the active key");
            assert_eq!(opens(&ring, &one).unwrap(), text);
            assert_eq!(opens(&ring, &two).unwrap(), text);
        }
        assert_eq!(MIN_SEALED_CERTIFICATE_KEY_LEN, 46);
        assert_eq!(MAX_SEALED_CERTIFICATE_KEY_LEN, 16_429);
    }

    #[test]
    fn an_empty_or_too_long_key_is_not_sealed() {
        let ring = ring(&[1]);

        for text in [String::new(), "k".repeat(MAX_CERTIFICATE_KEY_LEN + 1)] {
            let error = ring
                .seal_certificate_key(domain(DOMAIN), &pem(&text))
                .unwrap_err();
            assert!(
                matches!(error, CryptoError::InvalidCertificateKey),
                "{error:?}"
            );
        }
    }

    #[test]
    fn a_key_opens_only_for_its_domain_and_never_as_another_secret() {
        let ring = ring(&[1]);
        let sealed = ring
            .seal_certificate_key(domain(DOMAIN), &pem("token"))
            .unwrap();
        let name: EnvVarName = "TOKEN".parse().unwrap();
        let app: AppId = DOMAIN.parse().unwrap();

        assert!(matches!(
            ring.open_certificate_key(domain(OTHER_DOMAIN), &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_env(app, &name, &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_git_token(app, &sealed),
            Err(CryptoError::Tampered)
        ));
        // And the other way round.
        let env = ring.seal_env(app, &name, &SecretString::from(PEM)).unwrap();
        let token = ring.seal_git_token(app, &"token".parse().unwrap()).unwrap();
        for other in [env, token] {
            assert!(matches!(
                ring.open_certificate_key(domain(DOMAIN), &other),
                Err(CryptoError::Tampered)
            ));
        }
    }

    #[test]
    fn an_older_key_still_opens_and_a_missing_one_is_named() {
        let sealed = by_hand(1, DOMAIN, PEM.as_bytes());

        assert_eq!(opens(&ring(&[1, 2]), &sealed).unwrap(), PEM);
        assert!(matches!(
            ring(&[2]).open_certificate_key(domain(DOMAIN), &sealed),
            Err(CryptoError::UnknownKey { id: found }) if found == id(1)
        ));
    }

    #[test]
    fn bytes_not_shaped_like_a_sealed_key_are_malformed() {
        let ring = ring(&[1]);
        let sealed = by_hand(1, DOMAIN, PEM.as_bytes());
        let empty = by_hand(1, DOMAIN, b"");
        // Key 9 is not held: the size is refused before it is looked up.
        let too_long = by_hand(9, DOMAIN, &vec![b'a'; MAX_CERTIFICATE_KEY_LEN + 1]);
        let mut other_version = sealed.clone();
        other_version[0] = 2;
        let mut key_zero = sealed.clone();
        key_zero[1..5].copy_from_slice(&[0; 4]);
        let not_text = by_hand(1, DOMAIN, b"\xff\xfe");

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
                    ring.open_certificate_key(domain(DOMAIN), bad),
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
        let sealed = by_hand(1, DOMAIN, PEM.as_bytes());

        for at in 5..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 0x01;
            assert!(
                matches!(
                    ring.open_certificate_key(domain(DOMAIN), &changed),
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
            .derive_key(Purpose::CertificateKey, &mut okm)
            .unwrap();

        assert_eq!(okm.to_vec(), unhex(CERTIFICATE_KEY_1));
    }
}
