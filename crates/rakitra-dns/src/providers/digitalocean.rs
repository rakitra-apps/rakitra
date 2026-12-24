//! `DigitalOcean` DNS (API v2, bearer token).

use std::sync::Arc;

use zeroize::Zeroizing;

use super::{TTL, id_of, no_config, relative, send_delete, send_json, token, zone_names};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "api.digitalocean.com";

/// A `DigitalOcean` account.
pub struct DigitalOcean {
    token: Zeroizing<String>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for DigitalOcean {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DigitalOcean").finish_non_exhaustive()
    }
}

impl DigitalOcean {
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
}

impl DnsProvider for DigitalOcean {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let body = send_json(
                &*self.http,
                self.request(Method::Get, "/v2/domains?per_page=200"),
            )
            .await?;
            Ok(zone_names(
                body.get("domains").unwrap_or(&serde_json::Value::Null),
                "name",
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
            let request = self
                .request(Method::Post, &format!("/v2/domains/{zone}/records"))
                .json(&serde_json::json!({
                    "type": "TXT",
                    "name": relative(zone, name),
                    "data": value.as_str(),
                    "ttl": TTL,
                }));
            let body = send_json(&*self.http, request).await?;
            let id = id_of(
                body.get("domain_record")
                    .and_then(|r| r.get("id"))
                    .ok_or(DnsError::Unavailable)?,
            )?;
            RecordHandle::new(&id).map_err(|_| DnsError::Unavailable)
        })
    }

    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let id = id_of(&serde_json::json!(handle.as_str()))?;
            let target = format!("/v2/domains/{zone}/records/{id}");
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

    fn provider(http: &Arc<FakeHttp>) -> DigitalOcean {
        DigitalOcean::new("", "do-token-1234", http.clone()).unwrap()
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
        let http = Arc::new(FakeHttp::new().reply(
            200,
            r#"{"domains":[{"name":"example.com","ttl":1800},{"name":"example.org"}]}"#,
        ));
        assert_eq!(provider(&http).zones().await.unwrap().len(), 2);
        assert_eq!(http.requests()[0].host, "api.digitalocean.com");
    }

    #[tokio::test]
    async fn present_sends_a_relative_name_and_returns_the_id() {
        let http = Arc::new(
            FakeHttp::new().reply(201, r#"{"domain_record":{"id":3352896,"type":"TXT"}}"#),
        );
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(handle.as_str(), "3352896");
        let request = &http.requests()[0];
        assert_eq!(request.target, "/v2/domains/example.com/records");
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["name"], "_acme-challenge");
        assert_eq!(body["data"], VALUE);
        assert_eq!(body["type"], "TXT");
    }

    #[tokio::test]
    async fn errors_keep_their_meaning() {
        for (status, expected) in [
            (401, DnsError::Auth),
            (404, DnsError::ZoneNotFound),
            (422, DnsError::Rejected),
            (429, DnsError::RateLimited),
            (503, DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(status, "{}"));
            let outcome = provider(&http).present(&zone(), &name(), &value()).await;
            assert_eq!(outcome.unwrap_err(), expected);
        }
    }

    #[tokio::test]
    async fn cleanup_deletes_by_id_and_forgives_a_missing_record() {
        let http = Arc::new(FakeHttp::new().reply(204, "").reply(404, "{}"));
        let p = provider(&http);
        let handle = RecordHandle::new("3352896").unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        assert_eq!(http.requests()[0].method, Method::Delete);
        assert_eq!(
            http.requests()[0].target,
            "/v2/domains/example.com/records/3352896"
        );
    }

    #[tokio::test]
    async fn a_handle_that_is_not_an_id_never_reaches_a_path() {
        let http = Arc::new(FakeHttp::new());
        let handle = RecordHandle::new("12/../x").unwrap();
        let outcome = provider(&http).cleanup(&zone(), &handle).await;
        assert_eq!(outcome, Err(DnsError::Unavailable));
        assert!(http.requests().is_empty(), "{:?}", http.requests());
    }

    #[test]
    fn a_config_or_a_short_token_is_refused() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(DigitalOcean::new(r#"{"x":1}"#, "do-token-1234", http.clone()).is_err());
        assert!(DigitalOcean::new("{}", "x", http).is_err());
    }

    #[test]
    fn debug_output_names_the_provider_and_hides_the_token() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        let shown = format!(
            "{:?}",
            DigitalOcean::new("", "do-token-1234", http).unwrap()
        );
        assert!(shown.contains("DigitalOcean"));
        assert!(!shown.contains("token-1234"));
    }
}
