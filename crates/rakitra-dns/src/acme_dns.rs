//! The acme-dns provider: a small DNS server that only ever holds the
//! challenge of one registration, reached over HTTPS (ADR 0042).
//!
//! The owner of the domain adds one CNAME, `_acme-challenge.example.com`
//! pointing at the registration's `fulldomain`, once and by hand. After that
//! the CA's lookup follows the CNAME and rakitrad needs no key to the real
//! zone. acme-dns keeps the last two values it was given, which is what a
//! wildcard and its apex need.

use std::sync::Arc;

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::http::{error_for, transport_error};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

/// The length acme-dns accepts for a TXT value (a base64url SHA-256).
const VALUE_LEN: usize = 43;

/// The most zones one registration is set up for.
const ZONES_MAX: usize = 64;

/// What the `config` of an acme-dns provider holds.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The acme-dns server's host name, such as `auth.acme-dns.io`.
    server: String,
    /// The registration's `subdomain` (a UUID).
    subdomain: String,
    /// The zones whose `_acme-challenge` is a CNAME to this registration.
    zones: Vec<String>,
}

/// A provider that updates one acme-dns registration.
pub struct AcmeDns {
    server: String,
    subdomain: String,
    user: Zeroizing<String>,
    key: Zeroizing<String>,
    zones: Vec<ZoneName>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for AcmeDns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcmeDns")
            .field("server", &self.server)
            .field("subdomain", &self.subdomain)
            .finish_non_exhaustive()
    }
}

impl AcmeDns {
    /// Sets the provider up. `credentials` is `user:key`, as `register`
    /// of acme-dns returned them.
    ///
    /// # Errors
    ///
    /// [`BuildError::Invalid`] for a config that does not parse, a server or
    /// zone that is not a DNS name, a subdomain that is not letters, digits
    /// and dashes, or credentials that are not `user:key`.
    pub fn new(config: &str, credentials: &str, http: Arc<dyn Http>) -> Result<Self, BuildError> {
        let invalid = |what: &str| BuildError::Invalid(what.to_owned());
        let config: Config =
            serde_json::from_str(config).map_err(|_| invalid("the config is not valid"))?;
        let server = RecordName::parse(config.server.trim_end_matches('.'))
            .map_err(|_| invalid("the server name"))?
            .as_str()
            .to_owned();
        let subdomain_ok = !config.subdomain.is_empty()
            && config.subdomain.len() <= 64
            && config
                .subdomain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !subdomain_ok {
            return Err(invalid("the subdomain"));
        }
        if config.zones.is_empty() || config.zones.len() > ZONES_MAX {
            return Err(invalid("the zones: 1 to 64 are needed"));
        }
        let zones = config
            .zones
            .iter()
            .map(|zone| ZoneName::parse(zone.trim_end_matches('.')))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid("a zone name"))?;
        let (user, key) = credentials
            .split_once(':')
            .filter(|(user, key)| {
                let plain = |text: &str| {
                    !text.is_empty() && text.bytes().all(|b| (0x21..=0x7e).contains(&b))
                };
                plain(user) && plain(key)
            })
            .ok_or_else(|| invalid("the credentials: user:key"))?;
        Ok(Self {
            server,
            subdomain: config.subdomain,
            user: Zeroizing::new(user.to_owned()),
            key: Zeroizing::new(key.to_owned()),
            zones,
            http,
        })
    }
}

impl DnsProvider for AcmeDns {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move { Ok(self.zones.clone()) })
    }

    fn present<'a>(
        &'a self,
        _zone: &'a ZoneName,
        _name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        Box::pin(async move {
            if value.as_str().len() != VALUE_LEN {
                return Err(DnsError::Rejected);
            }
            let request = HttpRequest::new(Method::Post, &self.server, "/update")
                .header("X-Api-User", &self.user)
                .header("X-Api-Key", &self.key)
                .json(&serde_json::json!({
                    "subdomain": self.subdomain,
                    "txt": value.as_str(),
                }));
            let response = self.http.call(request).await.map_err(transport_error)?;
            if response.status != 200 {
                return Err(error_for(response.status));
            }
            RecordHandle::new(value.as_str()).map_err(|_| DnsError::Rejected)
        })
    }

    fn cleanup<'a>(
        &'a self,
        _zone: &'a ZoneName,
        _handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        // acme-dns has no delete: the next update pushes the oldest value out.
        Box::pin(async move { Ok(()) })
    }
}

#[cfg(test)]
#[path = "acme_dns/tests.rs"]
mod tests;
