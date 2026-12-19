//! The certificates `rakitrad` gives the proxy (ADR 0018).
//!
//! Only sizes and names are checked here. Whether a chain and its key are
//! any good is for the proxy to find out, which answers
//! [`Refused`](crate::proxy::ProxyResponse::Refused) when they are not.

use std::collections::HashSet;
use std::fmt;

use rakitra_core::{CertificateId, DomainHost};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// The most certificates in one list.
pub const MAX_CERTIFICATES: usize = 10_000;

/// The longest certificate chain, as PEM, in bytes.
pub const MAX_CHAIN_PEM_LEN: usize = 64 * 1024;

/// The longest private key, as PEM, in bytes.
pub const MAX_KEY_PEM_LEN: usize = 16 * 1024;

/// The certificate a domain should have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertificateEntry {
    /// The domain.
    pub host: DomainHost,
    /// Which of its certificates.
    pub id: CertificateId,
}

/// Every certificate the proxy should have: at most [`MAX_CERTIFICATES`],
/// at most one for a domain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CertificateList(Vec<CertificateEntry>);

/// Why entries do not make a list. The messages never repeat the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BadCertificateList {
    /// More than [`MAX_CERTIFICATES`] entries.
    #[error("a certificate list has at most 10000 entries")]
    TooMany,
    /// Two entries for one domain.
    #[error("two certificates are for the same domain")]
    DuplicateHost,
}

impl CertificateList {
    /// The entries, in the order `rakitrad` sent them.
    #[must_use]
    pub fn as_slice(&self) -> &[CertificateEntry] {
        &self.0
    }
}

impl TryFrom<Vec<CertificateEntry>> for CertificateList {
    type Error = BadCertificateList;

    fn try_from(entries: Vec<CertificateEntry>) -> Result<Self, Self::Error> {
        if entries.len() > MAX_CERTIFICATES {
            return Err(BadCertificateList::TooMany);
        }
        let mut seen = HashSet::with_capacity(entries.len());
        if !entries.iter().all(|entry| seen.insert(&entry.host)) {
            return Err(BadCertificateList::DuplicateHost);
        }
        Ok(Self(entries))
    }
}

impl<'de> Deserialize<'de> for CertificateList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let entries = Vec::<CertificateEntry>::deserialize(deserializer)?;
        Self::try_from(entries).map_err(serde::de::Error::custom)
    }
}

/// A PEM text that is longer than it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the PEM text is too long")]
pub struct PemTooLong;

/// A certificate chain as PEM, the domain's own certificate first: at most
/// [`MAX_CHAIN_PEM_LEN`] bytes, not checked further.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ChainPem(Box<str>);

impl ChainPem {
    /// The PEM text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ChainPem {
    type Error = PemTooLong;

    fn try_from(pem: String) -> Result<Self, Self::Error> {
        if pem.len() > MAX_CHAIN_PEM_LEN {
            return Err(PemTooLong);
        }
        Ok(Self(pem.into()))
    }
}

impl fmt::Debug for ChainPem {
    /// The length only: a chain is public, but of no use in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChainPem({} bytes)", self.0.len())
    }
}

impl<'de> Deserialize<'de> for ChainPem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let pem = String::deserialize(deserializer)?;
        Self::try_from(pem).map_err(serde::de::Error::custom)
    }
}

/// A private key as PEM: at most [`MAX_KEY_PEM_LEN`] bytes, not checked
/// further. It is never printed, and its memory is cleared when it is
/// dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPem(Zeroizing<String>);

impl KeyPem {
    /// The PEM text. Keep it out of logs and messages.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl TryFrom<Zeroizing<String>> for KeyPem {
    type Error = PemTooLong;

    fn try_from(pem: Zeroizing<String>) -> Result<Self, Self::Error> {
        if pem.len() > MAX_KEY_PEM_LEN {
            return Err(PemTooLong);
        }
        Ok(Self(pem))
    }
}

impl fmt::Debug for KeyPem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyPem(redacted)")
    }
}

impl Serialize for KeyPem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for KeyPem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let pem = Zeroizing::new(String::deserialize(deserializer)?);
        Self::try_from(pem).map_err(serde::de::Error::custom)
    }
}

/// A certificate with its private key, for one domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutCertificate {
    /// The domain it is for.
    pub host: DomainHost,
    /// Which of the domain's certificates it is.
    pub id: CertificateId,
    /// The chain, the domain's own certificate first.
    pub chain: ChainPem,
    /// The private key of the first certificate.
    pub key: KeyPem,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::proxy::{ProxyRequest, ProxyResponse};

    const ID: &str = "0193a0b8-7c00-7000-8000-000000000001";

    fn entry(host: &str) -> CertificateEntry {
        CertificateEntry {
            host: host.parse().unwrap(),
            id: ID.parse().unwrap(),
        }
    }

    fn key(text: &str) -> KeyPem {
        KeyPem::try_from(Zeroizing::new(text.to_owned())).unwrap()
    }

    fn put() -> PutCertificate {
        PutCertificate {
            host: "*.example.com".parse().unwrap(),
            id: ID.parse().unwrap(),
            chain: ChainPem::try_from("chain\n".to_owned()).unwrap(),
            key: key("hunter2\n"),
        }
    }

    #[test]
    fn the_requests_have_the_documented_json_form() {
        let list =
            CertificateList::try_from(vec![entry("example.com"), entry("*.example.com")]).unwrap();
        let cases = [
            (
                ProxyRequest::Certificates(list),
                format!(
                    r#"{{"certificates":[{{"host":"example.com","id":"{ID}"}},{{"host":"*.example.com","id":"{ID}"}}]}}"#
                ),
            ),
            (
                ProxyRequest::PutCertificate(put()),
                format!(
                    r#"{{"put_certificate":{{"host":"*.example.com","id":"{ID}","chain":"chain\n","key":"hunter2\n"}}}}"#
                ),
            ),
        ];
        for (request, json) in cases {
            assert_eq!(serde_json::to_string(&request).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<ProxyRequest>(&json).unwrap(),
                request
            );
        }
    }

    #[test]
    fn the_answers_have_the_documented_json_form() {
        let cases = [
            (
                ProxyResponse::Certificates {
                    missing: vec!["example.com".parse().unwrap()],
                },
                r#"{"certificates":{"missing":["example.com"]}}"#,
            ),
            (ProxyResponse::Stored, r#""stored""#),
            (ProxyResponse::Refused, r#""refused""#),
        ];
        for (answer, json) in cases {
            assert_eq!(serde_json::to_string(&answer).unwrap(), json);
            assert_eq!(serde_json::from_str::<ProxyResponse>(json).unwrap(), answer);
        }
    }

    #[test]
    fn a_list_names_a_domain_at_most_once() {
        assert_eq!(
            CertificateList::try_from(vec![entry("Example.com"), entry("example.com.")]),
            Err(BadCertificateList::DuplicateHost)
        );
        let both = vec![entry("example.com"), entry("*.example.com")];
        let list = CertificateList::try_from(both.clone()).unwrap();
        assert_eq!(list.as_slice(), both);
        assert_eq!(CertificateList::default().as_slice(), &[]);
    }

    #[test]
    fn a_list_has_at_most_10000_entries() {
        let mut entries: Vec<_> = (0..MAX_CERTIFICATES)
            .map(|n| entry(&format!("a{n}.example.com")))
            .collect();
        assert!(CertificateList::try_from(entries.clone()).is_ok());
        entries.push(entry("b.example.com"));
        assert_eq!(
            CertificateList::try_from(entries),
            Err(BadCertificateList::TooMany)
        );
    }

    #[test]
    fn pem_texts_have_a_longest_length() {
        // What ADR 0018 says: 64 KiB and 16 KiB.
        assert_eq!((MAX_CHAIN_PEM_LEN, MAX_KEY_PEM_LEN), (65_536, 16_384));
        let chain = |len| ChainPem::try_from("a".repeat(len));
        assert_eq!(
            chain(MAX_CHAIN_PEM_LEN).unwrap().as_str().len(),
            MAX_CHAIN_PEM_LEN
        );
        assert_eq!(chain(MAX_CHAIN_PEM_LEN + 1), Err(PemTooLong));
        let key = |len| KeyPem::try_from(Zeroizing::new("a".repeat(len)));
        assert_eq!(
            key(MAX_KEY_PEM_LEN).unwrap().expose().len(),
            MAX_KEY_PEM_LEN
        );
        assert_eq!(key(MAX_KEY_PEM_LEN + 1), Err(PemTooLong));
    }

    #[test]
    fn messages_from_json_are_checked_like_built_ones() {
        let long_chain = "a".repeat(MAX_CHAIN_PEM_LEN + 1);
        let long_key = "a".repeat(MAX_KEY_PEM_LEN + 1);
        let one = format!(r#"{{"host":"example.com","id":"{ID}"}}"#);
        for bad in [
            format!(r#"{{"certificates":[{one},{one}]}}"#),
            r#"{"certificates":[{"host":"example.com"}]}"#.to_owned(),
            format!(r#"{{"certificates":[{{"host":"../key","id":"{ID}"}}]}}"#),
            format!(r#"{{"certificates":[{{"host":"example.com","id":"{ID}","key":""}}]}}"#),
            format!(
                r#"{{"put_certificate":{{"host":"a.example","id":"{ID}","chain":"{long_chain}","key":""}}}}"#
            ),
            format!(
                r#"{{"put_certificate":{{"host":"a.example","id":"{ID}","chain":"","key":"{long_key}"}}}}"#
            ),
            format!(r#"{{"put_certificate":{{"host":"a.example","id":"{ID}","chain":""}}}}"#),
            format!(
                r#"{{"put_certificate":{{"host":"a.example","id":"{ID}","chain":"","key":"","x":0}}}}"#
            ),
        ] {
            assert!(serde_json::from_str::<ProxyRequest>(&bad).is_err());
        }
    }

    #[test]
    fn a_key_is_never_printed() {
        let request = ProxyRequest::PutCertificate(put());
        let printed = format!("{request:?}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(printed.contains("KeyPem(redacted)"), "{printed}");
        assert!(printed.contains("ChainPem(6 bytes)"), "{printed}");
        let long = "hunter2".repeat(MAX_KEY_PEM_LEN);
        let json = serde_json::to_string(&long).unwrap();
        let error = serde_json::from_str::<KeyPem>(&json).unwrap_err();
        assert!(!error.to_string().contains("hunter2"));
    }

    #[test]
    fn the_largest_certificate_fits_in_a_frame() {
        // Every byte of a PEM text takes at most two bytes in JSON, as the
        // line breaks do.
        let largest = PutCertificate {
            chain: ChainPem::try_from("\n".repeat(MAX_CHAIN_PEM_LEN)).unwrap(),
            key: key(&"\n".repeat(MAX_KEY_PEM_LEN)),
            ..put()
        };
        let json = serde_json::to_vec(&ProxyRequest::PutCertificate(largest)).unwrap();
        assert!(json.len() < crate::proxy::PROXY_MAX_FRAME_LEN / 2);
    }
}
