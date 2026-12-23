//! Sealing and opening the credentials of DNS providers (ADR 0042), in the
//! same format version 1 as env vars:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (1 to 4096 bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is derived with its own HKDF `info`, `rakitra dns-provider
//! v1`, and the associated data is `header ‖ "rakitra dns-provider v1" ‖
//! 0x00 ‖ directory URL`: credentials open only for the provider they
//! were made for, and never as another kind of secret.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::{DnsProviderId, failpoint};
use zeroize::{Zeroize, Zeroizing};

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, NONCE_LEN, TAG_LEN, header, split_header};
use crate::keyring::{DNS_PROVIDER_CONTEXT, Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The longest credentials text, as JSON, in bytes.
pub const MAX_DNS_PROVIDER_LEN: usize = 4 * 1024;

/// The length of sealed credentials of one byte.
pub const MIN_SEALED_DNS_PROVIDER_LEN: usize = MIN_SEALED_LEN + 1;

/// The length of sealed credentials of [`MAX_DNS_PROVIDER_LEN`] bytes.
pub const MAX_SEALED_DNS_PROVIDER_LEN: usize = MIN_SEALED_LEN + MAX_DNS_PROVIDER_LEN;

impl Keyring {
    /// Seals `json`, the credentials of the ACME account at `directory`, with the
    /// active key and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidDnsProvider`] for an empty text or one over
    /// [`MAX_DNS_PROVIDER_LEN`] bytes, [`CryptoError::Random`] when the
    /// random source fails, and [`CryptoError::Encrypt`].
    pub fn seal_dns_provider(
        &self,
        provider: DnsProviderId,
        json: &Zeroizing<String>,
    ) -> Result<Vec<u8>, CryptoError> {
        if !(1..=MAX_DNS_PROVIDER_LEN).contains(&json.len()) {
            return Err(CryptoError::InvalidDnsProvider);
        }
        let (id, cipher) = self.active_cipher(Purpose::DnsProvider);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place; wiped if encrypting fails while it still
        // holds the credentials.
        let mut body = Zeroizing::new(json.as_bytes().to_vec());
        let aad = associated_data(header, provider);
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
    /// provider.
    pub fn open_dns_provider(
        &self,
        provider: DnsProviderId,
        sealed: &[u8],
    ) -> Result<Zeroizing<String>, CryptoError> {
        // The size is checked before the key is looked up, as for env vars.
        if !(MIN_SEALED_DNS_PROVIDER_LEN..=MAX_SEALED_DNS_PROVIDER_LEN).contains(&sealed.len()) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, rest) = split_header(sealed)?;
        let (nonce, rest) = rest
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let (body, tag) = rest
            .split_last_chunk::<TAG_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let cipher = self.cipher(id, Purpose::DnsProvider)?;
        let aad = associated_data(*header, provider);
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
/// provider.
fn associated_data(header: [u8; HEADER_LEN], provider: DnsProviderId) -> Vec<u8> {
    [
        header.as_slice(),
        DNS_PROVIDER_CONTEXT,
        &[0],
        provider.to_string().as_bytes(),
    ]
    .concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::{AppId, EnvVarName};
    use secrecy::SecretString;

    use super::*;
    use crate::keyring::tests::counting;

    const ONE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01";
    const TWO: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e02";
    const JSON: &str = "{\"token\":\"secret\"}";

    fn id(text: &str) -> DnsProviderId {
        text.parse().unwrap()
    }

    fn json(text: &str) -> Zeroizing<String> {
        Zeroizing::new(text.to_owned())
    }

    fn ring(ids: &[u32]) -> Keyring {
        Keyring::new(ids.iter().map(|&n| counting(n))).unwrap()
    }

    #[test]
    fn sealed_credentials_open_back_with_a_fresh_nonce_each_time() {
        let ring = ring(&[1, 2]);
        let longest = "k".repeat(MAX_DNS_PROVIDER_LEN);

        for text in [JSON, "x", longest.as_str()] {
            let one = ring.seal_dns_provider(id(ONE), &json(text)).unwrap();
            let two = ring.seal_dns_provider(id(ONE), &json(text)).unwrap();

            assert_ne!(one, two);
            assert_eq!(one.len(), MIN_SEALED_LEN + text.len());
            assert_eq!(&one[..5], &[1, 0, 0, 0, 2], "sealed with the active key");
            assert_eq!(&*ring.open_dns_provider(id(ONE), &one).unwrap(), text);
        }
        assert_eq!(MIN_SEALED_DNS_PROVIDER_LEN, 46);
        assert_eq!(MAX_SEALED_DNS_PROVIDER_LEN, 4_141);
    }

    #[test]
    fn empty_or_too_long_credentials_are_not_sealed() {
        let ring = ring(&[1]);

        for text in [String::new(), "k".repeat(MAX_DNS_PROVIDER_LEN + 1)] {
            assert!(matches!(
                ring.seal_dns_provider(id(ONE), &json(&text)),
                Err(CryptoError::InvalidDnsProvider)
            ));
        }
    }

    #[test]
    fn credentials_open_only_for_their_provider_and_never_as_another_secret() {
        let ring = ring(&[1]);
        let sealed = ring.seal_dns_provider(id(ONE), &json("token")).unwrap();
        let name: EnvVarName = "TOKEN".parse().unwrap();
        let app: AppId = ONE.parse().unwrap();

        assert!(matches!(
            ring.open_dns_provider(id(TWO), &sealed),
            Err(CryptoError::Tampered)
        ));
        assert!(matches!(
            ring.open_env(app, &name, &sealed),
            Err(CryptoError::Tampered)
        ));
        let env = ring
            .seal_env(app, &name, &SecretString::from(JSON))
            .unwrap();
        let account = ring
            .seal_acme_account("https://acme.example/directory", &json(JSON))
            .unwrap();
        for other in [env, account] {
            assert!(matches!(
                ring.open_dns_provider(id(ONE), &other),
                Err(CryptoError::Tampered)
            ));
        }
    }

    #[test]
    fn an_older_key_still_opens_and_a_missing_one_is_named() {
        let sealed = ring(&[1]).seal_dns_provider(id(ONE), &json(JSON)).unwrap();

        assert!(ring(&[1, 2]).open_dns_provider(id(ONE), &sealed).is_ok());
        assert!(matches!(
            ring(&[2]).open_dns_provider(id(ONE), &sealed),
            Err(CryptoError::UnknownKey { .. })
        ));
    }

    #[test]
    fn bytes_that_are_not_sealed_credentials_are_malformed_or_tampered() {
        let ring = ring(&[1]);
        let sealed = ring.seal_dns_provider(id(ONE), &json(JSON)).unwrap();

        for short in [&sealed[..45], &[][..]] {
            assert!(matches!(
                ring.open_dns_provider(id(ONE), short),
                Err(CryptoError::Malformed)
            ));
        }
        let long = vec![1_u8; MAX_SEALED_DNS_PROVIDER_LEN + 1];
        assert!(matches!(
            ring.open_dns_provider(id(ONE), &long),
            Err(CryptoError::Malformed)
        ));
        for at in [0, 10, sealed.len() - 1] {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert!(ring.open_dns_provider(id(ONE), &changed).is_err(), "{at}");
        }
    }
}
