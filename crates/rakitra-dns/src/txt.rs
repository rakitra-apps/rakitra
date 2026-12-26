//! The TXT value of a DNS-01 challenge.

use std::fmt;

use sha2::{Digest, Sha256};

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// The length of a SHA-256 digest in unpadded base64url.
const LEN: usize = 43;

/// Why a string is not a challenge TXT value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TxtError {
    /// Not 43 characters.
    #[error("a challenge TXT value is 43 characters")]
    Length,
    /// A character outside the base64url alphabet, or a last character that
    /// would carry bits beyond the 256 of a digest.
    #[error("a challenge TXT value is unpadded base64url of a SHA-256 digest")]
    Alphabet,
}

/// What a provider puts in the TXT record: the unpadded base64url SHA-256 of
/// the key authorization (RFC 8555 section 8.4).
#[derive(Clone, PartialEq, Eq)]
pub struct TxtValue(String);

impl TxtValue {
    /// The value for a key authorization (`token.thumbprint`).
    #[must_use]
    pub fn from_key_authorization(key_authorization: &str) -> Self {
        let digest = Sha256::digest(key_authorization.as_bytes());
        let mut out = String::with_capacity(LEN);
        for chunk in digest.chunks(3) {
            let mut bytes = [0_u8; 4];
            for (slot, byte) in bytes.iter_mut().skip(1).zip(chunk) {
                *slot = *byte;
            }
            let n = u32::from_be_bytes(bytes);
            // 1 byte gives 2 characters, 2 bytes 3, 3 bytes 4.
            for shift in [18_u32, 12, 6, 0]
                .into_iter()
                .take(chunk.len().saturating_add(1))
            {
                out.push(sextet(n, shift));
            }
        }
        Self(out)
    }

    /// Checks a value read back, for example from a name server.
    ///
    /// # Errors
    ///
    /// [`TxtError`] when it is not the base64url of a 32-byte digest.
    pub fn parse(text: &str) -> Result<Self, TxtError> {
        if text.len() != LEN {
            return Err(TxtError::Length);
        }
        if !text.bytes().all(|b| ALPHABET.contains(&b)) {
            return Err(TxtError::Alphabet);
        }
        // 43 characters carry 258 bits; the last two must be zero.
        let last = text
            .bytes()
            .next_back()
            .and_then(|b| ALPHABET.iter().position(|a| *a == b));
        if last.is_none_or(|index| index % 4 != 0) {
            return Err(TxtError::Alphabet);
        }
        Ok(Self(text.to_owned()))
    }

    /// The value as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn sextet(n: u32, shift: u32) -> char {
    let index = u8::try_from((n >> shift) & 63).unwrap_or_default();
    ALPHABET
        .get(usize::from(index))
        .copied()
        .map_or('A', char::from)
}

impl fmt::Debug for TxtValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TxtValue({})", self.0)
    }
}

impl fmt::Display for TxtValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn rfc_8555_style_vector() {
        // SHA-256("abc") = ba7816bf 8f01cfea 414140de 5dae2223 b00361a3 96177a9c b410ff61 f20015ad
        let value = TxtValue::from_key_authorization("abc");
        assert_eq!(
            value.as_str(),
            "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0"
        );
    }

    #[test]
    fn a_computed_value_parses_back() {
        for input in ["", "a", "token.thumbprint", &"x".repeat(5000)] {
            let value = TxtValue::from_key_authorization(input);
            assert_eq!(value.as_str().len(), 43);
            assert_eq!(TxtValue::parse(value.as_str()).unwrap(), value);
        }
    }

    #[test]
    fn the_length_must_be_43() {
        assert_eq!(TxtValue::parse(""), Err(TxtError::Length));
        assert_eq!(TxtValue::parse(&"A".repeat(42)), Err(TxtError::Length));
        assert_eq!(TxtValue::parse(&"A".repeat(44)), Err(TxtError::Length));
        assert!(TxtValue::parse(&"A".repeat(43)).is_ok());
    }

    #[test]
    fn the_alphabet_is_base64url_without_padding() {
        for bad in ["+", "/", "=", " ", "é"] {
            let text = format!("{}{bad}", "A".repeat(42));
            assert!(TxtValue::parse(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_last_character_cannot_carry_extra_bits() {
        assert!(TxtValue::parse(&format!("{}B", "A".repeat(42))).is_err());
        assert!(TxtValue::parse(&format!("{}E", "A".repeat(42))).is_ok());
    }

    #[test]
    fn a_value_prints_with_and_without_its_wrapper() {
        let value = TxtValue::parse("LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo").unwrap();
        assert_eq!(
            value.to_string(),
            "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo"
        );
        assert!(format!("{value:?}").starts_with("TxtValue("));
    }
}
