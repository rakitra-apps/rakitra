//! Cloudflare (API v4, bearer token).

use std::sync::Arc;

use zeroize::Zeroizing;

use super::{TTL, id_of, no_config, send_delete, send_json, split_handle, token, zone_names};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "api.cloudflare.com";

/// A Cloudflare account, reached with an API token that may edit DNS.
pub struct Cloudflare {
    token: Zeroizing<String>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for Cloudflare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cloudflare").finish_non_exhaustive()
    }
}

impl Cloudflare {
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

    async fn zone_id(&self, zone: &ZoneName) -> Result<String, DnsError> {
        let target = format!("/client/v4/zones?name={zone}&per_page=1");
        let body = send_json(&*self.http, self.request(Method::Get, &target)).await?;
        let first = body
            .get("result")
            .and_then(|list| list.get(0))
            .ok_or(DnsError::ZoneNotFound)?;
        id_of(first.get("id").ok_or(DnsError::Unavailable)?)
    }
}

impl DnsProvider for Cloudflare {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let target = "/client/v4/zones?per_page=50&status=active";
            let body = send_json(&*self.http, self.request(Method::Get, target)).await?;
            Ok(zone_names(
                body.get("result").unwrap_or(&serde_json::Value::Null),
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
            let zone_id = self.zone_id(zone).await?;
            let request = self
                .request(
                    Method::Post,
                    &format!("/client/v4/zones/{zone_id}/dns_records"),
                )
                .json(&serde_json::json!({
                    "type": "TXT",
                    "name": name.as_str(),
                    "content": value.as_str(),
                    "ttl": TTL,
                }));
            let body = send_json(&*self.http, request).await?;
            let id = id_of(
                body.get("result")
                    .and_then(|r| r.get("id"))
                    .ok_or(DnsError::Unavailable)?,
            )?;
            RecordHandle::new(&format!("{zone_id}/{id}")).map_err(|_| DnsError::Unavailable)
        })
    }

    fn cleanup<'a>(
        &'a self,
        _zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let (zone_id, id) = split_handle(handle.as_str())?;
            let target = format!("/client/v4/zones/{zone_id}/dns_records/{id}");
            send_delete(&*self.http, self.request(Method::Delete, &target)).await
        })
    }
}

impl Cloudflare {
    /// Checks the token against `/user/tokens/verify` (used when it is added).
    ///
    /// # Errors
    ///
    /// [`DnsError::Auth`] when Cloudflare does not call the token active.
    pub async fn verify(&self) -> Result<(), DnsError> {
        let request = self.request(Method::Get, "/client/v4/user/tokens/verify");
        let body = send_json(&*self.http, request).await?;
        let active = body
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(|s| s.as_str())
            == Some("active");
        if active { Ok(()) } else { Err(DnsError::Auth) }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::{FakeHttp, HttpError};

    const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";

    fn provider(http: &Arc<FakeHttp>) -> Cloudflare {
        Cloudflare::new("{}", "cf-token-1234", http.clone()).unwrap()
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
    async fn zones_come_from_the_account() {
        let http = Arc::new(FakeHttp::new().reply(
            200,
            r#"{"success":true,"result":[{"id":"z1","name":"example.com"},{"id":"z2","name":"example.org"}]}"#,
        ));
        let zones = provider(&http).zones().await.unwrap();
        assert_eq!(zones.len(), 2);
        let request = &http.requests()[0];
        assert_eq!(request.host, "api.cloudflare.com");
        assert!(request.target.starts_with("/client/v4/zones?"));
        assert!(request.headers.contains(&(
            "Authorization".to_owned(),
            "Bearer cf-token-1234".to_owned()
        )));
    }

    #[tokio::test]
    async fn present_finds_the_zone_then_creates_the_record() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, r#"{"result":[{"id":"zone9","name":"example.com"}]}"#)
                .reply(200, r#"{"success":true,"result":{"id":"rec7"}}"#),
        );
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(handle.as_str(), "zone9/rec7");
        let requests = http.requests();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(
            requests[0].target,
            "/client/v4/zones?name=example.com&per_page=1"
        );
        assert_eq!(requests[1].method, Method::Post);
        assert_eq!(requests[1].target, "/client/v4/zones/zone9/dns_records");
        let body: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(body["type"], "TXT");
        assert_eq!(body["name"], "_acme-challenge.example.com");
        assert_eq!(body["content"], VALUE);
        assert_eq!(body["ttl"], 60);
    }

    #[tokio::test]
    async fn an_unknown_zone_or_a_bad_token_is_told_apart() {
        let http = Arc::new(FakeHttp::new().reply(200, r#"{"result":[]}"#));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::ZoneNotFound);

        let http = Arc::new(FakeHttp::new().reply(403, r#"{"success":false}"#));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::Auth);
    }

    #[tokio::test]
    async fn a_hostile_record_id_is_refused_before_it_reaches_a_path() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, r#"{"result":[{"id":"zone9"}]}"#)
                .reply(200, r#"{"result":{"id":"../../x"}}"#),
        );
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::Unavailable);
    }

    #[tokio::test]
    async fn cleanup_deletes_and_forgives_a_missing_record() {
        let http = Arc::new(FakeHttp::new().reply(200, "{}").reply(404, "{}"));
        let p = provider(&http);
        let handle = RecordHandle::new("zone9/rec7").unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        let requests = http.requests();
        assert_eq!(requests[0].method, Method::Delete);
        assert_eq!(
            requests[0].target,
            "/client/v4/zones/zone9/dns_records/rec7"
        );
    }

    #[tokio::test]
    async fn cleanup_reports_a_failure_and_a_bad_handle() {
        let http = Arc::new(FakeHttp::new().reply(500, "{}"));
        let p = provider(&http);
        let handle = RecordHandle::new("zone9/rec7").unwrap();
        assert_eq!(
            p.cleanup(&zone(), &handle).await,
            Err(DnsError::Unavailable)
        );
        let bad = RecordHandle::new("nohandle").unwrap();
        assert_eq!(p.cleanup(&zone(), &bad).await, Err(DnsError::Rejected));
    }

    #[tokio::test]
    async fn verify_wants_an_active_token() {
        let http = Arc::new(FakeHttp::new().reply(200, r#"{"result":{"status":"active"}}"#));
        assert!(provider(&http).verify().await.is_ok());
        let http = Arc::new(FakeHttp::new().reply(200, r#"{"result":{"status":"expired"}}"#));
        assert_eq!(provider(&http).verify().await, Err(DnsError::Auth));
        let http = Arc::new(FakeHttp::new().fail(HttpError::Timeout));
        assert_eq!(provider(&http).verify().await, Err(DnsError::Unavailable));
    }

    #[test]
    fn a_config_or_a_short_token_is_refused() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(Cloudflare::new(r#"{"x":1}"#, "cf-token-1234", http.clone()).is_err());
        assert!(Cloudflare::new("{}", "abc", http).is_err());
    }

    #[test]
    fn debug_hides_the_token() {
        let http = Arc::new(FakeHttp::new());
        let shown = format!("{:?}", provider(&http));
        assert!(!shown.contains("cf-token"));
        assert_eq!(shown, "Cloudflare { .. }");
    }
}
