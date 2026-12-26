use super::*;
use crate::{FakeHttp, HttpError};

const CONFIG: &str =
    r#"{"server":"auth.acme-dns.io","subdomain":"0e3b-aa","zones":["example.com","example.org."]}"#;
const CREDS: &str = "user-1:key-secret";
const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";

fn provider(http: &Arc<FakeHttp>) -> AcmeDns {
    AcmeDns::new(CONFIG, CREDS, http.clone()).unwrap()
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
async fn the_configured_zones_are_the_zones() {
    let http = Arc::new(FakeHttp::new());
    let zones = provider(&http).zones().await.unwrap();

    let names: Vec<_> = zones.iter().map(ZoneName::as_str).collect();
    assert_eq!(names, ["example.com", "example.org"]);
    let requests = http.requests();
    assert!(requests.is_empty(), "{requests:?}");
}

#[test]
fn acme_dns_takes_delegated_challenges() {
    let http = Arc::new(FakeHttp::new());
    assert!(provider(&http).delegated());
}

#[tokio::test]
async fn present_posts_the_value_with_the_registration_headers() {
    let http = Arc::new(FakeHttp::new().reply(200, &format!(r#"{{"txt":"{VALUE}"}}"#)));
    let handle = provider(&http)
        .present(&zone(), &name(), &value())
        .await
        .unwrap();

    assert_eq!(handle.as_str(), VALUE);
    let requests = http.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, Method::Post);
    assert_eq!(request.host, "auth.acme-dns.io");
    assert_eq!(request.target, "/update");
    assert!(
        request
            .headers
            .contains(&("X-Api-User".to_owned(), "user-1".to_owned()))
    );
    assert!(
        request
            .headers
            .contains(&("X-Api-Key".to_owned(), "key-secret".to_owned()))
    );
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["subdomain"], "0e3b-aa");
    assert_eq!(body["txt"], VALUE);
}

#[tokio::test]
async fn statuses_map_to_what_went_wrong() {
    for (status, expected) in [
        (401, DnsError::Auth),
        (403, DnsError::Auth),
        (400, DnsError::Rejected),
        (429, DnsError::RateLimited),
        (500, DnsError::Unavailable),
        (201, DnsError::Unavailable),
    ] {
        let http = Arc::new(FakeHttp::new().reply(status, "{}"));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), expected, "status {status}");
    }
}

#[tokio::test]
async fn a_call_that_fails_is_unavailable() {
    for error in [HttpError::Connect, HttpError::Timeout, HttpError::TooLarge] {
        let http = Arc::new(FakeHttp::new().fail(error));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::Unavailable);
    }
}

#[tokio::test]
async fn cleanup_makes_no_call_because_acme_dns_cannot_delete() {
    let http = Arc::new(FakeHttp::new());
    let handle = RecordHandle::new(VALUE).unwrap();

    provider(&http).cleanup(&zone(), &handle).await.unwrap();

    assert!(http.requests().is_empty(), "{:?}", http.requests());
}

#[test]
fn a_bad_setup_is_refused_without_echoing_the_credentials() {
    let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
    let bad_configs = [
        "not json",
        r#"{"server":"a.b","subdomain":"x","zones":["a.com"],"extra":1}"#,
        r#"{"server":"bad host","subdomain":"x","zones":["a.com"]}"#,
        r#"{"server":"a.b","subdomain":"","zones":["a.com"]}"#,
        r#"{"server":"a.b","subdomain":"x/y","zones":["a.com"]}"#,
        r#"{"server":"a.b","subdomain":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","zones":["a.com"]}"#,
        r#"{"server":"a.b","subdomain":"x","zones":[]}"#,
        r#"{"server":"a.b","subdomain":"x","zones":["bad zone"]}"#,
    ];
    for config in bad_configs {
        assert!(
            matches!(
                AcmeDns::new(config, CREDS, http.clone()),
                Err(BuildError::Invalid(_))
            ),
            "{config}"
        );
    }
    for creds in [
        "",
        "nocolon",
        ":sekret",
        "user:",
        "us er:sekret",
        "user:sek\nret",
    ] {
        let error = AcmeDns::new(CONFIG, creds, http.clone()).unwrap_err();
        assert!(matches!(error, BuildError::Invalid(_)), "{creds:?}");
        // The message may hint at the `user:key` shape, never echo the secret.
        assert!(!error.to_string().contains("sekret"), "{creds:?}");
    }
}

#[test]
fn zones_are_capped_at_64() {
    let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
    let zones: Vec<String> = (0..65).map(|i| format!("z{i}.example")).collect();
    let config = serde_json::json!({"server":"a.b","subdomain":"x","zones":zones}).to_string();

    assert!(AcmeDns::new(&config, CREDS, http).is_err());
}

#[test]
fn debug_hides_the_credentials() {
    let http = Arc::new(FakeHttp::new());
    let text = format!("{:?}", provider(&http));

    assert!(!text.contains("key-secret"));
    assert!(!text.contains("user-1"));
    assert!(text.contains("auth.acme-dns.io"));
}
