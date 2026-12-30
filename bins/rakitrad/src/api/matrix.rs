//! The authorization matrix (docs/dev/testing.md#matriks-otorisasi): every
//! operation of the `OpenAPI` document, sent by every kind of caller, must
//! answer what `docs/api/authorization.md` says. An operation without a
//! row there, or a row for one the document lacks, fails the test.
//!
//! What a cell says is whether the caller got through: `ok` for any answer
//! but 401 and 403, otherwise the error code. Ids in paths are fresh, so a
//! caller who gets through usually meets a 404 or, with a body of `{}`, a
//! 400; that is still `ok` here, since the matrix is about who may ask.
//!
//! The member columns (ADR 0058) need real ids: each of their cells gets a
//! project of its own with what the path names in it. A member whose grant
//! is elsewhere must be answered `not_found`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::extract::Request;
use rakitra_api::{ErrorBody, SESSION_COOKIE, openapi};
use rakitra_auth::SessionToken;
use rakitra_core::{AppRuntime, DatabaseEngine, DatabaseRuntime, SessionId};
use rakitra_crypto::{KeyId, Keyring, MasterKey};
use rakitra_db::{
    Actor, DeploymentKind, GrantRole, NewApp, NewDatabase, NewSession, Role, Scope, ServerRole,
    SignInProof, User, UserAgent,
};
use secrecy::ExposeSecret;

use super::{App, router};
use crate::access::Peer;
use crate::login::tests::hash;
use crate::server::tests::{Answer, Running, exchange, settings, start_with};

/// A minute, in milliseconds.
const MINUTE_MS: i64 = 60_000;
use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS};

/// The committed table.
const TABLE: &str = include_str!("../../../../docs/api/authorization.md");

/// When the requests are sent.
const NOW: i64 = 1_796_947_200_000;

/// A test-only header that makes the request come from root.
const AS_ROOT: &str = "x-test-as-root";

/// The kinds of caller, in the table's column order.
const CALLERS: [Caller; 12] = [
    Caller::Nobody,
    Caller::Expired,
    Caller::Revoked,
    Caller::Root,
    Caller::Bearer,
    Caller::OutsideSudo,
    Caller::Cookie,
    Caller::CookieWithoutCsrf,
    Caller::Member(Member::Viewer),
    Caller::Member(Member::Developer),
    Caller::Member(Member::Admin),
    Caller::Member(Member::Elsewhere),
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
    /// A member's bearer token, in sudo mode.
    Member(Member),
}

/// The members, by the grant they hold where the request goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Member {
    Viewer,
    Developer,
    Admin,
    /// `admin`, on another project only.
    Elsewhere,
}

impl Member {
    const fn username(self) -> &'static str {
        match self {
            Self::Viewer => "vera",
            Self::Developer => "dani",
            Self::Admin => "adi",
            Self::Elsewhere => "elle",
        }
    }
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
            Self::Member(Member::Viewer) => "viewer",
            Self::Member(Member::Developer) => "developer",
            Self::Member(Member::Admin) => "admin",
            Self::Member(Member::Elsewhere) => "other project",
        }
    }
}

/// An operation: its method, in capitals, and its path.
type Operation = (String, String);

/// The cells of a table line.
fn cells(line: &str) -> Vec<String> {
    line.trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().trim_matches('`').to_owned())
        .collect()
}

/// The rows of the matrix: the block of table lines that starts at its
/// heading, whatever else the file holds. Any table before or after it is
/// not the matrix.
fn rows() -> Vec<Vec<String>> {
    let mut columns = vec!["Method".to_owned(), "Path".to_owned()];
    columns.extend(CALLERS.iter().map(|caller| caller.heading().to_owned()));
    let mut lines = TABLE
        .lines()
        .skip_while(|line| !line.starts_with('|') || cells(line) != columns)
        .take_while(|line| line.starts_with('|'));
    assert!(lines.next().is_some(), "the matrix's heading is missing");
    lines
        .skip(1)
        .map(|line| {
            let row = cells(line);
            assert_eq!(row.len(), columns.len(), "{row:?}");
            row
        })
        .collect()
}

/// The rows of the matrix, by operation.
fn expected() -> BTreeMap<Operation, Vec<String>> {
    rows()
        .into_iter()
        .map(|mut row| {
            let rest = row.split_off(2);
            ((row[0].clone(), row[1].clone()), rest)
        })
        .collect()
}

/// Every operation of the `OpenAPI` document.
fn documented() -> BTreeSet<Operation> {
    let document = serde_json::to_value(openapi()).unwrap();
    let mut operations = BTreeSet::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        // A path item may also hold parameters, a summary and the like.
        for method in item.as_object().unwrap().keys().filter(|key| {
            [
                "get", "put", "post", "delete", "patch", "head", "options", "trace",
            ]
            .contains(&key.as_str())
        }) {
            operations.insert((method.to_uppercase(), path.clone()));
        }
    }
    operations
}

/// rakitrad serving, and the owner `ops`.
struct Server {
    running: Running,
    user: User,
    members: Vec<(Member, User)>,
    main: rakitra_core::ServerId,
}

/// rakitrad serving with the owner `ops`, where a request carrying
/// [`AS_ROOT`] comes from root and any other from uid 1000.
async fn serving() -> Server {
    let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
    let keyring = Arc::new(Keyring::new([key]).unwrap());
    let running = start_with(settings(), |database| {
        let app = App::new(database, keyring, Arc::new(|| NOW));
        // The peer is set for every request, so the columns hold whoever
        // runs the tests, root included.
        router(app, Duration::from_secs(30)).layer(axum::middleware::map_request(
            |mut request: Request| async move {
                let uid = if request.headers().contains_key(AS_ROOT) {
                    0
                } else {
                    1000
                };
                request.extensions_mut().insert(Peer::new(uid));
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
    let mut members = Vec::new();
    for member in [
        Member::Viewer,
        Member::Developer,
        Member::Admin,
        Member::Elsewhere,
    ] {
        let name = member.username().parse().unwrap();
        let created = running
            .database
            .create_user(&actor, &name, Role::Member, &hash())
            .await
            .unwrap();
        members.push((member, created));
    }
    let server = running
        .database
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap()
        .id;
    Server {
        running,
        user,
        members,
        main: server,
    }
}

/// A new project holding what `path` names, the grant of `member` on it (or
/// on another project), and `path` with its id in place.
async fn scoped(server: &Server, member: Member, path: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let db = &server.running.database;
    let actor = Actor::new("ops", "socket").unwrap();
    let project = db
        .create_project(&actor, &format!("p{n}").parse().unwrap())
        .await
        .unwrap()
        .id;
    let environment = db
        .create_environment(&actor, project, &"prod".parse().unwrap())
        .await
        .unwrap()
        .id;
    let new = NewApp {
        environment_id: environment,
        server_id: server.main,
        name: format!("a{n}").parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: AppRuntime::Native,
    };
    let app = db.create_app(&actor, &new).await.unwrap().id;
    let id = if path.starts_with("/v1/projects/") {
        project.to_string()
    } else if path.starts_with("/v1/environments/") {
        environment.to_string()
    } else if path.starts_with("/v1/apps/") {
        app.to_string()
    } else if path.starts_with("/v1/databases/") {
        let keyring =
            Keyring::new([MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap()])
                .unwrap();
        let new = NewDatabase {
            environment_id: environment,
            server_id: server.main,
            name: format!("d{n}").parse().unwrap(),
            engine: DatabaseEngine::Postgres,
            runtime: DatabaseRuntime::Container,
            memory: "256M".parse().unwrap(),
        };
        db.create_database(&actor, &keyring, &new)
            .await
            .unwrap()
            .id
            .to_string()
    } else if path.starts_with("/v1/domains/") {
        let host = format!("a{n}.example.com").parse().unwrap();
        db.add_domain(&actor, app, &host)
            .await
            .unwrap()
            .id
            .to_string()
    } else if path.starts_with("/v1/deployments/") {
        db.queue_deployment(&actor, app, DeploymentKind::Upload, None)
            .await
            .unwrap()
            .id
            .to_string()
    } else {
        SessionId::generate().to_string()
    };

    let granted = if member == Member::Elsewhere {
        db.create_project(&actor, &format!("q{n}").parse().unwrap())
            .await
            .unwrap()
            .id
    } else {
        project
    };
    let role = match member {
        Member::Viewer => GrantRole::Viewer,
        Member::Developer => GrantRole::Developer,
        Member::Admin | Member::Elsewhere => GrantRole::Admin,
    };
    db.set_grant(
        &actor,
        server.user_of(member).id,
        Scope::Project(granted),
        role,
    )
    .await
    .unwrap();
    path.replace("{id}", &id)
}

impl Server {
    fn user_of(&self, member: Member) -> &User {
        &self.members.iter().find(|(m, _)| *m == member).unwrap().1
    }
}

/// A new session of `ops` from `at` until `until`, in sudo mode or not;
/// its token and id.
async fn session(
    server: &Server,
    user: &User,
    (at, until): (i64, i64),
    sudo: bool,
) -> (SessionToken, SessionId) {
    let running = &server.running;
    let token = SessionToken::generate().unwrap();
    let new = NewSession {
        token: token.hash(),
        at_unix_ms: at,
        expires_at_unix_ms: until,
        idle_timeout_ms: IDLE_TIMEOUT_MS,
        sudo_until_unix_ms: sudo.then_some(at.saturating_add(SUDO_WINDOW_MS)),
        user_agent: UserAgent::lossy("matrix"),
    };
    let actor = Actor::new(user.username.as_str(), "socket").unwrap();
    let opened = running
        .database
        .sign_in_with(&actor, user.id, &hash(), SignInProof::Password, new)
        .await
        .unwrap()
        .unwrap();
    (token, opened.id)
}

/// The headers `caller` sends.
async fn headers(server: &Server, caller: Caller) -> Vec<(String, String)> {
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
            // Two minutes old and last used then, but its absolute timeout
            // ends now: only that turns it away, not the idle one.
            let at = NOW - 2 * MINUTE_MS;
            let (token, _) = session(server, &server.user, (at, NOW), false).await;
            vec![bearer(&token)]
        }
        Caller::Revoked => {
            let (token, _) =
                session(server, &server.user, (NOW, NOW + ABSOLUTE_TIMEOUT_MS), true).await;
            let actor = Actor::new("ops", "socket").unwrap();
            server
                .running
                .database
                .revoke_sessions(&actor, server.user.id, None, NOW)
                .await
                .unwrap();
            vec![bearer(&token)]
        }
        Caller::Bearer => vec![bearer(
            &session(server, &server.user, (NOW, NOW + ABSOLUTE_TIMEOUT_MS), true)
                .await
                .0,
        )],
        Caller::OutsideSudo => vec![bearer(
            &session(
                server,
                &server.user,
                (NOW, NOW + ABSOLUTE_TIMEOUT_MS),
                false,
            )
            .await
            .0,
        )],
        Caller::Cookie | Caller::CookieWithoutCsrf => {
            let (token, _) =
                session(server, &server.user, (NOW, NOW + ABSOLUTE_TIMEOUT_MS), true).await;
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
        Caller::Member(member) => vec![bearer(
            &session(
                server,
                server.user_of(member),
                (NOW, NOW + ABSOLUTE_TIMEOUT_MS),
                true,
            )
            .await
            .0,
        )],
    }
}

/// `method` `target` from a caller sending `headers`, with a body of
/// `{}` when the method takes one.
async fn send(server: &Server, method: &str, target: &str, headers: &[(String, String)]) -> Answer {
    send_body(server, method, target, headers, "{}").await
}

/// [`send`] with `body` for a method that takes one.
async fn send_body(
    server: &Server,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: &str,
) -> Answer {
    let mut raw = format!("{method} {target} HTTP/1.1\r\nHost: rakitra\r\n");
    for (name, value) in headers {
        write!(raw, "{name}: {value}\r\n").unwrap();
    }
    if ["POST", "PUT", "PATCH"].contains(&method) {
        write!(
            raw,
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    } else {
        raw.push_str("\r\n");
    }
    exchange(&server.running.path, raw.as_bytes())
        .await
        .unwrap()
}

/// What `caller` gets for `operation`: `ok`, the code of a 401 or 403, or
/// the bare status of a 405 or a 5xx, which no cell may hold.
async fn outcome(server: &Server, (method, path): &Operation, caller: Caller) -> String {
    let target = match caller {
        Caller::Member(member) => scoped(server, member, path).await,
        _ => path.replace("{id}", &SessionId::generate().to_string()),
    };
    let target = target
        .replace("{name}", "TOKEN")
        .replace("{app_id}", &SessionId::generate().to_string())
        .replace("{engine}", "docker")
        .replace("{host}", "registry.example.com")
        .replace("{username}", "nobody-here");
    let headers = headers(server, caller).await;
    let answer = send(server, method, &target, &headers).await;
    match answer.status {
        401 | 403 => {
            let body: ErrorBody = serde_json::from_str(&answer.body).unwrap();
            body.error.code.as_str().to_owned()
        }
        // The helper is not running in this fixture: the host routes that
        // ask it answer that the service is unavailable.
        503 => "unavailable".to_owned(),
        // With a grant on the resource, a 404 is about a part of it that
        // was never set up. Somebody's own items are theirs alone, never found through a grant.
        404 if caller == Caller::Member(Member::Elsewhere)
            && path.contains("{id}")
            && !path.starts_with("/v1/account/") =>
        {
            "not_found".to_owned()
        }
        405 | 500.. => answer.status.to_string(),
        _ => "ok".to_owned(),
    }
}

/// `operation` and its cells as a row of the table.
fn row((method, path): &Operation, cells: &[String]) -> String {
    format!("| {method} | `{path}` | {} |", cells.join(" | "))
}

#[tokio::test]
async fn every_operation_answers_every_caller_as_the_table_says() {
    rakitra_testkit::log::init();
    let _turn = crate::login::tests::TURN.lock().await;
    let expected = expected();
    let documented = documented();
    let listed: BTreeSet<Operation> = expected.keys().cloned().collect();
    let server = serving().await;

    let mut actual = BTreeMap::new();
    for operation in &documented {
        let mut cells = Vec::new();
        for caller in CALLERS {
            cells.push(outcome(&server, operation, caller).await);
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
    rakitra_testkit::log::init();
    let known = [
        "ok",
        "unauthorized",
        "csrf_failed",
        "reauth_required",
        "forbidden",
        "not_found",
        "unavailable",
    ];
    let rows = rows().len();

    let expected = expected();

    assert_eq!(rows, expected.len(), "an operation is listed twice");
    for cells in expected.values() {
        for cell in cells {
            assert!(known.contains(&cell.as_str()), "unknown cell {cell}");
        }
    }
}

/// Every operation with the database failing at each call it makes in turn
/// (docs/dev/testing.md): a 5xx is in the error format.
#[tokio::test]
async fn every_operation_answers_a_failing_database_in_the_error_format() {
    rakitra_testkit::log::init();
    let _turn = crate::login::tests::TURN.lock().await;
    let server = serving().await;
    let database = &server.running.database;
    for (method, path) in documented() {
        for caller in [Caller::Bearer, Caller::Member(Member::Admin)] {
            let target = match caller {
                Caller::Member(member) => scoped(&server, member, &path).await,
                _ if path.contains("{id}") => scoped(&server, Member::Admin, &path).await,
                _ => path.clone(),
            };
            let target = target
                .replace("{name}", "TOKEN")
                .replace("{app_id}", &SessionId::generate().to_string())
                .replace("{engine}", "docker")
                .replace("{host}", "registry.example.com")
                .replace("{username}", "nobody-here");
            let headers = headers(&server, caller).await;
            for n in 0.. {
                database.fail_call(n);
                let answer = send(&server, &method, &target, &headers).await;
                let walked = database.calls_made() <= n;
                database.fail_call(u64::MAX);
                if walked {
                    break;
                }
                // 503 is what a route that needs the helper says here.
                if answer.status >= 500 && answer.status != 503 {
                    assert!(
                        serde_json::from_str::<ErrorBody>(&answer.body).is_ok(),
                        "{method} {target}, call {n}: {answer:?}"
                    );
                }
                assert!(n < 100, "{method} {target} makes calls without end");
            }
        }
    }
}

// An exact domain wins over a wildcard in the proxy, so a name under another
// app's wildcard takes its visitors (ADR 0058).
#[tokio::test]
async fn a_name_under_a_wildcard_is_claimed_only_by_who_may_change_its_app() {
    rakitra_testkit::log::init();
    let server = serving().await;
    let db = &server.running.database;
    let actor = Actor::new("ops", "socket").unwrap();
    let developer = server.user_of(Member::Developer).id;
    let mut apps = Vec::new();
    let mut projects = Vec::new();
    for name in ["mine", "theirs"] {
        let project = db
            .create_project(&actor, &name.parse().unwrap())
            .await
            .unwrap()
            .id;
        let environment = db
            .create_environment(&actor, project, &"prod".parse().unwrap())
            .await
            .unwrap()
            .id;
        let new = NewApp {
            environment_id: environment,
            server_id: server.main,
            name: name.parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: AppRuntime::Native,
        };
        apps.push(db.create_app(&actor, &new).await.unwrap().id);
        projects.push(project);
    }
    let (mine, theirs) = (apps[0], apps[1]);
    db.set_grant(
        &actor,
        developer,
        Scope::Project(projects[0]),
        GrantRole::Developer,
    )
    .await
    .unwrap();
    let wildcard = "*.theirs.test".parse().unwrap();
    db.add_domain(&actor, theirs, &wildcard).await.unwrap();
    let add = |caller: Caller, app: rakitra_core::AppId, host: &'static str| {
        let server = &server;
        async move {
            let headers = headers(server, caller).await;
            let target = format!("/v1/apps/{app}/domains");
            let body = format!(r#"{{"host":"{host}"}}"#);
            send_body(server, "POST", &target, &headers, &body)
                .await
                .status
        }
    };
    let member = Caller::Member(Member::Developer);

    let refused = add(member, mine, "shop.theirs.test").await;
    let elsewhere = add(member, mine, "shop.other.test").await;
    let owner = add(Caller::Bearer, mine, "owned.theirs.test").await;
    let holder = add(Caller::Bearer, theirs, "www.theirs.test").await;
    db.set_grant(
        &actor,
        developer,
        Scope::Project(projects[1]),
        GrantRole::Developer,
    )
    .await
    .unwrap();
    let granted = add(member, mine, "shop.theirs.test").await;

    assert_eq!(refused, 409);
    assert_eq!(elsewhere, 201);
    assert_eq!(owner, 201);
    assert_eq!(holder, 201);
    assert_eq!(granted, 201);
}
