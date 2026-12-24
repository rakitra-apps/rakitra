//! DNS names, parsed once.

use std::fmt;

/// The longest name, without the final dot.
const NAME_MAX: usize = 253;

/// The longest label.
const LABEL_MAX: usize = 63;

/// The label that CAs look under (RFC 8555 section 8.4).
const CHALLENGE_LABEL: &str = "_acme-challenge";

/// Why a string is not a DNS name Rakitra accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// Nothing, or a name longer than 253 bytes.
    #[error("a DNS name is 1 to 253 bytes")]
    Length,
    /// An empty label (a leading, doubled or final dot).
    #[error("a DNS name has an empty label")]
    EmptyLabel,
    /// A label longer than 63 bytes.
    #[error("a DNS label is at most 63 bytes")]
    LabelLength,
    /// A byte outside letters, digits, `-` and `_`. Names with other
    /// characters must be sent as Punycode.
    #[error("a DNS label holds only ASCII letters, digits, '-' and '_'")]
    Character,
    /// A label that starts or ends with `-`.
    #[error("a DNS label does not start or end with '-'")]
    Hyphen,
    /// A zone needs at least two labels: no one can write a top-level zone.
    #[error("a zone has at least two labels")]
    ZoneDepth,
}

/// Checks a name and returns it in lower case.
fn parse(text: &str) -> Result<String, NameError> {
    if text.is_empty() || text.len() > NAME_MAX {
        return Err(NameError::Length);
    }
    for label in text.split('.') {
        if label.is_empty() {
            return Err(NameError::EmptyLabel);
        }
        if label.len() > LABEL_MAX {
            return Err(NameError::LabelLength);
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(NameError::Character);
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(NameError::Hyphen);
        }
    }
    Ok(text.to_ascii_lowercase())
}

/// A DNS zone a provider can write to, such as `example.com`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ZoneName(String);

impl ZoneName {
    /// Parses a zone name: lower-cased, without a final dot, at least two labels.
    ///
    /// # Errors
    ///
    /// [`NameError`] for anything that is not a plain ASCII DNS name.
    pub fn parse(text: &str) -> Result<Self, NameError> {
        let name = parse(text)?;
        if !name.contains('.') {
            return Err(NameError::ZoneDepth);
        }
        Ok(Self(name))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// How many labels the zone has; the deeper zone is the better match.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.0.split('.').count()
    }

    /// Whether `name` is the zone itself or below it. Whole labels only:
    /// `badexample.com` is not in `example.com`.
    #[must_use]
    pub fn contains(&self, name: &RecordName) -> bool {
        let (zone, name) = (self.0.as_str(), name.as_str());
        name == zone
            || name
                .strip_suffix(zone)
                .is_some_and(|rest| rest.ends_with('.'))
    }
}

impl fmt::Display for ZoneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The name of a record to create, such as `_acme-challenge.example.com`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordName(String);

impl RecordName {
    /// Parses a record name: lower-cased, without a final dot.
    ///
    /// # Errors
    ///
    /// [`NameError`] for anything that is not a plain ASCII DNS name.
    pub fn parse(text: &str) -> Result<Self, NameError> {
        parse(text).map(Self)
    }

    /// The name a CA looks under to validate `host`. A wildcard host
    /// (`*.example.com`) is validated at its base name (RFC 8555 section 7.1.3).
    ///
    /// # Errors
    ///
    /// [`NameError`] when `host` is not a name, or the result would be too long.
    pub fn challenge(host: &str) -> Result<Self, NameError> {
        let base = host.strip_prefix("*.").unwrap_or(host);
        let base = parse(base)?;
        parse(&format!("{CHALLENGE_LABEL}.{base}")).map(Self)
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RecordName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_lower_cased() {
        assert_eq!(
            ZoneName::parse("Example.COM").unwrap().as_str(),
            "example.com"
        );
        assert_eq!(
            RecordName::parse("A_B.Example.com").unwrap().as_str(),
            "a_b.example.com"
        );
    }

    #[test]
    fn a_label_of_63_bytes_fits_and_64_does_not() {
        let ok = format!("{}.com", "a".repeat(63));
        let long = format!("{}.com", "a".repeat(64));
        assert!(ZoneName::parse(&ok).is_ok());
        assert_eq!(ZoneName::parse(&long), Err(NameError::LabelLength));
    }

    #[test]
    fn a_name_of_253_bytes_fits_and_254_does_not() {
        let label = "a".repeat(63);
        let name = |len: usize| {
            let mut s = format!("{label}.{label}.{label}.");
            s.push_str(&"b".repeat(len - s.len()));
            s
        };
        assert_eq!(name(253).len(), 253);
        assert!(RecordName::parse(&name(253)).is_ok());
        assert_eq!(RecordName::parse(&name(254)), Err(NameError::Length));
        assert_eq!(RecordName::parse(""), Err(NameError::Length));
    }

    #[test]
    fn dots_must_separate_labels() {
        for bad in [".example.com", "example..com", "example.com."] {
            assert_eq!(RecordName::parse(bad), Err(NameError::EmptyLabel), "{bad}");
        }
    }

    #[test]
    fn only_ascii_name_characters_pass() {
        for bad in [
            "exämple.com",
            "exa mple.com",
            "*.example.com",
            "a/b.com",
            "a\0.com",
        ] {
            assert_eq!(RecordName::parse(bad), Err(NameError::Character), "{bad}");
        }
        assert!(RecordName::parse("xn--bcher-kva.example").is_ok());
    }

    #[test]
    fn a_label_does_not_start_or_end_with_a_hyphen() {
        for bad in ["-a.com", "a-.com", "a.-b.com"] {
            assert_eq!(RecordName::parse(bad), Err(NameError::Hyphen), "{bad}");
        }
        assert!(RecordName::parse("a-b.com").is_ok());
    }

    #[test]
    fn a_zone_has_two_labels_at_least() {
        assert_eq!(ZoneName::parse("com"), Err(NameError::ZoneDepth));
        assert!(ZoneName::parse("co.uk").is_ok());
        assert!(RecordName::parse("localhost").is_ok());
    }

    #[test]
    fn a_zone_contains_whole_labels_only() {
        let zone = ZoneName::parse("example.com").unwrap();
        for (name, inside) in [
            ("example.com", true),
            ("www.example.com", true),
            ("a.b.example.com", true),
            ("badexample.com", false),
            ("example.com.evil.org", false),
            ("com", false),
        ] {
            let name = RecordName::parse(name).unwrap();
            assert_eq!(zone.contains(&name), inside, "{name}");
        }
    }

    #[test]
    fn depth_counts_labels() {
        assert_eq!(ZoneName::parse("example.com").unwrap().depth(), 2);
        assert_eq!(ZoneName::parse("a.b.example.com").unwrap().depth(), 4);
    }

    #[test]
    fn a_challenge_name_sits_under_the_acme_label() {
        let name = RecordName::challenge("www.Example.com").unwrap();
        assert_eq!(name.as_str(), "_acme-challenge.www.example.com");
    }

    #[test]
    fn a_wildcard_is_validated_at_its_base() {
        let wild = RecordName::challenge("*.example.com").unwrap();
        let apex = RecordName::challenge("example.com").unwrap();
        assert_eq!(wild, apex);
    }

    #[test]
    fn a_challenge_name_that_grows_too_long_is_refused() {
        let host = format!("{0}.{0}.{0}.{1}", "a".repeat(61), "b".repeat(60));
        assert_eq!(host.len(), 246);
        assert!(RecordName::parse(&host).is_ok());
        assert_eq!(RecordName::challenge(&host), Err(NameError::Length));
    }

    #[test]
    fn a_challenge_for_a_bad_host_is_refused() {
        assert_eq!(
            RecordName::challenge("*.*.example.com"),
            Err(NameError::Character)
        );
        assert_eq!(RecordName::challenge(""), Err(NameError::Length));
    }

    #[test]
    fn a_record_name_prints_as_it_was_parsed() {
        assert_eq!(
            RecordName::parse("a.example.com").unwrap().to_string(),
            "a.example.com"
        );
    }
}
