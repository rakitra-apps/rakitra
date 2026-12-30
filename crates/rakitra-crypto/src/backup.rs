//! Backups (ADR 0063): the files sent to storage, and the sealed secret key
//! of the storage they go to.
//!
//! A backup file is a header followed by chunks:
//!
//! ```text
//! "RKBK" ‖ version (0x01) ‖ key id (4 bytes, big-endian) ‖ salt (32 bytes)
//! chunk: ciphertext (at most 64 KiB) ‖ tag (16 bytes)
//! ```
//!
//! Every file has its own key, derived with HKDF from the master key's
//! backup key and the salt. The nonce of a chunk is its number ‖ a byte that
//! is 1 for the last chunk ‖ zeros, and the header is the associated data,
//! so a file that was cut short, reordered or spliced does not open.
//!
//! The secret key of the storage is sealed like other secrets, under the
//! HKDF `info` `rakitra backup-target v1`.

use chacha20poly1305::{AeadInOut, Key, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rakitra_core::failpoint;
use secrecy::{ExposeSecret, SecretString};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::env::{HEADER_LEN, MIN_SEALED_LEN, header, split_sealed};
use crate::keyring::{BACKUP_TARGET_CONTEXT, MASTER_KEY_LEN, Purpose, fill_random};
use crate::{CryptoError, KeyId, Keyring};

/// The most bytes of one chunk before encryption.
pub const BACKUP_CHUNK_LEN: usize = 64 * 1024;

/// The bytes a tag adds to each chunk.
pub const BACKUP_TAG_LEN: usize = 16;

/// The first bytes of every backup file.
const MAGIC: &[u8; 4] = b"RKBK";

/// The version of the format.
const VERSION: u8 = 1;

/// The random bytes that make the key of a file.
const SALT_LEN: usize = 32;

/// The length of the header of a backup file.
pub const BACKUP_HEADER_LEN: usize = 4 + 1 + 4 + SALT_LEN;

/// The longest secret key of a storage, in bytes.
pub const MAX_BACKUP_SECRET_LEN: usize = 256;

/// Encrypts or decrypts the chunks of one backup file, in order.
pub struct BackupCipher {
    cipher: Box<XChaCha20Poly1305>,
    header: [u8; BACKUP_HEADER_LEN],
    next: u64,
    done: bool,
}

impl BackupCipher {
    /// The header the file starts with.
    #[must_use]
    pub const fn header(&self) -> &[u8; BACKUP_HEADER_LEN] {
        &self.header
    }

    /// Whether the last chunk has been sealed or opened.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    /// The nonce of the next chunk.
    fn nonce(&self, last: bool) -> XNonce {
        let mut nonce = [0_u8; 24];
        let (number, rest) = nonce.split_at_mut(8);
        number.copy_from_slice(&self.next.to_be_bytes());
        if let Some(flag) = rest.first_mut() {
            *flag = u8::from(last);
        }
        XNonce::from(nonce)
    }

    /// Moves to the chunk after this one.
    fn advance(&mut self, last: bool) -> Result<(), CryptoError> {
        self.next = self.next.checked_add(1).ok_or(CryptoError::Malformed)?;
        self.done = last;
        Ok(())
    }

    /// Encrypts `chunk` in place and appends its tag. `last` marks the end
    /// of the file; every file has exactly one last chunk, which may be
    /// empty.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for a chunk over [`BACKUP_CHUNK_LEN`] or
    /// one after the last, and [`CryptoError::Encrypt`].
    pub fn seal(&mut self, chunk: &mut Vec<u8>, last: bool) -> Result<(), CryptoError> {
        if self.done || chunk.len() > BACKUP_CHUNK_LEN {
            return Err(CryptoError::Malformed);
        }
        let nonce = self.nonce(last);
        let tag =
            self.cipher
                .encrypt_inout_detached(&nonce, &self.header, chunk.as_mut_slice().into());
        let tag = failpoint::inject("crypto.encrypt", tag, || chacha20poly1305::Error)
            .map_err(|_| CryptoError::Encrypt)?;
        chunk.extend_from_slice(&tag);
        self.advance(last)
    }

    /// Decrypts `chunk`, which ends in its tag, in place and removes the
    /// tag.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for a chunk of a length no chunk has or
    /// one after the last, and [`CryptoError::Tampered`] when it was
    /// changed, is in another place or `last` is wrong for it.
    pub fn open(&mut self, chunk: &mut Vec<u8>, last: bool) -> Result<(), CryptoError> {
        let length = chunk
            .len()
            .checked_sub(BACKUP_TAG_LEN)
            .filter(|length| !self.done && *length <= BACKUP_CHUNK_LEN)
            .ok_or(CryptoError::Malformed)?;
        let nonce = self.nonce(last);
        let (body, tag) = chunk.split_at_mut(length);
        let tag: [u8; BACKUP_TAG_LEN] = (&*tag).try_into().map_err(|_| CryptoError::Malformed)?;
        self.cipher
            .decrypt_inout_detached(&nonce, &self.header, body.into(), &Tag::from(tag))
            .map_err(|_| CryptoError::Tampered)?;
        chunk.truncate(length);
        self.advance(last)
    }
}

impl Keyring {
    /// A cipher for a new backup file, under the active key.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the random source fails, and
    /// [`CryptoError::Derive`].
    pub fn backup_encryptor(&self) -> Result<BackupCipher, CryptoError> {
        let mut salt = [0_u8; SALT_LEN];
        fill_random(&mut salt)?;
        let id = self.active();
        let mut header = [0_u8; BACKUP_HEADER_LEN];
        let parts = [MAGIC.as_slice(), &[VERSION], &id.get().to_be_bytes(), &salt].concat();
        header.copy_from_slice(&parts);
        self.backup_cipher(id, header)
    }

    /// A cipher for the backup file that starts with `header`.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not the header of a
    /// backup of version 1, [`CryptoError::UnknownKey`] when its key is not
    /// held, and [`CryptoError::Derive`].
    pub fn backup_decryptor(
        &self,
        header: &[u8; BACKUP_HEADER_LEN],
    ) -> Result<BackupCipher, CryptoError> {
        let id = header
            .strip_prefix(MAGIC)
            .and_then(|rest| rest.strip_prefix(&[VERSION]))
            .and_then(|rest| rest.first_chunk::<4>())
            .and_then(|id| KeyId::new(u32::from_be_bytes(*id)))
            .ok_or(CryptoError::Malformed)?;
        self.backup_cipher(id, *header)
    }

    fn backup_cipher(
        &self,
        id: KeyId,
        header: [u8; BACKUP_HEADER_LEN],
    ) -> Result<BackupCipher, CryptoError> {
        let salt = header
            .last_chunk::<SALT_LEN>()
            .ok_or(CryptoError::Malformed)?;
        let mut okm = Zeroizing::new([0_u8; MASTER_KEY_LEN]);
        let derived = Hkdf::<Sha256>::new(Some(salt), self.backup_key(id)?.as_slice())
            .expand(b"rakitra backup v1 file", okm.as_mut_slice());
        failpoint::inject("crypto.derive", derived, || hkdf::InvalidLength)
            .map_err(|_| CryptoError::Derive)?;
        let key: &Key = (&*okm).into();
        Ok(BackupCipher {
            cipher: Box::new(XChaCha20Poly1305::new(key)),
            header,
            next: 0,
            done: false,
        })
    }

    /// Seals `secret`, the secret key of the backup storage, with the active
    /// key and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// [`CryptoError::InvalidBackupSecret`] for an empty key or one over
    /// [`MAX_BACKUP_SECRET_LEN`] bytes, [`CryptoError::Random`] and
    /// [`CryptoError::Encrypt`].
    pub fn seal_backup_secret(&self, secret: &SecretString) -> Result<Vec<u8>, CryptoError> {
        let plain = secret.expose_secret().as_bytes();
        if !(1..=MAX_BACKUP_SECRET_LEN).contains(&plain.len()) {
            return Err(CryptoError::InvalidBackupSecret);
        }
        let (id, cipher) = self.active_cipher(Purpose::BackupTarget);
        let header = header(id);
        let mut nonce = XNonce::default();
        fill_random(nonce.as_mut_slice())?;
        let mut body = Zeroizing::new(plain.to_vec());
        let aad = target_associated_data(header);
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

    /// Opens `sealed`, the secret key of the backup storage.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Malformed`] for bytes that are not a sealed secret of
    /// version 1, [`CryptoError::UnknownKey`] when its key is not held, and
    /// [`CryptoError::Tampered`] when it was changed.
    pub fn open_backup_secret(&self, sealed: &[u8]) -> Result<SecretString, CryptoError> {
        let longest = MIN_SEALED_LEN.saturating_add(MAX_BACKUP_SECRET_LEN);
        if !(MIN_SEALED_LEN < sealed.len() && sealed.len() <= longest) {
            return Err(CryptoError::Malformed);
        }
        let (id, header, nonce, body, tag) = split_sealed(sealed)?;
        let cipher = self.cipher(id, Purpose::BackupTarget)?;
        let aad = target_associated_data(*header);
        let mut plain = Zeroizing::new(body.to_vec());
        cipher
            .decrypt_inout_detached(
                &XNonce::from(*nonce),
                &aad,
                plain.as_mut_slice().into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CryptoError::Tampered)?;
        std::str::from_utf8(&plain)
            .map(|text| SecretString::from(text.to_owned()))
            .map_err(|_| CryptoError::Malformed)
    }
}

/// The associated data binding a sealed secret to its header and purpose.
fn target_associated_data(header: [u8; HEADER_LEN]) -> Vec<u8> {
    [header.as_slice(), BACKUP_TARGET_CONTEXT].concat()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use secrecy::{ExposeSecret, SecretString};

    use super::*;
    use crate::keyring::tests::counting;

    fn keyring() -> Keyring {
        Keyring::new([counting(1)]).unwrap()
    }

    fn sealed(keyring: &Keyring, chunks: &[&[u8]]) -> ([u8; BACKUP_HEADER_LEN], Vec<Vec<u8>>) {
        let mut cipher = keyring.backup_encryptor().unwrap();
        let out = chunks
            .iter()
            .enumerate()
            .map(|(number, chunk)| {
                let mut chunk = chunk.to_vec();
                cipher
                    .seal(&mut chunk, number.saturating_add(1) == chunks.len())
                    .unwrap();
                chunk
            })
            .collect();
        (*cipher.header(), out)
    }

    #[test]
    fn chunks_open_in_order_with_the_right_end() {
        let keyring = keyring();
        let (header, mut chunks) = sealed(&keyring, &[b"first", b""]);
        let mut cipher = keyring.backup_decryptor(&header).unwrap();

        cipher.open(&mut chunks[0], false).unwrap();
        cipher.open(&mut chunks[1], true).unwrap();

        assert_eq!(chunks, [b"first".to_vec(), Vec::new()]);
        assert!(cipher.is_done());
    }

    #[test]
    fn a_cut_reordered_or_changed_file_does_not_open() {
        let keyring = keyring();
        let (header, chunks) = sealed(&keyring, &[b"first", b"second"]);
        let (other, _) = sealed(&keyring, &[b"first"]);

        for (header, number, last) in [(header, 0, true), (header, 1, true), (other, 0, false)] {
            let mut cipher = keyring.backup_decryptor(&header).unwrap();
            let mut chunk = chunks[number].clone();
            assert!(matches!(
                cipher.open(&mut chunk, last),
                Err(CryptoError::Tampered)
            ));
        }
    }

    #[test]
    fn a_long_chunk_and_a_chunk_after_the_last_are_refused() {
        let mut cipher = keyring().backup_encryptor().unwrap();

        assert!(
            cipher
                .seal(&mut vec![0; BACKUP_CHUNK_LEN + 1], false)
                .is_err()
        );
        cipher.seal(&mut vec![0; BACKUP_CHUNK_LEN], true).unwrap();
        assert!(cipher.seal(&mut Vec::new(), true).is_err());
    }

    #[test]
    fn the_storage_secret_opens_again_and_has_limits() {
        let keyring = keyring();
        let secret = SecretString::from("s3-secret");

        let sealed = keyring.seal_backup_secret(&secret).unwrap();
        let opened = keyring.open_backup_secret(&sealed).unwrap();

        assert_eq!(opened.expose_secret(), "s3-secret");
        for length in [0, MAX_BACKUP_SECRET_LEN + 1] {
            let secret = SecretString::from("a".repeat(length));
            assert!(keyring.seal_backup_secret(&secret).is_err());
        }
    }
}
