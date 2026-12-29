//! The caller's own account (step 2.5b): their sessions, password, TOTP
//! and recovery codes. Reading and revoking one's own sessions needs only
//! a session; every change of credentials needs sudo mode, and is checked
//! before its body is read.

use axum::Extension;
use axum::extract::{FromRequest, Request, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{ErrorCode, NewPasswordRequest, Sessions, TotpConfirmation};
use rakitra_auth::RecoveryCode;
use rakitra_core::SessionId;
use rakitra_db::DbError;
use secrecy::SecretString;
use serde::Serialize;
use tracing::error;

use super::session::info;
use super::{App, Json, Shown, answer, caller_of, denied, failure, throttled};
use crate::access::{Caller, Peer, ops};
use crate::account::{self, AccountError};
use crate::session::{CLEAR_COOKIE, time};

/// [`rakitra_api::TotpEnrollment`], with its secret borrowed.
#[derive(Serialize)]
struct EnrollmentBody<'a> {
    otpauth_uri: Shown<'a>,
    expires_at_unix_ms: i64,
}

/// [`rakitra_api::RecoveryCodes`], with its secrets borrowed.
#[derive(Serialize)]
struct CodesBody<'a> {
    codes: Vec<Shown<'a>>,
}

/// `GET /v1/account/sessions`.
pub(super) async fn own_sessions(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (found, _) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    let own = &found.session;
    match app.database.sessions(own.user.id, time(app.now())).await {
        Ok(sessions) => answer(
            StatusCode::OK,
            &Sessions {
                current: own.id.to_string(),
                sessions: sessions.iter().map(info).collect(),
            },
        ),
        Err(error) => {
            error!(%error, "listing sessions failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// `DELETE /v1/account/sessions/{id}`. Revoking the request's own session
/// signs it out, and drops its cookie. The id is read from the path only
/// after the caller is known, and any id that does not parse, percent
/// escapes included, is not found.
pub(super) async fn revoke_own_session(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (found, actor) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    let segment = uri.path().rsplit('/').next().unwrap_or_default();
    let Ok(id) = segment.parse::<SessionId>() else {
        return failure(ErrorCode::NotFound);
    };
    let own = &found.session;
    match app
        .database
        .revoke_session(actor, own.user.id, id, time(app.now()))
        .await
    {
        Ok(()) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            if id == own.id && found.by_cookie {
                response
                    .headers_mut()
                    .insert(SET_COOKIE, HeaderValue::from_static(CLEAR_COOKIE));
            }
            response
        }
        Err(DbError::NotFound { .. }) => failure(ErrorCode::NotFound),
        Err(error) => {
            error!(%error, "revoking a session failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// `PUT /v1/account/password`.
pub(super) async fn set_password(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = match caller_of(&app, peer, request.method(), request.headers()).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (permit, own) = match sudo(&caller, app.now()) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    let body = match Json::<NewPasswordRequest>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(refused) => return refused,
    };
    let password = SecretString::from(body.password.expose());
    match account::set_password(&app.database, &app.clock, permit, own, &password).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(error),
    }
}

/// `POST /v1/account/totp`.
pub(super) async fn start_totp(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let now = app.now();
    let (permit, own) = match sudo(&caller, now) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    match account::start_totp(&app.enrollments, permit, own, now) {
        Ok((uri, expires_at_unix_ms)) => answer(
            StatusCode::OK,
            &EnrollmentBody {
                otpauth_uri: Shown::secret(&uri),
                expires_at_unix_ms,
            },
        ),
        Err(error) => refused(error),
    }
}

/// `PUT /v1/account/totp`.
pub(super) async fn confirm_totp(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = match caller_of(&app, peer, request.method(), request.headers()).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (permit, own) = match sudo(&caller, app.now()) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    let body = match Json::<TotpConfirmation>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(refused) => return refused,
    };
    let code = SecretString::from(body.code.expose());
    let confirmed = account::confirm_totp(
        &app.database,
        &app.keyring,
        &app.enrollments,
        &app.clock,
        permit,
        own,
        &code,
    )
    .await;
    match confirmed {
        Ok(codes) => recovery_codes(&codes),
        Err(error) => refused(error),
    }
}

/// `DELETE /v1/account/totp`.
pub(super) async fn remove_totp(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (permit, own) = match sudo(&caller, app.now()) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    match account::remove_totp(&app.database, &app.clock, permit, own).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(error),
    }
}

/// `POST /v1/account/recovery-codes`.
pub(super) async fn new_recovery_codes(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (permit, own) = match sudo(&caller, app.now()) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    match account::new_recovery_codes(&app.database, &app.clock, permit, own).await {
        Ok(codes) => recovery_codes(&codes),
        Err(error) => refused(error),
    }
}

/// The permit to change the caller's own credentials at `now_unix_ms`, and
/// the session they change them from; root without a session has none.
pub(super) fn sudo(
    caller: &Caller,
    now_unix_ms: i64,
) -> Result<
    (
        crate::access::Authorized<'_, ops::ChangeOwnCredentials>,
        &rakitra_db::Session,
    ),
    Response,
> {
    let permit = caller
        .authorize::<ops::ChangeOwnCredentials>(now_unix_ms)
        .map_err(denied)?;
    let (found, _) = caller.session().map_err(denied)?;
    Ok((permit, &found.session))
}

/// New recovery codes, to show once.
fn recovery_codes(codes: &[RecoveryCode]) -> Response {
    answer(
        StatusCode::OK,
        &CodesBody {
            codes: codes
                .iter()
                .map(|code| Shown(code.expose_secret()))
                .collect(),
        },
    )
}

/// The answer to a change that did not go through.
pub(super) fn refused(error: AccountError) -> Response {
    match error {
        AccountError::PasswordTooShort => failure(ErrorCode::PasswordTooShort),
        AccountError::PasswordTooLong => failure(ErrorCode::PasswordTooLong),
        AccountError::PasswordCharacter => failure(ErrorCode::PasswordCharacter),
        AccountError::Busy => throttled(1),
        AccountError::NothingStarted
        | AccountError::NoTotp
        | AccountError::NoRelyingParty
        | AccountError::PasskeyTaken => failure(ErrorCode::Conflict),
        AccountError::NoPasskey => failure(ErrorCode::NotFound),
        AccountError::SecondFactorKept => failure(ErrorCode::SecondFactorKept),
        AccountError::CodeRejected => failure(ErrorCode::CodeRejected),
        AccountError::SudoEnded => failure(ErrorCode::ReauthRequired),
        AccountError::Internal(cause) => {
            error!(error = format!("{cause:#}"), "changing credentials failed");
            failure(ErrorCode::Internal)
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{ACCOUNT_SESSIONS_PATH, PASSWORD_PATH, RECOVERY_CODES_PATH, TOTP_PATH};
    use rakitra_auth::TotpSecret;
    use serde_json::json;

    use super::super::session::tests::{
        Fixture, MINUTE_MS, NOW, bearer, cookie, csrf_of, error_json, fixture, parts,
    };
    use super::super::tests::assert_error;
    use super::*;
    use crate::login::tests::PASSWORD;
    use crate::server::tests::Answer;

    fn session_id(signed: &Answer) -> String {
        signed.json()["session"]["id"].as_str().unwrap().to_owned()
    }

    fn revoke_path(id: &str) -> String {
        format!("{ACCOUNT_SESSIONS_PATH}/{id}")
    }

    async fn put_password(f: &Fixture, auth: &[(&str, String)], password: &str) -> Answer {
        f.send(
            "PUT",
            PASSWORD_PATH,
            auth,
            Some(&json!({"password": password})),
        )
        .await
    }

    #[tokio::test]
    async fn a_user_lists_their_own_sessions_and_revokes_one() {
        let f = fixture().await;
        let first = f.signed_in("bearer").await;
        let second = f.signed_in("bearer").await;

        let listed = f
            .send("GET", ACCOUNT_SESSIONS_PATH, &[bearer(&first)], None)
            .await;
        let revoked = f
            .send(
                "DELETE",
                &revoke_path(&session_id(&second)),
                &[bearer(&first)],
                None,
            )
            .await;
        let again = f
            .send(
                "DELETE",
                &revoke_path(&session_id(&second)),
                &[bearer(&first)],
                None,
            )
            .await;

        assert_eq!(listed.status, 200, "{listed:?}");
        let body = listed.json();
        assert_eq!(body["current"], session_id(&first).as_str());
        let ids: Vec<&str> = body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| session["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&session_id(&second).as_str()));
        assert_eq!(revoked.status, 204, "{revoked:?}");
        assert_eq!(revoked.header("set-cookie"), None);
        assert_error(
            &f.current(&[bearer(&second)]).await,
            ErrorCode::Unauthorized,
        );
        assert_error(&again, ErrorCode::NotFound);
        assert_eq!(f.current(&[bearer(&first)]).await.status, 200);
        // A bearer session revoking itself has no cookie to drop.
        let itself = f
            .send(
                "DELETE",
                &revoke_path(&session_id(&first)),
                &[bearer(&first)],
                None,
            )
            .await;
        assert_eq!(itself.status, 204, "{itself:?}");
        assert_eq!(itself.header("set-cookie"), None);
        assert_error(&f.current(&[bearer(&first)]).await, ErrorCode::Unauthorized);
    }

    #[tokio::test]
    async fn only_ones_own_existing_session_is_revoked() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let malformed = f
            .send("DELETE", &revoke_path("not-an-id"), &auth, None)
            .await;
        let unknown = f
            .send(
                "DELETE",
                &revoke_path(&SessionId::generate().to_string()),
                &auth,
                None,
            )
            .await;
        let nobody = f
            .send("DELETE", &revoke_path(&session_id(&signed)), &[], None)
            .await;
        let listed = f.send("GET", ACCOUNT_SESSIONS_PATH, &[], None).await;
        // Escapes, even of a real id, and bytes that are not UTF-8.
        let id = session_id(&signed);
        let escaped_id = format!("%{:02X}{}", id.as_bytes()[0], &id[1..]);
        let escaped = f
            .send("DELETE", &revoke_path(&escaped_id), &auth, None)
            .await;
        let not_utf8 = f.send("DELETE", &revoke_path("%FF"), &auth, None).await;
        let not_utf8_nobody = f.send("DELETE", &revoke_path("%FF"), &[], None).await;

        assert_error(&malformed, ErrorCode::NotFound);
        assert_error(&unknown, ErrorCode::NotFound);
        assert_error(&nobody, ErrorCode::Unauthorized);
        assert_error(&listed, ErrorCode::Unauthorized);
        assert_error(&escaped, ErrorCode::NotFound);
        assert_error(&not_utf8, ErrorCode::NotFound);
        assert_error(&not_utf8_nobody, ErrorCode::Unauthorized);
        assert_eq!(f.current(&auth).await.status, 200);
    }

    #[tokio::test]
    async fn a_session_that_idled_out_is_not_found() {
        let f = fixture().await;
        let idle = f.signed_in("bearer").await;
        f.at(NOW + 20 * MINUTE_MS);
        let active = f.signed_in("bearer").await;
        f.at(NOW + 31 * MINUTE_MS);

        let revoked = f
            .send(
                "DELETE",
                &revoke_path(&session_id(&idle)),
                &[bearer(&active)],
                None,
            )
            .await;

        assert_error(&revoked, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn revoking_the_cookie_session_itself_drops_the_cookie() {
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;
        let auth = [cookie(&signed), csrf_of(&signed)];

        let forged = f
            .send(
                "DELETE",
                &revoke_path(&session_id(&signed)),
                &[cookie(&signed)],
                None,
            )
            .await;
        let revoked = f
            .send("DELETE", &revoke_path(&session_id(&signed)), &auth, None)
            .await;

        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_eq!(revoked.status, 204, "{revoked:?}");
        assert_eq!(revoked.header("set-cookie"), Some(CLEAR_COOKIE));
        assert_error(
            &f.current(&[cookie(&signed)]).await,
            ErrorCode::Unauthorized,
        );
    }

    #[tokio::test]
    async fn a_new_password_needs_sudo_mode_and_follows_the_rules() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let other = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let short = put_password(&f, &auth, "short").await;
        let long = put_password(&f, &auth, &"x".repeat(2_000)).await;
        let odd = put_password(&f, &auth, "a control \u{7} character").await;
        let set = put_password(&f, &auth, "a brand new password").await;

        assert_error(&short, ErrorCode::PasswordTooShort);
        assert_error(&long, ErrorCode::PasswordTooLong);
        assert_error(&odd, ErrorCode::PasswordCharacter);
        assert_eq!(set.status, 204, "{set:?}");
        assert_eq!(set.body, "");
        assert_eq!(f.current(&auth).await.status, 200);
        assert_error(&f.current(&[bearer(&other)]).await, ErrorCode::Unauthorized);
        let old = f
            .sign_in(&json!({"username": "ops", "password": PASSWORD, "transport": "bearer"}))
            .await;
        assert_error(&old, ErrorCode::SignInFailed);
        let new = f
            .sign_in(&json!({"username": "ops", "password": "a brand new password", "transport": "bearer"}))
            .await;
        assert_eq!(new.status, 200, "{new:?}");
        // Outside sudo mode, and before its body is read.
        f.at(NOW + 11 * MINUTE_MS);
        let late = put_password(&f, &[bearer(&new)], "another new password").await;
        assert_error(&late, ErrorCode::ReauthRequired);
        let broken = format!(
            "PUT {PASSWORD_PATH} HTTP/1.1\r\nHost: rakitra\r\nAuthorization: Bearer rks1_x\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n"
        );
        assert_error(&f.raw(broken.as_bytes()).await, ErrorCode::Unauthorized);
    }

    #[tokio::test]
    async fn totp_is_enrolled_with_a_code_and_then_asked_for() {
        let f = fixture().await;
        f.at(59_000);
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let confirm = |code: &str| json!({"code": code});

        let early = f
            .send("PUT", TOTP_PATH, &auth, Some(&confirm("287082")))
            .await;
        let started = f.send("POST", TOTP_PATH, &auth, None).await;
        // The test swaps in RFC 6238's secret, whose code it knows.
        let id: SessionId = session_id(&signed).parse().unwrap();
        let sessions = f.app.database.sessions(f.user.id, time(59_000)).await;
        let own = sessions.unwrap().into_iter().find(|s| s.id == id).unwrap();
        let rfc = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
        f.app.enrollments.hold(&own, rfc, 59_000).unwrap();
        let wrong = f
            .send("PUT", TOTP_PATH, &auth, Some(&confirm("000000")))
            .await;
        let confirmed = f
            .send("PUT", TOTP_PATH, &auth, Some(&confirm("287082")))
            .await;

        assert_error(&early, ErrorCode::Conflict);
        assert_eq!(started.status, 200, "{started:?}");
        let uri = started.json()["otpauth_uri"].as_str().unwrap().to_owned();
        assert!(
            uri.starts_with("otpauth://totp/Rakitra:ops?secret="),
            "{uri}"
        );
        // Ten minutes on, which is also when sudo mode ends.
        assert_eq!(started.json()["expires_at_unix_ms"], 659_000);
        assert_error(&wrong, ErrorCode::CodeRejected);
        assert_eq!(confirmed.status, 200, "{confirmed:?}");
        let codes: Vec<String> = confirmed.json()["codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|code| code.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(codes.len(), 10);
        let without = f
            .sign_in(&json!({"username": "ops", "password": PASSWORD, "transport": "bearer"}))
            .await;
        assert_error(&without, ErrorCode::SecondFactorRequired);
        let with = f
            .sign_in(&json!({
                "username": "ops",
                "password": PASSWORD,
                "second_factor": {"recovery_code": codes[0]},
                "transport": "bearer"
            }))
            .await;
        assert_eq!(with.status, 200, "{with:?}");
    }

    #[tokio::test]
    async fn new_recovery_codes_and_removing_totp_need_sudo_mode() {
        let f = fixture().await;
        let plain = f.signed_in("bearer").await;
        let without = f
            .send("POST", RECOVERY_CODES_PATH, &[bearer(&plain)], None)
            .await;
        let none = f.send("DELETE", TOTP_PATH, &[bearer(&plain)], None).await;
        super::super::session::tests::enroll(&f).await;
        f.at(59_000);
        let signed = f
            .sign_in(&json!({
                "username": "ops",
                "password": PASSWORD,
                "second_factor": {"totp": "287082"},
                "transport": "bearer"
            }))
            .await;
        let auth = [bearer(&signed)];

        let codes = f.send("POST", RECOVERY_CODES_PATH, &auth, None).await;
        f.at(59_000 + 11 * MINUTE_MS);
        let late_codes = f.send("POST", RECOVERY_CODES_PATH, &auth, None).await;
        let late_start = f.send("POST", TOTP_PATH, &auth, None).await;
        let late_remove = f.send("DELETE", TOTP_PATH, &auth, None).await;
        let late_confirm = f
            .send("PUT", TOTP_PATH, &auth, Some(&json!({"code": "287082"})))
            .await;

        assert_eq!(codes.status, 200, "{codes:?}");
        let listed = codes.json()["codes"].as_array().unwrap().clone();
        assert_eq!(listed.len(), 10);
        assert!(listed.iter().all(|code| code.as_str().unwrap().len() == 19));
        assert_error(&without, ErrorCode::Conflict);
        assert_error(&none, ErrorCode::Conflict);
        for late in [late_codes, late_start, late_remove, late_confirm] {
            assert_error(&late, ErrorCode::ReauthRequired);
        }
    }

    #[tokio::test]
    async fn removing_totp_turns_the_second_factor_off() {
        let f = fixture().await;
        super::super::session::tests::enroll(&f).await;
        f.at(59_000);
        let signed = f
            .sign_in(&json!({
                "username": "ops",
                "password": PASSWORD,
                "second_factor": {"totp": "287082"},
                "transport": "cookie"
            }))
            .await;
        let auth = [cookie(&signed), csrf_of(&signed)];

        let forged = f.send("DELETE", TOTP_PATH, &[cookie(&signed)], None).await;
        let removed = f.send("DELETE", TOTP_PATH, &auth, None).await;
        let plain = f
            .sign_in(&json!({"username": "ops", "password": PASSWORD, "transport": "bearer"}))
            .await;

        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_eq!(removed.status, 204, "{removed:?}");
        assert_eq!(plain.status, 200, "{plain:?}");
    }

    #[tokio::test]
    async fn refused_changes_answer_with_their_codes() {
        let log = rakitra_testkit::log::capture();

        let cases = [
            (
                AccountError::PasswordTooShort,
                422,
                None,
                ErrorCode::PasswordTooShort,
            ),
            (
                AccountError::PasswordTooLong,
                422,
                None,
                ErrorCode::PasswordTooLong,
            ),
            (
                AccountError::PasswordCharacter,
                422,
                None,
                ErrorCode::PasswordCharacter,
            ),
            (
                AccountError::Busy,
                429,
                Some("1"),
                ErrorCode::TooManyRequests,
            ),
            (AccountError::NothingStarted, 409, None, ErrorCode::Conflict),
            (AccountError::NoTotp, 409, None, ErrorCode::Conflict),
            (AccountError::NoRelyingParty, 409, None, ErrorCode::Conflict),
            (AccountError::PasskeyTaken, 409, None, ErrorCode::Conflict),
            (AccountError::NoPasskey, 404, None, ErrorCode::NotFound),
            (
                AccountError::SecondFactorKept,
                409,
                None,
                ErrorCode::SecondFactorKept,
            ),
            (
                AccountError::CodeRejected,
                422,
                None,
                ErrorCode::CodeRejected,
            ),
            (
                AccountError::SudoEnded,
                403,
                None,
                ErrorCode::ReauthRequired,
            ),
            (
                AccountError::Internal(anyhow::anyhow!("disk on fire")),
                500,
                None,
                ErrorCode::Internal,
            ),
        ];

        for (error, status, retry, code) in cases {
            let (got, got_retry, body) = parts(refused(error)).await;
            assert_eq!(
                (got, got_retry.as_deref(), body),
                (status, retry, error_json(code))
            );
        }
        assert!(
            log.text()
                .contains(r#"changing credentials failed error="disk on fire""#),
            "{}",
            log.text()
        );
    }

    #[tokio::test]
    async fn root_without_a_session_has_no_account_of_its_own() {
        use super::super::session::{current, reauth, sign_out};

        let f = fixture().await;
        let root = || Extension(Peer::new(0));
        let state = || State(f.app.clone());
        let none = HeaderMap::new;
        let request = |method: Method| {
            Request::builder()
                .method(method)
                .uri("/")
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let revoke = Uri::from_static("/v1/account/sessions/x");

        let answers = [
            own_sessions(state(), root(), Method::GET, none()).await,
            revoke_own_session(state(), root(), revoke, Method::DELETE, none()).await,
            set_password(state(), root(), request(Method::PUT)).await,
            start_totp(state(), root(), Method::POST, none()).await,
            confirm_totp(state(), root(), request(Method::PUT)).await,
            remove_totp(state(), root(), Method::DELETE, none()).await,
            new_recovery_codes(state(), root(), Method::POST, none()).await,
            current(state(), root(), Method::GET, none()).await,
            sign_out(state(), root(), Method::DELETE, none()).await,
            reauth(state(), root(), request(Method::POST)).await,
        ];

        for answer in answers {
            let (status, _, body) = parts(answer).await;
            assert_eq!((status, body), (401, error_json(ErrorCode::Unauthorized)));
        }
    }

    #[tokio::test]
    async fn a_credential_body_of_the_wrong_shape_is_refused_in_sudo_mode() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let extra = json!({"password": "a brand new password", "old": "x"});

        let password = f.send("PUT", PASSWORD_PATH, &auth, Some(&extra)).await;
        let totp = f
            .send("PUT", TOTP_PATH, &auth, Some(&json!({"code": 287_082})))
            .await;

        assert_error(&password, ErrorCode::BadRequest);
        assert_error(&totp, ErrorCode::BadRequest);
    }

    #[tokio::test]
    async fn starting_totp_while_too_many_wait_is_throttled() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        for _ in 0..crate::account::MAX_PENDING {
            let user = rakitra_core::UserId::generate();
            let other = crate::account::tests::session_of(user, Some(i64::MAX));
            let secret = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
            f.app.enrollments.hold(&other, secret, NOW).unwrap();
        }

        let busy = f.send("POST", TOTP_PATH, &[bearer(&signed)], None).await;

        assert_error(&busy, ErrorCode::TooManyRequests);
        assert_eq!(busy.header("retry-after"), Some("1"));
    }
}
