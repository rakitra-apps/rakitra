//! The path an app's HTTP health check asks for (ADR 0021).
//!
//! Only characters that stand for themselves in a request target, so the
//! value can add nothing to the request line: no space, no control
//! character, no query, fragment or percent-encoding.

use std::fmt;
use std::str::FromStr;

/// The most bytes a health check path may have.
const MAX_LEN: usize = 256;

/// Why a string is not a health check path. The message never repeats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a health check path starts with / and has at most 256 of A-Z a-z 0-9 / . _ - ~")]
pub struct ParseHealthPathError;

/// A path such as `/health`, asked of an instance on loopback.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct HealthPath(Box<str>);

impl HealthPath {
    /// The path as text, with its leading `/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HealthPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for HealthPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("HealthPath").field(&self.0).finish()
    }
}

impl FromStr for HealthPath {
    type Err = ParseHealthPathError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/._-~".contains(&byte);
        if text.starts_with('/') && text.len() <= MAX_LEN && text.bytes().all(plain) {
            Ok(Self(text.into()))
        } else {
            Err(ParseHealthPathError)
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn plain_paths_are_taken_as_they_are() {
        let longest = format!("/{}", "a".repeat(MAX_LEN - 1));
        for text in ["/", "/health", "/a/b-c_d.e~f", "//", "/..", &longest] {
            let path: HealthPath = text.parse().unwrap();
            assert_eq!(path.as_str(), text);
            assert_eq!(path.to_string(), text);
            assert_eq!(format!("{path:?}"), format!("HealthPath({text:?})"));
        }
    }

    #[test]
    fn anything_that_could_change_the_request_is_refused() {
        let too_long = format!("/{}", "a".repeat(MAX_LEN));
        for text in [
            "",
            "health",
            "http://example.com/health",
            "/a b",
            "/a\r\nHost: x",
            "/a\tb",
            "/a\0",
            "/a?x=1",
            "/a#b",
            "/a%2e",
            "/a\\b",
            "/é",
            &too_long,
        ] {
            assert_eq!(
                text.parse::<HealthPath>(),
                Err(ParseHealthPathError),
                "{text:?}"
            );
        }
    }
}
