//! Builds a provider from what the database holds for it: its kind, the
//! plain configuration, and the opened credentials (ADR 0042).

use std::sync::Arc;

use crate::provider::DnsProvider;

/// The kinds of provider that can be built, in the order they are shown.
pub const KINDS: &[&str] = &[];

/// Why a provider could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// No provider of this kind exists in this version.
    #[error("unknown DNS provider kind {0:?}")]
    UnknownKind(String),
    /// The configuration or the credentials do not fit the kind.
    #[error("invalid DNS provider setup: {0}")]
    Invalid(String),
}

/// The provider of `kind`, set up with `config` (a JSON object) and
/// `credentials`.
///
/// # Errors
///
/// [`BuildError::UnknownKind`] for a kind that is not in [`KINDS`], and
/// [`BuildError::Invalid`] for a setup the kind does not accept.
pub fn build(
    kind: &str,
    _config: &str,
    _credentials: &str,
) -> Result<Arc<dyn DnsProvider>, BuildError> {
    Err(BuildError::UnknownKind(kind.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_that_does_not_exist_is_refused() {
        let error = build("nope", "{}", "secret").err().unwrap();

        assert_eq!(error, BuildError::UnknownKind("nope".to_owned()));
        assert!(!error.to_string().contains("secret"));
    }

    #[test]
    fn every_listed_kind_builds_or_says_what_is_wrong() {
        for kind in KINDS {
            let outcome = build(kind, "{}", "");
            assert!(
                !matches!(outcome, Err(BuildError::UnknownKind(_))),
                "{kind} is listed but unknown"
            );
        }
    }
}
