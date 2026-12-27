//! The agreement to the CA's terms (ADR 0044). An owner, or root on the
//! server's own socket, gives it; certificates are ordered from then on.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rakitra_api::{AcmeRequest, ErrorCode};
use rakitra_db::{AcmeCa, AcmeConsent, DbError};
use tracing::error;

use super::{App, answer, failure};
use crate::access::{Peer, ops};

/// `GET /v1/host/acme`.
pub(super) async fn status(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let _permit = permit!(caller, app, ops::ConfigureAcme);
    answer(StatusCode::OK, &app.acme.status())
}

/// `PUT /v1/host/acme`. Agreeing is explicit: `terms_agreed` must be true,
/// and the address is checked like `--acme-email`.
pub(super) async fn agree(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ConfigureAcme);
    let new = body!(request, AcmeRequest);
    if !new.terms_agreed {
        return failure(ErrorCode::BadRequest);
    }
    let Ok(email) = new.email.as_deref().map(crate::acme_email).transpose() else {
        return failure(ErrorCode::BadRequest);
    };
    if app.acme.by_flag() {
        return failure(ErrorCode::Conflict);
    }
    let consent = AcmeConsent {
        ca: if new.staging {
            AcmeCa::Staging
        } else {
            AcmeCa::Production
        },
        email,
    };
    match app
        .database
        .set_acme_consent(permit.actor(), &consent)
        .await
    {
        Ok(()) => {}
        Err(DbError::SudoEnded) => return failure(ErrorCode::ReauthRequired),
        Err(cause) => {
            error!(error = %cause, "storing the agreement to the CA's terms failed");
            return failure(ErrorCode::Internal);
        }
    }
    app.acme.agree(&consent);
    // Domains that waited are ordered in the scheduler's first round.
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::body::Body;
    use axum::http::Method;
    use axum::http::header::CONTENT_TYPE;
    use rakitra_api::HOST_ACME_PATH;
    use serde_json::{Value, json};

    use super::super::session::tests::{Fixture, fixture, parts};
    use super::*;
    use crate::AcmeSettings;
    use crate::acme_control::AcmeControl;

    /// `PUT /v1/host/acme` with `body`, from root on the socket.
    async fn put(app: &App, body: &Value) -> u16 {
        let request = Request::builder()
            .method(Method::PUT)
            .uri(HOST_ACME_PATH)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = agree(State(app.clone()), Extension(Peer::new(0)), request).await;
        response.status().as_u16()
    }

    async fn get(app: &App) -> Value {
        let request = Request::builder()
            .uri(HOST_ACME_PATH)
            .body(Body::empty())
            .unwrap();
        let response = status(State(app.clone()), Extension(Peer::new(0)), request).await;
        parts(response).await.2
    }

    fn waiting(f: &Fixture) -> App {
        f.app.clone().with_acme(AcmeControl::new(None, None, true))
    }

    #[tokio::test]
    async fn an_agreement_is_stored_and_takes_effect_at_once() {
        let f = fixture().await;
        let app = waiting(&f);
        assert_eq!(get(&app).await, json!({"ca": null, "set_by_flag": false}));

        let body = json!({"terms_agreed": true, "staging": true, "email": "ops@example.com"});
        assert_eq!(put(&app, &body).await, 204);

        assert_eq!(
            get(&app).await,
            json!({"ca": "staging", "set_by_flag": false})
        );
        let stored = app.database.acme_consent().await.unwrap().unwrap();
        assert_eq!(stored.ca, AcmeCa::Staging);
        assert_eq!(stored.email.as_deref(), Some("ops@example.com"));

        let body = json!({"terms_agreed": true, "staging": false, "email": null});
        assert_eq!(put(&app, &body).await, 204);
        let stored = app.database.acme_consent().await.unwrap().unwrap();
        assert_eq!(stored.ca, AcmeCa::Production);
    }

    #[tokio::test]
    async fn nothing_is_stored_without_agreement_or_with_a_bad_address() {
        let f = fixture().await;
        let app = waiting(&f);

        for body in [
            json!({"terms_agreed": false, "email": null}),
            json!({"email": null}),
            json!({"terms_agreed": true, "email": "ops"}),
            json!({"terms_agreed": true, "email": "a b@example.com"}),
            json!({"terms_agreed": true, "email": null, "directory": "https://x.test"}),
        ] {
            assert_eq!(put(&app, &body).await, 400, "{body}");
        }

        assert_eq!(app.database.acme_consent().await.unwrap(), None);
        assert!(!app.acme.ordering());
    }

    #[tokio::test]
    async fn rakitrads_flags_cannot_be_overridden() {
        let f = fixture().await;
        let flag = AcmeSettings {
            directory: "https://ca.test/dir".to_owned(),
            email: None,
            ca_file: None,
        };
        let app = f
            .app
            .clone()
            .with_acme(AcmeControl::new(Some(flag), None, true));

        let body = json!({"terms_agreed": true, "email": null});
        assert_eq!(put(&app, &body).await, 409);

        assert_eq!(app.database.acme_consent().await.unwrap(), None);
        assert_eq!(
            get(&app).await,
            json!({"ca": "custom", "set_by_flag": true})
        );
    }
}
