//! The credentials of a private Git repository (ADR 0011, amendment 3.5d):
//! an HTTPS token and the user name sent with it.
//!
//! The token is a secret: it lives in a [`SecretString`], `Debug` never
//! shows it, it has no `Serialize`, and no error repeats it. The user name
//! is not secret. Both end up in an `Authorization: Basic` header, so a
//! user name never holds the `:` that separates them.

use std::fmt;
use std::str::FromStr;

use secrecy::{ExposeSecret, SecretString};

/// The most characters a repository token may have.
pub const MAX_GIT_TOKEN_LEN: usize = 1024;

/// The most characters a repository user name may have.
pub const MAX_GIT_USERNAME_LEN: usize = 64;

/// The user name sent with a token when none is given. GitHub and GitLab
/// accept any user name with a token.
pub const DEFAULT_GIT_USERNAME: &str = "x-access-token";

/// Why a string is not a valid repository token.
///
/// The messages never repeat the rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseGitTokenError {
    /// The token is empty.
    #[error("repository token is empty")]
    Empty,
    /// The token is longer than [`MAX_GIT_TOKEN_LEN`] characters.
    #[error("repository token is longer than 1024 characters")]
    TooLong,
    /// The token has a character outside visible ASCII: a space, a control
    /// character or a non-ASCII letter.
    #[error("repository token may only contain visible ASCII characters, without spaces")]
    InvalidCharacter,
}

/// An HTTPS token for a private Git repository: 1 to 1024 visible ASCII
/// characters (`0x21` to `0x7E`).
pub struct GitToken(SecretString);

impl GitToken {
    /// The token itself, for the one place that sends it.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl Clone for GitToken {
    /// Another copy of the secret, wiped when dropped as this one is: the
    /// request that carries a token to the helper is cloned whole.
    fn clone(&self) -> Self {
        Self(SecretString::from(self.expose_secret()))
    }
}

impl fmt::Debug for GitToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitToken(..)")
    }
}

impl FromStr for GitToken {
    type Err = ParseGitTokenError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseGitTokenError::Empty);
        }
        if text.len() > MAX_GIT_TOKEN_LEN {
            return Err(ParseGitTokenError::TooLong);
        }
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ParseGitTokenError::InvalidCharacter);
        }
        Ok(Self(SecretString::from(text)))
    }
}

impl<'de> serde::Deserialize<'de> for GitToken {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a repository token")
    }
}

/// Why a string is not a valid repository user name.
///
/// The messages never repeat the rejected input: a token may have been
/// typed into the wrong field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseGitUsernameError {
    /// The name is empty.
    #[error("repository user name is empty")]
    Empty,
    /// The name is longer than [`MAX_GIT_USERNAME_LEN`] characters.
    #[error("repository user name is longer than 64 characters")]
    TooLong,
    /// The name has a character other than letters, digits and `._@+-`.
    #[error("repository user name may only contain letters, digits and . _ @ + -")]
    InvalidCharacter,
}

/// The user name sent with a repository token, such as `x-access-token`
/// or `x-token-auth`: 1 to 64 letters, digits and `._@+-`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GitUsername(Box<str>);

impl GitUsername {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for GitUsername {
    /// [`DEFAULT_GIT_USERNAME`].
    fn default() -> Self {
        Self(DEFAULT_GIT_USERNAME.into())
    }
}

impl AsRef<str> for GitUsername {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitUsername {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for GitUsername {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GitUsername({:?})", self.0)
    }
}

impl FromStr for GitUsername {
    type Err = ParseGitUsernameError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseGitUsernameError::Empty);
        }
        if text.len() > MAX_GIT_USERNAME_LEN {
            return Err(ParseGitUsernameError::TooLong);
        }
        if !text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'@' | b'+' | b'-')
        }) {
            return Err(ParseGitUsernameError::InvalidCharacter);
        }
        Ok(Self(text.into()))
    }
}

impl serde::Serialize for GitUsername {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for GitUsername {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a repository user name")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn reads_tokens_of_visible_ascii() {
        let longest = "a".repeat(MAX_GIT_TOKEN_LEN);
        for text in [
            "ghp_0123456789abcdefABCDEF",
            "glpat-xxxxxxxxxxxxxxxxxxxx",
            "x",
            "!~",
            "a:b@c/d+e=f%g$h\"i\\j",
            longest.as_str(),
        ] {
            let token: GitToken = text.parse().unwrap();
            assert_eq!(token.expose_secret(), text);
        }
    }

    #[test]
    fn refuses_empty_long_and_invisible_tokens() {
        let too_long = "a".repeat(MAX_GIT_TOKEN_LEN + 1);
        let cases = [
            ("", ParseGitTokenError::Empty),
            (too_long.as_str(), ParseGitTokenError::TooLong),
            ("ghp abc", ParseGitTokenError::InvalidCharacter),
            ("ghp\tabc", ParseGitTokenError::InvalidCharacter),
            ("ghp\nabc", ParseGitTokenError::InvalidCharacter),
            ("ghp\0abc", ParseGitTokenError::InvalidCharacter),
            ("ghp\u{7f}", ParseGitTokenError::InvalidCharacter),
            ("tökén", ParseGitTokenError::InvalidCharacter),
            (" ghp", ParseGitTokenError::InvalidCharacter),
        ];
        for (text, error) in cases {
            assert_eq!(text.parse::<GitToken>().unwrap_err(), error, "{text:?}");
        }
    }

    #[test]
    fn a_cloned_token_holds_the_same_secret() {
        let token: GitToken = "ghp_secret".parse().unwrap();

        let copy = token.clone();
        drop(token);

        assert_eq!(copy.expose_secret(), "ghp_secret");
    }

    #[test]
    fn a_token_never_shows_itself() {
        let token: GitToken = "ghp_secret".parse().unwrap();
        assert_eq!(format!("{token:?}"), "GitToken(..)");
        for text in ["ghp_secret ", "ghp_secret\n", ""] {
            let message = text.parse::<GitToken>().unwrap_err().to_string();
            assert!(!message.contains("ghp_secret"), "{message}");
        }
        let error = serde_json::from_str::<GitToken>(r#""ghp_secret x""#).unwrap_err();
        assert!(!error.to_string().contains("ghp_secret"), "{error}");
    }

    #[test]
    fn tokens_come_in_through_serde() {
        let token: GitToken = serde_json::from_str(r#""ghp_\"q\"""#).unwrap();
        assert_eq!(token.expose_secret(), "ghp_\"q\"");
        let error = serde_json::from_str::<GitToken>("7").unwrap_err();
        assert!(error.to_string().contains("a repository token"), "{error}");
    }

    #[test]
    fn reads_user_names() {
        let longest = "a".repeat(MAX_GIT_USERNAME_LEN);
        for text in [
            "x-access-token",
            "x-token-auth",
            "oauth2",
            "me@example.com",
            "a.b_c+d",
            "7",
            longest.as_str(),
        ] {
            let name: GitUsername = text.parse().unwrap();
            assert_eq!(name.as_str(), text);
            assert_eq!(name.as_ref(), text);
            assert_eq!(name.to_string(), text);
        }
    }

    #[test]
    fn refuses_user_names_that_would_break_the_header() {
        let too_long = "a".repeat(MAX_GIT_USERNAME_LEN + 1);
        let cases = [
            ("", ParseGitUsernameError::Empty),
            (too_long.as_str(), ParseGitUsernameError::TooLong),
            ("user:pass", ParseGitUsernameError::InvalidCharacter),
            ("a b", ParseGitUsernameError::InvalidCharacter),
            ("a\nb", ParseGitUsernameError::InvalidCharacter),
            ("a/b", ParseGitUsernameError::InvalidCharacter),
            ("a%b", ParseGitUsernameError::InvalidCharacter),
            ("a$b", ParseGitUsernameError::InvalidCharacter),
            ("ünï", ParseGitUsernameError::InvalidCharacter),
        ];
        for (text, error) in cases {
            assert_eq!(text.parse::<GitUsername>().unwrap_err(), error, "{text:?}");
        }
    }

    #[test]
    fn the_default_user_name_is_x_access_token() {
        assert_eq!(GitUsername::default().as_str(), "x-access-token");
        assert_eq!(
            DEFAULT_GIT_USERNAME.parse::<GitUsername>().unwrap(),
            GitUsername::default()
        );
    }

    #[test]
    fn user_names_go_through_serde_as_their_text() {
        let name: GitUsername = serde_json::from_str(r#""x-token-auth""#).unwrap();
        assert_eq!(serde_json::to_string(&name).unwrap(), r#""x-token-auth""#);
        assert_eq!(format!("{name:?}"), r#"GitUsername("x-token-auth")"#);
        let error = serde_json::from_str::<GitUsername>(r#""a:b""#).unwrap_err();
        assert!(error.to_string().contains("letters, digits"), "{error}");
        let error = serde_json::from_str::<GitUsername>("7").unwrap_err();
        assert!(
            error.to_string().contains("a repository user name"),
            "{error}"
        );
    }

    proptest! {
        #[test]
        fn a_token_is_accepted_exactly_when_it_is_visible_ascii(text in "\\PC{0,8}|[!-~]{1,40}") {
            let valid = !text.is_empty()
                && text.len() <= MAX_GIT_TOKEN_LEN
                && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte));
            prop_assert_eq!(text.parse::<GitToken>().is_ok(), valid);
        }

        #[test]
        fn no_user_name_holds_a_colon_or_a_space(text in "\\PC{0,70}") {
            if let Ok(name) = text.parse::<GitUsername>() {
                prop_assert!(!name.as_str().contains([':', ' ']));
                prop_assert_eq!(name.as_str(), text.as_str());
            }
        }
    }
}
