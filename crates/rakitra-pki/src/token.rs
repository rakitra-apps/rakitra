//! The token that lets one worker join.

use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use crate::PkiError;

/// The start of every join token, so a leaked one is easy to find.
pub const TOKEN_PREFIX: &str = "rjt1_";

/// How long a join token lives: 15 minutes.
pub const JOIN_TOKEN_TTL_SECS: i64 = 15 * 60;

/// The random part: 32 bytes, 64 hex digits.
const BODY_HEX_LEN: usize = 64;

/// A join token. Shown once, when made; only [`JoinToken::hash`] is kept.
pub struct JoinToken(SecretString);

impl JoinToken {
    /// A new token from the system's random source.
    ///
    /// # Errors
    ///
    /// [`PkiError::Random`] when the random source fails.
    pub fn generate() -> Result<Self, PkiError> {
        random_bytes().map(|bytes| Self::from_bytes(&bytes))
    }

    /// The token whose body is `bytes` in hex.
    fn from_bytes(bytes: &[u8; BODY_HEX_LEN / 2]) -> Self {
        let mut text = String::with_capacity(TOKEN_PREFIX.len().saturating_add(BODY_HEX_LEN));
        text.push_str(TOKEN_PREFIX);
        for byte in bytes {
            push_hex(&mut text, *byte);
        }
        Self(SecretString::from(text))
    }

    /// Reads a token a worker sent; `None` unless it has the exact shape,
    /// so nothing else reaches the database.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let body = text.strip_prefix(TOKEN_PREFIX)?;
        let shaped = body.len() == BODY_HEX_LEN
            && body
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        shaped.then(|| Self(SecretString::from(text.to_owned())))
    }

    /// The token as text, to show once.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    /// The SHA-256 of the token, which is what the database keeps. The
    /// token is 256 random bits, so a fast hash is enough.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.0.expose_secret().as_bytes()).into()
    }
}

impl std::fmt::Debug for JoinToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JoinToken(..)")
    }
}

/// Random bytes for a token body. The system source fails only when the
/// kernel has none, which the tests cannot cause.
#[cfg_attr(coverage_nightly, coverage(off))]
fn random_bytes() -> Result<zeroize::Zeroizing<[u8; BODY_HEX_LEN / 2]>, PkiError> {
    let mut bytes = zeroize::Zeroizing::new([0_u8; BODY_HEX_LEN / 2]);
    getrandom::fill(bytes.as_mut_slice()).map_err(PkiError::Random)?;
    Ok(bytes)
}

fn push_hex(text: &mut String, byte: u8) {
    text.push(hex_digit(byte >> 4));
    text.push(hex_digit(byte & 0x0f));
}

fn hex_digit(nibble: u8) -> char {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    DIGITS
        .get(usize::from(nibble))
        .copied()
        .map_or('0', char::from)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_token_lives_15_minutes() {
        assert_eq!(JOIN_TOKEN_TTL_SECS, 900);
    }

    #[test]
    fn a_byte_is_two_lowercase_hex_digits_high_nibble_first() {
        for (byte, text) in [
            (0x00, "00"),
            (0x1f, "1f"),
            (0xa5, "a5"),
            (0xf0, "f0"),
            (0xff, "ff"),
        ] {
            let mut out = String::new();
            push_hex(&mut out, byte);
            assert_eq!(out, text);
        }
    }

    #[test]
    fn a_generated_token_has_the_shape_and_parses_back() {
        let token = JoinToken::generate().unwrap();

        assert!(token.expose().starts_with(TOKEN_PREFIX));
        assert_eq!(token.expose().len(), TOKEN_PREFIX.len() + BODY_HEX_LEN);
        let again = JoinToken::parse(token.expose()).unwrap();
        assert_eq!(again.hash(), token.hash());
    }

    #[test]
    fn two_tokens_differ_and_hash_differently() {
        let (first, second) = (
            JoinToken::generate().unwrap(),
            JoinToken::generate().unwrap(),
        );

        assert_ne!(first.expose(), second.expose());
        assert_ne!(first.hash(), second.hash());
    }

    #[test]
    fn a_token_of_another_shape_is_refused() {
        let good = "a".repeat(BODY_HEX_LEN);
        assert!(JoinToken::parse(&format!("{TOKEN_PREFIX}{good}")).is_some());

        for bad in [
            String::new(),
            good.clone(),
            format!("rjt2_{good}"),
            format!("{TOKEN_PREFIX}{}", "a".repeat(BODY_HEX_LEN - 1)),
            format!("{TOKEN_PREFIX}{}", "a".repeat(BODY_HEX_LEN + 1)),
            format!("{TOKEN_PREFIX}{}", "A".repeat(BODY_HEX_LEN)),
            format!("{TOKEN_PREFIX}{}", "g".repeat(BODY_HEX_LEN)),
            format!("{TOKEN_PREFIX}{good} "),
        ] {
            assert!(JoinToken::parse(&bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn debug_never_shows_the_token() {
        let token = JoinToken::generate().unwrap();

        assert_eq!(format!("{token:?}"), "JoinToken(..)");
    }
}
