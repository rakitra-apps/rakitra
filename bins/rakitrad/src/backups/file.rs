//! A backup file on disk, sealed and opened chunk by chunk (ADR 0063).

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use anyhow::{Context as _, bail};
use rakitra_crypto::{BACKUP_CHUNK_LEN, BACKUP_HEADER_LEN, BACKUP_TAG_LEN, Keyring};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::sigv4;

/// A new file that only `rakitrad` reads.
fn create(path: &Path) -> anyhow::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

/// Up to `len` bytes of `from`, fewer only at its end.
fn chunk(from: &mut impl Read, len: usize) -> std::io::Result<Zeroizing<Vec<u8>>> {
    // Room for the tag, so sealing does not move the plaintext.
    let mut bytes = Zeroizing::new(Vec::with_capacity(len.saturating_add(BACKUP_TAG_LEN)));
    from.take(u64::try_from(len).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Writes `from`, sealed, to the new file `to`; returns its size and its
/// SHA-256 in hex.
pub(crate) fn seal(keyring: &Keyring, from: &Path, to: &Path) -> anyhow::Result<(u64, String)> {
    let mut input = File::open(from).with_context(|| format!("opening {}", from.display()))?;
    let mut output = create(to)?;
    let mut cipher = keyring.backup_encryptor()?;
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    let mut put = |bytes: &[u8]| -> anyhow::Result<()> {
        output.write_all(bytes).context("writing a backup")?;
        hash.update(bytes);
        size = size.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        Ok(())
    };
    put(cipher.header())?;
    let mut current = chunk(&mut input, BACKUP_CHUNK_LEN)?;
    loop {
        let next = chunk(&mut input, BACKUP_CHUNK_LEN)?;
        let last = next.is_empty();
        cipher.seal(&mut current, last)?;
        put(&current)?;
        if last {
            return Ok((size, sigv4::hex(&hash.finalize())));
        }
        current = next;
    }
}

/// Writes what the sealed file `from` holds to the new file `to`. A file
/// that was cut, reordered or changed is refused, and `to` is removed.
pub(super) fn open(keyring: &Keyring, from: &Path, to: &Path) -> anyhow::Result<()> {
    let mut input = File::open(from).with_context(|| format!("opening {}", from.display()))?;
    let mut header = [0_u8; BACKUP_HEADER_LEN];
    match input.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => bail!("not a backup file"),
        Err(error) => return Err(error).context("reading a backup"),
    }
    let mut cipher = keyring.backup_decryptor(&header)?;
    let mut output = create(to)?;
    let outcome = (|| {
        let full = BACKUP_CHUNK_LEN.saturating_add(BACKUP_TAG_LEN);
        let mut current = chunk(&mut input, full)?;
        loop {
            let next = chunk(&mut input, full)?;
            let last = next.is_empty();
            cipher.open(&mut current, last)?;
            output.write_all(&current)?;
            if last {
                return anyhow::Ok(());
            }
            current = next;
        }
    })();
    if outcome.is_err() {
        std::fs::remove_file(to).with_context(|| format!("removing {}", to.display()))?;
    }
    outcome
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_crypto::{KeyId, MasterKey};

    use super::*;

    fn keyring() -> Keyring {
        let id = KeyId::new(1).unwrap();
        Keyring::new([MasterKey::from_bytes(id, &[1; 32]).unwrap()]).unwrap()
    }

    #[test]
    fn files_of_every_length_around_a_chunk_come_back_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let lengths = [
            0,
            1,
            BACKUP_CHUNK_LEN - 1,
            BACKUP_CHUNK_LEN,
            BACKUP_CHUNK_LEN + 1,
            2 * BACKUP_CHUNK_LEN,
        ];
        for length in lengths {
            let plain = vec![7_u8; length];
            let from = dir.path().join(format!("plain-{length}"));
            let sealed = dir.path().join(format!("sealed-{length}"));
            let back = dir.path().join(format!("back-{length}"));
            std::fs::write(&from, &plain).unwrap();

            let (size, hash) = seal(&keyring(), &from, &sealed).unwrap();
            open(&keyring(), &sealed, &back).unwrap();

            let written = std::fs::read(&sealed).unwrap();
            assert_eq!(size, u64::try_from(written.len()).unwrap(), "{length}");
            assert_eq!(hash, sigv4::sha256_hex(&written), "{length}");
            assert_eq!(std::fs::read(&back).unwrap(), plain, "{length}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_told_apart_from_one_that_is_no_backup() {
        let dir = tempfile::tempdir().unwrap();

        let error = open(&keyring(), dir.path(), &dir.path().join("back")).unwrap_err();

        assert_eq!(error.to_string(), "reading a backup");
        assert!(!dir.path().join("back").exists());
    }

    #[test]
    fn a_cut_or_short_file_is_refused_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("plain");
        let sealed = dir.path().join("sealed");
        std::fs::write(&from, vec![7_u8; 2 * BACKUP_CHUNK_LEN]).unwrap();
        seal(&keyring(), &from, &sealed).unwrap();
        let whole = std::fs::read(&sealed).unwrap();
        let first = BACKUP_HEADER_LEN + BACKUP_CHUNK_LEN + BACKUP_TAG_LEN;

        for cut in [0, 10, BACKUP_HEADER_LEN, first, whole.len() - 1] {
            std::fs::write(&sealed, &whole[..cut]).unwrap();
            let back = dir.path().join(format!("back-{cut}"));

            assert!(open(&keyring(), &sealed, &back).is_err(), "{cut}");
            assert!(!back.exists(), "{cut}");
        }
    }
}
