//! The ACME challenges `rakitrad` asks the proxy to answer (ADR 0019).
//!
//! `rakitrad` is the ACME client; the proxy only shows what the CA asks to
//! see. A list replaces the one before it, and the proxy keeps it in
//! memory only.

use std::collections::HashSet;
use std::fmt;

use rakitra_core::Hostname;
use serde::{Deserialize, Deserializer, Serialize};

use crate::certificate::{ChainPem, KeyPem};

/// The most challenges in one list.
pub const MAX_CHALLENGES: usize = 16;

/// The longest token of an HTTP-01 challenge, in bytes.
pub const MAX_TOKEN_LEN: usize = 128;

/// The longest key authorization, in bytes.
pub const MAX_KEY_AUTHORIZATION_LEN: usize = 256;

/// Why a token or a key authorization is not one. The messages never
/// repeat the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BadChallengeText {
    /// Empty or too long.
    #[error("a token has 1 to 128 bytes and a key authorization 1 to 256")]
    Length,
    /// A byte outside the base64url alphabet, or `.` in a token.
    #[error("a token has letters, digits, `-` and `_`; a key authorization also `.`")]
    Character,
}

fn checked(text: &str, longest: usize, dot: bool) -> Result<(), BadChallengeText> {
    if text.is_empty() || text.len() > longest {
        return Err(BadChallengeText::Length);
    }
    let fits = |byte: &u8| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') || (dot && *byte == b'.')
    };
    if text.as_bytes().iter().all(fits) {
        Ok(())
    } else {
        Err(BadChallengeText::Character)
    }
}

/// The token of an HTTP-01 challenge: 1 to [`MAX_TOKEN_LEN`] letters, digits,
/// `-` and `_`. It ends up in a URL path, so nothing else is let through.
#[derive(Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct AcmeToken(Box<str>);

impl AcmeToken {
    /// The token.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AcmeToken {
    type Error = BadChallengeText;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        checked(&text, MAX_TOKEN_LEN, false)?;
        Ok(Self(text.into()))
    }
}

impl fmt::Debug for AcmeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AcmeToken({:?})", self.0)
    }
}

impl<'de> Deserialize<'de> for AcmeToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// What an HTTP-01 answer says: the token, a dot, and the thumbprint of the
/// account key. It tells nobody the account key itself.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct KeyAuthorization(Box<str>);

impl KeyAuthorization {
    /// The text to answer with.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for KeyAuthorization {
    type Error = BadChallengeText;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        checked(&text, MAX_KEY_AUTHORIZATION_LEN, true)?;
        Ok(Self(text.into()))
    }
}

impl fmt::Debug for KeyAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyAuthorization({} bytes)", self.0.len())
    }
}

impl<'de> Deserialize<'de> for KeyAuthorization {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// One thing the CA is to find at a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Challenge {
    /// A page at `http://<host>/.well-known/acme-challenge/<token>`.
    Http01 {
        /// The name, exactly as the CA asks for it.
        host: Hostname,
        /// The last segment of the path.
        token: AcmeToken,
        /// The page.
        key_authorization: KeyAuthorization,
    },
    /// A certificate for `host`, shown to a handshake that offers the ALPN
    /// protocol `acme-tls/1`.
    TlsAlpn01 {
        /// The name, exactly as the CA asks for it.
        host: Hostname,
        /// The challenge certificate, with the `acmeIdentifier` extension.
        chain: ChainPem,
        /// Its private key.
        key: KeyPem,
    },
}

impl Challenge {
    /// The name the challenge is for.
    #[must_use]
    pub fn host(&self) -> &Hostname {
        match self {
            Self::Http01 { host, .. } | Self::TlsAlpn01 { host, .. } => host,
        }
    }
}

/// What the proxy is to answer now: at most [`MAX_CHALLENGES`], and for one
/// name at most one challenge of each kind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ChallengeList(Vec<Challenge>);

/// Why entries do not make a list. The messages never repeat the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BadChallengeList {
    /// More than [`MAX_CHALLENGES`] entries.
    #[error("a challenge list has at most 16 entries")]
    TooMany,
    /// Two challenges of one kind for one name.
    #[error("two challenges of one kind are for the same name")]
    Duplicate,
    /// A key authorization that does not begin with its token and a dot.
    #[error("a key authorization begins with its token and a dot")]
    WrongAuthorization,
}

impl ChallengeList {
    /// The entries, in the order `rakitrad` sent them.
    #[must_use]
    pub fn as_slice(&self) -> &[Challenge] {
        &self.0
    }
}

impl TryFrom<Vec<Challenge>> for ChallengeList {
    type Error = BadChallengeList;

    fn try_from(entries: Vec<Challenge>) -> Result<Self, Self::Error> {
        if entries.len() > MAX_CHALLENGES {
            return Err(BadChallengeList::TooMany);
        }
        let mut seen = HashSet::with_capacity(entries.len());
        for entry in &entries {
            let kind = matches!(entry, Challenge::Http01 { .. });
            if !seen.insert((kind, entry.host())) {
                return Err(BadChallengeList::Duplicate);
            }
            if let Challenge::Http01 {
                token,
                key_authorization,
                ..
            } = entry
            {
                let own = key_authorization
                    .as_str()
                    .strip_prefix(token.as_str())
                    .is_some_and(|rest| rest.starts_with('.'));
                if !own {
                    return Err(BadChallengeList::WrongAuthorization);
                }
            }
        }
        Ok(Self(entries))
    }
}

impl<'de> Deserialize<'de> for ChallengeList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let entries = Vec::<Challenge>::deserialize(deserializer)?;
        Self::try_from(entries).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use zeroize::Zeroizing;

    use super::*;
    use crate::proxy::{ProxyRequest, ProxyResponse};

    fn http(host: &str, token: &str) -> Challenge {
        Challenge::Http01 {
            host: host.parse().unwrap(),
            token: AcmeToken::try_from(token.to_owned()).unwrap(),
            key_authorization: KeyAuthorization::try_from(format!("{token}.thumb")).unwrap(),
        }
    }

    fn alpn(host: &str) -> Challenge {
        Challenge::TlsAlpn01 {
            host: host.parse().unwrap(),
            chain: ChainPem::try_from("chain\n".to_owned()).unwrap(),
            key: KeyPem::try_from(Zeroizing::new("hunter2\n".to_owned())).unwrap(),
        }
    }

    #[test]
    fn the_request_has_the_documented_json_form() {
        let list = ChallengeList::try_from(vec![http("example.com", "tok-1_"), alpn("a.example")])
            .unwrap();
        let json = concat!(
            r#"{"challenges":[{"http01":{"host":"example.com","token":"tok-1_","key_authorization":"tok-1_.thumb"}},"#,
            r#"{"tls_alpn01":{"host":"a.example","chain":"chain\n","key":"hunter2\n"}}]}"#
        );
        let request = ProxyRequest::Challenges(list);
        assert_eq!(serde_json::to_string(&request).unwrap(), json);
        assert_eq!(serde_json::from_str::<ProxyRequest>(json).unwrap(), request);
        let empty = ProxyRequest::Challenges(ChallengeList::default());
        assert_eq!(
            serde_json::to_string(&empty).unwrap(),
            r#"{"challenges":[]}"#
        );
        assert_eq!(
            ProxyResponse::Stored,
            serde_json::from_str(r#""stored""#).unwrap()
        );
    }

    #[test]
    fn a_token_is_a_safe_path_segment() {
        let token = |text: &str| AcmeToken::try_from(text.to_owned());
        assert_eq!(token("abc-DEF_019").unwrap().as_str(), "abc-DEF_019");
        assert_eq!(token(""), Err(BadChallengeText::Length));
        assert_eq!(
            token(&"a".repeat(MAX_TOKEN_LEN + 1)),
            Err(BadChallengeText::Length)
        );
        assert!(token(&"a".repeat(MAX_TOKEN_LEN)).is_ok());
        for bad in ["a.b", "a/b", "..", "a b", "a%2e", "a\n", "é", "a?b", "a\0"] {
            assert_eq!(token(bad), Err(BadChallengeText::Character), "{bad:?}");
        }
    }

    #[test]
    fn a_key_authorization_may_have_a_dot_and_no_more() {
        let text = |text: &str| KeyAuthorization::try_from(text.to_owned());
        assert_eq!(text("tok.thumb-_").unwrap().as_str(), "tok.thumb-_");
        assert_eq!(text(""), Err(BadChallengeText::Length));
        assert_eq!(
            text(&"a".repeat(MAX_KEY_AUTHORIZATION_LEN + 1)),
            Err(BadChallengeText::Length)
        );
        assert!(text(&"a".repeat(MAX_KEY_AUTHORIZATION_LEN)).is_ok());
        for bad in ["a/b", "a b", "a\r\n", "a=", "é"] {
            assert_eq!(text(bad), Err(BadChallengeText::Character), "{bad:?}");
        }
    }

    #[test]
    fn a_name_has_one_challenge_of_each_kind() {
        let both = vec![http("example.com", "t"), alpn("example.com")];
        assert_eq!(
            ChallengeList::try_from(both.clone()).unwrap().as_slice(),
            both
        );
        assert_eq!(
            ChallengeList::try_from(vec![http("Example.com", "a"), http("example.com.", "b")]),
            Err(BadChallengeList::Duplicate)
        );
        assert_eq!(
            ChallengeList::try_from(vec![alpn("example.com"), alpn("example.com")]),
            Err(BadChallengeList::Duplicate)
        );
        assert_eq!(ChallengeList::default().as_slice(), &[]);
    }

    #[test]
    fn a_list_has_at_most_16_entries() {
        let mut entries: Vec<_> = (0..MAX_CHALLENGES)
            .map(|n| http(&format!("a{n}.example.com"), "t"))
            .collect();
        assert!(ChallengeList::try_from(entries.clone()).is_ok());
        entries.push(http("b.example.com", "t"));
        assert_eq!(
            ChallengeList::try_from(entries),
            Err(BadChallengeList::TooMany)
        );
    }

    #[test]
    fn a_key_authorization_belongs_to_its_token() {
        let wrong = |token: &str, authorization: &str| Challenge::Http01 {
            host: "example.com".parse().unwrap(),
            token: AcmeToken::try_from(token.to_owned()).unwrap(),
            key_authorization: KeyAuthorization::try_from(authorization.to_owned()).unwrap(),
        };
        for (token, authorization) in [
            ("abc", "abd.x"),
            ("abc", "abc"),
            ("abc", "abcd.x"),
            ("abc", "x.abc"),
        ] {
            assert_eq!(
                ChallengeList::try_from(vec![wrong(token, authorization)]),
                Err(BadChallengeList::WrongAuthorization),
                "{token} {authorization}"
            );
        }
        assert!(ChallengeList::try_from(vec![wrong("abc", "abc.")]).is_ok());
    }

    #[test]
    fn messages_from_json_are_checked_like_built_ones() {
        let one = r#"{"http01":{"host":"example.com","token":"t","key_authorization":"t.k"}}"#;
        for bad in [
            format!(r#"{{"challenges":[{one},{one}]}}"#),
            r#"{"challenges":[{"http01":{"host":"example.com","token":"a/b","key_authorization":"a/b.k"}}]}"#.to_owned(),
            r#"{"challenges":[{"http01":{"host":"*.example.com","token":"t","key_authorization":"t.k"}}]}"#.to_owned(),
            r#"{"challenges":[{"http01":{"host":"example.com","token":"t"}}]}"#.to_owned(),
            r#"{"challenges":[{"http01":{"host":"example.com","token":"t","key_authorization":"t.k","x":0}}]}"#.to_owned(),
            r#"{"challenges":[{"tls_alpn01":{"host":"example.com","chain":"c"}}]}"#.to_owned(),
            r#"{"challenges":[{"dns01":{"host":"example.com"}}]}"#.to_owned(),
            r#"{"challenges":[{"http01":{"host":"example.com","token":"t","key_authorization":"u.k"}}]}"#.to_owned(),
        ] {
            assert!(serde_json::from_str::<ProxyRequest>(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_challenge_key_is_never_printed() {
        let printed = format!("{:?}", alpn("example.com"));
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(printed.contains("KeyPem(redacted)"), "{printed}");
        let printed = format!("{:?}", http("example.com", "tok"));
        assert!(printed.contains("AcmeToken(\"tok\")"), "{printed}");
        assert!(printed.contains("KeyAuthorization(9 bytes)"), "{printed}");
        assert!(!printed.contains("thumb"), "{printed}");
        let error = serde_json::from_str::<KeyAuthorization>(r#""sec ret""#).unwrap_err();
        assert!(!error.to_string().contains("sec"), "{error}");
    }

    #[test]
    fn a_list_of_real_challenges_fits_in_a_frame() {
        // A challenge certificate has one name and one extension: under
        // 2 KiB. Allow four times that, and a key of 1 KiB.
        let big = |host: &str| Challenge::TlsAlpn01 {
            host: host.parse().unwrap(),
            chain: ChainPem::try_from("\n".repeat(8 * 1024)).unwrap(),
            key: KeyPem::try_from(Zeroizing::new("\n".repeat(1024))).unwrap(),
        };
        let entries: Vec<_> = (0..MAX_CHALLENGES)
            .map(|n| big(&format!("a{n}.example.com")))
            .collect();
        let list = ChallengeList::try_from(entries).unwrap();
        let json = serde_json::to_vec(&ProxyRequest::Challenges(list)).unwrap();
        assert!(json.len() < crate::proxy::PROXY_MAX_FRAME_LEN / 2);
    }
}
