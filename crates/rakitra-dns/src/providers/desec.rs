//! deSEC (`Authorization: Token`). A record set is replaced whole, so each
//! call reads the set, changes it and writes it back.

use std::sync::Arc;

use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::{no_config, quoted, relative, send, send_delete, send_json, token, zone_names};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "desec.io";

/// The shortest TTL deSEC accepts without a request to its support.
const TTL_MIN: u64 = 3600;

/// A deSEC account.
pub struct Desec {
    token: Zeroizing<String>,
    http: Arc<dyn Http>,
}

impl std::fmt::Debug for Desec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Desec").finish_non_exhaustive()
    }
}

impl Desec {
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
            .header("Authorization", &format!("Token {}", *self.token))
    }

    /// The values and the TTL of the set; empty when there is none.
    async fn read(&self, target: &str) -> Result<(Vec<String>, u64), DnsError> {
        let response = self
            .http
            .call(self.request(Method::Get, target))
            .await
            .map_err(|_| DnsError::Unavailable)?;
        match response.status {
            404 => Ok((Vec::new(), TTL_MIN)),
            200 => {
                let body = response.json().ok_or(DnsError::Unavailable)?;
                let records = body
                    .get("records")
                    .and_then(Value::as_array)
                    .ok_or(DnsError::Unavailable)?
                    .iter()
                    .filter_map(|r| r.as_str().map(str::to_owned))
                    .collect();
                let ttl = body.get("ttl").and_then(Value::as_u64).unwrap_or(TTL_MIN);
                Ok((records, ttl.max(TTL_MIN)))
            }
            status => Err(crate::http::error_for(status)),
        }
    }

    async fn write(
        &self,
        zone: &ZoneName,
        sub: &str,
        records: &[String],
        ttl: u64,
    ) -> Result<(), DnsError> {
        let path = format!("/api/v1/domains/{zone}/rrsets/{sub}/TXT/");
        if records.is_empty() {
            return send_delete(&*self.http, self.request(Method::Delete, &path)).await;
        }
        let body = json!({
            "subname": if sub == "@" { "" } else { sub },
            "type": "TXT",
            "ttl": ttl,
            "records": records,
        });
        send(&*self.http, self.request(Method::Put, &path).json(&body)).await?;
        Ok(())
    }
}

fn safe_sub(sub: &str) -> bool {
    !sub.is_empty()
        && sub
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
}

impl DnsProvider for Desec {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let body =
                send_json(&*self.http, self.request(Method::Get, "/api/v1/domains/")).await?;
            Ok(zone_names(&body, "name"))
        })
    }

    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        Box::pin(async move {
            let sub = relative(zone, name);
            let path = format!("/api/v1/domains/{zone}/rrsets/{sub}/TXT/");
            let (mut records, ttl) = self.read(&path).await?;
            let quoted = quoted(value.as_str());
            if !records.contains(&quoted) {
                records.push(quoted);
                self.write(zone, &sub, &records, ttl).await?;
            }
            RecordHandle::new(&format!("{sub}|{}", value.as_str())).map_err(|_| DnsError::Rejected)
        })
    }

    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let (sub, value) = handle.as_str().split_once('|').ok_or(DnsError::Rejected)?;
            if !safe_sub(sub) {
                return Err(DnsError::Rejected);
            }
            let path = format!("/api/v1/domains/{zone}/rrsets/{sub}/TXT/");
            let (mut records, ttl) = self.read(&path).await?;
            let quoted = quoted(value);
            let before = records.len();
            records.retain(|r| *r != quoted);
            if records.len() == before {
                return Ok(());
            }
            self.write(zone, sub, &records, ttl).await
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::FakeHttp;

    const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";
    const OTHER: &str = "\"other-value\"";

    fn provider(http: &Arc<FakeHttp>) -> Desec {
        Desec::new("{}", "desec-token-1234", http.clone()).unwrap()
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
            r#"[{"name":"example.com","minimum_ttl":3600},{"name":"example.dedyn.io"}]"#,
        ));
        let p = provider(&http);
        assert_eq!(p.zones().await.unwrap().len(), 2);
        assert!(http.requests()[0].headers.contains(&(
            "Authorization".to_owned(),
            "Token desec-token-1234".to_owned()
        )));
    }

    #[tokio::test]
    async fn present_creates_the_set_when_there_is_none() {
        let http = Arc::new(FakeHttp::new().reply(404, "{}").reply(201, "{}"));
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(handle.as_str(), format!("_acme-challenge|{VALUE}"));
        let put = &http.requests()[1];
        assert_eq!(put.method, Method::Put);
        assert_eq!(
            put.target,
            "/api/v1/domains/example.com/rrsets/_acme-challenge/TXT/"
        );
        let body: Value = serde_json::from_slice(&put.body).unwrap();
        assert_eq!(body["subname"], "_acme-challenge");
        assert_eq!(body["ttl"], 3600);
        assert_eq!(body["records"], json!([format!("\"{VALUE}\"")]));
    }

    #[tokio::test]
    async fn present_keeps_the_values_already_in_the_set() {
        let existing = format!(r#"{{"ttl":7200,"records":[{}]}}"#, json!(OTHER));
        let http = Arc::new(FakeHttp::new().reply(200, &existing).reply(200, "{}"));
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&http.requests()[1].body).unwrap();
        assert_eq!(body["records"], json!([OTHER, format!("\"{VALUE}\"")]));
        assert_eq!(body["ttl"], 7200);
    }

    #[tokio::test]
    async fn present_does_not_write_a_value_twice() {
        let existing = format!(r#"{{"ttl":3600,"records":["\"{VALUE}\""]}}"#);
        let http = Arc::new(FakeHttp::new().reply(200, &existing));
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(http.requests().len(), 1);
    }

    #[tokio::test]
    async fn the_apex_is_at_sign_in_the_path_and_empty_in_the_body() {
        let http = Arc::new(FakeHttp::new().reply(404, "{}").reply(201, "{}"));
        let apex = RecordName::parse("example.com").unwrap();
        provider(&http)
            .present(&zone(), &apex, &value())
            .await
            .unwrap();
        let put = &http.requests()[1];
        assert!(put.target.contains("/rrsets/@/TXT/"));
        let body: Value = serde_json::from_slice(&put.body).unwrap();
        assert_eq!(body["subname"], "");
    }

    #[tokio::test]
    async fn cleanup_writes_back_the_others_or_deletes_an_empty_set() {
        let both = format!(
            r#"{{"ttl":3600,"records":[{},"\"{VALUE}\""]}}"#,
            json!(OTHER)
        );
        let only = format!(r#"{{"ttl":3600,"records":["\"{VALUE}\""]}}"#);
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, &both)
                .reply(200, "{}")
                .reply(200, &only)
                .reply(204, ""),
        );
        let p = provider(&http);
        let handle = RecordHandle::new(&format!("_acme-challenge|{VALUE}")).unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        let requests = http.requests();
        let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(body["records"], json!([OTHER]));
        assert_eq!(requests[3].method, Method::Delete);
    }

    #[tokio::test]
    async fn cleanup_of_a_value_that_is_gone_writes_nothing() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(404, "{}")
                .reply(200, r#"{"records":["\"x\""]}"#),
        );
        let p = provider(&http);
        let handle = RecordHandle::new(&format!("_acme-challenge|{VALUE}")).unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        assert!(http.requests().iter().all(|r| r.method == Method::Get));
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
    }

    #[tokio::test]
    async fn errors_keep_their_meaning() {
        for (status, expected) in [
            (401, DnsError::Auth),
            (403, DnsError::Auth),
            (429, DnsError::RateLimited),
            (500, DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(status, "{}"));
            let outcome = provider(&http).present(&zone(), &name(), &value()).await;
            assert_eq!(outcome.unwrap_err(), expected);
        }
        let http = Arc::new(FakeHttp::new().reply(200, "not json"));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::Unavailable);
        let http = Arc::new(FakeHttp::new().reply(404, "{}").reply(400, "{}"));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::Rejected);
    }

    #[test]
    fn a_bad_setup_is_refused() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(Desec::new(r#"{"a":1}"#, "desec-token-1234", http.clone()).is_err());
        assert!(Desec::new("{}", "no", http).is_err());
    }

    #[test]
    fn debug_output_names_the_provider_and_hides_the_token() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        let shown = format!("{:?}", Desec::new("{}", "desec-token-1234", http).unwrap());
        assert!(shown.contains("Desec"));
        assert!(!shown.contains("token-1234"));
    }
}
