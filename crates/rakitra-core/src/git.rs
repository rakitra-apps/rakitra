//! The Git repository and branch an app is deployed from (ADR 0011,
//! amendment 3.5b).
//!
//! Both end up as arguments of `git clone`, which the helper runs through
//! `systemd-run` as the app's user, so the types accept only a small,
//! plain alphabet: no `%` or `$`, which systemd would read as specifiers or
//! variables, no whitespace, and nothing `git` could take for an option.

use std::fmt;
use std::str::FromStr;

use crate::host::{Hostname, ParseHostnameError};
use crate::text::decimal;

/// The most characters a repository URL may have.
pub const MAX_GIT_URL_LEN: usize = 512;

/// The most segments the path of a repository URL may have.
const MAX_PATH_SEGMENTS: usize = 32;

/// The most characters a branch name may have.
pub const MAX_GIT_BRANCH_LEN: usize = 255;

/// The only scheme a repository URL may have.
const SCHEME: &str = "https://";

/// Why a string is not a valid repository URL.
///
/// The messages never repeat the rejected input: it may hold a token typed
/// into the wrong field, and it may end up in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseGitUrlError {
    /// The URL is longer than [`MAX_GIT_URL_LEN`] characters.
    #[error("repository url is longer than 512 characters")]
    TooLong,
    /// The URL does not start with `https://`.
    #[error("repository url must start with https://")]
    NotHttps,
    /// The URL names a user or a password before its host.
    #[error(
        "repository url must not hold a user name or a token; private repositories get their token separately"
    )]
    UserInfo,
    /// The URL has a query (`?`) or a fragment (`#`).
    #[error("repository url must not have a query or a fragment")]
    QueryOrFragment,
    /// The host is not a valid hostname.
    #[error("repository url has an invalid host: {0}")]
    Host(ParseHostnameError),
    /// The port is not a number from 1 to 65535.
    #[error("repository url has a port that is not a number from 1 to 65535")]
    Port,
    /// The URL has no path after its host.
    #[error("repository url has no path, like https://example.com/team/app.git")]
    NoPath,
    /// The path has an empty segment: `//`, or a `/` at its end.
    #[error("repository url has an empty path segment")]
    EmptySegment,
    /// A path segment is `.` or `..`.
    #[error("repository url has a . or .. path segment")]
    DotSegment,
    /// The path has more than 32 segments.
    #[error("repository url has more than 32 path segments")]
    TooManySegments,
    /// The path has a character other than letters, digits and `._~+@-`,
    /// percent-encoding included.
    #[error("repository url path may only contain letters, digits and . _ ~ + @ -")]
    InvalidCharacter,
}

/// An `https` URL of a Git repository, such as
/// `https://example.com/team/app.git`, with its host in lowercase.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GitUrl(Box<str>);

impl GitUrl {
    /// The URL as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `other` leads to the same server: the same host and port,
    /// with no port the same as 443. A token given for one server is never
    /// sent to another (ADR 0011, amendment 3.5d).
    #[must_use]
    pub fn same_origin(&self, other: &Self) -> bool {
        self.origin() == other.origin()
    }

    /// The host and port, from the canonical form `parse` wrote.
    fn origin(&self) -> (&str, u16) {
        let rest = self.0.get(SCHEME.len()..).unwrap_or_default();
        let authority = rest
            .split_once('/')
            .map_or(rest, |(authority, _)| authority);
        match authority.split_once(':') {
            Some((host, port)) => (host, port.parse().unwrap_or(DEFAULT_PORT)),
            None => (authority, DEFAULT_PORT),
        }
    }
}

/// The port of an `https` URL that names none.
const DEFAULT_PORT: u16 = 443;

impl AsRef<str> for GitUrl {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for GitUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GitUrl({:?})", self.0)
    }
}

impl FromStr for GitUrl {
    type Err = ParseGitUrlError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() > MAX_GIT_URL_LEN {
            return Err(ParseGitUrlError::TooLong);
        }
        let rest = text
            .strip_prefix(SCHEME)
            .ok_or(ParseGitUrlError::NotHttps)?;
        if rest.contains(['?', '#']) {
            return Err(ParseGitUrlError::QueryOrFragment);
        }
        let (authority, path) = rest.split_once('/').ok_or(ParseGitUrlError::NoPath)?;
        if authority.contains('@') {
            return Err(ParseGitUrlError::UserInfo);
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(parse_port(port)?)),
            None => (authority, None),
        };
        let host: Hostname = host.parse().map_err(ParseGitUrlError::Host)?;
        check_path(path)?;
        let url = match port {
            Some(port) => format!("{SCHEME}{host}:{port}/{path}"),
            None => format!("{SCHEME}{host}/{path}"),
        };
        Ok(Self(url.into_boxed_str()))
    }
}

/// Reads a port from 1 to 65535, in plain digits.
fn parse_port(text: &str) -> Result<u16, ParseGitUrlError> {
    decimal(text)
        .ok()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|&port| port != 0)
        .ok_or(ParseGitUrlError::Port)
}

/// Checks the path of a repository URL, without its leading `/`.
fn check_path(path: &str) -> Result<(), ParseGitUrlError> {
    if path.is_empty() {
        return Err(ParseGitUrlError::NoPath);
    }
    let mut segments = 0_usize;
    for segment in path.split('/') {
        segments = segments.saturating_add(1);
        if segments > MAX_PATH_SEGMENTS {
            return Err(ParseGitUrlError::TooManySegments);
        }
        if segment.is_empty() {
            return Err(ParseGitUrlError::EmptySegment);
        }
        if segment == "." || segment == ".." {
            return Err(ParseGitUrlError::DotSegment);
        }
        if !segment.bytes().all(is_path_byte) {
            return Err(ParseGitUrlError::InvalidCharacter);
        }
    }
    Ok(())
}

/// Whether `byte` may appear in a path segment.
const fn is_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'@' | b'-')
}

impl serde::Serialize for GitUrl {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for GitUrl {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "an https url of a git repository")
    }
}

/// Why a string is not a valid branch name.
///
/// The messages never repeat the rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseGitBranchError {
    /// The name is empty.
    #[error("branch name is empty")]
    Empty,
    /// The name is longer than [`MAX_GIT_BRANCH_LEN`] characters.
    #[error("branch name is longer than 255 characters")]
    TooLong,
    /// The name has a character other than letters, digits and `._/+-`.
    #[error("branch name may only contain letters, digits and . _ / + -")]
    InvalidCharacter,
    /// The name starts with `-`, `.` or `/`.
    #[error("branch name must not start with -, . or /")]
    BadStart,
    /// The name ends with `/` or `.`.
    #[error("branch name must not end with / or .")]
    BadEnd,
    /// The name has `..` in it.
    #[error("branch name must not contain ..")]
    DoubleDot,
    /// The name has `//` in it.
    #[error("branch name must not contain //")]
    EmptySegment,
    /// A part between slashes starts with `.`.
    #[error("branch name has a part that starts with .")]
    DotSegment,
    /// A part between slashes ends with `.lock`.
    #[error("branch name has a part that ends with .lock")]
    LockSuffix,
    /// The name is `HEAD`.
    #[error("branch name must not be HEAD")]
    Head,
}

/// The name of a Git branch, such as `main` or `release/2.x`, as
/// `git check-ref-format --branch` accepts it, in a smaller alphabet.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GitBranch(Box<str>);

impl GitBranch {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for GitBranch {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for GitBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GitBranch({:?})", self.0)
    }
}

impl FromStr for GitBranch {
    type Err = ParseGitBranchError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseGitBranchError::Empty);
        }
        if text.len() > MAX_GIT_BRANCH_LEN {
            return Err(ParseGitBranchError::TooLong);
        }
        if !text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b'+' | b'-')
        }) {
            return Err(ParseGitBranchError::InvalidCharacter);
        }
        if text.starts_with(['-', '.', '/']) {
            return Err(ParseGitBranchError::BadStart);
        }
        if text.ends_with(['/', '.']) {
            return Err(ParseGitBranchError::BadEnd);
        }
        if text.contains("..") {
            return Err(ParseGitBranchError::DoubleDot);
        }
        for part in text.split('/') {
            if part.is_empty() {
                return Err(ParseGitBranchError::EmptySegment);
            }
            if part.starts_with('.') {
                return Err(ParseGitBranchError::DotSegment);
            }
            // Case folded: a case-insensitive file system treats `.LOCK`
            // like git's own lock files.
            let lock = part
                .len()
                .checked_sub(".lock".len())
                .and_then(|at| part.get(at..))
                .is_some_and(|tail| tail.eq_ignore_ascii_case(".lock"));
            if lock {
                return Err(ParseGitBranchError::LockSuffix);
            }
        }
        if text == "HEAD" {
            return Err(ParseGitBranchError::Head);
        }
        Ok(Self(text.into()))
    }
}

impl serde::Serialize for GitBranch {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for GitBranch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a git branch name")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
