//! The request's own session (step 2.5, ADR 0009): signing in, reading it,
//! re-authenticating it, and signing out.
//!
//! A sign-in names its transport. With `bearer` the token comes in the
//! answer, for the CLI; with `cookie` it comes only in `Set-Cookie`, which
//! the page's scripts cannot read, and the answer carries the CSRF token
//! instead. A re-authentication keeps the transport its session came with.
//!
//! Signing in needs no session, so nothing but its body stops a page on
//! another site from posting one: the body must be `application/json`,
//! which a browser sends cross-site only after a CORS preflight that
//! rakitrad never grants.
//!
//! The answers are written from the token where it is kept, a
//! [`SecretString`], without another copy; the answer's own bytes, like a
//! request's, are not wiped (`docs/04-security.md`).

use std::sync::Arc;

use axum::Extension;
use axum::extract::{FromRequest, Request, State};
use axum::http::header::{SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    ErrorCode, ReauthRequest, Role, Secret, SessionInfo, SignInRequest, Transport, UserInfo,
};
use rakitra_db::Session;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tracing::error;

use super::{App, Json, Shown, answer, denied, failure, throttled, unauthenticated};
use crate::access::{Caller, Peer};
use crate::login::{self, Attempt, PasskeyAnswer, Reauth, SecondFactor, SignInError};
use crate::passkey::Assertion;
use crate::session::{AuthError, CLEAR_COOKIE, carries_cookie, session_cookie};

/// [`rakitra_api::SignedIn`], with its secrets borrowed.
#[derive(Serialize)]
struct SignedInBody<'a> {
    session: SessionInfo,
    token: Option<Shown<'a>>,
    csrf_token: Option<Shown<'a>>,
}

/// [`rakitra_api::CurrentSession`], with its secret borrowed.
#[derive(Serialize)]
struct CurrentBody<'a> {
    session: SessionInfo,
    csrf_token: Option<Shown<'a>>,
}

/// `POST /v1/session`: signs in.
pub(super) async fn sign_in(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    Json(request): Json<SignInRequest>,
) -> Response {
    let now = app.now();
    let password = secret(request.password);
    let source = peer.source();
    let attempt = Attempt {
        username: &request.username,
        password: &password,
        second: request
            .second_factor
            .map(|factor| second_factor(&app, peer, factor)),
        now_unix_ms: now,
        source: &source,
        require_totp: peer.on_panel_socket(),
        user_agent: headers
            .get(USER_AGENT)
            .and_then(|agent| agent.to_str().ok()),
    };
    match login::sign_in(&app.database, &app.keyring, &app.throttle, attempt).await {
        Ok(signed) => signed_in(&signed, request.transport, now),
        Err(error) => not_signed_in(error),
    }
}

/// `GET /v1/session`: the request's session.
pub(super) async fn current(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match Caller::of(&app.database, peer, &method, &headers, &app.clock).await {
        Ok(caller) => caller,
        Err(error) => return unauthenticated(&error),
    };
    let (found, _) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    let csrf = found.by_cookie.then(|| found.token.csrf());
    answer(
        StatusCode::OK,
        &CurrentBody {
            session: info(&found.session),
            csrf_token: csrf.as_ref().map(Shown::secret),
        },
    )
}

/// `DELETE /v1/session`: signs out; a cookie is dropped too, also when it
/// holds no session that is still good, so the browser stops sending it.
pub(super) async fn sign_out(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let now = app.now();
    let caller = match Caller::of(&app.database, peer, &method, &headers, &app.clock).await {
        Ok(caller) => caller,
        Err(error @ AuthError::Invalid) if carries_cookie(&headers) => {
            return clear_cookie(unauthenticated(&error));
        }
        Err(error) => return unauthenticated(&error),
    };
    let (found, actor) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    // Gone already, by a twin request or a revocation: signed out all the
    // same.
    if let Err(error) = app.database.sign_out(actor, &found.session, now).await {
        error!(%error, "signing out failed");
        return failure(ErrorCode::Internal);
    }
    let response = StatusCode::NO_CONTENT.into_response();
    if found.by_cookie {
        clear_cookie(response)
    } else {
        response
    }
}

/// `response`, telling the browser to drop the session cookie.
fn clear_cookie(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(SET_COOKIE, HeaderValue::from_static(CLEAR_COOKIE));
    response
}

/// `POST /v1/session/reauth`: re-authenticates the request's session. The
/// session and its CSRF token are checked before the body is read, so a
/// caller without one has nothing read.
pub(super) async fn reauth(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let now = app.now();
    let checked = Caller::of(
        &app.database,
        peer,
        request.method(),
        request.headers(),
        &app.clock,
    )
    .await;
    let caller = match checked {
        Ok(caller) => caller,
        Err(error) => return unauthenticated(&error),
    };
    let (found, _) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    let body = match Json::<ReauthRequest>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(refused) => return refused,
    };
    let password = secret(body.password);
    let source = peer.source();
    let reauth = Reauth {
        session: &found.session,
        password: &password,
        second: body
            .second_factor
            .map(|factor| second_factor(&app, peer, factor)),
        now_unix_ms: now,
        source: &source,
    };
    let transport = if found.by_cookie {
        Transport::Cookie
    } else {
        Transport::Bearer
    };
    match login::reauth(&app.database, &app.keyring, &app.throttle, reauth).await {
        Ok(signed) => signed_in(&signed, transport, now),
        Err(error) => not_signed_in(error),
    }
}

/// The answer to a sign-in or re-authentication that went through: the
/// token in the body for `bearer`, or in a cookie with the CSRF token in
/// the body for `cookie`. An answer that fails to serialize (none of these
/// types can) carries no cookie: the session opened, or rotated by a
/// re-authentication, is never handed out and runs out unused.
pub(super) fn signed_in(
    signed: &login::SignedIn,
    transport: Transport,
    now_unix_ms: i64,
) -> Response {
    let (token, csrf) = match transport {
        Transport::Bearer => (Some(signed.token.to_text()), None),
        Transport::Cookie => (None, Some(signed.token.csrf())),
    };
    let mut response = answer(
        StatusCode::OK,
        &SignedInBody {
            session: info(&signed.session),
            token: token.as_ref().map(Shown::secret),
            csrf_token: csrf.as_ref().map(Shown::secret),
        },
    );
    if transport == Transport::Cookie && response.status() == StatusCode::OK {
        let cookie = session_cookie(
            &signed.token,
            now_unix_ms,
            signed.session.expires_at_unix_ms,
        );
        // A token is ASCII, so the cookie always makes a header value.
        let Ok(mut value) = HeaderValue::from_str(cookie.expose_secret()) else {
            error!("a session cookie is not a header value");
            return failure(ErrorCode::Internal);
        };
        value.set_sensitive(true);
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}

/// The answer to a sign-in or re-authentication that did not go through.
pub(super) fn not_signed_in(error: SignInError) -> Response {
    match error {
        SignInError::Failed => failure(ErrorCode::SignInFailed),
        SignInError::SecondFactorNeeded => failure(ErrorCode::SecondFactorRequired),
        SignInError::Busy => throttled(1),
        SignInError::Throttled(wait) => throttled(wait.secs()),
        SignInError::Internal(cause) => {
            error!(error = format!("{cause:#}"), "signing in failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// A user, as the API shows them.
pub(super) fn user_info(user: &rakitra_db::User) -> UserInfo {
    UserInfo {
        id: user.id.to_string(),
        username: user.username.as_str().to_owned(),
        role: match user.role {
            rakitra_db::Role::Owner => Role::Owner,
            rakitra_db::Role::Member => Role::Member,
            // Not sendable: the answer becomes an internal error.
            _ => Role::Unknown,
        },
    }
}

/// `session`, as the API shows it.
pub(super) fn info(session: &Session) -> SessionInfo {
    SessionInfo {
        id: session.id.to_string(),
        user: user_info(&session.user),
        created_at_unix_ms: session.created_at_unix_ms,
        last_seen_at_unix_ms: session.last_seen_at_unix_ms,
        expires_at_unix_ms: session.expires_at_unix_ms,
        sudo_until_unix_ms: session.sudo_until_unix_ms,
        source: session.source.clone(),
        user_agent: session
            .user_agent
            .as_ref()
            .map(|agent| agent.as_str().to_owned()),
    }
}

/// The second factor as the sign-in takes it.
fn second_factor(app: &App, peer: Peer, factor: rakitra_api::SecondFactor) -> SecondFactor {
    match factor {
        rakitra_api::SecondFactor::Totp(code) => SecondFactor::Totp(secret(code)),
        rakitra_api::SecondFactor::RecoveryCode(code) => SecondFactor::Recovery(secret(code)),
        rakitra_api::SecondFactor::Passkey(answer) => {
            SecondFactor::Passkey(Box::new(PasskeyAnswer(Assertion {
                ceremonies: Arc::clone(&app.ceremonies),
                on_panel: peer.on_panel_socket(),
                ceremony: answer.ceremony,
                credential: answer.credential,
            })))
        }
    }
}

/// A secret of the request, moved into a [`SecretString`].
fn secret(typed: Secret) -> SecretString {
    SecretString::from(typed.expose())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(super) mod tests {
    use std::fmt::Write as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::Duration;

    use axum::body::to_bytes;
    use rakitra_api::{ErrorBody, REAUTH_PATH, SESSION_COOKIE, SESSION_PATH};
    use rakitra_auth::{TotpSecret, generate_recovery_codes};
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::{Actor, DbError, User};
    use serde_json::{Value, json};

    use super::super::tests::{assert_error, assert_hardened};
    use super::super::{App, MAX_BODY_BYTES, router};
    use super::*;
    use crate::login::tests::{PASSWORD, TURN, hash};
    use crate::server::tests::{Answer, Running, exchange, own_uid, settings, start_with};
    use crate::session::{ABSOLUTE_TIMEOUT_MS, AuthError, SUDO_WINDOW_MS};
    use crate::throttle::RetryAfter;

    pub(crate) const NOW: i64 = 4_102_444_800_000;
    pub(crate) const MINUTE_MS: i64 = 60_000;

    pub(crate) struct Fixture {
        /// Sign-ins one test at a time, as in `login`'s tests.
        _turn: tokio::sync::MutexGuard<'static, ()>,
        pub(crate) running: Running,
        clock: Arc<AtomicI64>,
        pub(crate) app: App,
        pub(crate) keyring: Arc<Keyring>,
        pub(crate) user: User,
        /// Woken when the API queues a deployment or deletes an app.
        pub(crate) woken: Arc<tokio::sync::Notify>,
        /// Where a deploy engine keeps its apps, when there is one.
        pub(crate) root: Option<tempfile::TempDir>,
    }

    impl Fixture {
        pub(crate) fn at(&self, now_unix_ms: i64) {
            self.clock.store(now_unix_ms, Ordering::SeqCst);
        }

        /// Sends `method target` with `headers` and, if any, `body` as
        /// JSON.
        pub(crate) async fn send(
            &self,
            method: &str,
            target: &str,
            headers: &[(&str, String)],
            body: Option<&Value>,
        ) -> Answer {
            let mut raw = format!("{method} {target} HTTP/1.1\r\nHost: rakitra\r\n");
            for (name, value) in headers {
                write!(raw, "{name}: {value}\r\n").unwrap();
            }
            match body {
                Some(body) => {
                    let text = body.to_string();
                    write!(
                        raw,
                        "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
                        text.len()
                    )
                    .unwrap();
                }
                None => raw.push_str("\r\n"),
            }
            self.raw(raw.as_bytes()).await
        }

        /// Sends the request once for each database call it makes, with that
        /// call failing (docs/dev/testing.md): a failure is answered in the
        /// error format and never takes the server down. The last answer is
        /// the one no call failed in.
        pub(crate) async fn walk(
            &self,
            method: &str,
            target: &str,
            headers: &[(&str, String)],
            body: Option<&Value>,
        ) -> Answer {
            for n in 0.. {
                self.running.database.fail_call(n);
                let answer = self.send(method, target, headers, body).await;
                if self.running.database.calls_made() <= n {
                    // The failure still armed is not for the next request.
                    self.running.database.fail_call(u64::MAX);
                    return answer;
                }
                if answer.status >= 500 {
                    let text = answer.body.as_str();
                    assert!(
                        serde_json::from_str::<rakitra_api::ErrorBody>(text).is_ok(),
                        "{method} {target}, call {n}: {answer:?}"
                    );
                }
            }
            unreachable!("a request makes finitely many calls")
        }

        pub(crate) async fn raw(&self, raw: &[u8]) -> Answer {
            exchange(&self.running.path, raw).await.unwrap()
        }

        pub(crate) async fn sign_in(&self, body: &Value) -> Answer {
            let agent = [("User-Agent", "rakitra-test/1".to_owned())];
            self.send("POST", SESSION_PATH, &agent, Some(body)).await
        }

        /// Signs `ops` in with `transport`; the answer must be a success.
        pub(crate) async fn signed_in(&self, transport: &str) -> Answer {
            let answer = self
                .sign_in(&json!({"username": "ops", "password": PASSWORD, "transport": transport}))
                .await;
            assert_eq!(answer.status, 200, "{answer:?}");
            answer
        }

        pub(crate) async fn current(&self, headers: &[(&str, String)]) -> Answer {
            self.send("GET", SESSION_PATH, headers, None).await
        }
    }

    pub(crate) async fn fixture() -> Fixture {
        fixture_with(false).await
    }

    /// A fixture whose API hands uploads to a deploy engine over a fake
    /// runtime, when `engine` is true.
    pub(crate) async fn fixture_with(engine: bool) -> Fixture {
        fixture_shaped(engine, settings(), |app| app).await
    }

    /// [`fixture_with`], served behind `served` and with `shape` applied
    /// to its API.
    pub(crate) async fn fixture_shaped(
        engine: bool,
        served: crate::server::Settings,
        shape: impl FnOnce(App) -> App,
    ) -> Fixture {
        rakitra_testkit::log::init();
        let turn = TURN.lock().await;
        let clock = Arc::new(AtomicI64::new(NOW));
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        let keyring = Arc::new(Keyring::new([key]).unwrap());
        let (time, keys) = (Arc::clone(&clock), Arc::clone(&keyring));
        let mut kept = None;
        let root = engine.then(|| tempfile::tempdir().unwrap());
        let mut woken = None;
        let running = start_with(served, |database| {
            let (deploys, wake) = match &root {
                Some(root) => {
                    crate::deploy::Deploys::with_fake_engine(database.clone(), root.path())
                }
                None => crate::deploy::Deploys::for_tests(),
            };
            woken = Some(wake);
            let now = move || time.load(Ordering::SeqCst);
            let app = shape(App::new(database, keys, Arc::new(now)).with_deploys(deploys));
            kept = Some(app.clone());
            router(app, Duration::from_secs(30))
        });
        let app = kept.unwrap();
        let woken = woken.unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let user = running
            .database
            .create_user(
                &actor,
                &"ops".parse().unwrap(),
                rakitra_db::Role::Owner,
                &hash(),
            )
            .await
            .unwrap();
        Fixture {
            _turn: turn,
            running,
            clock,
            app,
            keyring,
            user,
            woken,
            root,
        }
    }

    /// Gives `ops` RFC 6238's secret, which shows 287082 at second 59, and
    /// returns its recovery codes.
    pub(crate) async fn enroll(f: &Fixture) -> Vec<String> {
        enroll_at(&f.running.database, &f.keyring, &f.user).await
    }

    /// Gives `user` a TOTP secret and recovery codes; the codes.
    pub(crate) async fn enroll_at(
        db: &rakitra_db::Database,
        keyring: &Keyring,
        user: &User,
    ) -> Vec<String> {
        let actor = Actor::new("owner", "socket").unwrap();
        let totp = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
        db.set_totp(&actor, keyring, user.id, &totp, None, None)
            .await
            .unwrap();
        let codes = generate_recovery_codes().unwrap();
        let hashes = std::array::from_fn(|at| codes[at].1.clone());
        db.set_recovery_codes(&actor, user.id, &hashes, None)
            .await
            .unwrap();
        codes
            .iter()
            .map(|(code, _)| code.expose_secret().to_owned())
            .collect()
    }

    pub(crate) fn bearer(answer: &Answer) -> (&'static str, String) {
        let token = answer.json()["token"].as_str().unwrap().to_owned();
        ("Authorization", format!("Bearer {token}"))
    }

    /// The cookie a cookie sign-in set, as the browser sends it back.
    pub(crate) fn cookie(answer: &Answer) -> (&'static str, String) {
        let set = answer.header("set-cookie").unwrap();
        ("Cookie", set.split(';').next().unwrap().to_owned())
    }

    pub(crate) fn csrf_of(answer: &Answer) -> (&'static str, String) {
        let token = answer.json()["csrf_token"].as_str().unwrap().to_owned();
        ("X-CSRF-Token", token)
    }

    pub(crate) async fn parts(response: Response) -> (u16, Option<String>, Value) {
        let status = response.status().as_u16();
        let retry = response
            .headers()
            .get("retry-after")
            .map(|value| value.to_str().unwrap().to_owned());
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, retry, serde_json::from_slice(&body).unwrap())
    }

    pub(crate) fn error_json(code: ErrorCode) -> Value {
        serde_json::to_value(ErrorBody::new(code)).unwrap()
    }

    #[tokio::test]
    async fn a_bearer_sign_in_hands_out_its_token_once() {
        let f = fixture().await;

        let answer = f.signed_in("bearer").await;

        assert_hardened(&answer);
        assert_eq!(answer.header("set-cookie"), None);
        let typed: rakitra_api::SignedIn = serde_json::from_str(&answer.body).unwrap();
        assert!(typed.token.is_some() && typed.csrf_token.is_none());
        let body = answer.json();
        assert!(
            body["token"].as_str().unwrap().starts_with("rks1_"),
            "{body}"
        );
        assert_eq!(body["csrf_token"], Value::Null);
        let session = &body["session"];
        assert_eq!(
            session["user"],
            json!({"id": f.user.id.to_string(), "username": "ops", "role": "owner"})
        );
        assert_eq!(session["created_at_unix_ms"], NOW);
        assert_eq!(session["last_seen_at_unix_ms"], NOW);
        assert_eq!(session["expires_at_unix_ms"], NOW + ABSOLUTE_TIMEOUT_MS);
        assert_eq!(session["sudo_until_unix_ms"], NOW + SUDO_WINDOW_MS);
        assert_eq!(session["source"], format!("socket:uid={}", own_uid()));
        assert_eq!(session["user_agent"], "rakitra-test/1");
        let current = f.current(&[bearer(&answer)]).await;
        assert_eq!(current.status, 200, "{current:?}");
        assert_eq!(
            current.json(),
            json!({"session": session.clone(), "csrf_token": null})
        );
    }

    #[tokio::test]
    async fn a_cookie_sign_in_sets_the_cookie_and_shows_only_the_csrf_token() {
        let f = fixture().await;

        let answer = f.signed_in("cookie").await;

        let body = answer.json();
        assert_eq!(body["token"], Value::Null);
        let csrf = body["csrf_token"].as_str().unwrap();
        assert!(csrf.starts_with("rkc1_"), "{body}");
        let set = answer.header("set-cookie").unwrap();
        assert!(set.starts_with(&format!("{SESSION_COOKIE}=rks1_")), "{set}");
        assert!(
            set.ends_with("; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=43200"),
            "{set}"
        );
        assert!(!answer.body.contains("rks1_"), "{}", answer.body);
        // A reloaded page reads its CSRF token again.
        let current = f.current(&[cookie(&answer)]).await;
        assert_eq!(current.status, 200, "{current:?}");
        let typed: rakitra_api::CurrentSession = serde_json::from_str(&current.body).unwrap();
        assert!(typed.csrf_token.is_some());
        assert_eq!(current.json()["csrf_token"], csrf);
        assert_eq!(current.json()["session"], body["session"]);
    }

    #[tokio::test]
    async fn every_wrong_sign_in_gets_the_same_answer() {
        let f = fixture().await;

        for (username, password) in [("ops", "wrong password"), ("nobody", PASSWORD)] {
            let answer = f
                .sign_in(
                    &json!({"username": username, "password": password, "transport": "bearer"}),
                )
                .await;
            assert_error(&answer, ErrorCode::SignInFailed);
            assert_eq!(
                answer.header("www-authenticate"),
                Some(r#"Bearer realm="rakitra""#)
            );
        }
    }

    #[tokio::test]
    async fn an_account_with_totp_signs_in_with_either_second_factor() {
        let f = fixture().await;
        let codes = enroll(&f).await;
        f.at(59_000);
        let with = |second: Value| json!({"username": "ops", "password": PASSWORD, "second_factor": second, "transport": "bearer"});

        let without = f
            .sign_in(&json!({"username": "ops", "password": PASSWORD, "transport": "bearer"}))
            .await;
        let wrong = f.sign_in(&with(json!({"totp": "000000"}))).await;
        let totp = f.sign_in(&with(json!({"totp": "287082"}))).await;
        let recovery = f
            .sign_in(&with(json!({"recovery_code": codes[0].clone()})))
            .await;
        let spent = f
            .sign_in(&with(json!({"recovery_code": codes[0].clone()})))
            .await;

        assert_error(&without, ErrorCode::SecondFactorRequired);
        assert_error(&wrong, ErrorCode::SignInFailed);
        assert_eq!(totp.status, 200, "{totp:?}");
        assert_eq!(recovery.status, 200, "{recovery:?}");
        assert_error(&spent, ErrorCode::SignInFailed);
    }

    #[tokio::test]
    async fn signing_out_a_bearer_session_ends_it() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;

        let answer = f
            .send("DELETE", SESSION_PATH, &[bearer(&signed)], None)
            .await;

        assert_eq!(answer.status, 204, "{answer:?}");
        assert_eq!(answer.body, "");
        assert_eq!(answer.header("set-cookie"), None);
        assert_eq!(answer.header("cache-control"), Some("no-store"));
        assert_error(
            &f.current(&[bearer(&signed)]).await,
            ErrorCode::Unauthorized,
        );
        let again = f
            .send("DELETE", SESSION_PATH, &[bearer(&signed)], None)
            .await;
        assert_error(&again, ErrorCode::Unauthorized);
    }

    #[tokio::test]
    async fn a_database_that_fails_at_any_step_does_not_sign_out_and_says_so() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..30 {
            let f = fixture().await;
            let signed = f.signed_in("bearer").await;
            f.app.database.fail_call(n);

            let answer = f
                .send("DELETE", SESSION_PATH, &[bearer(&signed)], None)
                .await;

            if f.app.database.calls_made() <= n {
                assert_eq!(answer.status, 204, "{n}: {answer:?}");
                walked = true;
                break;
            }
            assert_ne!(
                answer.status, 204,
                "call {n} failed and the sign-out did not"
            );
            assert_eq!(
                f.current(&[bearer(&signed)]).await.status,
                200,
                "{n}: the session is still there"
            );
        }
        assert!(walked);
    }

    #[tokio::test]
    async fn signing_out_a_cookie_session_needs_its_csrf_token_and_drops_the_cookie() {
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;

        let forged = f
            .send("DELETE", SESSION_PATH, &[cookie(&signed)], None)
            .await;
        let still = f.current(&[cookie(&signed)]).await;
        let answer = f
            .send(
                "DELETE",
                SESSION_PATH,
                &[cookie(&signed), csrf_of(&signed)],
                None,
            )
            .await;

        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_eq!(still.status, 200, "{still:?}");
        assert_eq!(answer.status, 204, "{answer:?}");
        assert_eq!(answer.header("set-cookie"), Some(CLEAR_COOKIE));
        assert_error(
            &f.current(&[cookie(&signed)]).await,
            ErrorCode::Unauthorized,
        );
        // A cookie whose session is gone is dropped all the same; a forged
        // request is not answered with that.
        let dead = f
            .send(
                "DELETE",
                SESSION_PATH,
                &[cookie(&signed), csrf_of(&signed)],
                None,
            )
            .await;
        assert_error(&dead, ErrorCode::Unauthorized);
        let junk = [("Cookie", format!("{SESSION_COOKIE}=junk"))];
        let junk = f.send("DELETE", SESSION_PATH, &junk, None).await;
        assert_error(&junk, ErrorCode::Unauthorized);
        assert_eq!(junk.header("set-cookie"), Some(CLEAR_COOKIE));
        assert_eq!(dead.header("set-cookie"), Some(CLEAR_COOKIE));
        assert_eq!(forged.header("set-cookie"), None);
    }

    #[tokio::test]
    async fn reauth_renews_sudo_mode_under_a_new_token() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let later = NOW + 20 * MINUTE_MS;
        f.at(later);

        let answer = f
            .send(
                "POST",
                REAUTH_PATH,
                &[bearer(&signed)],
                Some(&json!({"password": PASSWORD})),
            )
            .await;

        assert_eq!(answer.status, 200, "{answer:?}");
        assert_eq!(answer.header("set-cookie"), None);
        let body = answer.json();
        assert_eq!(body["csrf_token"], Value::Null);
        assert_ne!(body["token"], signed.json()["token"]);
        assert_ne!(body["session"]["id"], signed.json()["session"]["id"]);
        assert_eq!(
            body["session"]["sudo_until_unix_ms"],
            later + SUDO_WINDOW_MS
        );
        assert_eq!(body["session"]["created_at_unix_ms"], NOW);
        assert_error(
            &f.current(&[bearer(&signed)]).await,
            ErrorCode::Unauthorized,
        );
        let current = f.current(&[bearer(&answer)]).await;
        assert_eq!(current.json()["session"], body["session"]);
    }

    #[tokio::test]
    async fn reauth_of_a_cookie_session_needs_its_csrf_token_and_sets_a_new_cookie() {
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;
        let body = json!({"password": PASSWORD});

        let forged = f
            .send("POST", REAUTH_PATH, &[cookie(&signed)], Some(&body))
            .await;
        let answer = f
            .send(
                "POST",
                REAUTH_PATH,
                &[cookie(&signed), csrf_of(&signed)],
                Some(&body),
            )
            .await;

        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_eq!(answer.status, 200, "{answer:?}");
        assert_eq!(answer.json()["token"], Value::Null);
        assert_ne!(csrf_of(&answer), csrf_of(&signed));
        assert_ne!(cookie(&answer), cookie(&signed));
        let current = f.current(&[cookie(&answer)]).await;
        assert_eq!(current.json()["csrf_token"], answer.json()["csrf_token"]);
        assert_error(
            &f.current(&[cookie(&signed)]).await,
            ErrorCode::Unauthorized,
        );
    }

    #[tokio::test]
    async fn a_wrong_reauth_leaves_the_session_as_it_was() {
        let f = fixture().await;
        enroll(&f).await;
        f.at(59_000);
        let signed = f
            .sign_in(&json!({
                "username": "ops",
                "password": PASSWORD,
                "second_factor": {"totp": "287082"},
                "transport": "bearer"
            }))
            .await;

        let wrong = f
            .send(
                "POST",
                REAUTH_PATH,
                &[bearer(&signed)],
                Some(&json!({"password": "nope"})),
            )
            .await;
        let without = f
            .send(
                "POST",
                REAUTH_PATH,
                &[bearer(&signed)],
                Some(&json!({"password": PASSWORD})),
            )
            .await;

        assert_error(&wrong, ErrorCode::SignInFailed);
        assert_error(&without, ErrorCode::SecondFactorRequired);
        assert_eq!(f.current(&[bearer(&signed)]).await.status, 200);
    }

    #[tokio::test]
    async fn without_a_session_only_signing_in_answers() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let nothing: &[(&str, String)] = &[];
        let garbage = [("Authorization", "Bearer rks1_nope".to_owned())];
        let broken = b"POST /v1/session/reauth HTTP/1.1\r\nHost: rakitra\r\nContent-Type: application/json\r\nContent-Length: 1\r\n\r\n{";

        for headers in [nothing, &garbage[..]] {
            for (method, path, body) in [
                ("GET", SESSION_PATH, None),
                ("DELETE", SESSION_PATH, None),
                ("POST", REAUTH_PATH, Some(json!({"password": PASSWORD}))),
            ] {
                let answer = f.send(method, path, headers, body.as_ref()).await;
                assert_error(&answer, ErrorCode::Unauthorized);
                assert_eq!(answer.header("set-cookie"), None, "{method} {path}");
                assert_eq!(
                    answer.header("www-authenticate"),
                    Some(r#"Bearer realm="rakitra""#)
                );
            }
        }
        // The session is checked before the body is read: a body that
        // never comes is not waited for.
        assert_error(&f.raw(broken).await, ErrorCode::Unauthorized);
        let never = b"POST /v1/session/reauth HTTP/1.1\r\nHost: rakitra\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n";
        assert_error(&f.raw(never).await, ErrorCode::Unauthorized);
        // Two sessions at once are no session.
        let both = [
            bearer(&signed),
            ("Cookie", format!("{SESSION_COOKIE}=rks1_x")),
        ];
        assert_error(&f.current(&both).await, ErrorCode::BadRequest);
    }

    #[tokio::test]
    async fn a_reauth_body_must_be_one() {
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = bearer(&signed);

        let unknown = f
            .send(
                "POST",
                REAUTH_PATH,
                std::slice::from_ref(&auth),
                Some(&json!({"password": PASSWORD, "transport": "bearer"})),
            )
            .await;
        let plain = format!(
            "POST {REAUTH_PATH} HTTP/1.1\r\nHost: rakitra\r\n{}: {}\r\nContent-Length: 2\r\n\r\n{{}}",
            auth.0, auth.1
        );

        assert_error(&unknown, ErrorCode::BadRequest);
        assert_error(
            &f.raw(plain.as_bytes()).await,
            ErrorCode::UnsupportedMediaType,
        );
    }

    #[tokio::test]
    async fn a_sign_in_body_must_be_small_json_of_the_right_shape() {
        let f = fixture().await;
        let post = |headers: &str, body: &str| {
            format!(
                "POST {SESSION_PATH} HTTP/1.1\r\nHost: rakitra\r\n{headers}Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        let good =
            json!({"username": "ops", "password": PASSWORD, "transport": "bearer"}).to_string();
        let json = "Content-Type: application/json\r\n";

        for (headers, body, code) in [
            ("", good.as_str(), ErrorCode::UnsupportedMediaType),
            (
                "Content-Type: text/plain\r\n",
                good.as_str(),
                ErrorCode::UnsupportedMediaType,
            ),
            (
                "Content-Type: application/json\r\nContent-Type: application/json\r\n",
                good.as_str(),
                ErrorCode::UnsupportedMediaType,
            ),
            (
                "Content-Type: application/jsonp\r\n",
                good.as_str(),
                ErrorCode::UnsupportedMediaType,
            ),
            (json, "{", ErrorCode::BadRequest),
            (json, "", ErrorCode::BadRequest),
            (json, r#"{"username":"ops"}"#, ErrorCode::BadRequest),
            (
                json,
                r#"{"username":"ops","password":"x","transport":"bearer","admin":true}"#,
                ErrorCode::BadRequest,
            ),
        ] {
            let answer = f.raw(post(headers, body).as_bytes()).await;
            assert_error(&answer, code);
        }
        // Parameters of the media type do not matter.
        let charset = post("Content-Type: Application/JSON; charset=utf-8\r\n", &good);
        assert_eq!(f.raw(charset.as_bytes()).await.status, 200);
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused() {
        let f = fixture().await;
        let declared = format!(
            "POST {SESSION_PATH} HTTP/1.1\r\nHost: rakitra\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let chunk = "a".repeat(MAX_BODY_BYTES + 1);
        let chunked = format!(
            "POST {SESSION_PATH} HTTP/1.1\r\nHost: rakitra\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
            chunk.len()
        );

        assert_error(
            &f.raw(declared.as_bytes()).await,
            ErrorCode::PayloadTooLarge,
        );
        assert_error(&f.raw(chunked.as_bytes()).await, ErrorCode::PayloadTooLarge);
    }

    #[tokio::test]
    async fn sign_in_failures_answer_with_their_codes() {
        let log = rakitra_testkit::log::capture();

        let cases = [
            (
                not_signed_in(SignInError::Failed),
                401,
                None,
                ErrorCode::SignInFailed,
            ),
            (
                not_signed_in(SignInError::SecondFactorNeeded),
                401,
                None,
                ErrorCode::SecondFactorRequired,
            ),
            (
                not_signed_in(SignInError::Busy),
                429,
                Some("1"),
                ErrorCode::TooManyRequests,
            ),
            (
                not_signed_in(SignInError::Throttled(RetryAfter::new(1_500))),
                429,
                Some("2"),
                ErrorCode::TooManyRequests,
            ),
            (
                not_signed_in(SignInError::Internal(anyhow::anyhow!("disk on fire"))),
                500,
                None,
                ErrorCode::Internal,
            ),
        ];

        for (response, status, retry, code) in cases {
            let (got_status, got_retry, body) = parts(response).await;
            assert_eq!(
                (got_status, got_retry.as_deref(), body),
                (status, retry, error_json(code))
            );
        }
        assert!(
            log.text()
                .contains(r#"signing in failed error="disk on fire""#),
            "{}",
            log.text()
        );
    }

    #[tokio::test]
    async fn session_failures_answer_with_their_codes() {
        let log = rakitra_testkit::log::capture();

        let cases = [
            (
                unauthenticated(&AuthError::Missing),
                ErrorCode::Unauthorized,
            ),
            (
                unauthenticated(&AuthError::Invalid),
                ErrorCode::Unauthorized,
            ),
            (
                unauthenticated(&AuthError::Ambiguous),
                ErrorCode::BadRequest,
            ),
            (unauthenticated(&AuthError::Csrf), ErrorCode::CsrfFailed),
            (
                unauthenticated(&AuthError::Database(DbError::Closed)),
                ErrorCode::Internal,
            ),
            (
                denied(crate::access::Denied::SignInRequired),
                ErrorCode::Unauthorized,
            ),
            (
                denied(crate::access::Denied::ReauthRequired),
                ErrorCode::ReauthRequired,
            ),
            (
                denied(crate::access::Denied::Forbidden),
                ErrorCode::Forbidden,
            ),
        ];

        for (response, code) in cases {
            let (status, _, body) = parts(response).await;
            assert_eq!((status, body), (code.status(), error_json(code)));
        }
        assert!(
            log.text()
                .contains("reading a request's session failed error=the database is closed"),
            "{}",
            log.text()
        );
    }
}
