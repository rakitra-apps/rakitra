//! Hetzner DNS, through the Cloud API's zones and record sets (bearer token).

use std::sync::Arc;

use zeroize::Zeroizing;

use super::{TTL, no_config, quoted, relative, send, send_json, token, zone_names};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "api.hetzner.cloud";

/// A Hetzner project.
pub struct Hetzner {
    token: Zeroizing<String>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for Hetzner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hetzner").finish_non_exhaustive()
    }
}

impl Hetzner {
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

    async fn action(
        &self,
        zone: &ZoneName,
        rr_name: &str,
        action: &str,
        value: &str,
    ) -> Result<(), DnsError> {
        let target = format!("/v1/zones/{zone}/rrsets/{rr_name}/TXT/actions/{action}");
        let mut body = serde_json::json!({"records": [{"value": quoted(value)}]});
        if let (true, Some(fields)) = (action == "add_records", body.as_object_mut()) {
            fields.insert("ttl".to_owned(), serde_json::json!(TTL));
        }
        send(&*self.http, self.request(Method::Post, &target).json(&body)).await?;
        Ok(())
    }
}

impl DnsProvider for Hetzner {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let body = send_json(
                &*self.http,
                self.request(Method::Get, "/v1/zones?per_page=100"),
            )
            .await?;
            Ok(zone_names(
                body.get("zones").unwrap_or(&serde_json::Value::Null),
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
            let rr_name = relative(zone, name);
            self.action(zone, &rr_name, "add_records", value.as_str())
                .await?;
            RecordHandle::new(&format!("{rr_name}|{}", value.as_str()))
                .map_err(|_| DnsError::Rejected)
        })
    }

    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let (rr_name, value) = handle.as_str().split_once('|').ok_or(DnsError::Rejected)?;
            let safe = !rr_name.is_empty()
                && rr_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'));
            if !safe {
                return Err(DnsError::Rejected);
            }
            match self.action(zone, rr_name, "remove_records", value).await {
                Err(DnsError::ZoneNotFound) => Ok(()),
                other => other,
            }
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::FakeHttp;

    const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";

    fn provider(http: &Arc<FakeHttp>) -> Hetzner {
        Hetzner::new("{}", "hetzner-token-1234", http.clone()).unwrap()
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
    async fn zones_are_the_zones_of_the_project() {
        let http = Arc::new(FakeHttp::new().reply(
            200,
            r#"{"zones":[{"id":1,"name":"example.com"}],"meta":{}}"#,
        ));
        assert_eq!(
            provider(&http).zones().await.unwrap()[0].as_str(),
            "example.com"
        );
    }

    #[tokio::test]
    async fn present_adds_a_quoted_value_to_the_record_set() {
        let http = Arc::new(FakeHttp::new().reply(201, r#"{"action":{"id":1}}"#));
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(handle.as_str(), format!("_acme-challenge|{VALUE}"));
        let request = &http.requests()[0];
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.target,
            "/v1/zones/example.com/rrsets/_acme-challenge/TXT/actions/add_records"
        );
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["records"][0]["value"], format!("\"{VALUE}\""));
        assert_eq!(body["ttl"], 60);
    }

    #[tokio::test]
    async fn cleanup_removes_only_its_own_value() {
        let http = Arc::new(FakeHttp::new().reply(201, "{}").reply(404, "{}"));
        let p = provider(&http);
        let handle = RecordHandle::new(&format!("_acme-challenge|{VALUE}")).unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        let request = &http.requests()[0];
        assert!(request.target.ends_with("/actions/remove_records"));
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["records"][0]["value"], format!("\"{VALUE}\""));
        assert!(body.get("ttl").is_none());
    }

    #[tokio::test]
    async fn a_handle_that_could_change_the_path_is_refused() {
        let http = Arc::new(FakeHttp::new());
        for text in ["no-bar", "../x|v", "a/b|v", "|v"] {
            let handle = RecordHandle::new(text).unwrap();
            assert_eq!(
                provider(&http).cleanup(&zone(), &handle).await,
                Err(DnsError::Rejected),
                "{text}"
            );
        }
        assert!(http.requests().is_empty(), "{:?}", http.requests());
    }

    #[tokio::test]
    async fn errors_keep_their_meaning() {
        for (status, expected) in [
            (401, DnsError::Auth),
            (403, DnsError::Auth),
            (404, DnsError::ZoneNotFound),
            (422, DnsError::Rejected),
            (429, DnsError::RateLimited),
            (500, DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(status, "{}"));
            let outcome = provider(&http).present(&zone(), &name(), &value()).await;
            assert_eq!(outcome.unwrap_err(), expected);
        }
    }

    #[test]
    fn a_bad_setup_is_refused() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(Hetzner::new(r#"{"a":1}"#, "hetzner-token-1234", http.clone()).is_err());
        assert!(Hetzner::new("{}", "no", http).is_err());
    }

    #[test]
    fn debug_output_names_the_provider_and_hides_the_token() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        let shown = format!(
            "{:?}",
            Hetzner::new("{}", "hetzner-token-1234", http).unwrap()
        );
        assert!(shown.contains("Hetzner"));
        assert!(!shown.contains("token-1234"));
    }
}
