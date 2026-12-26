//! DNS providers (step 9.4, ADR 0042): `GET` and `POST /v1/dns-providers`
//! and `DELETE /v1/dns-providers/{name}`. Adding one needs sudo mode, since
//! it hands rakitrad a key to the owner's DNS. The credentials are read
//! from the body, checked against the provider and sealed; no answer and no
//! log line repeats them.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{DnsProviderInfo, DnsProviders, ErrorCode, NewDnsProviderRequest};
use rakitra_db::DnsProviderRecord;
use tracing::error;
use zeroize::Zeroizing;

use super::{App, answer, failure};
use crate::access::{Peer, ops};
use crate::dns_providers::{self, DnsProviderError, NewProvider};

/// `GET /v1/dns-providers`.
pub(super) async fn list(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Read);
    match dns_providers::providers(&app.database, permit).await {
        Ok(found) => answer(
            StatusCode::OK,
            &DnsProviders {
                providers: found.iter().map(info).collect(),
            },
        ),
        Err(error) => refused(&error),
    }
}

/// `POST /v1/dns-providers`.
pub(super) async fn add(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ManageServers);
    let new = body!(request, NewDnsProviderRequest);
    let credentials = Zeroizing::new(new.credentials.expose());
    let made = dns_providers::add_provider(
        &app.database,
        &app.keyring,
        permit,
        &dns_providers::real_builder(),
        NewProvider {
            name: &new.name,
            kind: &new.kind,
            config: &new.config,
            credentials: &credentials,
        },
    )
    .await;
    match made {
        Ok(record) => answer(StatusCode::CREATED, &info(&record)),
        Err(error) => refused(&error),
    }
}

/// `DELETE /v1/dns-providers/{name}`.
pub(super) async fn remove(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageServers);
    let name: String = id!(&uri);
    match dns_providers::remove_provider(&app.database, permit, &name).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(&error),
    }
}

/// A stored provider, as the API shows it: never with its credentials.
fn info(record: &DnsProviderRecord) -> DnsProviderInfo {
    DnsProviderInfo {
        id: record.id.to_string(),
        name: record.name.clone(),
        kind: record.kind.clone(),
        config: record.config.clone(),
        created_at_unix_ms: record.created_at_unix_ms,
    }
}

/// The answer to an operation that did not go through.
fn refused(cause: &DnsProviderError) -> Response {
    failure(match cause {
        DnsProviderError::NameInvalid => ErrorCode::NameInvalid,
        DnsProviderError::Invalid => ErrorCode::DnsProviderInvalid,
        DnsProviderError::NameTaken => ErrorCode::NameTaken,
        DnsProviderError::Full => ErrorCode::DnsProviderLimitReached,
        DnsProviderError::NotFound => ErrorCode::NotFound,
        DnsProviderError::SudoEnded => ErrorCode::ReauthRequired,
        DnsProviderError::Unavailable => ErrorCode::Unavailable,
        DnsProviderError::Internal(cause) => {
            error!(
                error = format!("{cause:#}"),
                "a DNS provider operation failed"
            );
            ErrorCode::Internal
        }
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{DNS_PROVIDER_PATH, DNS_PROVIDERS_PATH};
    use serde_json::{Value, json};

    use super::super::session::tests::{Fixture, bearer, error_json, fixture};
    use crate::server::tests::Answer;

    const CONFIG: &str =
        r#"{"server":"auth.example.org","subdomain":"abc-123","zones":["example.com"]}"#;

    fn body(name: &str, kind: &str, config: &str) -> Value {
        json!({"name": name, "kind": kind, "config": config, "credentials": "user:key-secret-9"})
    }

    async fn add(f: &Fixture, auth: &[(&str, String)], body: &Value) -> Answer {
        f.send("POST", DNS_PROVIDERS_PATH, auth, Some(body)).await
    }

    fn path(name: &str) -> String {
        DNS_PROVIDER_PATH.replace("{id}", name)
    }

    #[tokio::test]
    async fn a_provider_is_added_listed_without_its_secret_and_removed() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let added = add(&f, &auth, &body("acme", "acme-dns", CONFIG)).await;
        let listed = f.send("GET", DNS_PROVIDERS_PATH, &auth, None).await;
        let gone = f.send("DELETE", &path("acme"), &auth, None).await;
        let empty = f.send("GET", DNS_PROVIDERS_PATH, &auth, None).await;

        assert_eq!(added.status, 201, "{added:?}");
        assert_eq!(added.json()["name"], "acme");
        assert_eq!(added.json()["kind"], "acme-dns");
        assert_eq!(listed.status, 200);
        assert_eq!(listed.json()["providers"][0]["config"], CONFIG);
        for shown in [format!("{added:?}"), format!("{listed:?}")] {
            assert!(!shown.contains("key-secret-9"), "{shown}");
        }
        assert_eq!(gone.status, 204);
        assert_eq!(empty.json()["providers"], json!([]));
    }

    #[tokio::test]
    async fn a_setup_that_does_not_fit_is_refused_without_storing_it() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        for bad in [
            body("acme", "nonesuch", CONFIG),
            body("acme", "acme-dns", "{}"),
            body("acme", "acme-dns", "not json"),
            json!({"name": "acme", "kind": "acme-dns", "config": CONFIG, "credentials": "no-colon"}),
        ] {
            let answer = add(&f, &auth, &bad).await;
            assert_eq!(answer.status, 422, "{answer:?}");
            assert_eq!(
                answer.json(),
                error_json(rakitra_api::ErrorCode::DnsProviderInvalid)
            );
        }
        let listed = f.send("GET", DNS_PROVIDERS_PATH, &auth, None).await;
        assert_eq!(listed.json()["providers"], json!([]));
    }

    #[tokio::test]
    async fn names_must_be_valid_and_unique() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        assert_eq!(
            add(&f, &auth, &body("acme", "acme-dns", CONFIG))
                .await
                .status,
            201
        );

        let again = add(&f, &auth, &body("acme", "acme-dns", CONFIG)).await;
        let bad = add(&f, &auth, &body("Acme_1", "acme-dns", CONFIG)).await;

        assert_eq!(again.json(), error_json(rakitra_api::ErrorCode::NameTaken));
        assert_eq!(bad.json(), error_json(rakitra_api::ErrorCode::NameInvalid));
    }

    #[tokio::test]
    async fn removing_what_is_not_there_is_not_found() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let gone = f.send("DELETE", &path("nothing"), &auth, None).await;

        assert_eq!(gone.status, 404);
    }

    #[tokio::test]
    async fn a_body_with_an_unknown_field_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let mut extra = body("acme", "acme-dns", CONFIG);
        extra["x"] = json!(1);

        let answer = add(&f, &auth, &extra).await;

        // Not the documented body at all, as for every other endpoint.
        assert_eq!(answer.status, 400, "{answer:?}");
    }

    #[tokio::test]
    async fn a_provider_changes_the_audit_log_without_the_secret() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        add(&f, &auth, &body("acme", "acme-dns", CONFIG)).await;

        let audit = f.send("GET", "/v1/audit", &auth, None).await;

        let shown = format!("{audit:?}");
        assert!(shown.contains("dns_provider.add"), "{shown}");
        assert!(!shown.contains("key-secret-9"));
    }
}
