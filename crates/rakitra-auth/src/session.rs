//! Session tokens (step 2.2, `docs/04-security.md`).
//!
//! A session is named by 256 random bits, handed to the client once as
//! `rks1_` followed by 64 lowercase hex digits: in a cookie for the browser,
//! as a bearer token for the CLI. The server keeps only a SHA-256 of the
//! token under its own label ([`SessionTokenHash`]), so reading the
//! database gives no working session.
//!
//! The CSRF token is derived from the session token under another label and
//! shown as `rkc1_` and 64 hex digits. The web UI can fetch it again with
//! its cookie; knowing it reveals nothing of the session token, and without
//! the session token it cannot be made. It is compared in constant time.

use std::fmt;

use ctutils::{Choice, CtEq, CtGt, CtLt, CtSelect};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::AuthError;
use crate::random::fill_random;

/// What a session token starts with: its kind and format version.
pub const SESSION_TOKEN_PREFIX: &str = "rks1_";

/// What a CSRF token starts with.
pub const CSRF_TOKEN_PREFIX: &str = "rkc1_";

/// Random bytes in a session token: 256 bits.
pub(crate) const TOKEN_BYTES: usize = 32;

/// Hex digits after a prefix.
const HEX_DIGITS: usize = 64;

/// The length of a session token as text, and of a CSRF token.
pub const SESSION_TOKEN_LEN: usize = SESSION_TOKEN_PREFIX.len() + HEX_DIGITS;

// One length for both, so one buffer size fits either and never grows.
const _: () = assert!(CSRF_TOKEN_PREFIX.len() == SESSION_TOKEN_PREFIX.len());

/// The label hashed in front of a token for its stored hash.
const HASH_LABEL: &[u8] = b"rakitra session v1\0";

/// The label hashed in front of a token for its CSRF token.
const CSRF_LABEL: &[u8] = b"rakitra csrf v1\0";

/// A session's secret: whoever presents it acts as the session's user.
pub struct SessionToken(Zeroizing<[u8; TOKEN_BYTES]>);

impl fmt::Debug for SessionToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SessionToken(..)")
    }
}

impl SessionToken {
    /// A fresh token from the system's random source.
    ///
    /// # Errors
    ///
    /// [`AuthError::Random`] when the random source fails.
    pub fn generate() -> Result<Self, AuthError> {
        let mut bytes = Zeroizing::new([0_u8; TOKEN_BYTES]);
        fill_random(bytes.as_mut_slice())?;
        Ok(Self(bytes))
    }

    /// The token presented as `typed`, or `None` when it is not exactly
    /// `rks1_` and 64 lowercase hex digits. The digits are decoded without
    /// a branch on their values; only the length and prefix, which are no
    /// secret, decide early.
    #[must_use]
    pub fn parse(typed: &SecretString) -> Option<Self> {
        decode(typed, SESSION_TOKEN_PREFIX).map(Self)
    }

    /// The token as the client keeps it: `rks1_` and 64 hex digits.
    #[must_use]
    pub fn to_text(&self) -> SecretString {
        SecretString::from(prefixed(SESSION_TOKEN_PREFIX, self.0.as_slice()))
    }

    /// The hash the server stores and looks the session up by.
    #[must_use]
    pub fn hash(&self) -> SessionTokenHash {
        SessionTokenHash(*self.labelled(HASH_LABEL))
    }

    /// The session's CSRF token: `rkc1_` and 64 hex digits.
    #[must_use]
    pub fn csrf(&self) -> SecretString {
        SecretString::from(prefixed(CSRF_TOKEN_PREFIX, &*self.labelled(CSRF_LABEL)))
    }

    /// Whether `typed` is this session's CSRF token, compared in constant
    /// time. Its length is not secret.
    #[must_use]
    pub fn csrf_matches(&self, typed: &SecretString) -> bool {
        let typed = typed.expose_secret().as_bytes();
        let expected = Zeroizing::new(prefixed(CSRF_TOKEN_PREFIX, &*self.labelled(CSRF_LABEL)));
        typed.len() == expected.len() && typed.ct_eq(expected.as_bytes()).to_bool()
    }

    /// SHA-256 of `label` and the token, wiped on drop.
    fn labelled(&self, label: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut digest = Sha256::new();
        digest.update(label);
        digest.update(self.0.as_slice());
        Zeroizing::new(digest.finalize().into())
    }
}

/// The stored form of a session token: SHA-256 under its own label.
///
/// It has no `==`: sessions are found by it in the database's index, and a
/// lookup by the hash of 256 random bits leaks nothing worth timing.
#[derive(Clone, Copy)]
pub struct SessionTokenHash([u8; 32]);

impl fmt::Debug for SessionTokenHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SessionTokenHash(..)")
    }
}

impl SessionTokenHash {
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
}

/// The 32 bytes written as `prefix` and 64 lowercase hex digits, or `None`
/// for anything else. The digits are decoded without a branch on their
/// values; only the length and prefix, which are no secret, decide early.
pub(crate) fn decode(typed: &SecretString, prefix: &str) -> Option<Zeroizing<[u8; TOKEN_BYTES]>> {
    let digits = typed.expose_secret().strip_prefix(prefix)?.as_bytes();
    if digits.len() != HEX_DIGITS {
        return None;
    }
    let mut bytes = Zeroizing::new([0_u8; TOKEN_BYTES]);
    let mut valid = Choice::TRUE;
    let (pairs, _) = digits.as_chunks::<2>();
    for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
        let ((high, high_ok), (low, low_ok)) = (nibble(*high), nibble(*low));
        // The two nibbles share no bit, so adding them cannot carry.
        *byte = high.wrapping_shl(4).wrapping_add(low);
        valid &= high_ok & low_ok;
    }
    valid.to_bool().then_some(bytes)
}

/// The value of one lowercase hex digit, and whether it is one, without a
/// branch on the digit.
fn nibble(digit: u8) -> (u8, Choice) {
    let decimal = digit.wrapping_sub(b'0');
    let letter = digit.wrapping_sub(b'a');
    let is_letter = letter.ct_lt(&6);
    let value = decimal.ct_select(&letter.wrapping_add(10), is_letter);
    (value, decimal.ct_lt(&10).or(is_letter))
}

/// The lowercase hex digit for `value` (0 to 15), without a branch on it.
fn digit(value: u8) -> char {
    let decimal = value.wrapping_add(b'0');
    let letter = value.wrapping_add(b'a').wrapping_sub(10);
    char::from(decimal.ct_select(&letter, value.ct_gt(&9)))
}

/// `prefix` followed by `bytes` in lowercase hex, in a buffer wiped on drop
/// and never grown.
pub(crate) fn prefixed(prefix: &str, bytes: &[u8]) -> String {
    let len = prefix.len().saturating_add(bytes.len().saturating_mul(2));
    let mut text = Zeroizing::new(String::with_capacity(len));
    text.push_str(prefix);
    for byte in bytes {
        text.push(digit(byte >> 4));
        text.push(digit(byte & 0x0f));
    }
    // The caller's String takes the buffer; the Zeroizing wrapper is left
    // empty, so nothing is wiped twice and no copy stays behind.
    std::mem::take(&mut *text)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn parse(text: &str) -> Option<SessionToken> {
        SessionToken::parse(&SecretString::from(text.to_owned()))
    }

    fn csrf_matches(token: &SessionToken, typed: &str) -> bool {
        token.csrf_matches(&SecretString::from(typed.to_owned()))
    }

    const ZEROS: &str = "rks1_0000000000000000000000000000000000000000000000000000000000000000";

    #[test]
    fn a_generated_token_round_trips_through_its_text() {
        let token = SessionToken::generate().unwrap();
        let text = token.to_text();

        assert_eq!(text.expose_secret().len(), SESSION_TOKEN_LEN);
        assert!(text.expose_secret().starts_with("rks1_"));
        let read = parse(text.expose_secret()).unwrap();
        assert_eq!(read.hash().as_bytes(), token.hash().as_bytes());
        assert_eq!(read.csrf().expose_secret(), token.csrf().expose_secret());
    }

    #[test]
    fn two_tokens_differ() {
        let one = SessionToken::generate().unwrap();
        let two = SessionToken::generate().unwrap();

        assert_ne!(one.hash().as_bytes(), two.hash().as_bytes());
        assert_ne!(one.to_text().expose_secret(), two.to_text().expose_secret());
    }

    #[test]
    fn every_byte_value_round_trips() {
        let text: String = (0..32_u8)
            .map(|byte| format!("{:02x}", byte.wrapping_mul(8).wrapping_add(7)))
            .fold(String::from("rks1_"), |text, pair| text + &pair);
        let token = parse(&text).unwrap();
        assert_eq!(token.to_text().expose_secret(), text);
        for value in 0..=255_u8 {
            let one = format!("rks1_{:02x}{}", value, "0".repeat(62));
            assert_eq!(parse(&one).unwrap().0[0], value, "{value}");
        }
        // Every byte that is not a lowercase hex digit is refused anywhere.
        for byte in (0..=127_u8).filter(|b| !b"0123456789abcdef".contains(b)) {
            for at in [5, 37, 68] {
                let mut bad = ZEROS.as_bytes().to_vec();
                bad[at] = byte;
                let bad = String::from_utf8(bad).unwrap();
                assert!(parse(&bad).is_none(), "{byte} at {at}");
            }
        }
    }

    #[test]
    fn every_hex_digit_reads_back() {
        let text = "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let token = parse(text).unwrap();

        assert_eq!(token.to_text().expose_secret(), text);
        assert_eq!(
            token.0.as_slice()[..8],
            [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]
        );
    }

    #[test]
    fn the_hash_and_the_csrf_token_are_labelled_sha256() {
        // Computed with: printf 'rakitra session v1\0' > in; head -c 32
        // /dev/zero >> in; sha256sum in (and the same for the CSRF label).
        let token = parse(ZEROS).unwrap();
        let hex = |bytes: &[u8]| prefixed("", bytes);

        assert_eq!(
            hex(token.hash().as_bytes()),
            "7fa10461eab98f34213cf64693d04de68aaeee62b0603dc36fa1505e597539b3"
        );
        assert_eq!(
            token.csrf().expose_secret(),
            "rkc1_3f180f8b324438e90b2963fa188c83d5b9e4d0d59c141f6b9c155d26f1f88b65"
        );
    }

    #[test]
    fn only_the_exact_shape_is_a_token() {
        let upper = ZEROS.replace("rks1_0", "rks1_A");
        let short = &ZEROS[..ZEROS.len() - 1];
        let long = format!("{ZEROS}0");
        for typed in [
            "",
            "rks1_",
            short,
            &long,
            &upper,
            &ZEROS.replace("rks1_", "rks2_"),
            &ZEROS.replace("rks1_", "RKS1_"),
            &ZEROS.replace("rks1_0", "rks1_g"),
            &ZEROS.replace("rks1_0", "rks1_é"),
            &format!(" {ZEROS}"),
            &format!("{ZEROS}\n"),
        ] {
            assert!(parse(typed).is_none(), "{typed:?}");
        }
        assert!(parse(ZEROS).is_some());
    }

    #[test]
    fn the_csrf_token_matches_only_its_own_session() {
        let token = SessionToken::generate().unwrap();
        let other = SessionToken::generate().unwrap();
        let csrf = token.csrf();
        let csrf = csrf.expose_secret();

        assert!(csrf_matches(&token, csrf));
        assert!(!csrf_matches(&other, csrf));
        assert!(!csrf_matches(&token, ""));
        assert!(!csrf_matches(&token, &csrf[..csrf.len() - 1]));
        assert!(!csrf_matches(&token, &format!("{csrf}0")));
        assert!(!csrf_matches(&token, &csrf.to_ascii_uppercase()));
        // The CSRF token is not the session token, nor its hash.
        assert!(!csrf_matches(&token, token.to_text().expose_secret()));
        assert_ne!(&csrf[5..], prefixed("", token.hash().as_bytes()));
    }

    #[test]
    fn a_stored_hash_reads_back() {
        let hash = SessionToken::generate().unwrap().hash();

        assert_eq!(
            SessionTokenHash::from_bytes(*hash.as_bytes()).as_bytes(),
            hash.as_bytes()
        );
    }

    #[test]
    fn debug_shows_no_secret() {
        let token = SessionToken::generate().unwrap();

        assert_eq!(format!("{token:?}"), "SessionToken(..)");
        assert_eq!(format!("{:?}", token.hash()), "SessionTokenHash(..)");
    }
}
