//! Users (step 2.5c): list, create and delete them, and root's emergency
//! path (ADR 0009) to reset a user's password or second factor and revoke
//! their sessions. Each handler knows its caller and checks its permit
//! before it reads a path id or a body, so a caller who may not ask learns
//! nothing from the answer.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{ErrorCode, NewPasswordRequest, NewUserRequest, Role, Users};
use rakitra_core::UserId;
use secrecy::SecretString;
use tracing::error;

use super::account::refused as not_written;
use super::session::user_info;
use super::{App, answer, body, caller_of, denied, failure, path_segment};
use crate::access::{Caller, Peer, Principal, ops};
use crate::session::CLEAR_COOKIE;
use crate::users::{self, UserError};

/// `GET /v1/users`.
pub(super) async fn list(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let permit = match caller.authorize::<ops::ListUsers>(app.now()) {
        Ok(permit) => permit,
        Err(why) => return denied(why),
    };
    match users::list(&app.database, permit).await {
        Ok(found) => answer(
            StatusCode::OK,
            &Users {
                users: found.iter().map(user_info).collect(),
            },
        ),
        Err(error) => refused(error),
    }
}

/// `POST /v1/users`: by root without a session, the first owner only.
pub(super) async fn create(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = match caller_of(&app, peer, request.method(), request.headers()).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let now = app.now();
    let made = if matches!(caller.principal, Principal::Root) {
        let permit = match caller.authorize::<ops::CreateFirstOwner>(now) {
            Ok(permit) => permit,
            Err(why) => return denied(why),
        };
        let new = match body::<NewUserRequest>(request).await {
            Ok(new) => new,
            Err(refused) => return refused,
        };
        if new.role.is_some_and(|role| role != Role::Owner) {
            return failure(ErrorCode::BadRequest);
        }
        let password = SecretString::from(new.password.expose());
        users::create_first_owner(&app.database, permit, &new.username, &password).await
    } else {
        let permit = match caller.authorize::<ops::ManageUsers>(now) {
            Ok(permit) => permit,
            Err(why) => return denied(why),
        };
        let new = match body::<NewUserRequest>(request).await {
            Ok(new) => new,
            Err(refused) => return refused,
        };
        let role = match new.role {
            None | Some(Role::Member) => rakitra_db::Role::Member,
            Some(Role::Owner) => rakitra_db::Role::Owner,
            // A role this build cannot name.
            Some(_) => return failure(ErrorCode::BadRequest),
        };
        let password = SecretString::from(new.password.expose());
        users::create(&app.database, permit, &new.username, role, &password).await
    };
    match made {
        Ok(user) => answer(StatusCode::CREATED, &user_info(&user)),
        Err(error) => refused(error),
    }
}

/// `DELETE /v1/users/{id}`.
pub(super) async fn delete(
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
    let permit = match caller.authorize::<ops::ManageUsers>(app.now()) {
        Ok(permit) => permit,
        Err(why) => return denied(why),
    };
    let Some(id) = user_id(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    match users::delete(&app.database, permit, id).await {
        Ok(()) => done(&app, &caller, id),
        Err(error) => refused(error),
    }
}

/// `PUT /v1/users/{id}/password`.
pub(super) async fn reset_password(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = match caller_of(&app, peer, request.method(), request.headers()).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let permit = match caller.authorize::<ops::ResetPassword>(app.now()) {
        Ok(permit) => permit,
        Err(why) => return denied(why),
    };
    let Some(id) = user_id(request.uri()) else {
        return failure(ErrorCode::NotFound);
    };
    let new = match body::<NewPasswordRequest>(request).await {
        Ok(new) => new,
        Err(refused) => return refused,
    };
    let password = SecretString::from(new.password.expose());
    match users::reset_password(&app.database, permit, id, &password).await {
        Ok(()) => done(&app, &caller, id),
        Err(error) => refused(error),
    }
}

/// `DELETE /v1/users/{id}/second-factor`.
pub(super) async fn reset_second_factor(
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
    let permit = match caller.authorize::<ops::ResetSecondFactor>(app.now()) {
        Ok(permit) => permit,
        Err(why) => return denied(why),
    };
    let Some(id) = user_id(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    match users::reset_second_factor(&app.database, permit, id).await {
        Ok(()) => done(&app, &caller, id),
        Err(error) => refused(error),
    }
}

/// `DELETE /v1/users/{id}/sessions`.
pub(super) async fn revoke_sessions(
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
    let now = app.now();
    let permit = match caller.authorize::<ops::RevokeSessions>(now) {
        Ok(permit) => permit,
        Err(why) => return denied(why),
    };
    let Some(id) = user_id(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    match users::revoke_sessions(&app.database, permit, id, now).await {
        Ok(_) => done(&app, &caller, id),
        Err(error) => refused(error),
    }
}

/// The user a `/v1/users/{id}…` path names. An id that does not parse,
/// percent escapes included, names nobody.
fn user_id(uri: &Uri) -> Option<UserId> {
    path_segment(uri, 3)
}

/// `204` for a change to user `id`, which ends every session of theirs,
/// and with them any TOTP enrollment they had waiting: when the caller is
/// one of them, by cookie, the cookie goes too.
fn done(app: &App, caller: &Caller, id: UserId) -> Response {
    app.enrollments.forget(id);
    let mut response = StatusCode::NO_CONTENT.into_response();
    let own_cookie = matches!(
        &caller.principal,
        Principal::User(found) if found.by_cookie && found.session.user.id == id
    );
    if own_cookie {
        response
            .headers_mut()
            .insert(SET_COOKIE, HeaderValue::from_static(CLEAR_COOKIE));
    }
    response
}

/// The answer to an operation on users that did not go through.
fn refused(error: UserError) -> Response {
    match error {
        UserError::UsernameInvalid => failure(ErrorCode::UsernameInvalid),
        UserError::UsernameTaken => failure(ErrorCode::UsernameTaken),
        UserError::NotFound => failure(ErrorCode::NotFound),
        UserError::LastOwner => failure(ErrorCode::LastOwner),
        UserError::NotFirst => failure(ErrorCode::Conflict),
        UserError::Credentials(error) => not_written(error),
        UserError::Internal(cause) => {
            error!(error = format!("{cause:#}"), "a user operation failed");
            failure(ErrorCode::Internal)
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::body::Body;
    use axum::http::header::CONTENT_TYPE;
    use rakitra_api::{
        USER_PASSWORD_PATH, USER_PATH, USER_SECOND_FACTOR_PATH, USER_SESSIONS_PATH, USERS_PATH,
    };
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::Database;
    use serde_json::{Value, json};

    use super::super::session::tests::{
        Fixture, MINUTE_MS, NOW, bearer, cookie, csrf_of, enroll, error_json, fixture, parts,
    };
    use super::super::tests::assert_error;
    use super::*;
    use crate::account::AccountError;
    use crate::account::tests::session_of;
    use rakitra_auth::{TotpCode, TotpSecret};
    use rakitra_db::Session;

    fn secret() -> TotpSecret {
        TotpSecret::from_bytes(b"12345678901234567890").unwrap()
    }
    use crate::login::tests::PASSWORD;
    use crate::server::tests::Answer;

    const NEW_PASSWORD: &str = "a brand new password";

    fn at(path: &str, id: &str) -> String {
        path.replace("{id}", id)
    }

    fn root() -> Extension<Peer> {
        Extension(Peer::new(0))
    }

    fn uri(path: &str) -> Uri {
        path.parse().unwrap()
    }

    /// A request from root, with `body` as JSON.
    fn request(method: Method, path: &str, body: &Value) -> Request {
        Request::builder()
            .method(method)
            .uri(path)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn create_dev(f: &Fixture, auth: &[(&str, String)]) -> Answer {
        let new = json!({"username": "dev", "password": PASSWORD});
        f.send("POST", USERS_PATH, auth, Some(&new)).await
    }

    /// Whether a TOTP secret still waits for `session`: a wrong code is
    /// rejected only while one does.
    fn waits(f: &Fixture, session: &Session) -> bool {
        let wrong = TotpCode::new(&SecretString::from("000000".to_owned())).unwrap();
        matches!(
            f.app.enrollments.confirm(session.id, &wrong, NOW),
            Err(AccountError::CodeRejected)
        )
    }

    async fn sign_in_as(f: &Fixture, username: &str, password: &str) -> Answer {
        f.sign_in(&json!({"username": username, "password": password, "transport": "bearer"}))
            .await
    }

    #[tokio::test]
    async fn an_owner_lists_and_creates_users() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let made = create_dev(&f, &auth).await;
        let listed = f.send("GET", USERS_PATH, &auth, None).await;
        let dev = sign_in_as(&f, "dev", PASSWORD).await;

        assert_eq!(made.status, 201, "{made:?}");
        assert_eq!(made.json()["username"], "dev");
        assert_eq!(made.json()["role"], "member");
        let body = listed.json();
        let names: Vec<&str> = body["users"]
            .as_array()
            .unwrap()
            .iter()
            .map(|user| user["username"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["dev", "ops"]);
        assert_eq!(dev.status, 200, "{dev:?}");
    }

    #[tokio::test]
    async fn a_new_user_follows_the_rules() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let taken = f
            .send(
                "POST",
                USERS_PATH,
                &auth,
                Some(&json!({"username": "ops", "password": PASSWORD})),
            )
            .await;
        let upper = f
            .send(
                "POST",
                USERS_PATH,
                &auth,
                Some(&json!({"username": "Dev", "password": PASSWORD})),
            )
            .await;
        let kept = f
            .send(
                "POST",
                USERS_PATH,
                &auth,
                Some(&json!({"username": "root", "password": PASSWORD})),
            )
            .await;
        let short = f
            .send(
                "POST",
                USERS_PATH,
                &auth,
                Some(&json!({"username": "dev", "password": "short"})),
            )
            .await;
        let role = f
            .send(
                "POST",
                USERS_PATH,
                &auth,
                Some(&json!({"username": "dev", "password": PASSWORD, "role": "auditor"})),
            )
            .await;

        assert_error(&taken, ErrorCode::UsernameTaken);
        assert_error(&upper, ErrorCode::UsernameInvalid);
        assert_error(&kept, ErrorCode::UsernameInvalid);
        assert_error(&short, ErrorCode::PasswordTooShort);
        assert_error(&role, ErrorCode::BadRequest);
        let listed = f.send("GET", USERS_PATH, &auth, None).await;
        assert_eq!(listed.json()["users"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn managing_users_needs_sudo_mode_before_the_body_is_read() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let made = create_dev(&f, &auth).await;
        let dev = made.json()["id"].as_str().unwrap().to_owned();
        f.at(NOW + 11 * MINUTE_MS);
        let token = auth[0].1.clone();
        let broken = |method: &str, path: &str| {
            format!(
                "{method} {path} HTTP/1.1\r\nHost: rakitra\r\nAuthorization: {token}\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n"
            )
        };

        let listed = f.send("GET", USERS_PATH, &auth, None).await;
        let late = [
            f.raw(broken("POST", USERS_PATH).as_bytes()).await,
            f.send("DELETE", &at(USER_PATH, &dev), &auth, None).await,
            f.raw(broken("PUT", &at(USER_PASSWORD_PATH, &dev)).as_bytes())
                .await,
            f.send("DELETE", &at(USER_SECOND_FACTOR_PATH, &dev), &auth, None)
                .await,
            f.send("DELETE", &at(USER_SESSIONS_PATH, &dev), &auth, None)
                .await,
        ];

        assert_eq!(listed.status, 200, "{listed:?}");
        for answer in late {
            assert_error(&answer, ErrorCode::ReauthRequired);
        }
    }

    #[tokio::test]
    async fn deleting_a_user_ends_their_sessions_but_never_the_last_owner() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;
        let auth = [cookie(&signed), csrf_of(&signed)];
        let made = create_dev(&f, &auth).await;
        let dev = made.json()["id"].as_str().unwrap().to_owned();
        let dev_session = sign_in_as(&f, "dev", PASSWORD).await;

        let forged = f
            .send("DELETE", &at(USER_PATH, &dev), &[cookie(&signed)], None)
            .await;
        let deleted = f.send("DELETE", &at(USER_PATH, &dev), &auth, None).await;
        let again = f.send("DELETE", &at(USER_PATH, &dev), &auth, None).await;
        let malformed = f.send("DELETE", &at(USER_PATH, "%FF"), &auth, None).await;
        let own = f.user.id.to_string();
        let last = f.send("DELETE", &at(USER_PATH, &own), &auth, None).await;

        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_eq!(deleted.status, 204, "{deleted:?}");
        assert_eq!(deleted.header("set-cookie"), None);
        assert_error(
            &f.current(&[bearer(&dev_session)]).await,
            ErrorCode::Unauthorized,
        );
        assert_error(&again, ErrorCode::NotFound);
        assert_error(&malformed, ErrorCode::NotFound);
        assert_error(&last, ErrorCode::LastOwner);
    }

    #[tokio::test]
    async fn changing_a_user_drops_the_totp_secret_they_have_waiting() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let made = create_dev(&f, &auth).await;
        let dev: UserId = made.json()["id"].as_str().unwrap().parse().unwrap();
        let id = dev.to_string();
        let password = json!({"password": NEW_PASSWORD});
        let requests = [
            ("PUT", at(USER_PASSWORD_PATH, &id), Some(&password)),
            ("DELETE", at(USER_SECOND_FACTOR_PATH, &id), None),
            ("DELETE", at(USER_SESSIONS_PATH, &id), None),
            ("DELETE", at(USER_PATH, &id), None),
        ];

        for (method, path, body) in requests {
            let theirs = session_of(dev, Some(i64::MAX));
            let bystander = session_of(UserId::generate(), Some(i64::MAX));
            for session in [&theirs, &bystander] {
                f.app.enrollments.hold(session, secret(), NOW).unwrap();
            }

            let changed = f.send(method, &path, &auth, body).await;

            assert_eq!(changed.status, 204, "{path}: {changed:?}");
            assert!(!waits(&f, &theirs), "{path}");
            assert!(waits(&f, &bystander), "{path}");
        }
    }

    #[tokio::test]
    async fn a_failing_database_answers_internal() {
        rakitra_testkit::log::init();
        let (status, _, body) = parts(refused(UserError::Internal(anyhow::anyhow!(
            "disk on fire"
        ))))
        .await;

        assert_eq!(status, 500);
        assert_eq!(body, error_json(ErrorCode::Internal));
    }

    #[tokio::test]
    async fn an_id_that_does_not_parse_names_nobody() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let password = json!({"password": NEW_PASSWORD});

        let answers = [
            f.send(
                "PUT",
                &at(USER_PASSWORD_PATH, "%FF"),
                &auth,
                Some(&password),
            )
            .await,
            f.send("DELETE", &at(USER_SECOND_FACTOR_PATH, "nope"), &auth, None)
                .await,
            f.send("DELETE", &at(USER_SESSIONS_PATH, "nope"), &auth, None)
                .await,
        ];

        for answer in answers {
            assert_error(&answer, ErrorCode::NotFound);
        }
        assert_eq!(f.current(&auth).await.status, 200);
    }

    #[tokio::test]
    async fn deleting_oneself_drops_ones_cookie() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;
        let auth = [cookie(&signed), csrf_of(&signed)];
        // Another owner, so the one leaving is not the last.
        let new = json!({"username": "dev", "password": PASSWORD, "role": "owner"});
        f.send("POST", USERS_PATH, &auth, Some(&new)).await;
        let own = f.user.id.to_string();

        let deleted = f.send("DELETE", &at(USER_PATH, &own), &auth, None).await;

        assert_eq!(deleted.status, 204, "{deleted:?}");
        assert_eq!(deleted.header("set-cookie"), Some(CLEAR_COOKIE));
        assert_error(
            &f.current(&[cookie(&signed)]).await,
            ErrorCode::Unauthorized,
        );
    }

    #[tokio::test]
    async fn an_owner_resets_another_users_password_and_ends_their_sessions() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let made = create_dev(&f, &auth).await;
        let dev = made.json()["id"].as_str().unwrap().to_owned();
        let dev_session = sign_in_as(&f, "dev", PASSWORD).await;
        let path = at(USER_PASSWORD_PATH, &dev);

        let short = f
            .send("PUT", &path, &auth, Some(&json!({"password": "short"})))
            .await;
        let reset = f
            .send(
                "PUT",
                &path,
                &auth,
                Some(&json!({"password": NEW_PASSWORD})),
            )
            .await;
        let nobody = f
            .send(
                "PUT",
                &at(USER_PASSWORD_PATH, &UserId::generate().to_string()),
                &auth,
                Some(&json!({"password": NEW_PASSWORD})),
            )
            .await;

        assert_error(&short, ErrorCode::PasswordTooShort);
        assert_eq!(reset.status, 204, "{reset:?}");
        assert_error(&nobody, ErrorCode::NotFound);
        assert_error(
            &f.current(&[bearer(&dev_session)]).await,
            ErrorCode::Unauthorized,
        );
        assert_eq!(sign_in_as(&f, "dev", NEW_PASSWORD).await.status, 200);
        assert_eq!(f.current(&auth).await.status, 200);
    }

    #[tokio::test]
    async fn revoking_a_users_sessions_ends_them_ones_own_included() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;
        let auth = [cookie(&signed), csrf_of(&signed)];
        let other = f.signed_in("bearer").await;
        let made = create_dev(&f, &auth).await;
        let dev = made.json()["id"].as_str().unwrap().to_owned();
        let dev_session = sign_in_as(&f, "dev", PASSWORD).await;

        let theirs = f
            .send("DELETE", &at(USER_SESSIONS_PATH, &dev), &auth, None)
            .await;
        let own = f
            .send(
                "DELETE",
                &at(USER_SESSIONS_PATH, &f.user.id.to_string()),
                &auth,
                None,
            )
            .await;

        assert_eq!(theirs.status, 204, "{theirs:?}");
        assert_eq!(theirs.header("set-cookie"), None);
        assert_error(
            &f.current(&[bearer(&dev_session)]).await,
            ErrorCode::Unauthorized,
        );
        assert_eq!(own.status, 204, "{own:?}");
        assert_eq!(own.header("set-cookie"), Some(CLEAR_COOKIE));
        assert_error(&f.current(&[bearer(&other)]).await, ErrorCode::Unauthorized);
    }

    #[tokio::test]
    async fn root_without_a_session_takes_the_emergency_path() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let codes = enroll(&f).await;
        let ops = f.user.id.to_string();
        let state = || State(f.app.clone());

        let listed = list(state(), root(), Method::GET, HeaderMap::new()).await;
        let factor = reset_second_factor(
            state(),
            root(),
            uri(&at(USER_SECOND_FACTOR_PATH, &ops)),
            Method::DELETE,
            HeaderMap::new(),
        )
        .await;
        let password = reset_password(
            state(),
            root(),
            request(
                Method::PUT,
                &at(USER_PASSWORD_PATH, &ops),
                &json!({"password": NEW_PASSWORD}),
            ),
        )
        .await;
        let signed = sign_in_as(&f, "ops", NEW_PASSWORD).await;
        let revoked = revoke_sessions(
            state(),
            root(),
            uri(&at(USER_SESSIONS_PATH, &ops)),
            Method::DELETE,
            HeaderMap::new(),
        )
        .await;
        let second = create(
            state(),
            root(),
            request(
                Method::POST,
                USERS_PATH,
                &json!({"username": "dev", "password": PASSWORD}),
            ),
        )
        .await;
        let deleted = delete(
            state(),
            root(),
            uri(&at(USER_PATH, &ops)),
            Method::DELETE,
            HeaderMap::new(),
        )
        .await;

        let (status, _, body) = parts(listed).await;
        assert_eq!(status, 200);
        assert_eq!(body["users"][0]["username"], "ops");
        assert_eq!(factor.status(), StatusCode::NO_CONTENT);
        assert_eq!(password.status(), StatusCode::NO_CONTENT);
        // No second factor is asked for any more, and the old codes are gone.
        assert_eq!(signed.status, 200, "{signed:?} {}", codes.len());
        assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
        assert_error(
            &f.current(&[bearer(&signed)]).await,
            ErrorCode::Unauthorized,
        );
        let (status, _, body) = parts(second).await;
        assert_eq!((status, body), (409, error_json(ErrorCode::Conflict)));
        let (status, _, body) = parts(deleted).await;
        assert_eq!((status, body), (401, error_json(ErrorCode::Unauthorized)));
    }

    #[tokio::test]
    async fn root_creates_the_first_owner_once() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        let keyring = std::sync::Arc::new(Keyring::new([key]).unwrap());
        let app = App::new(database, keyring, std::sync::Arc::new(|| NOW));
        let first = |username: &str| {
            request(
                Method::POST,
                USERS_PATH,
                &json!({"username": username, "password": PASSWORD}),
            )
        };
        let _turn = crate::login::tests::TURN.lock().await;

        let member = request(
            Method::POST,
            USERS_PATH,
            &json!({"username": "eve", "password": PASSWORD, "role": "member"}),
        );
        let invalid = create(State(app.clone()), root(), first("Ops")).await;
        let not_an_owner = create(State(app.clone()), root(), member).await;
        let (status, _, body) = parts(not_an_owner).await;
        assert_eq!((status, body), (400, error_json(ErrorCode::BadRequest)));
        let made = create(State(app.clone()), root(), first("ops")).await;
        let again = create(State(app.clone()), root(), first("dev")).await;

        let (status, _, body) = parts(invalid).await;
        assert_eq!(
            (status, body),
            (422, error_json(ErrorCode::UsernameInvalid))
        );
        let (status, _, body) = parts(made).await;
        assert_eq!(status, 201);
        assert_eq!(body["username"], "ops");
        let (status, _, body) = parts(again).await;
        assert_eq!((status, body), (409, error_json(ErrorCode::Conflict)));
    }

    #[tokio::test]
    async fn refused_operations_answer_with_their_codes() {
        rakitra_testkit::log::init();
        let cases = [
            (UserError::UsernameInvalid, 422, ErrorCode::UsernameInvalid),
            (UserError::UsernameTaken, 409, ErrorCode::UsernameTaken),
            (UserError::NotFound, 404, ErrorCode::NotFound),
            (UserError::LastOwner, 409, ErrorCode::LastOwner),
            (UserError::NotFirst, 409, ErrorCode::Conflict),
            (
                UserError::Credentials(AccountError::SudoEnded),
                403,
                ErrorCode::ReauthRequired,
            ),
        ];

        for (error, status, code) in cases {
            let (got, _, body) = parts(refused(error)).await;
            assert_eq!((got, body), (status, error_json(code)));
        }
    }
}
