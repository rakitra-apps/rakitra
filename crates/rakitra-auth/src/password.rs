//! Passwords: checked when set, hashed with Argon2id, verified in constant
//! time.
//!
//! A stored hash is 49 bytes: a version byte, a 16-byte random salt and a
//! 32-byte Argon2id tag of the password's NFKC form. Version 1 means NFKC
//! and m = 12 MiB, t = 3, p = 1, the parameters chosen for rakitrad's RAM
//! budget, then 25 MB (owner decision 2026-12-11). No hash was stored before NFKC came
//! in (step 2.1b; accounts arrive in 2.1c), so version 1 has only ever
//! meant this. The parameters are not stored, so bytes changed outside
//! Rakitra can never make a verification take more memory or time.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use argon2::{Algorithm, Argon2, Block, Params, Version};
use ctutils::CtEq;
use rakitra_core::failpoint;
use secrecy::{ExposeSecret, SecretString};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::{
    canonical_combining_class, decompose_compatible, is_public_assigned,
};
use zeroize::Zeroizing;

use crate::AuthError;
use crate::random::fill_random;

/// The fewest characters a new password has, counted in NFC and again in
/// NFKC (see [`NewPassword`]).
pub const MIN_PASSWORD_LEN: usize = 12;

/// The most bytes a password has in NFKC, the form it is hashed in: plenty
/// for a passphrase, and a bound on what a sign-in hashes.
pub const MAX_PASSWORD_LEN: usize = 1024;

/// The most bytes read as typed, before normalizing: room for the same
/// password with its accents decomposed (NFD takes up to three times the
/// bytes), and a bound on the work of normalizing.
const MAX_TYPED_LEN: usize = 4 * MAX_PASSWORD_LEN;

/// The first byte of a version 1 hash.
const VERSION: u8 = 1;

/// Random salt per hash.
const SALT_LEN: usize = 16;

/// Argon2id's output.
const TAG_LEN: usize = 32;

/// The length of a stored [`PasswordHash`].
pub const PASSWORD_HASH_LEN: usize = 1 + SALT_LEN + TAG_LEN;

/// Version 1's memory, in KiB.
const M_COST_KIB: u32 = 12 * 1024;

/// Version 1's passes over the memory.
const T_COST: u32 = 3;

/// Version 1's lanes: rakitrad has one CPU to spare.
const P_COST: u32 = 1;

/// A new password, checked: at most 4096 bytes as typed; no unassigned,
/// private-use or control (`Cc`) character and no more than 30 combining
/// marks in a row; at least [`MIN_PASSWORD_LEN`] characters both in NFC and
/// in NFKC, so that neither decomposed accents nor compatibility characters
/// (U+FDFA is 18 characters in NFKC, halfwidth ｶﾞ is one) change the count;
/// and at most
/// [`MAX_PASSWORD_LEN`] bytes in NFKC, the form it is stored and checked
/// in, so the same password typed on two systems that compose accents
/// differently still matches. No other rule: length is what makes a
/// password hard to guess (NIST SP 800-63B). Unassigned characters are
/// refused because a later Unicode version could give them a decomposition
/// and so stop a stored hash from matching. Other invisible characters
/// (format characters such as U+200B) are not refused: this crate has no
/// table of them.
#[derive(Debug)]
pub struct NewPassword(SecretString);

impl NewPassword {
    /// Checks `password`'s characters and length, and normalizes it to NFKC.
    ///
    /// # Errors
    ///
    /// [`AuthError::PasswordCharacter`], [`AuthError::PasswordTooShort`] or
    /// [`AuthError::PasswordTooLong`].
    pub fn new(password: &SecretString) -> Result<Self, AuthError> {
        let text = password.expose_secret();
        // The bound first: an overlong input is not walked through.
        if text.len() > MAX_TYPED_LEN {
            return Err(AuthError::PasswordTooLong {
                max: MAX_PASSWORD_LEN,
            });
        }
        if !usable(text) {
            return Err(AuthError::PasswordCharacter);
        }
        let normal = nfkc(text).ok_or(AuthError::PasswordTooLong {
            max: MAX_PASSWORD_LEN,
        })?;
        // Counted both ways: NFKC can grow a character (U+FDFA is 18) or
        // join two (halfwidth ｶ and ﾞ are one ガ), and neither may bring a
        // password under the minimum.
        let short = |count: usize| count < MIN_PASSWORD_LEN;
        if short(text.nfc().count()) || short(normal.expose_secret().chars().count()) {
            return Err(AuthError::PasswordTooShort {
                min: MIN_PASSWORD_LEN,
            });
        }
        Ok(Self(normal))
    }
}

/// A stored password hash: version 1, salt and Argon2id tag.
///
/// It has no `==`: a hash is only ever checked with [`Self::verify`], in
/// constant time.
#[derive(Clone)]
pub struct PasswordHash([u8; PASSWORD_HASH_LEN]);

impl fmt::Debug for PasswordHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PasswordHash(..)")
    }
}

impl PasswordHash {
    /// Hashes `password` with a fresh random salt.
    ///
    /// # Errors
    ///
    /// [`AuthError::Random`] when the random source fails,
    /// [`AuthError::Busy`] when too many calls already wait for Argon2id,
    /// and [`AuthError::Hash`] when Argon2id fails (out of memory).
    pub fn new(password: &NewPassword) -> Result<Self, AuthError> {
        let mut bytes = [0_u8; PASSWORD_HASH_LEN];
        let (version, rest) = bytes.split_at_mut(1);
        let (salt, tag) = rest.split_at_mut(SALT_LEN);
        version.fill(VERSION);
        fill_random(salt)?;
        argon2id(password.0.expose_secret().as_bytes(), salt, tag)?;
        Ok(Self(bytes))
    }

    /// Reads a stored hash.
    ///
    /// # Errors
    ///
    /// [`AuthError::MalformedHash`] when `bytes` is not 49 bytes starting
    /// with version 1.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AuthError> {
        match <[u8; PASSWORD_HASH_LEN]>::try_from(bytes) {
            Ok(array) if array[0] == VERSION => Ok(Self(array)),
            _ => Err(AuthError::MalformedHash),
        }
    }

    /// The bytes to store.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// A hash no password matches, to verify against when a sign-in names
    /// no account, so that it takes as long as one that does.
    #[must_use]
    pub fn dummy() -> Self {
        let mut bytes = [0_u8; PASSWORD_HASH_LEN];
        bytes[0] = VERSION;
        Self(bytes)
    }

    /// Whether `guess` is the password, compared in constant time. A guess
    /// longer than [`MAX_PASSWORD_LEN`] bytes in NFKC, or 4096 bytes as
    /// typed, is no password, and is refused without hashing: that says
    /// nothing about the account.
    ///
    /// # Errors
    ///
    /// [`AuthError::Busy`] when too many calls already wait for Argon2id,
    /// and [`AuthError::Hash`] when Argon2id fails (out of memory).
    pub fn verify(&self, guess: &SecretString) -> Result<bool, AuthError> {
        let guess = guess.expose_secret();
        if guess.len() > MAX_TYPED_LEN || !usable(guess) {
            return Ok(false);
        }
        let Some(normal) = nfkc(guess) else {
            return Ok(false);
        };
        let (salt, stored) = self.0[1..].split_at(SALT_LEN);
        let mut tag = Zeroizing::new([0_u8; TAG_LEN]);
        argon2id(normal.expose_secret().as_bytes(), salt, tag.as_mut_slice())?;
        Ok(tag.as_slice().ct_eq(stored).to_bool())
    }
}

/// The most combining marks (non-starters) in a row, as in UAX #15's
/// Stream-Safe Text Format. The normalizer gathers a run in a buffer of its
/// own, which is not wiped; the bound keeps that buffer, and the work of
/// reordering the run, small.
const MAX_NON_STARTERS: usize = 30;

/// Whether every character of `text` may be in a password: assigned and
/// not private use (a later Unicode version cannot change its NFKC form),
/// not a control (`Cc`, as PRECIS, RFC 8265, refuses them), and no more than
/// [`MAX_NON_STARTERS`] combining marks in a row.
fn usable(text: &str) -> bool {
    // Counted in each character's compatibility decomposition, as UAX #15
    // does, so composed and decomposed forms of one text count alike.
    let mut run = 0_usize;
    let mut longest = 0_usize;
    for character in text.chars() {
        if !is_public_assigned(character) || character.is_control() {
            return false;
        }
        decompose_compatible(character, |part| {
            run = if canonical_combining_class(part) == 0 {
                0
            } else {
                run.saturating_add(1)
            };
            longest = longest.max(run);
        });
        if longest > MAX_NON_STARTERS {
            return false;
        }
    }
    true
}

/// `text` in NFKC, or `None` past [`MAX_PASSWORD_LEN`] bytes, counted
/// first so the buffer is sized up front, never grows, and never holds more
/// than the bound. Best effort: `unicode-normalization` keeps a few
/// characters at a time in buffers of its own, which are not wiped.
fn nfkc(text: &str) -> Option<SecretString> {
    let len = text.nfkc().try_fold(0_usize, |len, character| {
        len.checked_add(character.len_utf8())
            .filter(|&len| len <= MAX_PASSWORD_LEN)
    })?;
    let mut normal = String::with_capacity(len);
    normal.extend(text.nfkc());
    Some(SecretString::from(normal))
}

/// Held while Argon2id runs: one hash at a time in the whole process, so
/// its 12 MiB are taken once however many sign-ins arrive together.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The most calls at once, the one running and those waiting; more are
/// turned away with [`AuthError::Busy`], so the queue never grows
/// unbounded. A flood of sign-ins can fill it: step 2.3's limits per
/// address and account sit in front of it before sign-in is reachable.
const MAX_WAITING: usize = 8;

/// Calls waiting for or running Argon2id now.
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// A place among the calls waiting for Argon2id, given back on drop.
struct Place<'a>(&'a AtomicUsize);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A place among at most `max` calls in `waiting`, running included.
fn admit(waiting: &AtomicUsize, max: usize) -> Result<Place<'_>, AuthError> {
    // A refused call never takes a place, even for a moment.
    let taken = waiting
        .try_update(Ordering::AcqRel, Ordering::Acquire, |now| {
            (now < max).then(|| now.saturating_add(1))
        })
        .map(|_| Place(waiting))
        .map_err(|_| AuthError::Busy);
    failpoint::inject("auth.busy", taken, || AuthError::Busy)
}

/// Argon2id with version 1's parameters, into `tag`, one call at a time.
/// Its 12 MiB of working memory are allocated here and wiped on drop, so
/// no block derived from the password is left in freed memory.
fn argon2id(password: &[u8], salt: &[u8], tag: &mut [u8]) -> Result<(), AuthError> {
    let _place = admit(&WAITING, MAX_WAITING)?;
    // A panic while hashing leaves nothing half done to protect.
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let hashed = Params::new(M_COST_KIB, T_COST, P_COST, Some(TAG_LEN)).and_then(|params| {
        // Allocated so that a failure is an error, not an abort.
        let count = params.block_count();
        let mut blocks = Zeroizing::new(Vec::new());
        blocks
            .try_reserve_exact(count)
            .map_err(|_| argon2::Error::OutOfMemory)?;
        blocks.resize(count, Block::default());
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into_with_memory(
            password,
            salt,
            tag,
            blocks.as_mut_slice(),
        )
    });
    failpoint::inject("auth.hash", hashed, || argon2::Error::OutOfMemory).map_err(AuthError::Hash)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// Tests that run Argon2id take turns, so the process-wide limit of 8
    /// calls at once never turns one of them away, however many run.
    static HASHING: Mutex<()> = Mutex::new(());

    fn hashing() -> std::sync::MutexGuard<'static, ()> {
        HASHING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().fold(String::new(), |mut text, byte| {
            std::fmt::Write::write_fmt(&mut text, format_args!("{byte:02x}")).unwrap();
            text
        })
    }

    fn new_password(text: &str) -> NewPassword {
        NewPassword::new(&secret(text)).unwrap()
    }

    #[test]
    fn a_new_password_has_12_characters_to_1024_bytes() {
        let at = |len: usize| NewPassword::new(&secret(&"a".repeat(len)));

        assert!(matches!(
            at(11),
            Err(AuthError::PasswordTooShort { min: 12 })
        ));
        let chars = |text: &str| NewPassword::new(&secret(text));
        assert!(at(12).is_ok());
        assert!(at(1024).is_ok());
        assert!(matches!(
            at(1025),
            Err(AuthError::PasswordTooLong { max: 1024 })
        ));
        assert!(matches!(
            NewPassword::new(&secret("")),
            Err(AuthError::PasswordTooShort { .. })
        ));
        // The minimum counts characters, the maximum bytes.
        assert!(matches!(
            chars("€€€€"),
            Err(AuthError::PasswordTooShort { .. })
        ));
        assert!(matches!(
            chars("密码密码密码密码密码密"),
            Err(AuthError::PasswordTooShort { .. })
        ));
        assert!(chars("密码密码密码密码密码密码").is_ok());
        assert!(chars(&"€".repeat(341)).is_ok());
        assert!(matches!(
            chars(&"€".repeat(342)),
            Err(AuthError::PasswordTooLong { .. })
        ));
    }

    #[test]
    fn a_password_is_checked_and_hashed_in_nfkc() {
        let _turn = hashing();
        // "café" composed (é) and decomposed (e + U+0301), and in
        // fullwidth letters, are one password.
        let composed = "caf\u{e9} au lait 2026";
        let decomposed = "cafe\u{301} au lait 2026";
        let fullwidth = "\u{ff43}\u{ff41}\u{ff46}\u{e9} au lait 2026";

        let hash = PasswordHash::new(&new_password(decomposed)).unwrap();

        for guess in [composed, decomposed, fullwidth] {
            assert!(hash.verify(&secret(guess)).unwrap(), "{guess:?}");
        }
        assert!(!hash.verify(&secret("cafe au lait 2026")).unwrap());
        // Six accented letters, decomposed, are 12 characters as typed but
        // 6 composed: too short.
        assert!(matches!(
            NewPassword::new(&secret(&"e\u{301}".repeat(6))),
            Err(AuthError::PasswordTooShort { .. })
        ));
        assert!(NewPassword::new(&secret(&"e\u{301}".repeat(12))).is_ok());
    }

    #[test]
    fn the_byte_bound_is_on_the_nfkc_form() {
        let _turn = hashing();
        // 512 composed é are 1024 bytes; decomposed they are 1536 bytes as
        // typed, and still the same password.
        let composed = "\u{e9}".repeat(512);
        let decomposed = "e\u{301}".repeat(512);
        let hash = PasswordHash::new(&new_password(&composed)).unwrap();

        assert!(hash.verify(&secret(&decomposed)).unwrap());
        assert!(NewPassword::new(&secret(&decomposed)).is_ok());
        // One more é is past the bound in any form.
        assert!(matches!(
            NewPassword::new(&secret(&"e\u{301}".repeat(513))),
            Err(AuthError::PasswordTooLong { max: 1024 })
        ));
        assert!(!hash.verify(&secret(&"\u{e9}".repeat(513))).unwrap());
        // A short input can grow past the bound: 100 × U+FDFA are 300
        // bytes as typed and 3,300 in NFKC.
        assert!(matches!(
            NewPassword::new(&secret(&"\u{fdfa}".repeat(100))),
            Err(AuthError::PasswordTooLong { .. })
        ));
        // 1024 × U+1D41A (mathematical bold a, 4 bytes) are exactly 4096
        // bytes as typed and 1024 × "a" in NFKC: the most that is read.
        let bold = "\u{1d41a}".repeat(1024);
        let plain = PasswordHash::new(&new_password(&"a".repeat(1024))).unwrap();
        assert!(NewPassword::new(&secret(&bold)).is_ok());
        assert!(plain.verify(&secret(&bold)).unwrap());
        // More than 4096 bytes as typed are not even normalized.
        assert!(matches!(
            NewPassword::new(&secret(&" ".repeat(4097))),
            Err(AuthError::PasswordTooLong { .. })
        ));
        assert!(!hash.verify(&secret(&" ".repeat(4097))).unwrap());
    }

    #[test]
    fn the_minimum_counts_nfc_characters_not_compatibility_expansions() {
        // One U+FDFA is 18 characters in NFKC; 4 × U+3392 (squared MHz) are
        // 12. Neither is a 12-character password.
        for short in ["\u{fdfa}", &"\u{3392}".repeat(4), &"\u{fb01}".repeat(6)] {
            assert!(
                matches!(
                    NewPassword::new(&secret(short)),
                    Err(AuthError::PasswordTooShort { min: 12 })
                ),
                "{short:?}"
            );
        }
        // Twelve of them are.
        assert!(NewPassword::new(&secret(&"\u{fb01}".repeat(12))).is_ok());
        // Halfwidth ｶﾞ is two characters in NFC but one ガ in NFKC: six of
        // them are a 6-character password, whichever way it is typed.
        for six in ["\u{ff76}\u{ff9e}".repeat(6), "\u{30ac}".repeat(6)] {
            assert!(
                matches!(
                    NewPassword::new(&secret(&six)),
                    Err(AuthError::PasswordTooShort { min: 12 })
                ),
                "{six:?}"
            );
        }
    }

    #[test]
    fn unusable_characters_are_refused() {
        // U+0378 is unassigned (Greek block), U+E000 is private use, and a
        // pasted newline or a NUL is a control.
        for odd in ["\u{378}", "\u{e000}", "\u{10ffff}", "\n", "\0", "\u{85}"] {
            let text = format!("a long password {odd}");
            assert!(
                matches!(
                    NewPassword::new(&secret(&text)),
                    Err(AuthError::PasswordCharacter)
                ),
                "{odd:?}"
            );
        }
        assert!(NewPassword::new(&secret("a long password \u{e9}")).is_ok());
        // 30 combining marks in a row are read; 31 are not.
        let marks = |count: usize| format!("a long password a{}", "\u{301}".repeat(count));
        assert!(NewPassword::new(&secret(&marks(30))).is_ok());
        assert!(matches!(
            NewPassword::new(&secret(&marks(31))),
            Err(AuthError::PasswordCharacter)
        ));
        // Counted decomposed: é and 30 marks are 31 marks, as e + 31 are.
        let composed = format!("a long password \u{e9}{}", "\u{301}".repeat(30));
        assert!(matches!(
            NewPassword::new(&secret(&composed)),
            Err(AuthError::PasswordCharacter)
        ));
        // A starter between two runs starts the count again.
        let split = format!("{}b{}", marks(30), "\u{301}".repeat(30));
        assert!(NewPassword::new(&secret(&split)).is_ok());
    }

    #[test]
    fn nfkc_fills_a_buffer_sized_for_it() {
        // U+FDFA is one character that NFKC turns into 18.
        let normal = nfkc("\u{fdfa}").unwrap();

        assert_eq!(normal.expose_secret().chars().count(), 18);
        assert_eq!(nfkc("ascii only").unwrap().expose_secret(), "ascii only");
        assert_eq!(nfkc("").unwrap().expose_secret(), "");
        // Counting stops at the bound: 1024 bytes fit, 1025 do not.
        assert!(nfkc(&"a".repeat(1024)).is_some());
        assert!(nfkc(&"a".repeat(1025)).is_none());
    }

    #[test]
    fn a_hash_opens_for_its_password_only() {
        let _turn = hashing();
        let hash = PasswordHash::new(&new_password("correct horse battery")).unwrap();

        assert!(hash.verify(&secret("correct horse battery")).unwrap());
        for guess in [
            "correct horse batterY",
            "correct horse battery ",
            "",
            "correct horse",
        ] {
            assert!(!hash.verify(&secret(guess)).unwrap(), "{guess:?}");
        }
    }

    #[test]
    fn each_hash_has_its_own_salt() {
        let _turn = hashing();
        let password = new_password("the same password");

        let one = PasswordHash::new(&password).unwrap();
        let two = PasswordHash::new(&password).unwrap();

        assert_ne!(one.as_bytes(), two.as_bytes());
        assert_eq!(one.as_bytes()[0], 1);
        assert!(two.verify(&secret("the same password")).unwrap());
    }

    #[test]
    fn the_tag_is_argon2id_with_version_1_parameters() {
        let _turn = hashing();
        // Computed independently with OpenSSL (which gives RFC 9106's
        // Argon2id vector): openssl kdf -keylen 32 -kdfopt pass:password12345
        // -kdfopt salt:saltsaltsaltsalt -kdfopt iter:3 -kdfopt memcost:12288
        // -kdfopt lanes:1 ARGON2ID
        let expected = "5ba01ff2f84acbaac5c53ba439fcffb1854dbd974ef170387502562646c6ec24";
        let mut tag = [0_u8; TAG_LEN];

        argon2id(b"password12345", b"saltsaltsaltsalt", &mut tag).unwrap();

        assert_eq!(hex(&tag), expected);
    }

    #[test]
    fn stored_bytes_must_be_a_version_1_hash() {
        let _turn = hashing();
        let hash = PasswordHash::new(&new_password("stored and read back")).unwrap();

        let read = PasswordHash::from_bytes(hash.as_bytes()).unwrap();

        assert_eq!(read.as_bytes(), hash.as_bytes());
        assert!(read.verify(&secret("stored and read back")).unwrap());
        let mut other = hash.as_bytes().to_vec();
        other[0] = 2;
        for bad in [&other[..], &hash.as_bytes()[..48], &[], &[1; 50][..]] {
            assert!(
                matches!(PasswordHash::from_bytes(bad), Err(AuthError::MalformedHash)),
                "{} bytes",
                bad.len()
            );
        }
    }

    #[test]
    fn the_dummy_hash_takes_no_password() {
        let _turn = hashing();
        let dummy = PasswordHash::dummy();

        assert_eq!(dummy.as_bytes().len(), PASSWORD_HASH_LEN);
        assert_eq!(
            PasswordHash::from_bytes(dummy.as_bytes())
                .unwrap()
                .as_bytes(),
            dummy.as_bytes()
        );
        for guess in ["", "password1234", "dummy"] {
            assert!(!dummy.verify(&secret(guess)).unwrap(), "{guess:?}");
        }
    }

    #[test]
    fn an_overlong_guess_is_refused_without_hashing() {
        let _turn = hashing();
        let hash = PasswordHash::new(&new_password(&"x".repeat(1024))).unwrap();

        assert!(hash.verify(&secret(&"x".repeat(1024))).unwrap());
        assert!(!hash.verify(&secret(&"x".repeat(1025))).unwrap());
    }

    #[test]
    fn only_so_many_calls_wait_for_argon2id() {
        let waiting = AtomicUsize::new(0);

        let mut places: Vec<Place<'_>> = (0..3).map(|_| admit(&waiting, 3).unwrap()).collect();
        let refused = admit(&waiting, 3);

        assert!(matches!(refused, Err(AuthError::Busy)));
        // A refused call takes no place; a freed place is taken again.
        assert_eq!(waiting.load(Ordering::Acquire), 3);
        places.pop();
        assert_eq!(waiting.load(Ordering::Acquire), 2);
        assert!(admit(&waiting, 3).is_ok());
        drop(places);
        assert_eq!(waiting.load(Ordering::Acquire), 0);
    }

    #[test]
    fn debug_shows_no_hash_or_password() {
        let _turn = hashing();
        let password = new_password("do not print me");
        let hash = PasswordHash::new(&password).unwrap();

        assert_eq!(format!("{hash:?}"), "PasswordHash(..)");
        assert!(!format!("{password:?}").contains("print"));
    }
}
