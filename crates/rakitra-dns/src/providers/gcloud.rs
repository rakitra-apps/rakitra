//! Google Cloud DNS. The credentials are a service account's JSON key; each
//! call first trades a signed JWT (RS256) for an access token. A record set
//! is replaced whole by a change that deletes the old set and adds the new.

use std::sync::Arc;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::{TTL, id_of, invalid, quoted, send_json};
use crate::http::{error_for, transport_error};
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName, b64,
};

const HOST: &str = "dns.googleapis.com";
const TOKEN_HOST: &str = "oauth2.googleapis.com";
const TOKEN_AUDIENCE: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/ndev.clouddns.readwrite";

/// The form value `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`, encoded.
const GRANT: &str = "urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer";

/// How long an access token is asked to live, in seconds.
const TOKEN_LIFE: u64 = 3600;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The project id that owns the managed zones.
    project: String,
}

/// The parts of a service-account key that are used; the file has more.
#[derive(Deserialize)]
struct Account {
    client_email: String,
    private_key: String,
}

/// A Google Cloud project's public managed zones.
pub struct GoogleCloud {
    project: String,
    email: String,
    key: RsaKeyPair,
    http: Arc<dyn Http>,
    clock: fn() -> u64,
}

impl std::fmt::Debug for GoogleCloud {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleCloud")
            .field("project", &self.project)
            .field("email", &self.email)
            .finish_non_exhaustive()
    }
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The DER of a PEM block (`-----BEGIN PRIVATE KEY-----` ... `END`).
fn pem_der(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    let armored = pem.contains("-----BEGIN PRIVATE KEY-----");
    if armored { b64::decode(&body) } else { None }
}

impl GoogleCloud {
    /// `config` is `{"project": "..."}`; `credentials` is the service
    /// account's JSON key.
    ///
    /// # Errors
    ///
    /// [`BuildError::Invalid`] for a config or key file that does not parse, a
    /// project id that is not one, or a private key that is not an RSA PKCS#8 key.
    pub fn new(config: &str, credentials: &str, http: Arc<dyn Http>) -> Result<Self, BuildError> {
        Self::with(config, credentials, http, unix_seconds)
    }

    /// [`GoogleCloud::new`] with the clock chosen.
    ///
    /// # Errors
    ///
    /// As [`GoogleCloud::new`].
    pub fn with(
        config: &str,
        credentials: &str,
        http: Arc<dyn Http>,
        clock: fn() -> u64,
    ) -> Result<Self, BuildError> {
        let config: Config =
            serde_json::from_str(config).map_err(|_| invalid("the config is not valid"))?;
        let project_ok = (6..=30).contains(&config.project.len())
            && config
                .project
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !project_ok {
            return Err(invalid("the project id"));
        }
        let account: Account = serde_json::from_str(credentials)
            .map_err(|_| invalid("the credentials: a service account JSON key"))?;
        let private = Zeroizing::new(account.private_key);
        let der = pem_der(&private)
            .map(Zeroizing::new)
            .ok_or_else(|| invalid("the private key: PKCS#8 PEM"))?;
        let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| invalid("the private key: RSA"))?;
        let email_ok = account.client_email.len() <= 256
            && account
                .client_email
                .bytes()
                .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\');
        if !email_ok || account.client_email.is_empty() {
            return Err(invalid("the service account email"));
        }
        Ok(Self {
            project: config.project,
            email: account.client_email,
            key,
            http,
            clock,
        })
    }

    /// The signed JWT that asks for a token.
    fn assertion(&self) -> Result<String, DnsError> {
        let now = (self.clock)();
        let header = b64::encode_url(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = json!({
            "iss": self.email,
            "scope": SCOPE,
            "aud": TOKEN_AUDIENCE,
            "iat": now,
            "exp": now.saturating_add(TOKEN_LIFE),
        });
        let claims = b64::encode_url(claims.to_string().as_bytes());
        let signing_input = format!("{header}.{claims}");
        let mut signature = vec![0_u8; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing_input.as_bytes(),
                &mut signature,
            )
            .map_err(|_| DnsError::Auth)?;
        Ok(format!("{signing_input}.{}", b64::encode_url(&signature)))
    }

    async fn access_token(&self) -> Result<Zeroizing<String>, DnsError> {
        let assertion = self.assertion()?;
        let mut request = HttpRequest::new(Method::Post, TOKEN_HOST, "/token")
            .header("Content-Type", "application/x-www-form-urlencoded");
        request.body = format!("grant_type={GRANT}&assertion={assertion}").into_bytes();
        let response = self.http.call(request).await.map_err(transport_error)?;
        if response.status != 200 {
            return Err(match response.status {
                400 | 401 | 403 => DnsError::Auth,
                status => error_for(status),
            });
        }
        let body = response.json().ok_or(DnsError::Unavailable)?;
        let token = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty() && t.bytes().all(|b| (0x21..=0x7e).contains(&b)))
            .ok_or(DnsError::Auth)?;
        Ok(Zeroizing::new(token.to_owned()))
    }

    fn request(token: &str, method: Method, target: &str) -> HttpRequest {
        HttpRequest::new(method, HOST, target).header("Authorization", &format!("Bearer {token}"))
    }

    fn base(&self) -> String {
        format!("/dns/v1/projects/{}", self.project)
    }

    /// The public managed zones: (`dnsName` without its dot, the zone's name).
    async fn managed_zones(&self, token: &str) -> Result<Vec<(ZoneName, String)>, DnsError> {
        let target = format!("{}/managedZones", self.base());
        let body = send_json(&*self.http, Self::request(token, Method::Get, &target)).await?;
        Ok(body
            .get("managedZones")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|z| z.get("visibility").and_then(Value::as_str) != Some("private"))
            .filter_map(|z| {
                let dns =
                    ZoneName::parse(z.get("dnsName")?.as_str()?.trim_end_matches('.')).ok()?;
                let name = id_of(z.get("name")?).ok()?;
                Some((dns, name))
            })
            .collect())
    }

    /// The values and TTL of the TXT set at `fqdn`.
    async fn read(
        &self,
        token: &str,
        managed: &str,
        fqdn: &str,
    ) -> Result<(Vec<String>, u32), DnsError> {
        let target = format!(
            "{}/managedZones/{managed}/rrsets?name={fqdn}.&type=TXT",
            self.base()
        );
        let body = send_json(&*self.http, Self::request(token, Method::Get, &target)).await?;
        let wanted = format!("{fqdn}.");
        let set = body
            .get("rrsets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|s| {
                s.get("type").and_then(Value::as_str) == Some("TXT")
                    && s.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(&wanted))
            });
        Ok(set.map_or((Vec::new(), TTL), |set| {
            let values = set
                .get("rrdatas")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let ttl = set
                .get("ttl")
                .and_then(Value::as_u64)
                .and_then(|t| u32::try_from(t).ok())
                .unwrap_or(TTL);
            (values, ttl)
        }))
    }

    /// Replaces the set `old` by `new` (either may be empty) in one change.
    async fn change(
        &self,
        token: &str,
        managed: &str,
        fqdn: &str,
        old: (&[String], u32),
        new: &[String],
    ) -> Result<(), DnsError> {
        let set = |values: &[String], ttl: u32| json!({"name": format!("{fqdn}."), "type": "TXT", "ttl": ttl, "rrdatas": values});
        let mut body = serde_json::Map::new();
        if !old.0.is_empty() {
            body.insert("deletions".to_owned(), json!([set(old.0, old.1)]));
        }
        if !new.is_empty() {
            body.insert("additions".to_owned(), json!([set(new, old.1)]));
        }
        let target = format!("{}/managedZones/{managed}/changes", self.base());
        let request = Self::request(token, Method::Post, &target).json(&Value::Object(body));
        send_json(&*self.http, request).await.map(|_| ())
    }

    async fn managed_name(&self, token: &str, zone: &ZoneName) -> Result<String, DnsError> {
        self.managed_zones(token)
            .await?
            .into_iter()
            .find(|(dns, _)| dns == zone)
            .map(|(_, name)| name)
            .ok_or(DnsError::ZoneNotFound)
    }
}

impl DnsProvider for GoogleCloud {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let token = self.access_token().await?;
            let mut zones: Vec<ZoneName> = self
                .managed_zones(&token)
                .await?
                .into_iter()
                .map(|(dns, _)| dns)
                .collect();
            zones.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            zones.dedup();
            Ok(zones)
        })
    }

    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        Box::pin(async move {
            let token = self.access_token().await?;
            let managed = self.managed_name(&token, zone).await?;
            let handle =
                RecordHandle::new(&format!("{managed}|{}|{}", name.as_str(), value.as_str()))
                    .map_err(|_| DnsError::Rejected)?;
            let (values, ttl) = self.read(&token, &managed, name.as_str()).await?;
            let mine = quoted(value.as_str());
            if values.contains(&mine) {
                return Ok(handle);
            }
            let mut merged = values.clone();
            merged.push(mine);
            self.change(&token, &managed, name.as_str(), (&values, ttl), &merged)
                .await?;
            Ok(handle)
        })
    }

    fn cleanup<'a>(
        &'a self,
        _zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let mut parts = handle.as_str().splitn(3, '|');
            let (Some(managed), Some(fqdn), Some(value)) =
                (parts.next(), parts.next(), parts.next())
            else {
                return Err(DnsError::Rejected);
            };
            let managed = id_of(&json!(managed)).map_err(|_| DnsError::Rejected)?;
            let fqdn = RecordName::parse(fqdn).map_err(|_| DnsError::Rejected)?;
            let token = self.access_token().await?;
            let (values, ttl) = self.read(&token, &managed, fqdn.as_str()).await?;
            let mine = quoted(value);
            let rest: Vec<String> = values.iter().filter(|v| **v != mine).cloned().collect();
            if rest.len() == values.len() {
                return Ok(());
            }
            self.change(&token, &managed, fqdn.as_str(), (&values, ttl), &rest)
                .await
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::OnceLock;

    use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;
    use crate::FakeHttp;

    const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";
    const NOW: u64 = 1_700_000_000;

    fn clock() -> u64 {
        NOW
    }
    /// A throwaway RSA key as PKCS#8 PEM, generated once per test run so
    /// that no private key is kept in the repository.
    fn key() -> &'static str {
        static KEY: OnceLock<String> = OnceLock::new();
        KEY.get_or_init(|| {
            let pair = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
            let der: Pkcs8V1Der<'_> = pair.as_der().unwrap();
            let mut body = b64::encode_url(der.as_ref())
                .replace('-', "+")
                .replace('_', "/");
            while !body.len().is_multiple_of(4) {
                body.push('=');
            }
            format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n")
        })
    }
    fn credentials() -> String {
        json!({
            "type": "service_account",
            "client_email": "dns@proj-123456.iam.gserviceaccount.com",
            "private_key": key(),
            "token_uri": "https://oauth2.googleapis.com/token",
        })
        .to_string()
    }
    fn provider(http: &Arc<FakeHttp>) -> GoogleCloud {
        GoogleCloud::with(
            r#"{"project":"proj-123456"}"#,
            &credentials(),
            http.clone(),
            clock,
        )
        .unwrap()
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

    const TOKEN: &str =
        r#"{"access_token":"ya29.token-value","expires_in":3600,"token_type":"Bearer"}"#;
    const ZONES: &str = r#"{"managedZones":[
        {"name":"private-one","dnsName":"example.com.","visibility":"private"},
        {"name":"public-one","dnsName":"example.com.","visibility":"public"},
        {"name":"other","dnsName":"example.org."}]}"#;

    #[test]
    fn the_assertion_is_a_jwt_that_the_public_key_verifies() {
        let http = Arc::new(FakeHttp::new());
        let p = provider(&http);
        let jwt = p.assertion().unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let decode = |text: &str| {
            // base64url back to bytes through the standard decoder.
            let mut std = text.replace('-', "+").replace('_', "/");
            while !std.len().is_multiple_of(4) {
                std.push('=');
            }
            b64::decode(&std).unwrap()
        };
        let header: Value = serde_json::from_slice(&decode(parts[0])).unwrap();
        assert_eq!(header, json!({"alg":"RS256","typ":"JWT"}));
        let claims: Value = serde_json::from_slice(&decode(parts[1])).unwrap();
        assert_eq!(claims["iss"], "dns@proj-123456.iam.gserviceaccount.com");
        assert_eq!(claims["scope"], SCOPE);
        assert_eq!(claims["aud"], TOKEN_AUDIENCE);
        assert_eq!(claims["iat"], NOW);
        assert_eq!(claims["exp"], NOW + 3600);
        let public =
            UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, p.key.public_key().as_ref());
        public
            .verify(
                format!("{}.{}", parts[0], parts[1]).as_bytes(),
                &decode(parts[2]),
            )
            .unwrap();
    }

    #[tokio::test]
    async fn the_token_request_carries_the_assertion_and_nothing_else() {
        let http = Arc::new(FakeHttp::new().reply(200, TOKEN).reply(200, ZONES));
        let zones = provider(&http).zones().await.unwrap();
        assert_eq!(zones.len(), 2);
        let requests = http.requests();
        assert_eq!(requests[0].host, "oauth2.googleapis.com");
        assert_eq!(requests[0].target, "/token");
        let body = String::from_utf8(requests[0].body.clone()).unwrap();
        assert!(body.starts_with(&format!("grant_type={GRANT}&assertion=")));
        assert!(!body.contains("PRIVATE KEY"));
        assert_eq!(requests[1].host, "dns.googleapis.com");
        assert_eq!(
            requests[1].target,
            "/dns/v1/projects/proj-123456/managedZones"
        );
        assert!(requests[1].headers.contains(&(
            "Authorization".to_owned(),
            "Bearer ya29.token-value".to_owned()
        )));
    }

    #[tokio::test]
    async fn present_adds_a_set_in_the_public_zone() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, TOKEN)
                .reply(200, ZONES)
                .reply(200, r#"{"rrsets":[]}"#)
                .reply(200, r#"{"id":"1","status":"pending"}"#),
        );
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(
            handle.as_str(),
            format!("public-one|_acme-challenge.example.com|{VALUE}")
        );
        let requests = http.requests();
        assert_eq!(
            requests[3].target,
            "/dns/v1/projects/proj-123456/managedZones/public-one/changes"
        );
        let body: Value = serde_json::from_slice(&requests[3].body).unwrap();
        assert!(body.get("deletions").is_none());
        assert_eq!(body["additions"][0]["name"], "_acme-challenge.example.com.");
        assert_eq!(body["additions"][0]["type"], "TXT");
        assert_eq!(body["additions"][0]["ttl"], 60);
        assert_eq!(
            body["additions"][0]["rrdatas"],
            json!([format!("\"{VALUE}\"")])
        );
    }

    #[tokio::test]
    async fn present_replaces_the_old_set_with_the_merged_one() {
        let existing = json!({"rrsets":[{
            "name":"_acme-challenge.example.com.","type":"TXT","ttl":300,"rrdatas":["\"other\""]
        }]})
        .to_string();
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, TOKEN)
                .reply(200, ZONES)
                .reply(200, &existing)
                .reply(200, "{}"),
        );
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&http.requests()[3].body).unwrap();
        assert_eq!(body["deletions"][0]["rrdatas"], json!(["\"other\""]));
        assert_eq!(body["deletions"][0]["ttl"], 300);
        assert_eq!(
            body["additions"][0]["rrdatas"],
            json!(["\"other\"", format!("\"{VALUE}\"")])
        );
    }

    #[tokio::test]
    async fn present_does_not_write_a_value_twice() {
        let existing = json!({"rrsets":[{
            "name":"_acme-challenge.example.com.","type":"TXT","ttl":60,"rrdatas":[format!("\"{VALUE}\"")]
        }]})
        .to_string();
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, TOKEN)
                .reply(200, ZONES)
                .reply(200, &existing),
        );
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(http.requests().len(), 3);
    }

    #[tokio::test]
    async fn cleanup_keeps_the_other_values_or_deletes_the_set() {
        let both = json!({"rrsets":[{"name":"_acme-challenge.example.com.","type":"TXT","ttl":60,
            "rrdatas":["\"other\"", format!("\"{VALUE}\"")]}]})
        .to_string();
        let only = json!({"rrsets":[{"name":"_acme-challenge.example.com.","type":"TXT","ttl":60,
            "rrdatas":[format!("\"{VALUE}\"")]}]})
        .to_string();
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, TOKEN)
                .reply(200, &both)
                .reply(200, "{}")
                .reply(200, TOKEN)
                .reply(200, &only)
                .reply(200, "{}"),
        );
        let p = provider(&http);
        let handle =
            RecordHandle::new(&format!("public-one|_acme-challenge.example.com|{VALUE}")).unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        let requests = http.requests();
        let first: Value = serde_json::from_slice(&requests[2].body).unwrap();
        assert_eq!(first["additions"][0]["rrdatas"], json!(["\"other\""]));
        let second: Value = serde_json::from_slice(&requests[5].body).unwrap();
        assert!(second.get("additions").is_none());
        assert_eq!(
            second["deletions"][0]["rrdatas"],
            json!([format!("\"{VALUE}\"")])
        );
    }

    #[tokio::test]
    async fn cleanup_of_a_value_that_is_gone_writes_nothing() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, TOKEN)
                .reply(200, r#"{"rrsets":[]}"#),
        );
        let handle =
            RecordHandle::new(&format!("public-one|_acme-challenge.example.com|{VALUE}")).unwrap();
        provider(&http).cleanup(&zone(), &handle).await.unwrap();
        assert!(
            http.requests()
                .iter()
                .all(|r| r.method != Method::Post || r.host == "oauth2.googleapis.com")
        );
    }

    #[tokio::test]
    async fn a_malformed_handle_is_refused_before_any_call() {
        let http = Arc::new(FakeHttp::new());
        for text in ["nothing", "a|b", "../x|_a.example.com|v", "ok|bad name|v"] {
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
    async fn a_refused_assertion_is_an_auth_error() {
        for status in [400, 401] {
            let http = Arc::new(FakeHttp::new().reply(status, r#"{"error":"invalid_grant"}"#));
            assert_eq!(provider(&http).zones().await, Err(DnsError::Auth));
        }
        let http = Arc::new(FakeHttp::new().reply(200, r#"{"access_token":""}"#));
        assert_eq!(provider(&http).zones().await, Err(DnsError::Auth));
        let http = Arc::new(FakeHttp::new().reply(503, ""));
        assert_eq!(provider(&http).zones().await, Err(DnsError::Unavailable));
    }

    #[tokio::test]
    async fn api_errors_keep_their_meaning() {
        for (status, expected) in [
            (403, DnsError::Auth),
            (404, DnsError::ZoneNotFound),
            (409, DnsError::Rejected),
            (429, DnsError::RateLimited),
            (500, DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(200, TOKEN).reply(status, "{}"));
            assert_eq!(provider(&http).zones().await, Err(expected), "{status}");
        }
    }

    #[tokio::test]
    async fn a_zone_that_is_only_private_is_not_found() {
        let private =
            r#"{"managedZones":[{"name":"p","dnsName":"example.com.","visibility":"private"}]}"#;
        let http = Arc::new(FakeHttp::new().reply(200, TOKEN).reply(200, private));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::ZoneNotFound);
    }

    #[test]
    fn a_bad_setup_is_refused_without_echoing_the_key() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        let good = credentials();
        for config in [
            "",
            "{}",
            r#"{"project":"x"}"#,
            r#"{"project":"Bad_Project"}"#,
            r#"{"project":"proj-123456","x":1}"#,
        ] {
            assert!(
                GoogleCloud::with(config, &good, http.clone(), clock).is_err(),
                "{config}"
            );
        }
        let cases = [
            "not json".to_owned(),
            json!({"client_email":"a@b","private_key":"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----"}).to_string(),
            json!({"client_email":"a@b","private_key":"not pem"}).to_string(),
            json!({"client_email":"","private_key":key()}).to_string(),
            json!({"client_email":"a b@c","private_key":key()}).to_string(),
            json!({"client_email":"a\"@c","private_key":key()}).to_string(),
            json!({"client_email":format!("{}@c", "a".repeat(300)),"private_key":key()}).to_string(),
            json!({"private_key":key()}).to_string(),
        ];
        for creds in cases {
            let error =
                GoogleCloud::with(r#"{"project":"proj-123456"}"#, &creds, http.clone(), clock)
                    .unwrap_err();
            assert!(!error.to_string().contains("PRIVATE KEY"));
        }
    }

    #[test]
    fn debug_hides_the_key() {
        let http = Arc::new(FakeHttp::new());
        let text = format!("{:?}", provider(&http));
        assert!(text.contains("proj-123456"));
        assert!(!text.contains("PRIVATE"));
        assert!(!text.contains("RsaKeyPair"));
    }

    #[test]
    fn pem_is_read_and_anything_else_refused() {
        assert_eq!(
            pem_der("-----BEGIN PRIVATE KEY-----\nZm9v\n-----END PRIVATE KEY-----\n"),
            Some(b"foo".to_vec())
        );
        assert_eq!(
            pem_der("-----BEGIN RSA PRIVATE KEY-----\nZm9v\n-----END RSA PRIVATE KEY-----"),
            None
        );
        assert_eq!(pem_der("Zm9v"), None);
        assert_eq!(pem_der("-----BEGIN PRIVATE KEY----- Zm9v"), None);
    }

    #[test]
    fn the_real_clock_is_past_2020() {
        assert!(unix_seconds() > 1_577_836_800);
    }

    #[tokio::test]
    async fn a_call_that_fails_at_any_step_fails_present_and_cleanup() {
        let both = json!({"rrsets":[{"name":"_acme-challenge.example.com.","type":"TXT","ttl":60,
            "rrdatas":["\"other\"", format!("\"{VALUE}\"")]}]})
        .to_string();
        let handle =
            RecordHandle::new(&format!("public-one|_acme-challenge.example.com|{VALUE}")).unwrap();
        let steps = [TOKEN, ZONES, r#"{"rrsets":[]}"#, "{}"];
        for ok in 0..steps.len() {
            let mut http = FakeHttp::new();
            for step in &steps[..ok] {
                http = http.reply(200, step);
            }
            let http = Arc::new(http.fail(crate::HttpError::Timeout));
            assert!(
                provider(&http)
                    .present(&zone(), &name(), &value())
                    .await
                    .is_err(),
                "present after {ok}"
            );
        }
        let steps = [TOKEN, &both, "{}"];
        for ok in 0..steps.len() {
            let mut http = FakeHttp::new();
            for step in &steps[..ok] {
                http = http.reply(200, step);
            }
            let http = Arc::new(http.fail(crate::HttpError::Timeout));
            assert!(
                provider(&http).cleanup(&zone(), &handle).await.is_err(),
                "cleanup after {ok}"
            );
        }
    }

    #[tokio::test]
    async fn a_set_of_another_type_or_name_is_not_the_set_to_extend() {
        let existing = json!({"rrsets":[
            {"name":"_acme-challenge.example.com.","type":"CNAME","ttl":300,"rrdatas":["x.example.net."]},
            {"name":"_acme-challenge.other.example.com.","type":"TXT","ttl":300,"rrdatas":["\"other\""]},
        ]})
        .to_string();
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, TOKEN)
                .reply(200, ZONES)
                .reply(200, &existing)
                .reply(200, "{}"),
        );
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&http.requests()[3].body).unwrap();
        assert!(body.get("deletions").is_none(), "{body}");
        assert_eq!(
            body["additions"][0]["rrdatas"],
            json!([format!("\"{VALUE}\"")])
        );
    }
}
