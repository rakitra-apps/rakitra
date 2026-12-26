//! The ACME challenges the proxy answers (ADR 0019).
//!
//! `rakitrad` is the ACME client. It sends the whole list of challenges the
//! CA may ask about, and again every 30 seconds while any is active. The
//! proxy keeps the list in memory only, and forgets it when nothing renews
//! it within [`LIFETIME`]: a challenge that outlives its order would keep a
//! private key and a page the CA no longer asks for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use rakitra_core::Hostname;
use rakitra_ipc::proxy::{Challenge, ChallengeList};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio::time::Instant;

/// How long a list is answered without being sent again.
pub(crate) const LIFETIME: Duration = Duration::from_mins(10);

/// The ALPN protocol of a TLS-ALPN-01 validation (RFC 8737).
pub(crate) const ALPN_PROTOCOL: &[u8] = b"acme-tls/1";

/// The path that HTTP-01 validations ask for, up to the token.
pub(crate) const HTTP_PATH: &str = "/.well-known/acme-challenge/";

/// The most certificates in a challenge chain; a challenge certificate is
/// self-signed, so one is all it has.
const MAX_CHAIN: usize = 2;

/// What is answered now.
#[derive(Default)]
struct Active {
    /// When the list came.
    at: Option<Instant>,
    /// The key authorization of each token asked for at a name.
    pages: HashMap<(Hostname, String), String>,
    /// The TLS settings that answer a validation at a name.
    alpn: HashMap<Hostname, Arc<ServerConfig>>,
}

/// The challenges in force.
pub(crate) struct Challenges {
    provider: Arc<CryptoProvider>,
    active: Mutex<Active>,
}

impl std::fmt::Debug for Challenges {
    /// Without the lists: some hold private keys.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Challenges").finish_non_exhaustive()
    }
}

impl Challenges {
    pub(crate) fn new(provider: Arc<CryptoProvider>) -> Self {
        Self {
            provider,
            active: Mutex::default(),
        }
    }

    /// Replaces what is answered with `list`.
    ///
    /// # Errors
    ///
    /// When a TLS-ALPN-01 entry cannot be used. The list is taken whole or
    /// not at all: nothing changes then, and the one in force keeps its
    /// time. The
    /// errors never repeat what the PEM says.
    pub(crate) fn replace(&self, list: &ChallengeList) -> Result<()> {
        let mut next = Active {
            at: Some(Instant::now()),
            ..Active::default()
        };
        for entry in list.as_slice() {
            match entry {
                Challenge::Http01 {
                    host,
                    token,
                    key_authorization,
                } => {
                    next.pages.insert(
                        (host.clone(), token.as_str().to_owned()),
                        key_authorization.as_str().to_owned(),
                    );
                }
                Challenge::TlsAlpn01 { host, chain, key } => {
                    let config = self
                        .alpn_config(host, chain.as_str(), key.expose())
                        .context("a TLS-ALPN-01 challenge cannot be used")?;
                    next.alpn.insert(host.clone(), Arc::new(config));
                }
            }
        }
        *self.active() = next;
        Ok(())
    }

    /// What an HTTP-01 validation of `token` at `host` is to be shown.
    pub(crate) fn page(&self, host: &Hostname, token: &str) -> Option<String> {
        self.current()
            .pages
            .get(&(host.clone(), token.to_owned()))
            .cloned()
    }

    /// The TLS settings for a validation at `host`.
    pub(crate) fn config(&self, host: &Hostname) -> Option<Arc<ServerConfig>> {
        self.current().alpn.get(host).cloned()
    }

    /// What is in force. A list that was not renewed in time is dropped
    /// here, with the private keys in it, not only hidden.
    fn current(&self) -> MutexGuard<'_, Active> {
        let mut active = self.active();
        if active.at.is_some_and(|at| at.elapsed() >= LIFETIME) {
            *active = Active::default();
        }
        active
    }

    fn active(&self) -> MutexGuard<'_, Active> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests what is inside is still whole.
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn alpn_config(&self, host: &Hostname, chain: &str, key: &str) -> Result<ServerConfig> {
        let mut certificates = Vec::new();
        for certificate in CertificateDer::pem_slice_iter(chain.as_bytes()) {
            ensure!(
                certificates.len() < MAX_CHAIN,
                "the chain has more than {MAX_CHAIN} certificates"
            );
            certificates.push(certificate.map_err(|_| anyhow!("the chain is not valid PEM"))?);
        }
        let Some(leaf) = certificates.first() else {
            bail!("the chain has no certificate");
        };
        let leaf = read(leaf).context("reading the first certificate")?;
        ensure!(
            leaf.names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(host.as_str())),
            "the certificate is not for the name"
        );
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
            .map_err(|_| anyhow!("the private key is not valid PEM"))?;
        let key = self
            .provider
            .key_provider
            .load_private_key(key)
            .context("loading the private key")?;
        ensure!(
            key.public_key()
                .is_some_and(|public| public.as_ref() == leaf.public_key.as_slice()),
            "the private key is not the certificate's"
        );
        let key = CertifiedKey::new(certificates, key);
        let mut config = ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_safe_default_protocol_versions()
            .context("setting up TLS")?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(SingleCertAndKey::from(key)));
        // Only this protocol: a visitor never gets this certificate for
        // anything else.
        config.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
        Ok(config)
    }
}

/// What a challenge certificate says about itself.
struct Leaf {
    names: Vec<String>,
    public_key: Vec<u8>,
}

/// Reads a certificate. Not with `rustls-webpki`: RFC 8737 makes the
/// `acmeIdentifier` extension of a challenge certificate critical, and
/// webpki refuses a critical extension it does not know. Only an exact
/// name counts: a challenge is for one host, so a wildcard does not do.
fn read(certificate: &CertificateDer<'_>) -> Result<Leaf> {
    let (rest, parsed) = x509_parser::parse_x509_certificate(certificate.as_ref())
        .map_err(|e| anyhow!("the certificate cannot be read: {e}"))?;
    ensure!(rest.is_empty(), "the certificate has data after its end");
    let alternative = parsed
        .subject_alternative_name()
        .map_err(|e| anyhow!("the names of the certificate cannot be read: {e}"))?;
    let names = alternative.map_or_else(Vec::new, |extension| {
        extension
            .value
            .general_names
            .iter()
            .filter_map(|name| match name {
                x509_parser::extensions::GeneralName::DNSName(dns) => Some((*dns).to_owned()),
                _ => None,
            })
            .collect()
    });
    Ok(Leaf {
        names,
        public_key: parsed.tbs_certificate.subject_pki.raw.to_vec(),
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use rakitra_ipc::proxy::{AcmeToken, KeyAuthorization};

    use super::*;
    use crate::certs::tests::certificate;

    fn challenges() -> Challenges {
        Challenges::new(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
    }

    fn host(name: &str) -> Hostname {
        name.parse().unwrap()
    }

    pub(crate) fn http(name: &str, token: &str) -> Challenge {
        Challenge::Http01 {
            host: host(name),
            token: AcmeToken::try_from(token.to_owned()).unwrap(),
            key_authorization: KeyAuthorization::try_from(format!("{token}.thumb")).unwrap(),
        }
    }

    pub(crate) fn alpn(name: &str) -> Challenge {
        alpn_with(&certificate(name))
    }

    /// A challenge made of `put`, for the name it is for.
    pub(crate) fn alpn_with(put: &rakitra_ipc::proxy::PutCertificate) -> Challenge {
        Challenge::TlsAlpn01 {
            host: put.host.to_string().parse().unwrap(),
            chain: put.chain.clone(),
            key: put.key.clone(),
        }
    }

    pub(crate) fn list(entries: Vec<Challenge>) -> ChallengeList {
        ChallengeList::try_from(entries).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_is_shown_for_its_name_and_token_only() {
        let c = challenges();
        c.replace(&list(vec![http("example.com", "tok")])).unwrap();
        assert_eq!(
            c.page(&host("example.com"), "tok").as_deref(),
            Some("tok.thumb")
        );
        assert_eq!(c.page(&host("other.example"), "tok"), None);
        assert_eq!(c.page(&host("example.com"), "tok2"), None);
        assert_eq!(c.page(&host("example.com"), ""), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_list_replaces_the_old_one() {
        let c = challenges();
        c.replace(&list(vec![http("example.com", "one"), alpn("example.com")]))
            .unwrap();
        c.replace(&list(vec![http("example.com", "two")])).unwrap();
        assert_eq!(c.page(&host("example.com"), "one"), None);
        assert!(c.page(&host("example.com"), "two").is_some());
        assert!(c.config(&host("example.com")).is_none());
        c.replace(&ChallengeList::default()).unwrap();
        assert_eq!(c.page(&host("example.com"), "two"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_list_that_is_not_renewed_is_forgotten() {
        let c = challenges();
        c.replace(&list(vec![http("example.com", "tok"), alpn("example.com")]))
            .unwrap();
        tokio::time::advance(LIFETIME.checked_sub(Duration::from_secs(1)).unwrap()).await;
        assert!(c.page(&host("example.com"), "tok").is_some());
        assert!(c.config(&host("example.com")).is_some());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(c.page(&host("example.com"), "tok"), None);
        assert!(c.config(&host("example.com")).is_none());
        // Dropped, not only hidden: the keys are gone from memory.
        assert!(c.active().alpn.is_empty() && c.active().pages.is_empty());
        // Sending it again brings it back.
        c.replace(&list(vec![http("example.com", "tok")])).unwrap();
        assert!(c.page(&host("example.com"), "tok").is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_answered_before_a_list_comes() {
        let c = challenges();
        assert_eq!(c.page(&host("example.com"), "tok"), None);
        assert!(c.config(&host("example.com")).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_certificate_for_another_name_is_refused_and_nothing_changes() {
        let c = challenges();
        c.replace(&list(vec![http("example.com", "tok")])).unwrap();
        let other = certificate("other.example");
        let wrong = Challenge::TlsAlpn01 {
            host: host("example.com"),
            chain: other.chain,
            key: other.key,
        };
        let error = c.replace(&list(vec![http("example.com", "new"), wrong]));
        assert!(error.is_err());
        assert!(c.page(&host("example.com"), "tok").is_some());
        assert_eq!(c.page(&host("example.com"), "new"), None);
    }

    /// A TLS-ALPN-01 certificate as RFC 8737 has it: the `acmeIdentifier`
    /// extension is critical, which a certificate parser that does not know
    /// it refuses.
    fn alpn_certificate(name: &str) -> Challenge {
        alpn_certificate_for(name, name)
    }

    /// Like [`alpn_certificate`], naming `san` in the certificate for `name`.
    fn alpn_certificate_for(san: &str, name: &str) -> Challenge {
        let mut params = rcgen::CertificateParams::new(vec![san.to_owned()]).unwrap();
        params
            .custom_extensions
            .push(rcgen::CustomExtension::new_acme_identifier(&[7; 32]));
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        Challenge::TlsAlpn01 {
            host: host(name),
            chain: rakitra_ipc::proxy::ChainPem::try_from(certificate.pem()).unwrap(),
            key: rakitra_ipc::proxy::KeyPem::try_from(zeroize::Zeroizing::new(key.serialize_pem()))
                .unwrap(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_certificate_with_the_critical_acme_extension_is_accepted() {
        let c = challenges();
        c.replace(&list(vec![alpn_certificate("example.com")]))
            .unwrap();
        assert!(c.config(&host("example.com")).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wildcard_certificate_is_not_for_a_host_below_it() {
        let c = challenges();
        let Challenge::TlsAlpn01 { chain, key, .. } =
            alpn_certificate_for("*.example.com", "a.example.com")
        else {
            unreachable!()
        };
        let below = Challenge::TlsAlpn01 {
            host: host("a.example.com"),
            chain,
            key,
        };
        assert!(c.replace(&list(vec![below])).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_certificate_with_the_acme_extension_for_another_name_is_refused() {
        let c = challenges();
        let Challenge::TlsAlpn01 { chain, key, .. } = alpn_certificate("other.example") else {
            unreachable!()
        };
        let wrong = Challenge::TlsAlpn01 {
            host: host("example.com"),
            chain,
            key,
        };
        assert!(c.replace(&list(vec![wrong])).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_of_another_certificate_is_refused() {
        let c = challenges();
        let (one, two) = (certificate("example.com"), certificate("example.com"));
        let mixed = Challenge::TlsAlpn01 {
            host: host("example.com"),
            chain: one.chain,
            key: two.key,
        };
        assert!(c.replace(&list(vec![mixed])).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_chain_that_is_empty_or_not_pem_is_refused() {
        let c = challenges();
        let key = || {
            rakitra_ipc::proxy::KeyPem::try_from(zeroize::Zeroizing::new(
                certificate("example.com").key.expose().to_owned(),
            ))
            .unwrap()
        };
        for text in [
            "",
            "-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n",
        ] {
            let entry = Challenge::TlsAlpn01 {
                host: host("example.com"),
                chain: rakitra_ipc::proxy::ChainPem::try_from(text.to_owned()).unwrap(),
                key: key(),
            };
            assert!(c.replace(&list(vec![entry])).is_err(), "{text:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_that_is_not_pem_is_refused() {
        let c = challenges();
        let put = certificate("example.com");
        let entry = Challenge::TlsAlpn01 {
            host: host("example.com"),
            chain: put.chain,
            key: rakitra_ipc::proxy::KeyPem::try_from(zeroize::Zeroizing::new("nope".to_owned()))
                .unwrap(),
        };
        assert!(c.replace(&list(vec![entry])).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_chain_of_more_certificates_than_a_challenge_needs_is_refused() {
        let c = challenges();
        let put = certificate("example.com");
        let pem = put.chain.as_str();
        let entry = Challenge::TlsAlpn01 {
            host: host("example.com"),
            chain: rakitra_ipc::proxy::ChainPem::try_from(pem.repeat(3)).unwrap(),
            key: put.key,
        };
        assert!(c.replace(&list(vec![entry])).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn the_settings_offer_only_the_challenge_protocol() {
        let c = challenges();
        c.replace(&list(vec![alpn("example.com")])).unwrap();
        let config = c.config(&host("example.com")).unwrap();
        assert_eq!(config.alpn_protocols, vec![ALPN_PROTOCOL.to_vec()]);
    }

    #[test]
    fn debug_shows_no_key() {
        let c = challenges();
        assert_eq!(format!("{c:?}"), "Challenges { .. }");
    }
}
