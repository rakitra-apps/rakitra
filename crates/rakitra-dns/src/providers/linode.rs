//! Linode / Akamai DNS Manager (API v4, bearer token).

use std::sync::Arc;

use zeroize::Zeroizing;

use super::{id_of, no_config, relative, send_delete, send_json, split_handle, token, zone_names};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "api.linode.com";

/// The shortest TTL Linode accepts, in seconds.
const TTL: u32 = 30;

/// A Linode account.
pub struct Linode {
    token: Zeroizing<String>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for Linode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Linode").finish_non_exhaustive()
    }
}

impl Linode {
    /// # Errors
    ///
    /// [`BuildError::Invalid`] for a config (it takes none) or a token that does not fit.
    pub fn new(config: &str, credentials: &str, http: Arc<dyn Http>) -> Result<Self, BuildError> {
        no_config(config)?;
        Ok(Self {
            token: token(credentials)?,
            http,
        })
    }

    fn request(&self, method: Method, target: &str) -> HttpRequest {
        HttpRequest::new(method, HOST, target)
            .header("Authorization", &format!("Bearer {}", *self.token))
    }

    /// The numeric id Linode gives `zone`.
    async fn domain_id(&self, zone: &ZoneName) -> Result<String, DnsError> {
        let body = send_json(
            &*self.http,
            self.request(Method::Get, "/v4/domains?page_size=500"),
        )
        .await?;
        let list = body.get("data").and_then(|d| d.as_array());
        let found = list
            .into_iter()
            .flatten()
            .find(|d| d.get("domain").and_then(|n| n.as_str()) == Some(zone.as_str()))
            .ok_or(DnsError::ZoneNotFound)?;
        id_of(found.get("id").ok_or(DnsError::Unavailable)?)
    }
}

impl DnsProvider for Linode {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let body = send_json(
                &*self.http,
                self.request(Method::Get, "/v4/domains?page_size=500"),
            )
            .await?;
            Ok(zone_names(
                body.get("data").unwrap_or(&serde_json::Value::Null),
                "domain",
            ))
        })
    }

    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        Box::pin(async move {
            let domain = self.domain_id(zone).await?;
            let rel = relative(zone, name);
            let request = self
                .request(Method::Post, &format!("/v4/domains/{domain}/records"))
                .json(&serde_json::json!({
                    "type": "TXT",
                    "name": if rel == "@" { "" } else { rel.as_str() },
                    "target": value.as_str(),
                    "ttl_sec": TTL,
                }));
            let body = send_json(&*self.http, request).await?;
            let id = id_of(body.get("id").ok_or(DnsError::Unavailable)?)?;
            RecordHandle::new(&format!("{domain}/{id}")).map_err(|_| DnsError::Unavailable)
        })
    }

    fn cleanup<'a>(
        &'a self,
        _zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let (domain, id) = split_handle(handle.as_str())?;
            let domain = id_of(&serde_json::json!(domain))?;
            let id = id_of(&serde_json::json!(id))?;
            let target = format!("/v4/domains/{domain}/records/{id}");
            send_delete(&*self.http, self.request(Method::Delete, &target)).await
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::FakeHttp;

    const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";
    const DOMAINS: &str = r#"{"data":[{"id":1234,"domain":"other.org"},{"id":5678,"domain":"example.com"}],"page":1,"pages":1}"#;

    fn provider(http: &Arc<FakeHttp>) -> Linode {
        Linode::new("{}", "linode-token-1234", http.clone()).unwrap()
    }
    fn zone() -> ZoneName {
        ZoneName::parse("example.com").unwrap()
    }
    fn name() -> RecordName {
        RecordName::challenge("example.com").unwrap()
    }
    fn value() -> TxtValue {
        TxtValue::parse(VALUE).unwrap()
    }

    #[tokio::test]
    async fn zones_are_the_domains_of_the_account() {
        let http = Arc::new(FakeHttp::new().reply(200, DOMAINS));
        assert_eq!(provider(&http).zones().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn present_looks_up_the_domain_id_then_creates_the_record() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, DOMAINS)
                .reply(200, r#"{"id":99,"type":"TXT"}"#),
        );
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(handle.as_str(), "5678/99");
        let request = &http.requests()[1];
        assert_eq!(request.target, "/v4/domains/5678/records");
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["name"], "_acme-challenge");
        assert_eq!(body["target"], VALUE);
        assert_eq!(body["ttl_sec"], 30);
    }

    #[tokio::test]
    async fn a_record_at_the_apex_has_an_empty_name() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, DOMAINS)
                .reply(200, r#"{"id":99,"type":"TXT"}"#),
        );
        let apex = RecordName::parse("example.com").unwrap();
        provider(&http)
            .present(&zone(), &apex, &value())
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&http.requests()[1].body).unwrap();
        assert_eq!(body["name"], "");
    }

    #[tokio::test]
    async fn a_zone_the_account_lacks_is_not_found() {
        let http = Arc::new(FakeHttp::new().reply(200, r#"{"data":[]}"#));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::ZoneNotFound);
    }

    #[tokio::test]
    async fn errors_keep_their_meaning() {
        for (status, expected) in [
            (401, DnsError::Auth),
            (429, DnsError::RateLimited),
            (500, DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(status, "{}"));
            let outcome = provider(&http).present(&zone(), &name(), &value()).await;
            assert_eq!(outcome.unwrap_err(), expected);
        }
    }

    #[tokio::test]
    async fn cleanup_deletes_and_forgives_a_missing_record() {
        let http = Arc::new(FakeHttp::new().reply(200, "{}").reply(404, "{}"));
        let p = provider(&http);
        let handle = RecordHandle::new("5678/99").unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        assert_eq!(http.requests()[0].target, "/v4/domains/5678/records/99");
        let bad = RecordHandle::new("5678").unwrap();
        assert_eq!(p.cleanup(&zone(), &bad).await, Err(DnsError::Rejected));
    }

    #[test]
    fn a_bad_setup_is_refused() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(Linode::new(r#"{"a":1}"#, "linode-token-1234", http.clone()).is_err());
        assert!(Linode::new("{}", "no", http).is_err());
    }

    #[test]
    fn debug_output_names_the_provider_and_hides_the_token() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        let shown = format!(
            "{:?}",
            Linode::new("{}", "linode-token-1234", http).unwrap()
        );
        assert!(shown.contains("Linode"));
        assert!(!shown.contains("token-1234"));
    }
}
