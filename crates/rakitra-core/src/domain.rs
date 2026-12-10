//! The host an app domain answers for: one hostname, or a wildcard.
//!
//! A domain is written as a [`Hostname`] (`app.example.com`) or a
//! [`WildcardHost`] (`*.example.com`). Text that starts with `*.` is read as
//! a wildcard, anything else as a hostname, so each domain has one spelling.

use std::fmt;
use std::str::FromStr;

use crate::host::{Hostname, ParseHostnameError, ParseWildcardError, WildcardHost};

/// Why a string is not a valid domain host.
///
/// The message is the one of the hostname or wildcard error, which never
/// repeats the rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseDomainHostError {
    /// The text is not a valid hostname.
    #[error(transparent)]
    Hostname(ParseHostnameError),
    /// The text starts with `*.` but is not a valid wildcard.
    #[error(transparent)]
    Wildcard(ParseWildcardError),
}

/// The host of an app domain: exactly one hostname, or every hostname one
/// label under a base.
///
/// Domains sort by hostname, each hostname before the wildcard over it, as
/// the database lists them.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum DomainHost {
    /// One hostname, such as `app.example.com`.
    Exact(Hostname),
    /// A wildcard, such as `*.example.com`.
    Wildcard(WildcardHost),
}

impl DomainHost {
    /// The hostname itself, or the base under a wildcard: `example.com` in
    /// both `example.com` and `*.example.com`.
    #[must_use]
    pub const fn hostname(&self) -> &Hostname {
        match self {
            Self::Exact(host) => host,
            Self::Wildcard(wildcard) => wildcard.base(),
        }
    }

    /// Whether this is a wildcard.
    #[must_use]
    pub const fn is_wildcard(&self) -> bool {
        matches!(self, Self::Wildcard(_))
    }
}

impl Ord for DomainHost {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.hostname()
            .cmp(other.hostname())
            .then(self.is_wildcard().cmp(&other.is_wildcard()))
    }
}

impl PartialOrd for DomainHost {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl From<Hostname> for DomainHost {
    fn from(host: Hostname) -> Self {
        Self::Exact(host)
    }
}

impl From<WildcardHost> for DomainHost {
    fn from(wildcard: WildcardHost) -> Self {
        Self::Wildcard(wildcard)
    }
}

impl fmt::Display for DomainHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(host) => host.fmt(f),
            Self::Wildcard(wildcard) => wildcard.fmt(f),
        }
    }
}

impl fmt::Debug for DomainHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DomainHost(\"{self}\")")
    }
}

impl FromStr for DomainHost {
    type Err = ParseDomainHostError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.starts_with("*.") {
            text.parse()
                .map(Self::Wildcard)
                .map_err(ParseDomainHostError::Wildcard)
        } else {
            text.parse()
                .map(Self::Exact)
                .map_err(ParseDomainHostError::Hostname)
        }
    }
}

impl serde::Serialize for DomainHost {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for DomainHost {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a hostname or a wildcard like *.example.com")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn domain(text: &str) -> Result<DomainHost, ParseDomainHostError> {
        text.parse()
    }

    #[test]
    fn reads_hostnames_and_wildcards_in_their_canonical_form() {
        let cases = [
            ("example.com", "example.com", "example.com", false),
            (
                "App.Example.COM.",
                "app.example.com",
                "app.example.com",
                false,
            ),
            ("*.example.com", "*.example.com", "example.com", true),
            (
                "*.App.Example.com.",
                "*.app.example.com",
                "app.example.com",
                true,
            ),
        ];
        for (text, canonical, hostname, is_wildcard) in cases {
            let host = domain(text).unwrap();
            assert_eq!(host.to_string(), canonical, "{text}");
            assert_eq!(host.hostname().as_str(), hostname, "{text}");
            assert_eq!(host.is_wildcard(), is_wildcard, "{text}");
            assert_eq!(domain(canonical), Ok(host.clone()));
            assert_eq!(format!("{host:?}"), format!("DomainHost(\"{canonical}\")"));
        }
    }

    #[test]
    fn a_wildcard_and_its_base_are_different_domains() {
        let exact = domain("example.com").unwrap();
        let wildcard = domain("*.example.com").unwrap();
        assert_ne!(exact, wildcard);
        assert_eq!(exact.hostname(), wildcard.hostname());
    }

    #[test]
    fn sorts_by_hostname_with_each_wildcard_after_its_base() {
        let mut hosts =
            ["*.b.com", "b.com", "*.a.com", "a.b.com", "a.com"].map(|t| domain(t).unwrap());
        hosts.sort();
        assert_eq!(
            hosts.map(|host| host.to_string()),
            ["a.b.com", "a.com", "*.a.com", "b.com", "*.b.com"]
        );
        let exact = domain("a.com").unwrap();
        assert_eq!(exact.cmp(&exact.clone()), std::cmp::Ordering::Equal);
        assert_eq!(
            exact.partial_cmp(&domain("*.a.com").unwrap()),
            Some(std::cmp::Ordering::Less)
        );
    }

    #[test]
    fn builds_from_either_kind() {
        let host: Hostname = "example.com".parse().unwrap();
        let wildcard: WildcardHost = "*.example.com".parse().unwrap();
        assert_eq!(DomainHost::from(host.clone()), DomainHost::Exact(host));
        assert_eq!(
            DomainHost::from(wildcard.clone()),
            DomainHost::Wildcard(wildcard)
        );
    }

    #[test]
    fn reports_the_error_of_the_kind_it_read() {
        let cases = [
            (
                "",
                ParseDomainHostError::Hostname(ParseHostnameError::Empty),
            ),
            (
                "localhost",
                ParseDomainHostError::Hostname(ParseHostnameError::SingleLabel),
            ),
            (
                "app.*.example.com",
                ParseDomainHostError::Hostname(ParseHostnameError::Wildcard),
            ),
            (
                "*example.com",
                ParseDomainHostError::Hostname(ParseHostnameError::InvalidCharacter),
            ),
            (
                "*",
                ParseDomainHostError::Hostname(ParseHostnameError::Wildcard),
            ),
            (
                "*.com",
                ParseDomainHostError::Wildcard(ParseWildcardError::Base(
                    ParseHostnameError::SingleLabel,
                )),
            ),
            (
                "*.*.example.com",
                ParseDomainHostError::Wildcard(ParseWildcardError::Base(
                    ParseHostnameError::Wildcard,
                )),
            ),
        ];
        for (text, error) in cases {
            assert_eq!(domain(text), Err(error), "{text:?}");
        }
        for sample in rakitra_testkit::strategy::WEIRD {
            if let Ok(host) = domain(sample) {
                assert_eq!(domain(&host.to_string()), Ok(host), "{sample:?}");
            }
        }
    }

    #[test]
    fn error_messages_are_the_inner_ones() {
        assert_eq!(
            ParseDomainHostError::Hostname(ParseHostnameError::Empty).to_string(),
            ParseHostnameError::Empty.to_string()
        );
        assert_eq!(
            ParseDomainHostError::Wildcard(ParseWildcardError::NotWildcard).to_string(),
            ParseWildcardError::NotWildcard.to_string()
        );
    }

    #[test]
    fn serde_uses_the_canonical_text() {
        let host = domain("*.Example.com").unwrap();
        assert_eq!(serde_json::to_string(&host).unwrap(), "\"*.example.com\"");
        assert_eq!(
            serde_json::from_str::<DomainHost>("\"*.example.com\"").unwrap(),
            host
        );
        let error = serde_json::from_str::<DomainHost>("\"*.com\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "wildcard base: hostname needs at least two labels, like example.com at line 1 column 7"
        );
        let error = serde_json::from_str::<DomainHost>("1").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: integer `1`, expected a hostname or a wildcard like *.example.com at line 1 column 1"
        );
    }

    proptest! {
        #[test]
        fn parses_as_the_kind_its_prefix_names(text in "(\\*\\.)?[a-zA-Z0-9.*-]{0,40}|\\PC{0,20}") {
            match domain(&text) {
                Ok(DomainHost::Exact(host)) => {
                    prop_assert!(!text.starts_with("*."));
                    prop_assert_eq!(text.parse::<Hostname>(), Ok(host));
                }
                Ok(DomainHost::Wildcard(wildcard)) => {
                    prop_assert_eq!(text.parse::<WildcardHost>(), Ok(wildcard));
                }
                Err(ParseDomainHostError::Hostname(error)) => {
                    prop_assert_eq!(text.parse::<Hostname>(), Err(error));
                }
                Err(ParseDomainHostError::Wildcard(error)) => {
                    prop_assert_eq!(text.parse::<WildcardHost>(), Err(error));
                }
            }
        }
    }
}
