//! Webhook secrets (ADR 0014): 256 random bits, shown once as `rkh1_` and
//! 64 hex digits. That text is what the owner pastes into GitHub or
//! GitLab, so it is both the HMAC-SHA256 key of GitHub's
//! `X-Hub-Signature-256` and the value GitLab sends in `X-Gitlab-Token`.
//! Both checks are constant-time; only lengths, which are not secret, may
//! end them early.

use std::fmt;

use ctutils::CtEq;
use hmac::{Hmac, KeyInit, Mac};
use secrecy::{ExposeSecret, ExposeSecretMut, SecretBox, SecretString};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::AuthError;
use crate::random::fill_random;
use crate::session::prefixed;

/// A webhook secret's length: 256 bits.
pub const WEBHOOK_SECRET_LEN: usize = 32;

/// What a webhook secret's text starts with, so a leaked one is easy to
/// spot and to tell from a session token.
pub const WEBHOOK_SECRET_PREFIX: &str = "rkh1_";

/// What a GitHub signature header starts with.
const GITHUB_SIGNATURE_PREFIX: &[u8] = b"sha256=";

/// A webhook secret, kept sealed by `rakitrad` and by the Git host.
pub struct WebhookSecret(SecretBox<[u8; WEBHOOK_SECRET_LEN]>);

impl fmt::Debug for WebhookSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WebhookSecret(..)")
    }
}

impl WebhookSecret {
    /// A new secret from the system's random source.
    ///
    /// # Errors
    ///
    /// [`AuthError::Random`] when the random source fails.
    pub fn generate() -> Result<Self, AuthError> {
        let mut secret = SecretBox::new(Box::new([0_u8; WEBHOOK_SECRET_LEN]));
        fill_random(secret.expose_secret_mut())?;
        Ok(Self(secret))
    }

    /// A stored secret, as it was opened.
    #[must_use]
    pub const fn new(secret: SecretBox<[u8; WEBHOOK_SECRET_LEN]>) -> Self {
        Self(secret)
    }

    /// The secret's bytes, to seal before they are stored.
    #[must_use]
    pub fn expose_secret(&self) -> &[u8; WEBHOOK_SECRET_LEN] {
        self.0.expose_secret()
    }

    /// The text the owner gives the Git host: `rkh1_` and 64 hex digits.
    #[must_use]
    pub fn text(&self) -> SecretString {
        SecretString::from(prefixed(WEBHOOK_SECRET_PREFIX, self.0.expose_secret()))
    }

    /// Whether `signature`, the value of GitHub's `X-Hub-Signature-256`, is
    /// `sha256=` and the hex HMAC-SHA256 of `body` under this secret's
    /// text. The MAC is compared in constant time.
    #[must_use]
    pub fn verify_github(&self, body: &[u8], signature: &[u8]) -> bool {
        let Some(mac) = signature
            .strip_prefix(GITHUB_SIGNATURE_PREFIX)
            .and_then(unhex)
        else {
            return false;
        };
        let text = Zeroizing::new(prefixed(WEBHOOK_SECRET_PREFIX, self.0.expose_secret()));
        // HMAC takes a key of any length.
        <Hmac<Sha256> as KeyInit>::new_from_slice(text.as_bytes()).is_ok_and(|mut hmac| {
            hmac.update(body);
            hmac.verify_slice(&mac).is_ok()
        })
    }

    /// Whether `token`, the value of GitLab's `X-Gitlab-Token`, is this
    /// secret's text, compared in constant time.
    #[must_use]
    pub fn verify_gitlab(&self, token: &[u8]) -> bool {
        let text = Zeroizing::new(prefixed(WEBHOOK_SECRET_PREFIX, self.0.expose_secret()));
        token.len() == text.len() && token.ct_eq(text.as_bytes()).to_bool()
    }
}

/// 64 hex digits, either case, as 32 bytes.
fn unhex(text: &[u8]) -> Option<[u8; 32]> {
    let (pairs, []) = text.as_chunks::<2>() else {
        return None;
    };
    if pairs.len() != 32 {
        return None;
    }
    let mut bytes = [0_u8; 32];
    for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
        // Not bit operators: `^` for `|` would decode the same, so a
        // mutant of it could not be told apart. It never overflows.
        *byte = nibble(*high)?.checked_mul(16)?.checked_add(nibble(*low)?)?;
    }
    Some(bytes)
}

/// The value of one hex digit.
fn nibble(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// A secret whose bytes are 0, 1, …, 31.
    fn counting() -> WebhookSecret {
        WebhookSecret::new(SecretBox::new(Box::new(std::array::from_fn(|at| {
            u8::try_from(at).unwrap()
        }))))
    }

    const COUNTING_TEXT: &str =
        "rkh1_000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    fn hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 0xf])
            .map(|digit| char::from_digit(u32::from(digit), 16).unwrap())
            .collect()
    }

    fn mac(key: &[u8], body: &[u8]) -> String {
        let mut hmac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
        hmac.update(body);
        hex(&hmac.finalize().into_bytes())
    }

    #[test]
    fn hmac_matches_githubs_documented_example() {
        // docs.github.com, "Validating webhook deliveries".
        assert_eq!(
            mac(b"It's a Secret to Everybody", b"Hello, World!"),
            "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17"
        );
    }

    #[test]
    fn the_text_is_the_prefix_and_64_hex_digits() {
        let secret = counting();

        assert_eq!(secret.text().expose_secret(), COUNTING_TEXT);
        assert_eq!(format!("{secret:?}"), "WebhookSecret(..)");
        assert_eq!(secret.expose_secret()[31], 31);
    }

    #[test]
    fn generated_secrets_differ() {
        let one = WebhookSecret::generate().unwrap();
        let two = WebhookSecret::generate().unwrap();

        assert_ne!(one.expose_secret(), two.expose_secret());
        assert_eq!(one.text().expose_secret().len(), 69);
        assert!(
            one.text()
                .expose_secret()
                .starts_with(WEBHOOK_SECRET_PREFIX)
        );
    }

    #[test]
    fn a_github_signature_under_the_text_is_accepted_in_either_case() {
        let secret = counting();
        let body = br#"{"ref":"refs/heads/main"}"#;
        let lower = format!("sha256={}", mac(COUNTING_TEXT.as_bytes(), body));
        let upper = format!(
            "sha256={}",
            mac(COUNTING_TEXT.as_bytes(), body).to_uppercase()
        );

        assert!(secret.verify_github(body, lower.as_bytes()));
        assert!(secret.verify_github(body, upper.as_bytes()));
        assert!(secret.verify_github(
            b"",
            format!("sha256={}", mac(COUNTING_TEXT.as_bytes(), b"")).as_bytes()
        ));
    }

    #[test]
    fn a_github_signature_that_does_not_match_is_refused() {
        let secret = counting();
        let body = br#"{"ref":"refs/heads/main"}"#;
        let good = mac(COUNTING_TEXT.as_bytes(), body);
        let mut flipped = good.clone().into_bytes();
        flipped[63] = if flipped[63] == b'0' { b'1' } else { b'0' };
        let flipped = String::from_utf8(flipped).unwrap();
        let other_key = mac(b"rkh1_another", body);
        // Keyed with the raw bytes instead of the text.
        let raw_key = mac(secret.expose_secret(), body);

        for bad in [
            format!("sha256={flipped}"),
            format!("sha256={other_key}"),
            format!("sha256={raw_key}"),
            format!("sha1={good}"),
            format!("SHA256={good}"),
            format!("sha256= {good}"),
            format!("sha256={good} "),
            format!("sha256={}", &good[..62]),
            format!("sha256={good}00"),
            format!("sha256={}g", &good[..63]),
            format!("sha256={}+1", &good[..62]),
            good.clone(),
            "sha256=".to_owned(),
            String::new(),
        ] {
            assert!(!secret.verify_github(body, bad.as_bytes()), "{bad}");
        }
        // The right signature for another body.
        assert!(!secret.verify_github(b"{}", format!("sha256={good}").as_bytes()));
        // An odd number of digits, and bytes that are not ASCII.
        assert!(!secret.verify_github(body, b"sha256=abc"));
        assert!(!secret.verify_github(body, "sha256=é".repeat(32).as_bytes()));
    }

    #[test]
    fn a_gitlab_token_must_be_the_whole_text() {
        let secret = counting();
        let mut changed = COUNTING_TEXT.as_bytes().to_vec();
        changed[68] = b'e';

        assert!(secret.verify_gitlab(COUNTING_TEXT.as_bytes()));
        for bad in [
            &changed[..],
            &COUNTING_TEXT.as_bytes()[..68],
            format!("{COUNTING_TEXT} ").as_bytes(),
            COUNTING_TEXT.to_uppercase().as_bytes(),
            &COUNTING_TEXT.as_bytes()[5..],
            b"",
        ] {
            assert!(
                !secret.verify_gitlab(bad),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn hex_reads_exactly_32_bytes() {
        let digits = "00ff".repeat(16);

        assert_eq!(unhex(digits.as_bytes()).unwrap()[..2], [0x00, 0xff]);
        assert_eq!(unhex(b""), None);
        assert_eq!(unhex(&digits.as_bytes()[..63]), None);
        assert_eq!(unhex("0".repeat(66).as_bytes()), None);
        assert_eq!(nibble(b'a'), Some(10));
        assert_eq!(nibble(b'F'), Some(15));
        assert_eq!(nibble(b'g'), None);
        assert_eq!(nibble(b'/'), None);
    }
}
