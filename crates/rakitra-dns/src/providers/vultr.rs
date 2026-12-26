//! Vultr DNS (API v2, bearer token).

use std::sync::Arc;

use zeroize::Zeroizing;

use super::{TTL, id_of, no_config, quoted, relative, send_delete, send_json, token, zone_names};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "api.vultr.com";

/// A Vultr account.
pub struct Vultr {
    token: Zeroizing<String>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for Vultr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vultr").finish_non_exhaustive()
    }
}

impl Vultr {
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

impl DnsProvider for Vultr {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let body = send_json(
                &*self.http,
                self.request(Method::Get, "/v2/domains?per_page=500"),
            )
            .await?;
            Ok(zone_names(
                body.get("domains").unwrap_or(&serde_json::Value::Null),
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
            let rel = relative(zone, name);
            let request = self
                .request(Method::Post, &format!("/v2/domains/{zone}/records"))
                .json(&serde_json::json!({
                    "type": "TXT",
                    "name": if rel == "@" { "" } else { rel.as_str() },
                    "data": quoted(value.as_str()),
                    "ttl": TTL,
                }));
            let body = send_json(&*self.http, request).await?;
            let id = id_of(
                body.get("record")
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

    fn provider(http: &Arc<FakeHttp>) -> Vultr {
        Vultr::new("{}", "vultr-token-1234", http.clone()).unwrap()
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
            r#"{"domains":[{"domain":"example.com","date_created":"2020-01-01"}],"meta":{"total":1}}"#,
        ));
        let zones = provider(&http).zones().await.unwrap();
        assert_eq!(zones[0].as_str(), "example.com");
    }

    #[tokio::test]
    async fn present_quotes_the_value_and_returns_the_id() {
        let http = Arc::new(FakeHttp::new().reply(
            201,
            r#"{"record":{"id":"cb676a46-66fd-4dfb-b839-443f2e6c0b60","type":"TXT"}}"#,
        ));
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(handle.as_str(), "cb676a46-66fd-4dfb-b839-443f2e6c0b60");
        let body: serde_json::Value = serde_json::from_slice(&http.requests()[0].body).unwrap();
        assert_eq!(body["name"], "_acme-challenge");
        assert_eq!(body["data"], format!("\"{VALUE}\""));
    }

    #[tokio::test]
    async fn the_apex_is_an_empty_name() {
        let http = Arc::new(FakeHttp::new().reply(201, r#"{"record":{"id":"r1"}}"#));
        let apex = RecordName::parse("example.com").unwrap();
        provider(&http)
            .present(&zone(), &apex, &value())
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&http.requests()[0].body).unwrap();
        assert_eq!(body["name"], "");
    }

    #[tokio::test]
    async fn errors_keep_their_meaning() {
        for (status, expected) in [
            (401, DnsError::Auth),
            (400, DnsError::Rejected),
            (429, DnsError::RateLimited),
            (500, DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(status, "{}"));
            let outcome = provider(&http).present(&zone(), &name(), &value()).await;
            assert_eq!(outcome.unwrap_err(), expected);
        }
    }

    #[tokio::test]
    async fn cleanup_deletes_by_id_and_forgives_a_missing_record() {
        let http = Arc::new(FakeHttp::new().reply(204, "").reply(404, ""));
        let p = provider(&http);
        let handle = RecordHandle::new("r1").unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        assert_eq!(
            http.requests()[0].target,
            "/v2/domains/example.com/records/r1"
        );
    }

    #[test]
    fn a_bad_setup_is_refused() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(Vultr::new("[1]", "vultr-token-1234", http.clone()).is_err());
        assert!(Vultr::new("{}", "", http).is_err());
    }

    #[test]
    fn debug_output_names_the_provider_and_hides_the_token() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        let shown = format!("{:?}", Vultr::new("{}", "vultr-token-1234", http).unwrap());
        assert!(shown.contains("Vultr"));
        assert!(!shown.contains("token-1234"));
    }
}
