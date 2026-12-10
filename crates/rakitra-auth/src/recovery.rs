//! Recovery codes: the way in when the authenticator app is lost.
//!
//! An account gets [`RECOVERY_CODE_COUNT`] codes of 80 random bits, shown
//! once as `XXXX-XXXX-XXXX-XXXX` in Crockford's base32 and stored only as
//! SHA-256 hashes. 80 bits leave nothing to guess, so a fast hash is
//! enough. A code typed back is read leniently (any case, dashes and
//! whitespace anywhere, `O` for `0`, `I` or `L` for `1`), and each code opens
//! one sign-in: the caller deletes its hash once used.

use std::fmt;

use ctutils::{Choice, CtAssign, CtEq};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::AuthError;
use crate::base32::{CROCKFORD, encode};
use crate::random::fill_random;

/// How many codes an account gets.
pub const RECOVERY_CODE_COUNT: usize = 10;

/// Random bytes per code: 80 bits.
const CODE_BYTES: usize = 10;

// Base32 here encodes whole groups of 5 bytes only.
const _: () = assert!(CODE_BYTES.is_multiple_of(5));

/// Characters per code, without dashes.
const CODE_CHARS: usize = 16;

/// The longest input read as a code: room for separators, and a bound.
const MAX_INPUT_LEN: usize = 64;

/// A code to show the account once.
pub struct RecoveryCode(SecretString);

impl fmt::Debug for RecoveryCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RecoveryCode(..)")
    }
}

impl RecoveryCode {
    /// The code as shown: `XXXX-XXXX-XXXX-XXXX`.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

/// The stored SHA-256 hash of a code.
///
/// It has no `==`: a hash is only ever looked for with [`Self::find_in`],
/// in constant time.
#[derive(Clone)]
pub struct RecoveryHash([u8; 32]);

impl fmt::Debug for RecoveryHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RecoveryHash(..)")
    }
}

impl RecoveryHash {
    /// The hash of a code as typed, or `None` when it cannot be a code.
    #[must_use]
    pub fn of(typed: &SecretString) -> Option<Self> {
        let typed = typed.expose_secret();
        if typed.len() > MAX_INPUT_LEN {
            return None;
        }
        let mut canonical = Zeroizing::new(String::with_capacity(CODE_CHARS));
        for character in typed.chars() {
            if character == '-' || character.is_whitespace() {
                continue;
            }
            let Ok(byte) = u8::try_from(character) else {
                return None;
            };
            let byte = match byte.to_ascii_uppercase() {
                b'O' => b'0',
                b'I' | b'L' => b'1',
                other => other,
            };
            // Never past the 16 characters it was sized for: a longer input
            // is no code, and a grown buffer would leave a copy behind.
            if !CROCKFORD.contains(&byte) || canonical.len() == CODE_CHARS {
                return None;
            }
            canonical.push(char::from(byte));
        }
        (canonical.len() == CODE_CHARS).then(|| Self(Sha256::digest(canonical.as_bytes()).into()))
    }

    /// A stored hash.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The bytes to store.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Where this hash is among `stored`, comparing against every one of
    /// them in constant time.
    ///
    /// A code opens one sign-in only if the caller deletes its stored hash
    /// in the same step that accepts it (a `DELETE` that must report one
    /// row) and treats losing that race as a failed sign-in: two requests
    /// with the same code may both find it here.
    #[must_use]
    pub fn find_in(&self, stored: &[Self]) -> Option<usize> {
        let mut found = 0_usize;
        let mut any = Choice::FALSE;
        for (index, hash) in stored.iter().enumerate() {
            let matched = hash.0.ct_eq(&self.0);
            found.ct_assign(&index, matched);
            any |= matched;
        }
        any.to_bool().then_some(found)
    }
}

/// A fresh set of codes, each with its hash: show the codes once, store the
/// hashes.
///
/// # Errors
///
/// [`AuthError::Random`] when the random source fails.
pub fn generate_recovery_codes() -> Result<Vec<(RecoveryCode, RecoveryHash)>, AuthError> {
    let mut codes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    for _ in 0..RECOVERY_CODE_COUNT {
        let mut bytes = Zeroizing::new([0_u8; CODE_BYTES]);
        fill_random(bytes.as_mut_slice())?;
        let plain = encode(bytes.as_slice(), CROCKFORD);
        let mut shown = String::with_capacity(CODE_CHARS.saturating_add(3));
        for (index, character) in plain.chars().enumerate() {
            if index != 0 && index.is_multiple_of(4) {
                shown.push('-');
            }
            shown.push(character);
        }
        let hash = RecoveryHash(Sha256::digest(plain.as_bytes()).into());
        codes.push((RecoveryCode(SecretString::from(shown)), hash));
    }
    Ok(codes)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn of(typed: &str) -> Option<RecoveryHash> {
        RecoveryHash::of(&SecretString::from(typed.to_owned()))
    }

    #[test]
    fn ten_codes_of_four_groups_each_open_by_their_own_hash() {
        let codes = generate_recovery_codes().unwrap();
        let hashes: Vec<RecoveryHash> = codes.iter().map(|(_, hash)| hash.clone()).collect();

        assert_eq!(codes.len(), 10);
        for (index, (code, hash)) in codes.iter().enumerate() {
            let shown = code.expose_secret();
            assert_eq!(shown.len(), 19, "{index}");
            assert!(
                shown
                    .split('-')
                    .all(|group| group.len() == 4 && group.bytes().all(|b| CROCKFORD.contains(&b))),
                "{index}"
            );
            assert_eq!(
                of(shown).map(|typed| *typed.as_bytes()),
                Some(*hash.as_bytes())
            );
            assert_eq!(of(shown).unwrap().find_in(&hashes), Some(index));
        }
        let mut shown: Vec<&str> = codes.iter().map(|(code, _)| code.expose_secret()).collect();
        shown.sort_unstable();
        shown.dedup();
        assert_eq!(shown.len(), 10, "every code is different");
    }

    #[test]
    fn a_code_is_read_leniently_and_hashed_as_sha256_of_its_16_characters() {
        // SHA-256 of "0123456789ABCDEF", computed with sha256sum.
        let expected = "2125b2c332b1113aae9bfc5e9f7e3b4c91d828cb942c2df1eeb02502eccae9e9";
        let hex = |hash: RecoveryHash| -> String {
            hash.as_bytes()
                .iter()
                .fold(String::new(), |mut text, byte| {
                    std::fmt::Write::write_fmt(&mut text, format_args!("{byte:02x}")).unwrap();
                    text
                })
        };

        for typed in [
            "0123-4567-89AB-CDEF",
            "0123456789abcdef",
            " 0123 4567 89ab cdef ",
            "O123-4567-89AB-CDEF",
            "0I23-4567-89AB-CDEF",
            "0l23-4567-89AB-CDEF",
            "0123-4567-89AB-CDEF\n",
            "\t0123\u{a0}4567 89AB-CDEF",
        ] {
            assert_eq!(of(typed).map(hex).as_deref(), Some(expected), "{typed:?}");
        }
    }

    #[test]
    fn what_cannot_be_a_code_has_no_hash() {
        for typed in [
            "",
            "0123-4567-89AB-CDE",
            "0123-4567-89AB-CDEF0",
            "0123-4567-89AB-CDEU",
            "0123_4567_89AB_CDEF",
            "0123-4567-89AB-CDÉF",
            "0123-4567-89AB-CDE\u{2160}",
            &format!("0123456789ABCDEF{}", " ".repeat(49)),
        ] {
            assert!(of(typed).is_none(), "{typed:?}");
        }
        // Exactly 64 bytes of input is still read.
        let padded = format!("0123456789ABCDEF{}", " ".repeat(48));
        assert!(of(&padded).is_some());
    }

    #[test]
    fn a_hash_not_stored_is_not_found() {
        let codes = generate_recovery_codes().unwrap();
        let stored: Vec<RecoveryHash> = codes.iter().map(|(_, hash)| hash.clone()).collect();
        let other = of("0000-0000-0000-0000").unwrap();

        assert_eq!(other.find_in(&stored), None);
        assert_eq!(other.find_in(&[]), None);
        let read = RecoveryHash::from_bytes(*stored[3].as_bytes());
        assert_eq!(read.find_in(&stored), Some(3));
    }

    #[test]
    fn debug_shows_no_code_or_hash() {
        let (code, hash) = generate_recovery_codes().unwrap().remove(0);

        assert_eq!(format!("{code:?}"), "RecoveryCode(..)");
        assert_eq!(format!("{hash:?}"), "RecoveryHash(..)");
    }
}
