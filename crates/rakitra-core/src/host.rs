//! Hostnames and wildcard hostnames, as used for app domains.
//!
//! Only ASCII is accepted. An internationalized name is entered in its
//! punycode form (`xn--…`), which is kept as typed: Rakitra converts no
//! Unicode, so two names that merely look alike can never be the same
//! hostname. Each label has 1 to 63 letters, digits and hyphens, not at its
//! start or end, and the whole name has at most 253 characters and at least
//! two labels. The last label must not be all digits, so an IPv4 address is
//! never mistaken for a hostname.
//!
//! Hostnames are case-insensitive, so the text form is folded to lowercase
//! and a trailing dot is dropped: `Example.COM.` and `example.com` are the
//! same hostname, written `example.com`.

use std::fmt;
use std::str::FromStr;

/// The most characters a hostname may have (RFC 1035, without the dot that
/// ends a fully qualified name).
const MAX_LEN: usize = 253;

/// The most characters one label may have.
const MAX_LABEL_LEN: usize = 63;

/// Why a string is not a valid hostname.
///
/// The messages never repeat the rejected input: it comes from outside and
/// may end up in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseHostnameError {
    /// The hostname is empty, or only a dot.
    #[error("hostname is empty")]
    Empty,
    /// The hostname has characters outside ASCII.
    #[error("hostname is not ascii; enter an internationalized name in its punycode (xn--) form")]
    NotAscii,
    /// The hostname is longer than 253 characters.
    #[error("hostname is longer than 253 characters")]
    TooLong,
    /// Two dots in a row, or a dot at the start.
    #[error("hostname has an empty label")]
    EmptyLabel,
    /// A label is `*`.
    #[error("hostname is a wildcard; a wildcard is only allowed as *.<hostname>")]
    Wildcard,
    /// A label has a character other than letters, digits and `-`.
    #[error("hostname may only contain letters, digits, - and .")]
    InvalidCharacter,
    /// A label is longer than 63 characters.
    #[error("hostname has a label longer than 63 characters")]
    LabelTooLong,
    /// A label starts or ends with a hyphen.
    #[error("hostname has a label that starts or ends with -")]
    HyphenAtLabelEdge,
    /// A label has `--` in its third and fourth characters without being
    /// punycode (RFC 5891 reserves those labels).
    #[error(
        "hostname has a label with -- in its third and fourth characters that does not start with xn--"
    )]
    ReservedLabel,
    /// The hostname has a single label, such as `localhost`.
    #[error("hostname needs at least two labels, like example.com")]
    SingleLabel,
    /// The last label is all digits, as in an IPv4 address.
    #[error("hostname's last label is all digits; an ip address is not a hostname")]
    NumericTopLabel,
}

/// A valid hostname, in lowercase and without a trailing dot.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hostname(Box<str>);

impl Hostname {
    /// The hostname as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Hostname {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hostname({:?})", self.0)
    }
}

impl FromStr for Hostname {
    type Err = ParseHostnameError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.strip_suffix('.').unwrap_or(text);
        if text.is_empty() {
            return Err(ParseHostnameError::Empty);
        }
        if !text.is_ascii() {
            return Err(ParseHostnameError::NotAscii);
        }
        // ASCII, so bytes and characters agree.
        if text.len() > MAX_LEN {
            return Err(ParseHostnameError::TooLong);
        }
        let host = text.to_ascii_lowercase();
        let mut labels = host.split('.');
        let mut top = labels.next().unwrap_or_default();
        check_label(top)?;
        let mut single = true;
        for label in labels {
            check_label(label)?;
            top = label;
            single = false;
        }
        if single {
            return Err(ParseHostnameError::SingleLabel);
        }
        if top.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ParseHostnameError::NumericTopLabel);
        }
        Ok(Self(host.into_boxed_str()))
    }
}

/// Checks one lowercase ASCII label.
fn check_label(label: &str) -> Result<(), ParseHostnameError> {
    if label.is_empty() {
        return Err(ParseHostnameError::EmptyLabel);
    }
    if label == "*" {
        return Err(ParseHostnameError::Wildcard);
    }
    if !label
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(ParseHostnameError::InvalidCharacter);
    }
    if label.len() > MAX_LABEL_LEN {
        return Err(ParseHostnameError::LabelTooLong);
    }
    if label.starts_with('-') || label.ends_with('-') {
        return Err(ParseHostnameError::HyphenAtLabelEdge);
    }
    if label.get(2..4) == Some("--") && !label.starts_with("xn--") {
        return Err(ParseHostnameError::ReservedLabel);
    }
    Ok(())
}

impl serde::Serialize for Hostname {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Hostname {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a hostname")
    }
}

/// Why a string is not a valid wildcard hostname.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseWildcardError {
    /// The text does not start with `*.`.
    #[error("wildcard must start with *.")]
    NotWildcard,
    /// The wildcard is longer than 253 characters.
    #[error("wildcard is longer than 253 characters")]
    TooLong,
    /// What follows `*.` is not a valid hostname.
    ///
    /// The hostname error is part of the message rather than a `source`, so
    /// a caller that prints the error chain does not show it twice.
    #[error("wildcard base: {0}")]
    Base(ParseHostnameError),
}

/// A wildcard hostname: `*.` and a [`Hostname`], such as `*.example.com`.
///
/// The `*` stands for exactly one label, and only as the leftmost one.
/// Whether a wildcard may be used (it needs the DNS-01 challenge) is decided
/// where a domain is added, not here.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WildcardHost {
    base: Hostname,
}

impl WildcardHost {
    /// The hostname under the wildcard: `example.com` in `*.example.com`.
    #[must_use]
    pub const fn base(&self) -> &Hostname {
        &self.base
    }
}

impl fmt::Display for WildcardHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "*.{}", self.base)
    }
}

impl fmt::Debug for WildcardHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WildcardHost(\"*.{}\")", self.base)
    }
}

impl FromStr for WildcardHost {
    type Err = ParseWildcardError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let base = text
            .strip_prefix("*.")
            .ok_or(ParseWildcardError::NotWildcard)?;
        let base: Hostname = base.parse().map_err(ParseWildcardError::Base)?;
        Self::try_from(base)
    }
}

impl TryFrom<Hostname> for WildcardHost {
    type Error = ParseWildcardError;

    /// Puts `*.` in front of `base`, which must leave room for it.
    fn try_from(base: Hostname) -> Result<Self, Self::Error> {
        // `*.` takes two of the 253 characters.
        if base.as_str().len() > MAX_LEN.saturating_sub(2) {
            return Err(ParseWildcardError::TooLong);
        }
        Ok(Self { base })
    }
}

impl serde::Serialize for WildcardHost {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for WildcardHost {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a wildcard hostname")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn host(text: &str) -> Result<Hostname, ParseHostnameError> {
        text.parse()
    }

    fn wildcard(text: &str) -> Result<WildcardHost, ParseWildcardError> {
        text.parse()
    }

    /// A hostname of exactly `length` characters (193 to 256): three
    /// 63-character labels and the rest.
    fn of_length(length: usize) -> String {
        let full = "a".repeat(MAX_LABEL_LEN);
        let rest = "b".repeat(length.checked_sub(192).unwrap());
        format!("{full}.{full}.{full}.{rest}")
    }

    #[test]
    fn accepts_hostnames() {
        for text in [
            "example.com",
            "app.example.com",
            "a.b",
            "x1.example.co.id",
            "my-app.example.com",
            "123.example.com",
            "example.c0m",
            "xn--bcher-kva.example",
            "app.xn--p1ai",
        ] {
            let name = host(text).unwrap();
            assert_eq!(name.as_str(), text);
            assert_eq!(name.to_string(), text);
            assert_eq!(AsRef::<str>::as_ref(&name), text);
        }
    }

    #[test]
    fn folds_case_and_drops_one_trailing_dot() {
        let cases = [
            ("Example.COM", "example.com"),
            ("example.com.", "example.com"),
            ("APP.Example.Com.", "app.example.com"),
            ("XN--BCHER-KVA.example", "xn--bcher-kva.example"),
        ];
        for (text, canonical) in cases {
            assert_eq!(host(text).unwrap().as_str(), canonical, "{text:?}");
        }
        assert_eq!(host("example.com.."), Err(ParseHostnameError::EmptyLabel));
    }

    #[test]
    fn length_is_checked_at_the_limits_and_one_past_them() {
        let label = |n| format!("{}.com", "a".repeat(n));
        assert!(host(&label(63)).is_ok());
        assert_eq!(host(&label(64)), Err(ParseHostnameError::LabelTooLong));

        assert_eq!(of_length(253).len(), 253);
        assert!(host(&of_length(253)).is_ok());
        assert!(host(&format!("{}.", of_length(253))).is_ok());
        assert_eq!(host(&of_length(254)), Err(ParseHostnameError::TooLong));
    }

    #[test]
    fn rejects_each_broken_rule_with_its_own_error() {
        let cases = [
            ("", ParseHostnameError::Empty),
            (".", ParseHostnameError::Empty),
            ("exämple.com", ParseHostnameError::NotAscii),
            ("bücher.example", ParseHostnameError::NotAscii),
            (".example.com", ParseHostnameError::EmptyLabel),
            ("example..com", ParseHostnameError::EmptyLabel),
            ("*.example.com", ParseHostnameError::Wildcard),
            ("app.*.example.com", ParseHostnameError::Wildcard),
            ("../example.com", ParseHostnameError::EmptyLabel),
            ("a*.example.com", ParseHostnameError::InvalidCharacter),
            ("_dmarc.example.com", ParseHostnameError::InvalidCharacter),
            ("my_app.example.com", ParseHostnameError::InvalidCharacter),
            ("example.com:443", ParseHostnameError::InvalidCharacter),
            ("user@example.com", ParseHostnameError::InvalidCharacter),
            ("example.com/path", ParseHostnameError::InvalidCharacter),
            ("-app.example.com", ParseHostnameError::HyphenAtLabelEdge),
            ("app-.example.com", ParseHostnameError::HyphenAtLabelEdge),
            ("example.-com", ParseHostnameError::HyphenAtLabelEdge),
            ("ab--cd.example.com", ParseHostnameError::ReservedLabel),
            ("XY--cd.example.com", ParseHostnameError::ReservedLabel),
            ("localhost", ParseHostnameError::SingleLabel),
            ("com.", ParseHostnameError::SingleLabel),
            ("example.123", ParseHostnameError::NumericTopLabel),
        ];
        for (text, error) in cases {
            assert_eq!(host(text), Err(error), "{text:?}");
        }
        // Hyphens elsewhere are fine.
        assert!(host("a-b--c.example.com").is_ok());
        assert!(host("ab-.cd").is_err());
    }

    #[test]
    fn rejects_ip_literals_and_special_names() {
        let cases = [
            ("127.0.0.1", ParseHostnameError::NumericTopLabel),
            ("0.0.0.0", ParseHostnameError::NumericTopLabel),
            ("10.0.0.1.", ParseHostnameError::NumericTopLabel),
            ("::1", ParseHostnameError::InvalidCharacter),
            ("::", ParseHostnameError::InvalidCharacter),
            ("[::1]", ParseHostnameError::InvalidCharacter),
            ("[fe80::1%eth0]", ParseHostnameError::InvalidCharacter),
            ("::ffff:127.0.0.1", ParseHostnameError::InvalidCharacter),
            ("localhost", ParseHostnameError::SingleLabel),
        ];
        for (text, error) in cases {
            assert_eq!(host(text), Err(error), "{text:?}");
        }
    }

    #[test]
    fn rejects_weird_text() {
        let not_ascii = [
            // Cyrillic а, a homoglyph of a.
            "exаmple.com",
            "example.com\u{200b}",
            "\u{202e}moc.elpmaxe",
            "\u{feff}example.com",
            "example.com😀",
            "e\u{301}xample.com",
            "example\u{3002}com",
        ];
        for text in not_ascii {
            assert_eq!(host(text), Err(ParseHostnameError::NotAscii), "{text:?}");
        }
        let bad_character = [
            " example.com",
            "example.com ",
            "example.com\n",
            "example.com\r\nX-Evil: 1",
            "example.com\0",
            "example\t.com",
            "$(id).example.com",
            "%2e%2e.example.com",
        ];
        for text in bad_character {
            assert_eq!(
                host(text),
                Err(ParseHostnameError::InvalidCharacter),
                "{text:?}"
            );
        }
        for sample in rakitra_testkit::strategy::WEIRD {
            assert!(host(sample).is_err(), "{sample:?}");
        }
    }

    #[test]
    fn rejects_huge_input_without_trouble() {
        let huge = "a.".repeat(5_000_000);
        assert_eq!(host(&huge), Err(ParseHostnameError::TooLong));
    }

    #[test]
    fn debug_shows_the_kind_and_the_name() {
        assert_eq!(
            format!("{:?}", host("Example.com").unwrap()),
            "Hostname(\"example.com\")"
        );
        assert_eq!(
            format!("{:?}", wildcard("*.Example.com").unwrap()),
            "WildcardHost(\"*.example.com\")"
        );
    }

    #[test]
    fn hostname_error_messages_are_lowercase_and_never_echo_input() {
        let messages = [
            ParseHostnameError::Empty,
            ParseHostnameError::NotAscii,
            ParseHostnameError::TooLong,
            ParseHostnameError::EmptyLabel,
            ParseHostnameError::Wildcard,
            ParseHostnameError::InvalidCharacter,
            ParseHostnameError::LabelTooLong,
            ParseHostnameError::HyphenAtLabelEdge,
            ParseHostnameError::ReservedLabel,
            ParseHostnameError::SingleLabel,
            ParseHostnameError::NumericTopLabel,
        ]
        .map(|error| error.to_string());

        assert_eq!(
            messages,
            [
                "hostname is empty",
                "hostname is not ascii; enter an internationalized name in its punycode (xn--) form",
                "hostname is longer than 253 characters",
                "hostname has an empty label",
                "hostname is a wildcard; a wildcard is only allowed as *.<hostname>",
                "hostname may only contain letters, digits, - and .",
                "hostname has a label longer than 63 characters",
                "hostname has a label that starts or ends with -",
                "hostname has a label with -- in its third and fourth characters that does not start with xn--",
                "hostname needs at least two labels, like example.com",
                "hostname's last label is all digits; an ip address is not a hostname",
            ]
        );
    }

    #[test]
    fn hostname_serde_round_trips_the_canonical_form() {
        let name = host("Example.com.").unwrap();
        assert_eq!(serde_json::to_string(&name).unwrap(), "\"example.com\"");
        let back: Hostname = serde_json::from_str("\"EXAMPLE.com\"").unwrap();
        assert_eq!(back, name);
        let owned: Hostname =
            serde_json::from_value(serde_json::Value::String("example.com".to_owned())).unwrap();
        assert_eq!(owned, name);
    }

    #[test]
    fn hostname_deserialize_reports_errors() {
        let error = serde_json::from_str::<Hostname>("\"localhost\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "hostname needs at least two labels, like example.com at line 1 column 11"
        );
        let error = serde_json::from_str::<Hostname>("[]").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: sequence, expected a hostname at line 1 column 0"
        );
    }

    #[test]
    fn accepts_wildcards_over_a_hostname() {
        let cases = [
            ("*.example.com", "*.example.com", "example.com"),
            ("*.App.Example.com.", "*.app.example.com", "app.example.com"),
            (
                "*.xn--p1ai.example",
                "*.xn--p1ai.example",
                "xn--p1ai.example",
            ),
        ];
        for (text, canonical, base) in cases {
            let name = wildcard(text).unwrap();
            assert_eq!(name.to_string(), canonical);
            assert_eq!(name.base().as_str(), base);
        }
    }

    #[test]
    fn rejects_broken_wildcards() {
        let cases = [
            ("", ParseWildcardError::NotWildcard),
            ("example.com", ParseWildcardError::NotWildcard),
            ("*example.com", ParseWildcardError::NotWildcard),
            ("app.*.example.com", ParseWildcardError::NotWildcard),
            (" *.example.com", ParseWildcardError::NotWildcard),
            ("*", ParseWildcardError::NotWildcard),
            ("*.", ParseWildcardError::Base(ParseHostnameError::Empty)),
            (
                "*.com",
                ParseWildcardError::Base(ParseHostnameError::SingleLabel),
            ),
            (
                "*.*.example.com",
                ParseWildcardError::Base(ParseHostnameError::Wildcard),
            ),
            (
                "*.-a.example.com",
                ParseWildcardError::Base(ParseHostnameError::HyphenAtLabelEdge),
            ),
            (
                "*.1.2.3.4",
                ParseWildcardError::Base(ParseHostnameError::NumericTopLabel),
            ),
            (
                "*.exämple.com",
                ParseWildcardError::Base(ParseHostnameError::NotAscii),
            ),
        ];
        for (text, error) in cases {
            assert_eq!(wildcard(text), Err(error), "{text:?}");
        }
    }

    #[test]
    fn wildcard_length_counts_the_star() {
        assert!(wildcard(&format!("*.{}", of_length(251))).is_ok());
        assert_eq!(
            wildcard(&format!("*.{}", of_length(252))),
            Err(ParseWildcardError::TooLong)
        );
        assert_eq!(
            wildcard(&format!("*.{}", of_length(254))),
            Err(ParseWildcardError::Base(ParseHostnameError::TooLong))
        );
    }

    #[test]
    fn wildcard_from_a_base_leaves_room_for_the_star() {
        let base = host(&of_length(251)).unwrap();
        let name = WildcardHost::try_from(base.clone()).unwrap();
        assert_eq!(name.base(), &base);
        assert_eq!(name.to_string().len(), 253);
        let base = host(&of_length(252)).unwrap();
        assert_eq!(
            WildcardHost::try_from(base),
            Err(ParseWildcardError::TooLong)
        );
        let base = host("example.com").unwrap();
        assert_eq!(
            WildcardHost::try_from(base).unwrap(),
            wildcard("*.example.com").unwrap()
        );
    }

    #[test]
    fn wildcard_error_messages_name_the_cause() {
        let messages = [
            ParseWildcardError::NotWildcard,
            ParseWildcardError::TooLong,
            ParseWildcardError::Base(ParseHostnameError::SingleLabel),
        ]
        .map(|error| error.to_string());
        assert_eq!(
            messages,
            [
                "wildcard must start with *.",
                "wildcard is longer than 253 characters",
                "wildcard base: hostname needs at least two labels, like example.com",
            ]
        );
    }

    #[test]
    fn wildcard_serde_round_trips_the_canonical_form() {
        let name = wildcard("*.Example.com").unwrap();
        assert_eq!(serde_json::to_string(&name).unwrap(), "\"*.example.com\"");
        let back: WildcardHost = serde_json::from_str("\"*.example.com.\"").unwrap();
        assert_eq!(back, name);
        let error = serde_json::from_str::<WildcardHost>("\"example.com\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "wildcard must start with *. at line 1 column 13"
        );
        let error = serde_json::from_str::<WildcardHost>("1").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: integer `1`, expected a wildcard hostname at line 1 column 1"
        );
    }

    /// Labels the rules allow, one in five of them punycode.
    fn label() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => "[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?",
            1 => "xn--[a-z0-9]{1,20}",
        ]
        .prop_filter("reserved label", |label| {
            label.get(2..4) != Some("--") || label.to_ascii_lowercase().starts_with("xn--")
        })
    }

    proptest! {
        #[test]
        fn every_hostname_the_rules_allow_is_accepted(
            labels in prop::collection::vec(label(), 1..4),
            top in "[a-zA-Z]{2,6}",
            dot in any::<bool>(),
        ) {
            let text = format!("{}.{top}{}", labels.join("."), if dot { "." } else { "" });
            let name = host(&text).unwrap();
            let canonical = text.trim_end_matches('.').to_ascii_lowercase();
            prop_assert_eq!(name.as_str(), canonical.as_str());
            prop_assert_eq!(host(name.as_str()).unwrap(), name.clone());
            let star: WildcardHost = format!("*.{text}").parse().unwrap();
            prop_assert_eq!(star.base(), &name);
        }

        #[test]
        fn accepted_text_is_canonical_and_valid(text in "[a-zA-Z0-9.*_-]{0,30}|\\PC{0,30}") {
            if let Ok(name) = host(&text) {
                let canonical = name.as_str();
                prop_assert_eq!(canonical, text.strip_suffix('.').unwrap_or(&text).to_ascii_lowercase());
                prop_assert!(canonical.len() <= MAX_LEN);
                prop_assert!(canonical.contains('.'));
                prop_assert!(canonical.split('.').all(|label| !label.is_empty()
                    && label.len() <= MAX_LABEL_LEN
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')));
                prop_assert_eq!(host(canonical).unwrap(), name.clone());
            }
        }

        #[test]
        fn weird_text_is_refused_or_canonical(text in rakitra_testkit::strategy::weird_text()) {
            if let Ok(name) = host(&text) {
                prop_assert_eq!(host(name.as_str()).unwrap(), name.clone());
                prop_assert!(name.as_str().is_ascii());
            }
            if let Ok(name) = wildcard(&text) {
                prop_assert_eq!(wildcard(&name.to_string()).unwrap(), name.clone());
            }
        }
    }
}
