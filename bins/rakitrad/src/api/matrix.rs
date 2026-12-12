//! The authorization matrix (docs/dev/testing.md#matriks-otorisasi): every
//! operation of the `OpenAPI` document, sent by every kind of caller, must
//! answer what `docs/api/authorization.md` says. An operation without a
//! row there, or a row for one the document lacks, fails the test.
//!
//! What a cell says is whether the caller got through: `ok` for any answer
//! but 401 and 403, otherwise the error code. Ids in paths are fresh, so a
//! caller who gets through usually meets a 404 or, with a body of `{}`, a
//! 400; that is still `ok` here, since the matrix is about who may ask.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Request;
use rakitra_api::{ErrorBody, SESSION_COOKIE, openapi};
use rakitra_auth::SessionToken;
use rakitra_core::SessionId;
use rakitra_crypto::{KeyId, Keyring, MasterKey};
use rakitra_db::{Actor, NewSession, Role, SignInProof, User, UserAgent};
use secrecy::ExposeSecret;

use super::{App, router};
use crate::access::Peer;
use crate::login::tests::hash;
use crate::server::tests::{Answer, Running, exchange, settings, start_with};
use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS};

/// The committed table.
const TABLE: &str = include_str!("../../../../docs/api/authorization.md");

/// When the requests are sent.
const NOW: i64 = 1_796_947_200_000;

/// A test-only header that makes the request come from root.
const AS_ROOT: &str = "x-test-as-root";

/// The kinds of caller, in the table's column order.
const CALLERS: [Caller; 8] = [
    Caller::Nobody,
    Caller::Expired,
    Caller::Revoked,
    Caller::Root,
    Caller::Bearer,
    Caller::OutsideSudo,
    Caller::Cookie,
    Caller::CookieWithoutCsrf,
];

/// Who sends a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Caller {
    /// No session, from a user who is not root.
    Nobody,
    /// The bearer token of a session past its absolute timeout.
    Expired,
    /// The bearer token of a revoked session.
    Revoked,
    /// Root on the socket, without a session (ADR 0009).
    Root,
    /// An owner's bearer token, in sudo mode.
    Bearer,
    /// An owner's bearer token, outside sudo mode.
    OutsideSudo,
    /// An owner's session cookie with its CSRF token, in sudo mode.
    Cookie,
    /// An owner's session cookie without its CSRF token, in sudo mode.
    CookieWithoutCsrf,
}

impl Caller {
    /// Its column heading in the table.
    const fn heading(self) -> &'static str {
        match self {
            Self::Nobody => "tanpa sesi",
            Self::Expired => "sesi kedaluwarsa",
            Self::Revoked => "sesi dicabut",
            Self::Root => "root tanpa sesi",
            Self::Bearer => "bearer",
            Self::OutsideSudo => "bearer tanpa sudo",
            Self::Cookie => "cookie",
            Self::CookieWithoutCsrf => "cookie tanpa CSRF",
        }
    }
}

/// An operation: its method, in capitals, and its path.
type Operation = (String, String);

/// The rows of the committed table, by operation.
fn expected() -> BTreeMap<Operation, Vec<String>> {
    let mut lines = TABLE
        .lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().trim_matches('`').to_owned())
                .collect::<Vec<_>>()
        });
    let heading = lines.next().expect("the table has a heading");
    let mut columns = vec!["Method".to_owned(), "Path".to_owned()];
    columns.extend(CALLERS.iter().map(|caller| caller.heading().to_owned()));
    assert_eq!(heading, columns, "the table's columns");
    lines
        .skip(1)
        .map(|mut cells| {
            assert_eq!(cells.len(), columns.len(), "{cells:?}");
            let rest = cells.split_off(2);
            ((cells[0].clone(), cells[1].clone()), rest)
        })
        .collect()
}

/// Every operation of the `OpenAPI` document.
fn documented() -> BTreeSet<Operation> {
    let document = serde_json::to_value(openapi()).unwrap();
    let mut operations = BTreeSet::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        for method in item.as_object().unwrap().keys() {
            operations.insert((method.to_uppercase(), path.clone()));
        }
    }
    operations
}

/// rakitrad serving with the owner `ops`, where a request carrying
/// [`AS_ROOT`] comes from root.
async fn serving() -> (Running, User, Arc<Keyring>) {
    let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
    let keyring = Arc::new(Keyring::new([key]).unwrap());
    let keys = Arc::clone(&keyring);
    let running = start_with(settings(), |database| {
        let app = App::new(database, keys, Arc::new(|| NOW));
        router(app, Duration::from_secs(30)).layer(axum::middleware::map_request(
            |mut request: Request| async move {
                if request.headers().contains_key(AS_ROOT) {
                    request.extensions_mut().insert(Peer::new(0));
                }
                request
            },
        ))
    });
    let actor = Actor::new("owner", "socket").unwrap();
    let user = running
        .database
        .create_user(&actor, &"ops".parse().unwrap(), Role::Owner, &hash())
        .await
        .unwrap();
    (running, user, keyring)
}

/// A new session of `user` from `at`, in sudo mode or not; its token and
/// id.
async fn session(running: &Running, user: &User, at: i64, sudo: bool) -> (SessionToken, SessionId) {
    let token = SessionToken::generate().unwrap();
    let new = NewSession {
        token: token.hash(),
        at_unix_ms: at,
        expires_at_unix_ms: at.saturating_add(ABSOLUTE_TIMEOUT_MS),
        idle_timeout_ms: IDLE_TIMEOUT_MS,
        sudo_until_unix_ms: sudo.then_some(at.saturating_add(SUDO_WINDOW_MS)),
        user_agent: UserAgent::lossy("matrix"),
    };
    let actor = Actor::new("ops", "socket").unwrap();
    let opened = running
        .database
        .sign_in_with(&actor, user.id, SignInProof::Password, new)
        .await
        .unwrap()
        .unwrap();
    (token, opened.id)
}

/// The headers `caller` sends.
async fn headers(running: &Running, user: &User, caller: Caller) -> Vec<(String, String)> {
    let bearer = |token: &SessionToken| {
        (
            "Authorization".to_owned(),
            format!("Bearer {}", token.to_text().expose_secret()),
        )
    };
    match caller {
        Caller::Nobody => Vec::new(),
        Caller::Root => vec![(AS_ROOT.to_owned(), "1".to_owned())],
        Caller::Expired => {
            let (token, _) = session(running, user, NOW - ABSOLUTE_TIMEOUT_MS - 1, false).await;
            vec![bearer(&token)]
        }
        Caller::Revoked => {
            let (token, _) = session(running, user, NOW, true).await;
            let actor = Actor::new("ops", "socket").unwrap();
            running
                .database
                .revoke_sessions(&actor, user.id, None, NOW)
                .await
                .unwrap();
            vec![bearer(&token)]
        }
        Caller::Bearer => vec![bearer(&session(running, user, NOW, true).await.0)],
        Caller::OutsideSudo => vec![bearer(&session(running, user, NOW, false).await.0)],
        Caller::Cookie | Caller::CookieWithoutCsrf => {
            let (token, _) = session(running, user, NOW, true).await;
            let mut sent = vec![(
                "Cookie".to_owned(),
                format!("{SESSION_COOKIE}={}", token.to_text().expose_secret()),
            )];
            if caller == Caller::Cookie {
                sent.push((
                    "X-CSRF-Token".to_owned(),
                    token.csrf().expose_secret().to_owned(),
                ));
            }
            sent
        }
    }
}

/// What `caller` gets for `operation`: `ok`, or the code of a 401 or 403.
async fn outcome(running: &Running, user: &User, operation: &Operation, caller: Caller) -> String {
    let (method, path) = operation;
    let target = path
        .replace("{id}", &SessionId::generate().to_string())
        .replace("{name}", "TOKEN");
    let mut raw = format!("{method} {target} HTTP/1.1\r\nHost: rakitrad\r\n");
    for (name, value) in headers(running, user, caller).await {
        write!(raw, "{name}: {value}\r\n").unwrap();
    }
    if ["POST", "PUT", "PATCH"].contains(&method.as_str()) {
        raw.push_str("Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{}");
    } else {
        raw.push_str("\r\n");
    }
    let answer: Answer = exchange(&running.path, raw.as_bytes()).await.unwrap();
    if [401, 403].contains(&answer.status) {
        let body: ErrorBody = serde_json::from_str(&answer.body).unwrap();
        body.error.code.as_str().to_owned()
    } else {
        "ok".to_owned()
    }
}

/// `operation` and its cells as a row of the table.
fn row((method, path): &Operation, cells: &[String]) -> String {
    format!("| {method} | `{path}` | {} |", cells.join(" | "))
}

#[tokio::test]
async fn every_operation_answers_every_caller_as_the_table_says() {
    let _turn = crate::login::tests::TURN.lock().await;
    let expected = expected();
    let documented = documented();
    let listed: BTreeSet<Operation> = expected.keys().cloned().collect();
    let (running, user, _keyring) = serving().await;

    let mut actual = BTreeMap::new();
    for operation in &documented {
        let mut cells = Vec::new();
        for caller in CALLERS {
            cells.push(outcome(&running, &user, operation, caller).await);
        }
        actual.insert(operation.clone(), cells);
    }

    let missing: Vec<String> = documented
        .difference(&listed)
        .map(|operation| row(operation, &actual[operation]))
        .collect();
    let extra: Vec<&Operation> = listed.difference(&documented).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "docs/api/authorization.md lacks rows for:\n{}\nand has rows for what the API does not \
         document: {extra:?}",
        missing.join("\n")
    );
    let wrong: Vec<String> = actual
        .iter()
        .filter(|(operation, cells)| expected[*operation] != **cells)
        .map(|(operation, cells)| {
            format!(
                "expected {}\nanswered {}",
                row(operation, &expected[operation]),
                row(operation, cells)
            )
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_table_has_one_row_per_operation_and_only_known_cells() {
    let known = [
        "ok",
        "unauthorized",
        "csrf_failed",
        "reauth_required",
        "forbidden",
    ];
    let rows = TABLE
        .lines()
        .filter(|line| {
            line.starts_with("| GET") || line.starts_with("| P") || line.starts_with("| DELETE")
        })
        .count();

    let expected = expected();

    assert_eq!(rows, expected.len(), "an operation is listed twice");
    for cells in expected.values() {
        for cell in cells {
            assert!(known.contains(&cell.as_str()), "unknown cell {cell}");
        }
    }
}
