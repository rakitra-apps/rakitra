//! API tokens (ADR 0059): `rkt1_` and 64 lowercase hex digits, 256 random
//! bits shown once. The server stores SHA-256 of the token under its own
//! label, so neither the database nor a session token's hash passes for one.

use std::fmt;

use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::AuthError;
use crate::random::fill_random;
use crate::session::{TOKEN_BYTES, decode, prefixed};

/// What an API token starts with.
pub const API_TOKEN_PREFIX: &str = "rkt1_";

/// The label hashed in front of a token for its stored hash.
const HASH_LABEL: &[u8] = b"rakitra api token v1\0";

/// An API token: whoever presents it acts with what it was made for.
pub struct ApiToken(Zeroizing<[u8; TOKEN_BYTES]>);

impl fmt::Debug for ApiToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiToken(..)")
    }
}

impl ApiToken {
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
    /// `rkt1_` and 64 lowercase hex digits.
    #[must_use]
    pub fn parse(typed: &SecretString) -> Option<Self> {
        decode(typed, API_TOKEN_PREFIX).map(Self)
    }

    /// Whether `typed` claims to be an API token, by its prefix.
    #[must_use]
    pub fn is_one(typed: &SecretString) -> bool {
        typed.expose_secret().starts_with(API_TOKEN_PREFIX)
    }

    /// The token as the client keeps it.
    #[must_use]
    pub fn to_text(&self) -> SecretString {
        SecretString::from(prefixed(API_TOKEN_PREFIX, self.0.as_slice()))
    }

    /// The hash the server stores and looks the token up by. Like a
    /// session's, it is found in an index and never compared.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(HASH_LABEL);
        digest.update(self.0.as_slice());
        digest.finalize().into()
    }
}

#[cfg(test)]
mod tests {
    use secrecy::{ExposeSecret as _, SecretString};

    use super::ApiToken;
    use crate::SessionToken;

    fn text(typed: &str) -> SecretString {
        SecretString::from(typed.to_owned())
    }

    #[test]
    fn a_token_reads_back_and_two_differ() {
        let one = ApiToken::generate().unwrap();
        let two = ApiToken::generate().unwrap();

        let back = ApiToken::parse(&one.to_text()).unwrap();

        assert!(one.to_text().expose_secret().starts_with("rkt1_"));
        assert_eq!(one.to_text().expose_secret().len(), 69);
        assert_eq!(back.hash(), one.hash());
        assert_ne!(one.hash(), two.hash());
    }

    #[test]
    fn anything_else_is_no_token() {
        let zeros = "0".repeat(64);
        for typed in [
            String::new(),
            "rkt1_".to_owned(),
            format!("rks1_{zeros}"),
            format!("rkt1_{}", "0".repeat(63)),
            format!("rkt1_{}", "0".repeat(65)),
            format!("rkt1_{}", "A".repeat(64)),
            format!(" rkt1_{zeros}"),
        ] {
            assert!(ApiToken::parse(&text(&typed)).is_none(), "{typed}");
        }
        assert!(SessionToken::parse(&ApiToken::generate().unwrap().to_text()).is_none());
    }
}
