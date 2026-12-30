//! Sessions as `rakitrad` uses them (step 2.2, ADR 0009,
//! `docs/04-security.md`): how long one lasts, how a request carries it,
//! and the CSRF check for the browser.
//!
//! A request carries its session in exactly one way:
//!
//! - `Authorization: Bearer rks1_…`, for the CLI. The browser never sends
//!   it by itself, so it needs no CSRF token.
//! - The cookie `__Host-rakitra-session`, for the browser. A request that
//!   may change state (any method but `GET`, `HEAD` and `OPTIONS`) also
//!   carries the session's CSRF token in `X-CSRF-Token`.
//!
//! A request with both, with the cookie twice, or with the header twice is
//! refused: no rule decides which one wins, so none can be gamed.

use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::{HeaderMap, Method};
use rakitra_auth::{ApiToken, SessionToken};
use rakitra_db::{Database, DbError, Session, SessionTime};
use secrecy::{ExposeSecret, SecretString};

/// A session unused this long ends: 30 minutes.
pub const IDLE_TIMEOUT_MS: i64 = 30 * 60 * 1000;

/// A session ends this long after it opened, however much it is used: 12
/// hours.
pub const ABSOLUTE_TIMEOUT_MS: i64 = 12 * 60 * 60 * 1000;

/// Sensitive actions are allowed this long after signing in or
/// re-authenticating: 10 minutes.
pub const SUDO_WINDOW_MS: i64 = 10 * 60 * 1000;

// Sudo mode must end before a session can idle out: a change of
// credentials checks only sudo mode when it is written (`rakitra_db::Keep`).
const _: () = assert!(SUDO_WINDOW_MS < IDLE_TIMEOUT_MS);

/// The session cookie's name. `__Host-` makes the browser keep it only
/// when it was set over HTTPS, for `/`, and without a `Domain`.
pub use rakitra_api::SESSION_COOKIE;

/// The header that carries the CSRF token.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// The session time at `now_unix_ms`, with the idle timeout.
#[must_use]
pub fn time(now_unix_ms: i64) -> SessionTime {
    SessionTime {
        now_unix_ms,
        idle_timeout_ms: IDLE_TIMEOUT_MS,
    }
}

/// Why a request has no session to act with.
#[derive(Debug)]
#[non_exhaustive]
pub enum AuthError {
    /// It carries none.
    Missing,
    /// It carries its session in more than one way, or one way twice.
    Ambiguous,
    /// What it carries is no session, or one that ended or was revoked.
    Invalid,
    /// A cookie request that may change state without the session's CSRF
    /// token.
    Csrf,
    /// The database failed.
    Database(DbError),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "no session",
            Self::Ambiguous => "a session is carried in more than one way",
            Self::Invalid => "the session is unknown or has ended",
            Self::Csrf => "the CSRF token is missing or wrong",
            Self::Database(_) => "reading the session failed",
        })
    }
}

impl std::error::Error for AuthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

/// A request's session, and the token it came with.
#[derive(Debug)]
pub struct Authenticated {
    /// The session, with its user.
    pub session: Session,
    /// Its token, to give the CSRF token again or to sign out.
    pub token: SessionToken,
    /// Whether it came in the cookie.
    pub by_cookie: bool,
}

/// The session `headers` carry for a `method` request at `now_unix_ms`.
///
/// # Errors
///
/// [`AuthError`] naming why there is none to act with.
pub async fn authenticate(
    database: &Database,
    method: &Method,
    headers: &HeaderMap,
    now_unix_ms: i64,
) -> Result<Authenticated, AuthError> {
    let (text, by_cookie) = match (bearer(headers)?, cookie(headers)?) {
        (Some(_), Some(_)) => return Err(AuthError::Ambiguous),
        (Some(text), None) => (text, false),
        (None, Some(text)) => (text, true),
        (None, None) => return Err(AuthError::Missing),
    };
    let token = SessionToken::parse(&text).ok_or(AuthError::Invalid)?;
    // The CSRF token before the session: looking the session up records a
    // use, which a refused request must not do.
    if by_cookie && !safe(method) {
        let mut sent = headers.get_all(CSRF_HEADER).iter();
        let (Some(csrf), None) = (sent.next(), sent.next()) else {
            return Err(AuthError::Csrf);
        };
        if !token.csrf_matches(&secret(csrf.as_bytes())) {
            return Err(AuthError::Csrf);
        }
    }
    let session = database
        .session(token.hash(), time(now_unix_ms))
        .await
        .map_err(AuthError::Database)?
        .ok_or(AuthError::Invalid)?;
    Ok(Authenticated {
        session,
        token,
        by_cookie,
    })
}

/// The API token a request carries, if its bearer token claims to be one
/// (ADR 0059). A token is never read from the cookie.
///
/// # Errors
///
/// [`AuthError::Ambiguous`] when the request carries another credential
/// too, and [`AuthError::Invalid`] for a token that does not parse.
pub(crate) fn api_token(headers: &HeaderMap) -> Result<Option<ApiToken>, AuthError> {
    let Some(text) = bearer(headers)?.filter(ApiToken::is_one) else {
        return Ok(None);
    };
    if cookie(headers)?.is_some() {
        return Err(AuthError::Ambiguous);
    }
    ApiToken::parse(&text).map(Some).ok_or(AuthError::Invalid)
}

/// Whether `method` must not change state.
fn safe(method: &Method) -> bool {
    [Method::GET, Method::HEAD, Method::OPTIONS].contains(method)
}

/// The bearer token in `Authorization`, if any. Another scheme, such as
/// the Basic auth of a proxy in front of the panel, is not ours and carries
/// no session; two bearer tokens are ambiguous.
fn bearer(headers: &HeaderMap) -> Result<Option<SecretString>, AuthError> {
    let mut found = None;
    for value in &headers.get_all(AUTHORIZATION) {
        let bytes = value.as_bytes();
        let Some(token) = bytes
            .get(..7)
            .filter(|scheme| scheme.eq_ignore_ascii_case(b"bearer "))
            .and_then(|_| bytes.get(7..))
        else {
            continue;
        };
        if found.is_some() {
            return Err(AuthError::Ambiguous);
        }
        found = Some(secret(token.trim_ascii()));
    }
    Ok(found)
}

/// The session cookie, if any, among every `Cookie` header. The header is
/// read as bytes, pair by pair: another site's cookie with bytes that are
/// not ASCII (sent along when it is set for a parent domain) must not hide
/// ours.
fn cookie(headers: &HeaderMap) -> Result<Option<SecretString>, AuthError> {
    let mut found = None;
    for value in &headers.get_all(COOKIE) {
        for pair in value.as_bytes().split(|&byte| byte == b';') {
            let Some(at) = pair.iter().position(|&byte| byte == b'=') else {
                continue;
            };
            let (name, value) = pair.split_at(at);
            if name.trim_ascii() != SESSION_COOKIE.as_bytes() {
                continue;
            }
            if found.is_some() {
                return Err(AuthError::Ambiguous);
            }
            found = Some(secret(value.get(1..).unwrap_or_default().trim_ascii()));
        }
    }
    Ok(found)
}

/// Whether `headers` carry the session cookie, whatever its value.
#[must_use]
pub fn carries_cookie(headers: &HeaderMap) -> bool {
    !matches!(cookie(headers), Ok(None))
}

/// `bytes` as a secret. A token is ASCII, so anything else becomes text no
/// token matches.
fn secret(bytes: &[u8]) -> SecretString {
    SecretString::from(String::from_utf8_lossy(bytes).into_owned())
}

/// The attributes every session cookie carries.
const COOKIE_ATTRIBUTES: &str = "; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=";

/// The `Set-Cookie` value that hands `token` to the browser until the
/// session's absolute end, `expires_at_unix_ms`. It is built in one buffer
/// sized up front, so no copy of the token is left behind by a regrowth.
#[must_use]
pub fn session_cookie(
    token: &SessionToken,
    now_unix_ms: i64,
    expires_at_unix_ms: i64,
) -> SecretString {
    let max_age = expires_at_unix_ms
        .saturating_sub(now_unix_ms)
        .max(0)
        .div_euclid(1000)
        .to_string();
    let token = token.to_text();
    let token = token.expose_secret();
    let mut cookie = String::with_capacity(
        [SESSION_COOKIE, "=", token, COOKIE_ATTRIBUTES, &max_age]
            .iter()
            .map(|part| part.len())
            .sum(),
    );
    cookie.push_str(SESSION_COOKIE);
    cookie.push('=');
    cookie.push_str(token);
    cookie.push_str(COOKIE_ATTRIBUTES);
    cookie.push_str(&max_age);
    SecretString::from(cookie)
}

/// The `Set-Cookie` value that makes the browser drop the session cookie.
pub const CLEAR_COOKIE: &str =
    "__Host-rakitra-session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0";

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    use std::sync::OnceLock;

    use axum::http::HeaderValue;
    use rakitra_auth::{NewPassword, PasswordHash};
    use rakitra_db::{Actor, NewSession, Role, SignInProof, UserAgent};

    const NOW: i64 = 1_796_947_200_000;

    struct Fixture {
        _dir: tempfile::TempDir,
        db: Database,
        token: SessionToken,
        session: Session,
    }

    fn hash() -> PasswordHash {
        static HASH: OnceLock<PasswordHash> = OnceLock::new();
        HASH.get_or_init(|| {
            let password = SecretString::from("correct horse battery".to_owned());
            PasswordHash::new(&NewPassword::new(&password).unwrap()).unwrap()
        })
        .clone()
    }

    /// A database with `ops` signed in at `NOW`.
    async fn fixture() -> Fixture {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("data")).unwrap();
        let actor = Actor::new("ops", "socket").unwrap();
        let user = db
            .create_user(&actor, &"ops".parse().unwrap(), Role::Owner, &hash())
            .await
            .unwrap();
        let token = SessionToken::generate().unwrap();
        let new = NewSession {
            token: token.hash(),
            at_unix_ms: NOW,
            expires_at_unix_ms: NOW + ABSOLUTE_TIMEOUT_MS,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: None,
            user_agent: UserAgent::lossy("test"),
        };
        let session = db
            .sign_in_with(&actor, user.id, &hash(), SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
        Fixture {
            _dir: dir,
            db,
            token,
            session,
        }
    }

    fn text(token: &SessionToken) -> String {
        token.to_text().expose_secret().to_owned()
    }

    fn headers(pairs: &[(&'static str, String)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn bearer_of(f: &Fixture) -> (&'static str, String) {
        ("authorization", format!("Bearer {}", text(&f.token)))
    }

    fn cookie_of(f: &Fixture) -> (&'static str, String) {
        (
            "cookie",
            format!("theme=dark; {SESSION_COOKIE}={}", text(&f.token)),
        )
    }

    fn csrf_of(f: &Fixture) -> (&'static str, String) {
        (CSRF_HEADER, f.token.csrf().expose_secret().to_owned())
    }

    async fn auth(
        f: &Fixture,
        method: Method,
        pairs: &[(&'static str, String)],
    ) -> Result<Authenticated, AuthError> {
        authenticate(&f.db, &method, &headers(pairs), NOW + 1).await
    }

    #[tokio::test]
    async fn a_bearer_token_authenticates_any_method_without_csrf() {
        let f = fixture().await;

        for method in [Method::GET, Method::POST, Method::DELETE] {
            let found = auth(&f, method, &[bearer_of(&f)]).await.unwrap();
            assert_eq!(found.session, f.session);
            assert!(!found.by_cookie);
            assert_eq!(found.token.hash().as_bytes(), f.token.hash().as_bytes());
        }
        // The scheme is read in any case, as RFC 9110 has it.
        let lower = ("authorization", format!("bearer {}", text(&f.token)));
        assert!(auth(&f, Method::POST, &[lower]).await.is_ok());
    }

    #[tokio::test]
    async fn a_cookie_authenticates_reads_alone_and_writes_with_csrf() {
        let f = fixture().await;

        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            let found = auth(&f, method, &[cookie_of(&f)]).await.unwrap();
            assert!(found.by_cookie);
            assert_eq!(found.session, f.session);
        }
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            let refused = auth(&f, method.clone(), &[cookie_of(&f)]).await;
            assert!(matches!(refused, Err(AuthError::Csrf)), "{method}");
            let found = auth(&f, method, &[cookie_of(&f), csrf_of(&f)]).await;
            assert!(found.unwrap().by_cookie);
        }
    }

    #[tokio::test]
    async fn a_wrong_or_doubled_csrf_token_is_refused() {
        let f = fixture().await;
        let other = SessionToken::generate().unwrap();
        let wrong = (CSRF_HEADER, other.csrf().expose_secret().to_owned());
        let not_text = HeaderValue::from_bytes(b"\xff").unwrap();
        let mut binary = headers(&[cookie_of(&f)]);
        binary.append(CSRF_HEADER, not_text);

        let cases = [
            auth(&f, Method::POST, &[cookie_of(&f), wrong]).await,
            auth(&f, Method::POST, &[cookie_of(&f), csrf_of(&f), csrf_of(&f)]).await,
            authenticate(&f.db, &Method::POST, &binary, NOW + 1).await,
        ];

        for refused in cases {
            assert!(matches!(refused, Err(AuthError::Csrf)), "{refused:?}");
        }
    }

    #[tokio::test]
    async fn a_session_carried_two_ways_or_twice_is_refused() {
        let f = fixture().await;
        let cookie = format!("{SESSION_COOKIE}={}", text(&f.token));

        let cases = [
            auth(&f, Method::GET, &[bearer_of(&f), cookie_of(&f)]).await,
            auth(&f, Method::GET, &[bearer_of(&f), bearer_of(&f)]).await,
            auth(
                &f,
                Method::GET,
                &[("cookie", format!("{cookie}; {cookie}"))],
            )
            .await,
            auth(&f, Method::GET, &[cookie_of(&f), ("cookie", cookie)]).await,
        ];

        for refused in cases {
            assert!(matches!(refused, Err(AuthError::Ambiguous)), "{refused:?}");
        }
    }

    #[tokio::test]
    async fn nothing_or_something_else_is_no_session() {
        let f = fixture().await;
        let other = SessionToken::generate().unwrap();
        let header = |name, value: &[u8]| {
            let mut map = HeaderMap::new();
            map.append(name, HeaderValue::from_bytes(value).unwrap());
            map
        };
        let db = &f.db;
        let get =
            |map: HeaderMap| async move { authenticate(db, &Method::GET, &map, NOW + 1).await };

        let missing = [
            auth(&f, Method::GET, &[]).await,
            get(header(COOKIE, b"theme=dark; bare; =x")).await,
            get(header(
                COOKIE,
                format!("rakitra-session={}", text(&f.token)).as_bytes(),
            ))
            .await,
            get(header(COOKIE, b"a=\xff")).await,
            // Another scheme, or none, is not a bearer token.
            get(header(
                AUTHORIZATION,
                format!("Basic {}", text(&f.token)).as_bytes(),
            ))
            .await,
            get(header(AUTHORIZATION, b"Bearer")).await,
            get(header(AUTHORIZATION, b"")).await,
        ];
        let invalid = [
            get(header(AUTHORIZATION, b"Bearer rks1_nope")).await,
            get(header(
                AUTHORIZATION,
                format!("Bearer {}", text(&other)).as_bytes(),
            ))
            .await,
            get(header(AUTHORIZATION, b"Bearer \xff")).await,
            get(header(COOKIE, format!("{SESSION_COOKIE}=x").as_bytes())).await,
            get(header(COOKIE, format!("{SESSION_COOKIE}=").as_bytes())).await,
        ];

        for refused in missing {
            assert!(matches!(refused, Err(AuthError::Missing)), "{refused:?}");
        }
        for refused in invalid {
            assert!(matches!(refused, Err(AuthError::Invalid)), "{refused:?}");
        }
    }

    #[tokio::test]
    async fn other_cookies_and_other_schemes_do_not_hide_the_session() {
        let f = fixture().await;
        let mut map = HeaderMap::new();
        let cookie = format!("x=Jos\u{e9}; {SESSION_COOKIE}={} ;y=1", text(&f.token));
        map.append(COOKIE, HeaderValue::from_bytes(cookie.as_bytes()).unwrap());
        map.append(
            AUTHORIZATION,
            HeaderValue::from_static("Basic b3BzOnNlY3JldA=="),
        );

        let found = authenticate(&f.db, &Method::GET, &map, NOW + 1)
            .await
            .unwrap();

        assert!(found.by_cookie);
        assert_eq!(found.session, f.session);
    }

    #[tokio::test]
    async fn a_missing_csrf_token_is_refused_before_the_session_is_used() {
        let f = fixture().await;
        let later = NOW + rakitra_db::TOUCH_EVERY_MS + 1;

        let refused = authenticate(&f.db, &Method::POST, &headers(&[cookie_of(&f)]), later).await;
        let ended = authenticate(
            &f.db,
            &Method::POST,
            &headers(&[cookie_of(&f)]),
            NOW + IDLE_TIMEOUT_MS,
        )
        .await;

        assert!(matches!(refused, Err(AuthError::Csrf)), "{refused:?}");
        assert!(matches!(ended, Err(AuthError::Csrf)), "{ended:?}");
        let found = f.db.sessions(f.session.user.id, time(later)).await.unwrap();
        assert_eq!(found, std::slice::from_ref(&f.session));
    }

    #[tokio::test]
    async fn an_ended_or_revoked_session_is_no_session() {
        let f = fixture().await;
        let idle = authenticate(
            &f.db,
            &Method::GET,
            &headers(&[bearer_of(&f)]),
            NOW + IDLE_TIMEOUT_MS,
        )
        .await;
        assert!(matches!(idle, Err(AuthError::Invalid)), "{idle:?}");

        let actor = Actor::new("ops", "socket").unwrap();
        f.db.sign_out(&actor, &f.session, NOW + 1).await.unwrap();
        let revoked = auth(&f, Method::GET, &[bearer_of(&f)]).await;
        assert!(matches!(revoked, Err(AuthError::Invalid)), "{revoked:?}");
    }

    #[tokio::test]
    async fn a_database_failure_is_reported_as_such() {
        let f = fixture().await;
        f.db.clone().close().await.unwrap();

        let failed = auth(&f, Method::GET, &[bearer_of(&f)]).await.unwrap_err();

        assert!(matches!(failed, AuthError::Database(_)));
        assert_eq!(failed.to_string(), "reading the session failed");
        assert!(std::error::Error::source(&failed).is_some());
    }

    #[test]
    fn errors_say_what_happened() {
        for (error, text) in [
            (AuthError::Missing, "no session"),
            (
                AuthError::Ambiguous,
                "a session is carried in more than one way",
            ),
            (AuthError::Invalid, "the session is unknown or has ended"),
            (AuthError::Csrf, "the CSRF token is missing or wrong"),
        ] {
            assert_eq!(error.to_string(), text);
            assert!(std::error::Error::source(&error).is_none());
        }
    }

    #[test]
    fn the_cookie_is_host_only_secure_http_only_strict_and_ends_with_the_session() {
        let token = SessionToken::generate().unwrap();

        let cookie = session_cookie(&token, NOW, NOW + ABSOLUTE_TIMEOUT_MS);

        assert_eq!(
            cookie.expose_secret(),
            format!(
                "__Host-rakitra-session={}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=43200",
                text(&token)
            )
        );
        let late = session_cookie(&token, NOW + 1, NOW);
        assert!(late.expose_secret().ends_with("; Max-Age=0"));
        let rounded = session_cookie(&token, NOW, NOW + 1_999);
        assert!(rounded.expose_secret().ends_with("; Max-Age=1"));
        assert_eq!(
            CLEAR_COOKIE,
            "__Host-rakitra-session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
        );
    }

    #[test]
    fn the_session_time_carries_the_idle_timeout() {
        assert_eq!(
            time(NOW),
            SessionTime {
                now_unix_ms: NOW,
                idle_timeout_ms: IDLE_TIMEOUT_MS
            }
        );
    }

    #[test]
    fn a_session_cookie_is_seen_whatever_its_value() {
        let carries = |pairs: &[(&'static str, String)]| carries_cookie(&headers(pairs));

        assert!(!carries(&[]));
        assert!(!carries(&[("cookie", "theme=dark".to_owned())]));
        assert!(!carries(&[("authorization", "Bearer rks1_x".to_owned())]));
        assert!(carries(&[("cookie", format!("{SESSION_COOKIE}=junk"))]));
        assert!(carries(&[("cookie", format!("{SESSION_COOKIE}="))]));
        // Twice is ambiguous, and still a cookie to drop.
        assert!(carries(&[(
            "cookie",
            format!("{SESSION_COOKIE}=a; {SESSION_COOKIE}=b")
        )]));
    }

    #[test]
    fn the_timeouts_are_the_documented_ones() {
        // docs/04-security.md: 30 minutes idle, 12 hours in all, and a
        // sudo window of 10 minutes.
        assert_eq!(IDLE_TIMEOUT_MS, 1_800_000);
        assert_eq!(ABSOLUTE_TIMEOUT_MS, 43_200_000);
        assert_eq!(SUDO_WINDOW_MS, 600_000);
    }
}
