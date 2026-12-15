//! Sealing and opening secrets of a fixed length `N`, bound to one subject
//! (a user or an app id), in format version 1:
//!
//! ```text
//! version (0x01) ‖ key id (4 bytes, big-endian) ‖ nonce (24 bytes)
//!   ‖ ciphertext (N bytes) ‖ tag (16 bytes)
//! ```
//!
//! The key is the one derived for the purpose, and the associated data is
//! `header ‖ context ‖ 0x00 ‖ subject`, where the context is the purpose's
//! HKDF `info`: a sealed secret opens only for its own purpose and
//! subject. TOTP secrets (ADR 0008, amendment 2.1b) and webhook secrets
//! (ADR 0014) are sealed this way.

use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rakitra_core::failpoint;
use secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, NONCE_LEN, TAG_LEN, header, split_header};
use crate::keyring::{Purpose, fill_random};
use crate::{CryptoError, Keyring};

/// The length of a sealed secret of `n` bytes.
pub(crate) const fn sealed_len(n: usize) -> usize {
    match MIN_SEALED_LEN.checked_add(n) {
        Some(len) => len,
        None => usize::MAX,
    }
}

impl Keyring {
    /// Seals `secret` for `purpose` and `subject` with the active key and a
    /// fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the random source fails, and
    /// [`CryptoError::Encrypt`].
    pub(crate) fn seal_fixed<const N: usize>(
        &self,
        purpose: Purpose,
        subject: &str,
        secret: &[u8; N],
    ) -> Result<Vec<u8>, CryptoError> {
        let (id, cipher) = self.active_cipher(purpose);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        // Encrypted in place, in a buffer that wipes itself if encrypting
        // fails while it still holds the secret. Copied straight into the
        // heap, so no copy is left on the stack.
        let mut body = SecretBox::new(Box::new([0_u8; N]));
        body.expose_secret_mut().copy_from_slice(secret);
        let aad = associated_data(header, purpose, subject);
        let tag = cipher.encrypt_inout_detached(
            &nonce,
            &aad,
            body.expose_secret_mut().as_mut_slice().into(),
        );
        let tag = failpoint::inject("crypto.encrypt", tag, || chacha20poly1305::Error)
            .map_err(|_| CryptoError::Encrypt)?;
        let mut sealed = Vec::with_capacity(sealed_len(N));
        sealed.extend_from_slice(&header);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(body.expose_secret());
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    /// Opens `sealed`, a secret of `N` bytes sealed for `purpose` and
    /// `subject`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed secret of
    /// `N` bytes in version 1, [`CryptoError::UnknownKey`] when its key is
    /// not held, and [`CryptoError::Tampered`] when it was changed or
    /// belongs to another purpose or subject.
    pub(crate) fn open_fixed<const N: usize>(
        &self,
        purpose: Purpose,
        subject: &str,
        sealed: &[u8],
    ) -> Result<SecretBox<[u8; N]>, CryptoError> {
        // The size is checked before the key is looked up, as for env vars;
        // past it every part has its place.
        if sealed.len() != sealed_len(N) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, rest) = split_header(sealed)?;
        // Read in order, nonce, ciphertext and tag, with no offsets to get
        // wrong; the length above says every part is there.
        let mut bytes = rest.iter().copied();
        let nonce: [u8; NONCE_LEN] = std::array::from_fn(|_| bytes.next().unwrap_or_default());
        // Decrypted in place, in a buffer that wipes itself.
        let mut plain = SecretBox::new(Box::new([0_u8; N]));
        for (slot, byte) in plain.expose_secret_mut().iter_mut().zip(&mut bytes) {
            *slot = byte;
        }
        let tag: [u8; TAG_LEN] = std::array::from_fn(|_| bytes.next().unwrap_or_default());
        let cipher = self.cipher(id, purpose)?;
        let aad = associated_data(*header, purpose, subject);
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

/// The associated data binding a sealed secret to its header, purpose and
/// subject.
fn associated_data(header: [u8; HEADER_LEN], purpose: Purpose, subject: &str) -> Vec<u8> {
    [
        header.as_slice(),
        purpose.context(),
        &[0],
        subject.as_bytes(),
    ]
    .concat()
}
