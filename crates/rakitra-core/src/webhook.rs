//! What a Git host's webhook names (ADR 0014): the host that sent it and
//! the id of one delivery, which a resent delivery repeats.

use std::fmt;
use std::str::FromStr;

/// The most characters a delivery id may have.
pub const MAX_WEBHOOK_DELIVERY_LEN: usize = 64;

/// The Git host a webhook comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebhookProvider {
    /// GitHub: HMAC-SHA256 in `X-Hub-Signature-256`.
    Github,
    /// GitLab: the secret itself in `X-Gitlab-Token`.
    Gitlab,
}

impl WebhookProvider {
    /// The provider as it is written in a URL and in the database.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
        }
    }
}

impl fmt::Display for WebhookProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not `github` or `gitlab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("webhook provider is neither github nor gitlab")]
pub struct ParseWebhookProviderError;

impl FromStr for WebhookProvider {
    type Err = ParseWebhookProviderError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "github" => Ok(Self::Github),
            "gitlab" => Ok(Self::Gitlab),
            _ => Err(ParseWebhookProviderError),
        }
    }
}

/// Why a string is not a valid delivery id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseWebhookDeliveryError {
    /// The id is empty.
    #[error("webhook delivery id is empty")]
    Empty,
    /// The id is longer than [`MAX_WEBHOOK_DELIVERY_LEN`] characters.
    #[error("webhook delivery id is longer than 64 characters")]
    TooLong,
    /// The id has a character other than ASCII letters, digits and `-`.
    #[error("webhook delivery id may only contain letters, digits and -")]
    InvalidCharacter,
}

/// The id a Git host gives one delivery, such as GitHub's
/// `X-GitHub-Delivery`: 1 to 64 ASCII letters, digits and `-`. A UUID in
/// either case fits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WebhookDelivery(Box<str>);

impl WebhookDelivery {
    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WebhookDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for WebhookDelivery {
    type Err = ParseWebhookDeliveryError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseWebhookDeliveryError::Empty);
        }
        if text.len() > MAX_WEBHOOK_DELIVERY_LEN {
            return Err(ParseWebhookDeliveryError::TooLong);
        }
        if !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(ParseWebhookDeliveryError::InvalidCharacter);
        }
        Ok(Self(text.into()))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn providers_are_github_and_gitlab_in_lowercase() {
        for provider in [WebhookProvider::Github, WebhookProvider::Gitlab] {
            assert_eq!(provider.as_str().parse(), Ok(provider));
            assert_eq!(provider.to_string(), provider.as_str());
        }
        for other in ["", "GitHub", "GITLAB", "bitbucket", "github ", "gitea"] {
            assert_eq!(
                other.parse::<WebhookProvider>(),
                Err(ParseWebhookProviderError)
            );
        }
    }

    #[test]
    fn deliveries_are_uuids_and_short_ids() {
        for good in [
            "72d3162e-cc78-11e3-81ab-4c9367dc0958",
            "72D3162E-CC78-11E3-81AB-4C9367DC0958",
            "1",
            "-",
            &"a".repeat(64),
        ] {
            let delivery: WebhookDelivery = good.parse().unwrap();
            assert_eq!(delivery.as_str(), good);
            assert_eq!(delivery.to_string(), good);
        }
    }

    #[test]
    fn deliveries_refuse_empty_long_and_odd_text() {
        assert_eq!(
            "".parse::<WebhookDelivery>(),
            Err(ParseWebhookDeliveryError::Empty)
        );
        assert_eq!(
            "a".repeat(65).parse::<WebhookDelivery>(),
            Err(ParseWebhookDeliveryError::TooLong)
        );
        for odd in [
            "a b", "a_b", "a/b", "a\0b", "a\nb", "é", "a%20", "{id}", "a.b", "ａ",
        ] {
            assert_eq!(
                odd.parse::<WebhookDelivery>(),
                Err(ParseWebhookDeliveryError::InvalidCharacter),
                "{odd:?}"
            );
        }
        // 64 bytes but fewer characters: counted in bytes, refused anyway.
        assert!("é".repeat(32).parse::<WebhookDelivery>().is_err());
    }
}
