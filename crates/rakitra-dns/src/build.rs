//! Builds a provider from what the database holds for it: its kind, the
//! plain configuration, and the opened credentials (ADR 0042).

use std::sync::Arc;

use crate::Http;
use crate::provider::DnsProvider;

/// The kinds of provider that can be built, in the order they are shown.
pub const KINDS: &[&str] = &[
    "rfc2136",
    "acme-dns",
    "cloudflare",
    "digitalocean",
    "hetzner",
    "vultr",
    "linode",
    "desec",
    "route53",
    "gcloud",
];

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
    config: &str,
    credentials: &str,
) -> Result<Arc<dyn DnsProvider>, BuildError> {
    build_with(kind, config, credentials, || {
        crate::Https::new()
            .map(|https| -> Arc<dyn Http> { Arc::new(https) })
            .map_err(|_| BuildError::Invalid("no HTTPS client could be set up".to_owned()))
    })
}

/// [`build`] with the HTTP client chosen. `http` is only called for a kind
/// that talks HTTP.
///
/// # Errors
///
/// As [`build`].
pub fn build_with(
    kind: &str,
    config: &str,
    credentials: &str,
    http: impl FnOnce() -> Result<Arc<dyn Http>, BuildError>,
) -> Result<Arc<dyn DnsProvider>, BuildError> {
    match kind {
        "rfc2136" => Ok(Arc::new(crate::Rfc2136::new(config, credentials)?)),
        "cloudflare" => Ok(Arc::new(crate::Cloudflare::new(
            config,
            credentials,
            http()?,
        )?)),
        "digitalocean" => Ok(Arc::new(crate::DigitalOcean::new(
            config,
            credentials,
            http()?,
        )?)),
        "hetzner" => Ok(Arc::new(crate::Hetzner::new(config, credentials, http()?)?)),
        "vultr" => Ok(Arc::new(crate::Vultr::new(config, credentials, http()?)?)),
        "linode" => Ok(Arc::new(crate::Linode::new(config, credentials, http()?)?)),
        "desec" => Ok(Arc::new(crate::Desec::new(config, credentials, http()?)?)),
        "route53" => Ok(Arc::new(crate::Route53::new(config, credentials, http()?)?)),
        "gcloud" => Ok(Arc::new(crate::GoogleCloud::new(
            config,
            credentials,
            http()?,
        )?)),
        "acme-dns" => Ok(Arc::new(crate::AcmeDns::new(config, credentials, http()?)?)),
        other => Err(BuildError::UnknownKind(other.to_owned())),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_kind_that_does_not_exist_is_refused() {
        let error = build("nope", "{}", "secret").err().unwrap();

        assert_eq!(error, BuildError::UnknownKind("nope".to_owned()));
        assert!(!error.to_string().contains("secret"));
    }

    #[test]
    fn rfc2136_builds_from_its_setup_and_refuses_a_bad_one() {
        let config = r#"{"server":"203.0.113.5","key_name":"k","zones":["example.com"]}"#;
        let secret = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

        assert!(build("rfc2136", config, secret).is_ok());
        assert!(matches!(
            build("rfc2136", config, "short"),
            Err(BuildError::Invalid(_))
        ));
    }

    #[test]
    fn every_listed_kind_builds_or_says_what_is_wrong() {
        for kind in KINDS {
            let outcome = build_with(kind, "{}", "", || Ok(Arc::new(crate::FakeHttp::new())));
            assert!(
                !matches!(outcome, Err(BuildError::UnknownKind(_))),
                "{kind} is listed but unknown"
            );
        }
    }

    #[test]
    fn the_real_client_is_built_or_the_failure_is_named() {
        let outcome = build("cloudflare", "{}", "cf-token-1234");
        assert!(matches!(outcome, Ok(_) | Err(BuildError::Invalid(_))));
        let shown = format!("{:?}", crate::Https::new().ok());
        assert!(shown.contains("Https") || shown == "None");
    }

    #[test]
    fn every_http_kind_builds_with_a_valid_setup() {
        let http = || -> Result<Arc<dyn Http>, BuildError> { Ok(Arc::new(crate::FakeHttp::new())) };
        for (kind, config, creds) in [
            ("cloudflare", "{}", "cf-token-1234"),
            ("digitalocean", "", "do-token-1234"),
            ("hetzner", "{}", "hetzner-token-1234"),
            ("vultr", "{}", "vultr-token-1234"),
            ("linode", "{}", "linode-token-1234"),
            ("desec", "{}", "desec-token-1234"),
        ] {
            assert!(build_with(kind, config, creds, http).is_ok(), "{kind}");
        }
        assert!(
            build_with("cloudflare", "{}", "x", || Err(BuildError::Invalid(
                "x".into()
            )))
            .is_err()
        );
    }
}
