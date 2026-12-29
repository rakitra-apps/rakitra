//! Env vars: migration 0004 held to the rules `rakitra_core` and
//! `rakitra_crypto` use, and the repository: what it stores, what it
//! refuses, that no value reaches SQLite or the audit log in the clear,
//! and that rotation re-seals without losing a value.

use proptest::prelude::*;
use rakitra_core::{AppId, EnvVarName};
use rakitra_crypto::{CryptoError, KeyId, Keyring, MAX_SEALED_LEN, MIN_SEALED_LEN, MasterKey};
use rusqlite::{Connection, ErrorCode, params};
use secrecy::{ExposeSecret, SecretString};

use crate::{
    Actor, App, AuditEvent, Database, DbError, EnvVar, MAX_ENV_BYTES_PER_APP, MAX_ENV_VARS_PER_APP,
    NewApp, ServerRole, connection, env_bytes, files, migrate,
};

const APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04";
const OTHER_APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e05";

// --- Migration 0004 ---------------------------------------------------------

/// A migrated database holding two apps.
struct Schema {
    _dir: tempfile::TempDir,
    conn: Connection,
}

fn schema() -> Schema {
    let dir = tempfile::tempdir().unwrap();
    let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
        .unwrap()
        .database;
    let mut conn = connection::open_writer(&path).unwrap();
    migrate::run(&mut conn, migrate::MIGRATIONS, |_, _| Ok(())).unwrap();
    conn.execute_batch(&format!(
        "INSERT INTO projects VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01', 'p', 0);
         INSERT INTO environments VALUES
             ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e02', '0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01', 'e', 0);
         INSERT INTO servers VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e03', 's', 'main', 0);
         INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES ('{APP}', '0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e02',
             '0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e03', 'web', NULL, NULL, 0, 'native', NULL, NULL);
         INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES ('{OTHER_APP}', '0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e02',
             '0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e03', 'api', NULL, NULL, 0, 'native', NULL, NULL);"
    ))
    .unwrap();
    Schema { _dir: dir, conn }
}

/// A blob shaped like a sealed value: version 1, `key` in the header, and
/// zeros up to `len` bytes.
fn blob(key: u32, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    for (slot, byte) in bytes
        .iter_mut()
        .zip([1].into_iter().chain(key.to_be_bytes()))
    {
        *slot = byte;
    }
    bytes
}

/// How the database answered.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Written,
    /// A CHECK refused it.
    Refused,
    /// A trigger, or ON DELETE RESTRICT, refused it with this message.
    Raised(String),
}

/// Runs `sql` inside a savepoint that is rolled back.
fn probe(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Answer {
    conn.execute_batch("SAVEPOINT probe").unwrap();
    let result = conn.execute(sql, params);
    conn.execute_batch("ROLLBACK TO probe; RELEASE probe")
        .unwrap();
    match result {
        Ok(_) => Answer::Written,
        Err(rusqlite::Error::SqliteFailure(error, message))
            if error.code == ErrorCode::ConstraintViolation =>
        {
            if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_CHECK {
                Answer::Refused
            } else {
                Answer::Raised(message.unwrap_or_default())
            }
        }
        Err(other) => panic!("unexpected error {other}"),
    }
}

fn insert(conn: &Connection, app: &str, name: &str, key: i64, value: &[u8]) -> Answer {
    probe(
        conn,
        "INSERT INTO env_vars VALUES (?1, ?2, ?3, ?4, 0, 0)",
        params![app, name, key, value],
    )
}

thread_local! {
    static SHARED: std::cell::RefCell<Option<Schema>> = const { std::cell::RefCell::new(None) };
}

/// Asserts the database and `EnvVarName` agree on `text`.
fn names_agree(text: &str) {
    SHARED.with(|cell| {
        let mut slot = cell.borrow_mut();
        let conn = &slot.get_or_insert_with(schema).conn;
        let rust = text.parse::<EnvVarName>().is_ok();
        let answer = insert(conn, APP, text, 1, &blob(1, MIN_SEALED_LEN));
        assert_eq!(answer == Answer::Written, rust, "{text:?}: {answer:?}");
    });
}

#[test]
fn names_agree_at_the_edges_of_every_rule() {
    let cases = [
        "",
        "A",
        "_",
        "a",
        "DATABASE_URL",
        "db_url_2",
        "1A",
        "_1",
        "A-B",
        "A.B",
        "A B",
        "É",
        "A\0",
        "\0",
        "A\n",
        "PORT",
        "PORTS",
        "port",
        "XPORT",
        "RAKITRA_",
        "RAKITRA_X",
        "RAKITRA",
        "rakitra_x",
        "XRAKITRA_X",
    ];
    for text in cases {
        names_agree(text);
    }
    for length in [127, 128, 129] {
        names_agree(&"A".repeat(length));
        names_agree(&format!("{}é", "A".repeat(length)));
    }
}

proptest! {
    #[test]
    fn names_agree_on_any_text(
        text in prop_oneof![
            "[A-Za-z0-9_]{0,130}",
            "(PORT|RAKITRA_)[A-Za-z0-9_ -]{0,4}",
            rakitra_testkit::strategy::weird_text(),
            rakitra_testkit::strategy::around(128),
        ],
    ) {
        names_agree(&text);
    }
}

#[test]
fn values_must_be_a_sealed_value_of_the_named_key() {
    let s = schema();
    let conn = &s.conn;
    let ok = |key: i64, value: &[u8]| insert(conn, APP, "A", key, value);

    assert_eq!(ok(1, &blob(1, MIN_SEALED_LEN)), Answer::Written);
    assert_eq!(ok(1, &blob(1, MAX_SEALED_LEN)), Answer::Written);
    let max = u32::MAX;
    assert_eq!(ok(i64::from(max), &blob(max, 45)), Answer::Written);
    let refused = [
        (1, blob(1, 44)),
        (1, blob(1, 65_582)),
        (1, Vec::new()),
        // The header names another key than the column.
        (1, blob(2, 45)),
        (2, blob(1, 45)),
        (256, blob(1, 45)),
        (0, blob(0, 45)),
        (4_294_967_296, blob(0, 45)),
        (-1, blob(max, 45)),
    ];
    for (key, value) in refused {
        assert_eq!(ok(key, &value), Answer::Refused, "{key} {}", value.len());
    }
    for version in [0, 2, 0xff] {
        let mut value = blob(1, 45);
        value[0] = version;
        assert_eq!(ok(1, &value), Answer::Refused, "version {version}");
    }
}

#[test]
fn an_app_holds_at_most_256_env_vars() {
    let s = schema();
    let conn = &s.conn;
    for n in 0..256 {
        let name = format!("V{n}");
        let row = params![APP, name, 1, blob(1, 45)];
        conn.execute("INSERT INTO env_vars VALUES (?1, ?2, ?3, ?4, 0, 0)", row)
            .unwrap();
    }

    let full = insert(conn, APP, "V256", 1, &blob(1, 45));
    let elsewhere = insert(conn, OTHER_APP, "V256", 1, &blob(1, 45));
    let replaced = probe(
        conn,
        "UPDATE env_vars SET value = ?1 WHERE name = 'V0'",
        [blob(1, 46)],
    );

    assert_eq!(
        full,
        Answer::Raised("an app has at most 256 env vars".into())
    );
    assert_eq!(elsewhere, Answer::Written);
    assert_eq!(replaced, Answer::Written);
    assert_eq!(MAX_ENV_VARS_PER_APP, 256);
}

// --- Migration 0013 ---------------------------------------------------------

/// 16 rows `V00`..`V15` for `APP` whose sealed values of 65576 bytes make
/// exactly 1 MiB: each takes 3 + 65576 - 43 = 65536 bytes.
fn fill_to_the_limit(conn: &Connection) {
    for n in 0..16 {
        let row = params![APP, format!("V{n:02}"), 1, blob(1, 65_576)];
        conn.execute("INSERT INTO env_vars VALUES (?1, ?2, ?3, ?4, 0, 0)", row)
            .unwrap();
    }
}

fn set_value(conn: &Connection, name: &str, len: usize) -> Answer {
    probe(
        conn,
        "UPDATE env_vars SET value = ?1 WHERE app_id = ?2 AND name = ?3",
        params![blob(1, len), APP, name],
    )
}

const TOO_LARGE: &str = "an app holds at most 1 MiB of env vars";

#[test]
fn an_app_holds_at_most_1_mib_of_env_vars() {
    let s = schema();
    let conn = &s.conn;
    fill_to_the_limit(conn);

    // The smallest new row: a 1-byte name and an empty value, 3 bytes.
    let one_more = insert(conn, APP, "X", 1, &blob(1, 45));
    let elsewhere = insert(conn, OTHER_APP, "X", 1, &blob(1, 45));
    let grown = set_value(conn, "V00", 65_577);
    let same = set_value(conn, "V00", 65_576);
    let shrunk = set_value(conn, "V00", 65_575);
    let key_only = probe(
        conn,
        "UPDATE env_vars SET updated_at = 1 WHERE app_id = ?1",
        [APP],
    );

    assert_eq!(one_more, Answer::Raised(TOO_LARGE.into()));
    assert_eq!(elsewhere, Answer::Written);
    assert_eq!(grown, Answer::Raised(TOO_LARGE.into()));
    assert_eq!(same, Answer::Written);
    assert_eq!(shrunk, Answer::Written);
    assert_eq!(key_only, Answer::Written);
}

#[test]
fn a_row_fits_once_another_shrinks() {
    let s = schema();
    let conn = &s.conn;
    fill_to_the_limit(conn);
    // 3 bytes free, exactly what `X` with an empty value takes.
    conn.execute(
        "UPDATE env_vars SET value = ?1 WHERE name = 'V00'",
        [blob(1, 65_573)],
    )
    .unwrap();

    assert_eq!(insert(conn, APP, "X", 1, &blob(1, 45)), Answer::Written);
    assert_eq!(
        insert(conn, APP, "XY", 1, &blob(1, 45)),
        Answer::Raised(TOO_LARGE.into())
    );
}

#[test]
fn rows_over_the_limit_from_before_0013_may_shrink_but_not_grow() {
    let s = schema();
    let conn = &s.conn;
    conn.execute_batch(
        "DROP TRIGGER env_vars_total_on_insert; DROP TRIGGER env_vars_total_on_update;",
    )
    .unwrap();
    fill_to_the_limit(conn);
    conn.execute(
        "INSERT INTO env_vars VALUES (?1, 'OVER', 1, ?2, 0, 0)",
        params![APP, blob(1, 1_000)],
    )
    .unwrap();
    conn.execute_batch(include_str!("../migrations/0013_env_total.sql"))
        .unwrap();

    assert_eq!(set_value(conn, "OVER", 999), Answer::Written);
    assert_eq!(set_value(conn, "OVER", 1_000), Answer::Written);
    assert_eq!(
        set_value(conn, "OVER", 1_001),
        Answer::Raised(TOO_LARGE.into())
    );
}

#[test]
fn a_row_counts_its_name_in_bytes() {
    let s = schema();
    let conn = &s.conn;
    fill_to_the_limit(conn);
    conn.execute(
        "UPDATE env_vars SET value = ?1 WHERE name = 'V00'",
        [blob(1, 65_571)],
    )
    .unwrap();

    // 5 bytes free: `ABC` and an empty value take 3 + 2.
    assert_eq!(insert(conn, APP, "ABC", 1, &blob(1, 45)), Answer::Written);
    assert_eq!(
        insert(conn, APP, "ABCD", 1, &blob(1, 45)),
        Answer::Raised(TOO_LARGE.into())
    );
}

#[test]
fn a_row_never_moves_and_its_app_cannot_go_while_it_is_there() {
    let s = schema();
    let conn = &s.conn;
    conn.execute(
        "INSERT INTO env_vars VALUES (?1, 'A', 1, ?2, 0, 0)",
        params![APP, blob(1, 45)],
    )
    .unwrap();
    let moved = Answer::Raised("an env var never moves to another app or name".into());

    let renamed = probe(conn, "UPDATE env_vars SET name = 'B'", []);
    let rehomed = probe(conn, "UPDATE env_vars SET app_id = ?1", [OTHER_APP]);
    let same = probe(
        conn,
        "UPDATE env_vars SET name = 'A', key_id = 2, value = ?1",
        [blob(2, 45)],
    );
    let delete_app = probe(conn, "DELETE FROM apps WHERE id = ?1", [APP]);
    let orphan = insert(
        conn,
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8eff",
        "A",
        1,
        &blob(1, 45),
    );

    assert_eq!(renamed, moved);
    assert_eq!(rehomed, moved);
    assert_eq!(same, Answer::Written);
    assert_eq!(
        delete_app,
        Answer::Raised("FOREIGN KEY constraint failed".into())
    );
    assert_eq!(
        orphan,
        Answer::Raised("FOREIGN KEY constraint failed".into())
    );
}

#[test]
fn rekeying_skips_a_row_whose_value_changed_since_it_was_read() {
    let s = schema();
    let conn = &s.conn;
    // A value whose nonce (bytes 6 to 29) is 7, 7, 7, …
    let mut value = blob(1, 45);
    for byte in value.iter_mut().skip(5).take(24) {
        *byte = 7;
    }
    conn.execute(
        "INSERT INTO env_vars VALUES (?1, 'A', 1, ?2, 0, 0)",
        params![APP, value],
    )
    .unwrap();
    let mut other = [7_u8; 24];
    other[23] = 8;

    let stale = params![APP, "A", other, 2, blob(2, 45)];
    let current = params![APP, "A", [7_u8; 24], 2, blob(2, 45)];

    assert_eq!(conn.execute(crate::sql::REKEY_ENV_VAR, stale).unwrap(), 0);
    assert_eq!(conn.execute(crate::sql::REKEY_ENV_VAR, current).unwrap(), 1);
}

#[test]
fn a_rotation_batch_stops_at_its_byte_budget_but_takes_at_least_one_row() {
    let s = schema();
    let conn = &s.conn;
    for (name, len) in [("A", 100), ("B", 100), ("C", 100)] {
        let row = params![APP, name, blob(1, len)];
        conn.execute("INSERT INTO env_vars VALUES (?1, ?2, 1, ?3, 0, 0)", row)
            .unwrap();
    }
    let after = |bytes: i64, last: (&str, &str)| -> Vec<String> {
        let mut statement = conn.prepare(crate::sql::ENV_STALE).unwrap();
        statement
            .query_map(params![2, 10, bytes, last.0, last.1], |row| row.get(1))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let batch = |bytes: i64| after(bytes, ("", ""));

    // A row is taken when the rows before it hold less than the budget.
    assert_eq!(batch(1), ["A"]);
    assert_eq!(batch(100), ["A"]);
    assert_eq!(batch(101), ["A", "B"]);
    assert_eq!(batch(200), ["A", "B"]);
    assert_eq!(batch(201), ["A", "B", "C"]);
    // A batch starts after the last row the one before it looked at.
    assert_eq!(after(1000, (APP, "A")), ["B", "C"]);
    assert_eq!(after(1000, (APP, "C")), Vec::<String>::new());
    // Rows on the active key are never read.
    let mut statement = conn.prepare(crate::sql::ENV_STALE).unwrap();
    let mut found = statement.query(params![1, 10, 1000, "", ""]).unwrap();
    assert!(found.next().unwrap().is_none());
}

// --- Repository -------------------------------------------------------------

struct Fixture {
    parent: tempfile::TempDir,
    db: Database,
    app: App,
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let db = Database::open(&parent.path().join("data")).unwrap();
    let actor = owner();
    let server = db
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = db
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = db
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let new = NewApp {
        environment_id: environment.id,
        server_id: server.id,
        name: "web".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    let app = db.create_app(&actor, &new).await.unwrap();
    Fixture { parent, db, app }
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn key(n: u8) -> MasterKey {
    MasterKey::from_bytes(KeyId::new(u32::from(n)).unwrap(), &[n; 32]).unwrap()
}

/// A keyring of the keys numbered `ids`; key n is 32 bytes of n.
fn ring(ids: &[u8]) -> Keyring {
    Keyring::new(ids.iter().copied().map(key)).unwrap()
}

fn name(text: &str) -> EnvVarName {
    text.parse().unwrap()
}

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

fn id(n: u32) -> KeyId {
    KeyId::new(n).unwrap()
}

async fn audit(db: &Database) -> Vec<AuditEvent> {
    db.audit_events(0, 1000).await.unwrap()
}

/// The audit events after the fixture's own.
async fn new_events(db: &Database) -> Vec<(String, Option<String>)> {
    audit(db)
        .await
        .into_iter()
        .skip(4)
        .map(|event| (event.action, event.target))
        .collect()
}

async fn open(f: &Fixture, ring: &Keyring, text: &str) -> Result<String, DbError> {
    f.db.env_var(ring, f.app.id, &name(text))
        .await
        .map(|value| value.expose_secret().to_owned())
}

#[tokio::test]
async fn a_server_gets_the_values_of_its_apps_and_no_others() {
    let f = fixture().await;
    let ring = ring(&[1]);
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("B_TOKEN"), &secret("two"))
        .await
        .unwrap();
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("A_TOKEN"), &secret("one"))
        .await
        .unwrap();
    let other =
        f.db.add_server(&owner(), &"edge".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();

    let mine =
        f.db.server_env_values(&ring, f.app.server_id)
            .await
            .unwrap();
    let theirs = f.db.server_env_values(&ring, other.id).await.unwrap();

    let seen: Vec<_> = mine
        .iter()
        .map(|(app, name, value)| (*app, name.to_string(), value.expose_secret().to_owned()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (f.app.id, "A_TOKEN".to_owned(), "one".to_owned()),
            (f.app.id, "B_TOKEN".to_owned(), "two".to_owned()),
        ]
    );
    assert!(theirs.is_empty());
}

/// Runs `sql` on the writer with CHECKs and foreign keys off, as an editor
/// outside Rakitra could. Triggers still run.
async fn tamper(db: &Database, sql: String) {
    db.write(move |conn| {
        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON; {sql}; \
             PRAGMA ignore_check_constraints = OFF; PRAGMA foreign_keys = ON;"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
}

/// SQL that changes byte 45 (in the ciphertext) of env var `name`'s value,
/// as an edit outside Rakitra could.
fn flip_byte_45(name: &str) -> String {
    format!(
        "UPDATE env_vars SET value = CAST(substr(value, 1, 44) \
             || CASE WHEN substr(value, 45, 1) = x'00' THEN x'01' ELSE x'00' END \
             || substr(value, 46) AS BLOB) \
         WHERE name = '{name}'"
    )
}

/// Every byte of the database's files, to search for plaintext.
async fn stored_bytes(f: &Fixture) -> Vec<u8> {
    f.db.write(|conn| {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        Ok(())
    })
    .await
    .unwrap();
    let mut bytes = Vec::new();
    for entry in std::fs::read_dir(f.parent.path().join("data")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            bytes.extend(std::fs::read(path).unwrap());
        }
    }
    bytes
}

/// The `what` of a [`DbError::NotFound`].
fn not_found<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::NotFound { what }) => what,
        other => panic!("found: {other:?}"),
    }
}

/// The `what` of a [`DbError::Corrupt`].
fn corrupt<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::Corrupt { what }) => what,
        other => panic!("not corrupt: {other:?}"),
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test]
async fn a_value_set_opens_again_and_is_never_stored_or_audited_in_the_clear() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let value = "postgres://shop:correct-horse-battery-staple@db/shop";

    let set =
        f.db.set_env_var(
            &owner(),
            &ring,
            f.app.id,
            &name("DATABASE_URL"),
            &secret(value),
        )
        .await
        .unwrap();

    assert_eq!(open(&f, &ring, "DATABASE_URL").await.unwrap(), value);
    assert_eq!(set.app_id, f.app.id);
    assert_eq!(set.name, name("DATABASE_URL"));
    assert_eq!(set.key_id, id(1));
    assert_eq!(set.created_at_unix_ms, set.updated_at_unix_ms);
    assert_eq!(f.db.env_vars(f.app.id).await.unwrap(), vec![set]);
    assert_eq!(
        new_events(&f.db).await,
        vec![("env.set".into(), Some("DATABASE_URL (web)".into()))]
    );
    let stored = stored_bytes(&f).await;
    assert!(
        contains(&stored, b"DATABASE_URL"),
        "the search reads the files"
    );
    assert!(!contains(&stored, b"correct-horse-battery-staple"));
}

#[tokio::test]
async fn revealing_a_value_opens_it_and_audits_the_name_never_the_value() {
    let f = fixture().await;
    let ring = std::sync::Arc::new(ring(&[1]));
    let value = "correct-horse-battery-staple";
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("TOKEN"), &secret(value))
        .await
        .unwrap();

    let shown =
        f.db.reveal_env_var(&owner(), &ring, f.app.id, &name("TOKEN"))
            .await
            .unwrap();
    let missing =
        f.db.reveal_env_var(&owner(), &ring, f.app.id, &name("NONE"))
            .await;
    let nowhere =
        f.db.reveal_env_var(&owner(), &ring, AppId::generate(), &name("TOKEN"))
            .await;

    assert_eq!(shown.expose_secret(), value);
    assert_eq!(not_found(missing), "env var");
    assert_eq!(not_found(nowhere), "app");
    assert_eq!(
        new_events(&f.db).await,
        vec![
            ("env.set".into(), Some("TOKEN (web)".into())),
            ("env.reveal".into(), Some("TOKEN (web)".into())),
        ]
    );
    let events = audit(&f.db).await;
    let reveal = events.last().unwrap();
    assert_eq!(
        (reveal.actor.as_str(), reveal.source.as_str()),
        ("owner", "socket")
    );
}

#[tokio::test]
async fn revealing_needs_the_actors_sudo_mode_when_it_is_written() {
    let f = fixture().await;
    let ring = std::sync::Arc::new(ring(&[1]));
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("TOKEN"), &secret("v"))
        .await
        .unwrap();
    // A session that is not there is not in sudo mode either.
    let gone = owner().in_sudo(crate::Keep {
        session: rakitra_core::SessionId::generate(),
        clock: std::sync::Arc::new(|| 0),
    });

    let refused =
        f.db.reveal_env_var(&gone, &ring, f.app.id, &name("TOKEN"))
            .await;

    assert!(matches!(refused, Err(DbError::SudoEnded)), "{refused:?}");
    assert_eq!(new_events(&f.db).await.len(), 1);
}

#[tokio::test]
async fn a_revealed_value_that_was_changed_outside_does_not_open() {
    let f = fixture().await;
    let ring = std::sync::Arc::new(ring(&[1]));
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("TOKEN"), &secret("v"))
        .await
        .unwrap();
    tamper(&f.db, flip_byte_45("TOKEN")).await;

    let changed =
        f.db.reveal_env_var(&owner(), &ring, f.app.id, &name("TOKEN"))
            .await;

    assert!(matches!(changed, Err(DbError::Crypto(_))), "{changed:?}");
    // A value that did not open was never shown, so nothing is audited.
    assert_eq!(new_events(&f.db).await.len(), 1);
}

#[tokio::test]
async fn setting_again_replaces_the_value_and_keeps_when_it_was_created() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let set = |value: &'static str| {
        let (db, ring, app) = (&f.db, &ring, f.app.id);
        async move {
            db.set_env_var(&owner(), ring, app, &name("TOKEN"), &secret(value))
                .await
                .unwrap()
        }
    };

    let first = set("old").await;
    tokio::task::yield_now().await;
    let second = set("new").await;

    assert_eq!(open(&f, &ring, "TOKEN").await.unwrap(), "new");
    assert_eq!(second.created_at_unix_ms, first.created_at_unix_ms);
    assert!(second.updated_at_unix_ms >= first.updated_at_unix_ms);
    assert_eq!(f.db.env_vars(f.app.id).await.unwrap(), vec![second]);
    assert_eq!(new_events(&f.db).await.len(), 2);
}

#[tokio::test]
async fn env_vars_are_listed_by_name_per_app() {
    let f = fixture().await;
    let ring = ring(&[1]);
    for text in ["ZETA", "ALPHA", "MID"] {
        f.db.set_env_var(&owner(), &ring, f.app.id, &name(text), &secret("v"))
            .await
            .unwrap();
    }

    let names: Vec<_> =
        f.db.env_vars(f.app.id)
            .await
            .unwrap()
            .into_iter()
            .map(|var: EnvVar| var.name.to_string())
            .collect();

    assert_eq!(names, ["ALPHA", "MID", "ZETA"]);
}

#[tokio::test]
async fn an_unknown_app_or_name_is_not_found_and_changes_nothing() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let nowhere = AppId::generate();

    let set =
        f.db.set_env_var(&owner(), &ring, nowhere, &name("A"), &secret("v"))
            .await;
    let read_app = f.db.env_var(&ring, nowhere, &name("A")).await;
    let read_name = open(&f, &ring, "A").await;
    let list = f.db.env_vars(nowhere).await;
    let delete_app = f.db.delete_env_var(&owner(), nowhere, &name("A")).await;
    let delete_name = f.db.delete_env_var(&owner(), f.app.id, &name("A")).await;

    assert_eq!(not_found(set.map(drop)), "app");
    assert_eq!(not_found(read_app.map(drop)), "app");
    assert_eq!(not_found(read_name), "env var");
    assert_eq!(not_found(list), "app");
    assert_eq!(not_found(delete_app), "app");
    assert_eq!(not_found(delete_name), "env var");
    assert_eq!(new_events(&f.db).await, []);
}

#[tokio::test]
async fn a_value_that_cannot_be_sealed_is_refused_before_anything_is_written() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let too_long = "a".repeat(rakitra_crypto::MAX_ENV_VALUE_LEN + 1);

    for value in ["a\0b", too_long.as_str()] {
        let result =
            f.db.set_env_var(&owner(), &ring, f.app.id, &name("A"), &secret(value))
                .await;
        assert!(
            matches!(result, Err(DbError::Crypto(CryptoError::InvalidValue))),
            "{result:?}"
        );
    }

    assert_eq!(f.db.env_vars(f.app.id).await.unwrap(), []);
    assert_eq!(new_events(&f.db).await, []);
}

#[tokio::test]
async fn the_257th_env_var_of_an_app_is_refused_but_a_replacement_is_not() {
    let f = fixture().await;
    let ring = ring(&[1]);
    for n in 0..MAX_ENV_VARS_PER_APP {
        f.db.set_env_var(
            &owner(),
            &ring,
            f.app.id,
            &name(&format!("V{n}")),
            &secret("v"),
        )
        .await
        .unwrap();
    }

    let extra =
        f.db.set_env_var(&owner(), &ring, f.app.id, &name("EXTRA"), &secret("v"))
            .await
            .unwrap_err();
    let replaced =
        f.db.set_env_var(&owner(), &ring, f.app.id, &name("V0"), &secret("w"))
            .await;

    assert!(matches!(extra, DbError::Full { max: 256, .. }), "{extra:?}");
    assert_eq!(
        extra.to_string(),
        "app already has 256 env vars, the most allowed"
    );
    assert!(replaced.is_ok(), "{replaced:?}");
    assert_eq!(open(&f, &ring, "V0").await.unwrap(), "w");
    assert_eq!(f.db.env_vars(f.app.id).await.unwrap().len(), 256);
}

/// 15 values of 64 KiB under `V00`..`V14` and `LAST` sized so the app's
/// env vars take exactly [`MAX_ENV_BYTES_PER_APP`].
async fn fill_app_to_the_limit(f: &Fixture, ring: &Keyring) -> usize {
    for n in 0..15 {
        let value = secret(&"a".repeat(65_536));
        f.db.set_env_var(&owner(), ring, f.app.id, &name(&format!("V{n:02}")), &value)
            .await
            .unwrap();
    }
    let last = MAX_ENV_BYTES_PER_APP
        .saturating_sub(env_bytes(3, 65_536).saturating_mul(15))
        .saturating_sub(env_bytes(4, 0));
    f.db.set_env_var(
        &owner(),
        ring,
        f.app.id,
        &name("LAST"),
        &secret(&"b".repeat(last)),
    )
    .await
    .unwrap();
    last
}

#[tokio::test]
async fn an_app_takes_env_vars_up_to_1_mib() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let last = fill_app_to_the_limit(&f, &ring).await;
    let events = audit(&f.db).await.len();

    let set = |text: &'static str, value: String| {
        let (db, ring, app) = (&f.db, &ring, f.app.id);
        async move {
            db.set_env_var(&owner(), ring, app, &name(text), &secret(&value))
                .await
        }
    };
    let new = set("X", String::new()).await.unwrap_err();
    let grown = set("LAST", "b".repeat(last + 1)).await.unwrap_err();
    let refused_events = audit(&f.db).await.len();
    let same = set("LAST", "c".repeat(last)).await;
    let shrunk = set("LAST", "d".repeat(last - 3)).await;
    let fits = set("X", String::new()).await;

    assert!(
        matches!(new, DbError::TooLarge { max: 1_048_576, .. }),
        "{new:?}"
    );
    assert_eq!(
        new.to_string(),
        "app may hold at most 1048576 bytes of env vars"
    );
    assert!(matches!(grown, DbError::TooLarge { .. }), "{grown:?}");
    assert_eq!(refused_events, events, "a refusal is not audited");
    assert!(same.is_ok(), "{same:?}");
    assert!(shrunk.is_ok(), "{shrunk:?}");
    assert!(fits.is_ok(), "{fits:?}");
    assert_eq!(open(&f, &ring, "LAST").await.unwrap(), "d".repeat(last - 3));
}

#[tokio::test]
async fn the_limit_is_per_app() {
    let f = fixture().await;
    let ring = ring(&[1]);
    fill_app_to_the_limit(&f, &ring).await;
    let other =
        f.db.create_app(
            &owner(),
            &NewApp {
                environment_id: f.app.environment_id,
                server_id: f.app.server_id,
                name: "api".parse().unwrap(),
                memory: None,
                cpu: None,
                runtime: rakitra_core::AppRuntime::Native,
            },
        )
        .await
        .unwrap();

    let set =
        f.db.set_env_var(&owner(), &ring, other.id, &name("X"), &secret("v"))
            .await;

    assert!(set.is_ok(), "{set:?}");
}

#[tokio::test]
async fn env_values_opens_every_value_by_name() {
    let f = fixture().await;
    let ring = ring(&[1, 2]);
    for (text, value) in [("B", "two\nlines"), ("A", ""), ("C", "$HOME \"q\"")] {
        f.db.set_env_var(&owner(), &ring, f.app.id, &name(text), &secret(value))
            .await
            .unwrap();
    }
    let events = audit(&f.db).await.len();

    let values = f.db.env_values(&ring, f.app.id).await.unwrap();

    let plain: Vec<(String, String)> = values
        .iter()
        .map(|(n, v)| (n.to_string(), v.expose_secret().to_owned()))
        .collect();
    assert_eq!(
        plain,
        [
            ("A".to_owned(), String::new()),
            ("B".to_owned(), "two\nlines".to_owned()),
            ("C".to_owned(), "$HOME \"q\"".to_owned()),
        ]
    );
    assert_eq!(audit(&f.db).await.len(), events, "not audited");
}

#[tokio::test]
async fn env_values_of_an_app_without_any_is_empty() {
    let f = fixture().await;

    let values = f.db.env_values(&ring(&[1]), f.app.id).await.unwrap();

    assert!(values.is_empty());
}

#[tokio::test]
async fn env_values_refuses_an_unknown_app() {
    let f = fixture().await;
    let unknown: AppId = OTHER_APP.parse().unwrap();

    let result = f.db.env_values(&ring(&[1]), unknown).await;

    assert_eq!(not_found(result), "app");
}

#[tokio::test]
async fn env_values_fails_when_any_value_does_not_open() {
    let f = fixture().await;
    let ring = ring(&[1]);
    for text in ["A", "B"] {
        f.db.set_env_var(&owner(), &ring, f.app.id, &name(text), &secret("v"))
            .await
            .unwrap();
    }
    let other_key = self::ring(&[2]);

    let missing_key = f.db.env_values(&other_key, f.app.id).await;
    tamper(&f.db, flip_byte_45("B")).await;
    let changed = f.db.env_values(&ring, f.app.id).await;
    tamper(
        &f.db,
        "UPDATE env_vars SET key_id = 7 WHERE name = 'A'".to_owned(),
    )
    .await;
    let mismatched = f.db.env_values(&ring, f.app.id).await;

    assert!(
        matches!(missing_key, Err(DbError::Crypto(_))),
        "{missing_key:?}"
    );
    assert!(matches!(changed, Err(DbError::Crypto(_))), "{changed:?}");
    assert_eq!(corrupt(mismatched), "env var value");
}

#[tokio::test]
async fn env_values_refuses_a_stored_name_that_does_not_decode() {
    let f = fixture().await;
    let ring = ring(&[1]);
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("A"), &secret("v"))
        .await
        .unwrap();
    tamper(
        &f.db,
        "DROP TRIGGER env_vars_stay_put; UPDATE env_vars SET name = 'PORT' WHERE name = 'A'"
            .to_owned(),
    )
    .await;

    let result = f.db.env_values(&ring, f.app.id).await;

    assert_eq!(corrupt(result), "env var name");
}

#[tokio::test]
async fn env_values_refuses_an_app_over_the_limit_from_before_0013() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let big = secret(&"a".repeat(65_536));
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("A"), &big)
        .await
        .unwrap();
    // As 0004 alone allowed: 17 values of 64 KiB, copied from A.
    tamper(
        &f.db,
        "DROP TRIGGER env_vars_total_on_insert; \
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 16) \
         INSERT INTO env_vars SELECT app_id, 'B' || i, key_id, value, created_at, updated_at \
         FROM env_vars, n WHERE name = 'A'"
            .to_owned(),
    )
    .await;

    let over = f.db.env_values(&ring, f.app.id).await;
    // Over the limit, a value that does not grow is still taken.
    let same =
        f.db.set_env_var(&owner(), &ring, f.app.id, &name("B1"), &big)
            .await;
    tamper(&f.db, "DELETE FROM env_vars WHERE name <> 'A'".to_owned()).await;
    let under = f.db.env_values(&ring, f.app.id).await.unwrap();

    assert!(
        matches!(
            over,
            Err(DbError::TooLarge {
                max: MAX_ENV_BYTES_PER_APP,
                ..
            })
        ),
        "{over:?}"
    );
    assert!(same.is_ok(), "{same:?}");
    assert_eq!(under.len(), 1);
    assert_eq!(under[0].1.expose_secret().len(), 65_536);
}

#[tokio::test]
async fn env_values_opens_an_app_at_exactly_1_mib() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let each = MAX_ENV_BYTES_PER_APP / 16 - env_bytes(3, 0);
    for n in 0..16 {
        f.db.set_env_var(
            &owner(),
            &ring,
            f.app.id,
            &name(&format!("V{n:02}")),
            &secret(&"a".repeat(each)),
        )
        .await
        .unwrap();
    }

    let values = f.db.env_values(&ring, f.app.id).await.unwrap();

    assert_eq!(values.len(), 16);
}

#[tokio::test]
async fn rows_that_count_below_zero_take_no_room() {
    let f = fixture().await;
    let ring = ring(&[1]);
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("A"), &secret("v"))
        .await
        .unwrap();
    tamper(
        &f.db,
        "PRAGMA ignore_check_constraints = ON; DROP TRIGGER env_vars_total_on_update; \
         UPDATE env_vars SET value = x'01' WHERE name = 'A'"
            .to_owned(),
    )
    .await;

    let set =
        f.db.set_env_var(&owner(), &ring, f.app.id, &name("B"), &secret("v"))
            .await;

    assert!(set.is_ok(), "{set:?}");
}

#[tokio::test]
async fn a_full_app_answers_full_before_too_large() {
    let f = fixture().await;
    let ring = ring(&[1]);
    let big = secret(&"a".repeat(65_536));
    // 256 vars, 15 of them of 64 KiB: about 984 KiB in all.
    for n in 0..MAX_ENV_VARS_PER_APP {
        let value = if n < 15 { big.clone() } else { secret("") };
        f.db.set_env_var(
            &owner(),
            &ring,
            f.app.id,
            &name(&format!("V{n:03}")),
            &value,
        )
        .await
        .unwrap();
    }

    // A new name of 64 KiB would be both one too many and too large.
    let new =
        f.db.set_env_var(&owner(), &ring, f.app.id, &name("NEW"), &big)
            .await;

    assert!(matches!(new, Err(DbError::Full { .. })), "{new:?}");
}

#[tokio::test]
async fn deleting_removes_the_value_and_is_audited_and_frees_the_app() {
    let f = fixture().await;
    let ring = ring(&[1]);
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("A"), &secret("v"))
        .await
        .unwrap();

    let in_use = f.db.delete_app(&owner(), f.app.id).await.unwrap_err();
    f.db.delete_env_var(&owner(), f.app.id, &name("A"))
        .await
        .unwrap();

    assert!(
        matches!(
            in_use,
            DbError::InUse {
                what: "app",
                by: "env vars"
            }
        ),
        "{in_use:?}"
    );
    assert!(matches!(
        open(&f, &ring, "A").await,
        Err(DbError::NotFound { what: "env var" })
    ));
    assert_eq!(
        new_events(&f.db).await,
        vec![
            ("env.set".into(), Some("A (web)".into())),
            ("env.delete".into(), Some("A (web)".into())),
        ]
    );
    f.db.delete_app(&owner(), f.app.id).await.unwrap();
}

#[tokio::test]
async fn a_value_needs_its_key_and_its_own_row() {
    let f = fixture().await;
    let ring = ring(&[1]);
    for (text, value) in [("A", "first"), ("B", "second")] {
        f.db.set_env_var(&owner(), &ring, f.app.id, &name(text), &secret(value))
            .await
            .unwrap();
    }

    let without_key = open(&f, &self::ring(&[2]), "A").await;
    // Swap the two sealed values, as an editor of the file could.
    tamper(
        &f.db,
        "UPDATE env_vars SET value = (SELECT value FROM env_vars AS o WHERE o.name <> env_vars.name)"
            .into(),
    )
    .await;
    let swapped = open(&f, &ring, "A").await;

    assert!(
        matches!(without_key, Err(DbError::Crypto(CryptoError::UnknownKey { id: found })) if found == id(1)),
        "{without_key:?}"
    );
    assert!(
        matches!(swapped, Err(DbError::Crypto(CryptoError::Tampered))),
        "{swapped:?}"
    );
}

#[tokio::test]
async fn a_row_changed_outside_rakitra_is_reported_as_corrupt() {
    let f = fixture().await;
    let ring = ring(&[1]);
    f.db.set_env_var(&owner(), &ring, f.app.id, &name("A"), &secret("v"))
        .await
        .unwrap();

    tamper(&f.db, "UPDATE env_vars SET key_id = 2".into()).await;
    let mismatched = open(&f, &ring, "A").await;
    tamper(&f.db, "UPDATE env_vars SET key_id = 0".into()).await;
    let zero = f.db.env_key_counts().await;
    let zero_read = open(&f, &ring, "A").await;
    tamper(
        &f.db,
        "UPDATE env_vars SET key_id = 1; INSERT INTO env_vars \
         SELECT app_id, 'not-a-name', key_id, value, 0, 0 FROM env_vars"
            .into(),
    )
    .await;
    let bad_name = f.db.env_vars(f.app.id).await;
    let bad_stale = f.db.rekey_env(&self::ring(&[1, 2])).await;

    assert_eq!(corrupt(mismatched), "env var value");
    assert_eq!(corrupt(zero), "env var key id");
    assert_eq!(corrupt(zero_read), "env var key id");
    assert_eq!(corrupt(bad_name), "env var name");
    // Rotation passes the row it cannot decode and re-seals the rest.
    assert_eq!(
        bad_stale.unwrap(),
        crate::Rekeyed {
            resealed: 1,
            unopened: 1,
            complete: true
        }
    );
}

#[tokio::test]
async fn rotation_reseals_every_old_value_in_audited_batches() {
    let f = fixture().await;
    let old = ring(&[1]);
    for n in 0..5 {
        let value = format!("value {n}");
        f.db.set_env_var(
            &owner(),
            &old,
            f.app.id,
            &name(&format!("V{n}")),
            &secret(&value),
        )
        .await
        .unwrap();
    }
    let both = ring(&[1, 2]);
    let before = audit(&f.db).await.len();

    let resealed = f.db.rekey_env_in(&both, (2, 1 << 20), 10).await.unwrap();
    let again = f.db.rekey_env_in(&both, (2, 1 << 20), 10).await.unwrap();

    let done = |resealed| crate::Rekeyed {
        resealed,
        unopened: 0,
        complete: true,
    };
    assert_eq!((resealed, again), (done(5), done(0)));
    assert_eq!(f.db.env_key_counts().await.unwrap(), vec![(id(2), 5)]);
    let only_new = ring(&[2]);
    for n in 0..5 {
        let text = format!("V{n}");
        assert_eq!(
            open(&f, &only_new, &text).await.unwrap(),
            format!("value {n}")
        );
    }
    let events = audit(&f.db).await;
    assert!(
        events
            .iter()
            .skip(before)
            .all(|event| event.actor == "rakitrad" && event.source == "rotation"),
        "{events:?}"
    );
    let batches: Vec<_> = audit(&f.db)
        .await
        .into_iter()
        .skip(before)
        .map(|event| (event.action, event.target))
        .collect();
    let rekey = |n: &str| {
        (
            "env.rekey".to_owned(),
            Some(format!("{n} env vars to key 2")),
        )
    };
    assert_eq!(batches, vec![rekey("2"), rekey("2"), rekey("1")]);
    let listed = f.db.env_vars(f.app.id).await.unwrap();
    assert!(listed.iter().all(|var| var.key_id == id(2)));
    assert!(
        listed
            .iter()
            .all(|var| var.updated_at_unix_ms == var.created_at_unix_ms),
        "rotation is not a change of value"
    );
}

#[tokio::test]
async fn rotation_stops_after_its_batch_limit_and_resumes_next_time() {
    let f = fixture().await;
    let old = ring(&[1]);
    for n in 0..5 {
        f.db.set_env_var(
            &owner(),
            &old,
            f.app.id,
            &name(&format!("V{n}")),
            &secret("v"),
        )
        .await
        .unwrap();
    }
    let both = ring(&[1, 2]);

    let first = f.db.rekey_env_in(&both, (2, 1 << 20), 1).await.unwrap();
    let counts = f.db.env_key_counts().await.unwrap();
    // Two batches of two leave one row; three batches take the last one,
    // and say so though no fourth batch looked.
    let second = f.db.rekey_env_in(&both, (2, 1 << 20), 1).await.unwrap();
    let rest = f.db.rekey_env_in(&both, (1, 1 << 20), 1).await.unwrap();

    assert_eq!(
        first,
        crate::Rekeyed {
            resealed: 2,
            unopened: 0,
            complete: false
        }
    );
    assert_eq!(counts, vec![(id(1), 3), (id(2), 2)]);
    assert_eq!(
        second,
        crate::Rekeyed {
            resealed: 2,
            unopened: 0,
            complete: false
        }
    );
    assert_eq!(
        rest,
        crate::Rekeyed {
            resealed: 1,
            unopened: 0,
            complete: true
        }
    );
}

#[tokio::test]
async fn rotation_leaves_a_value_it_cannot_open_and_reseals_the_rest() {
    let f = fixture().await;
    for (n, key) in [(0, 1), (1, 3), (2, 1), (3, 1)] {
        f.db.set_env_var(
            &owner(),
            &ring(&[key]),
            f.app.id,
            &name(&format!("V{n}")),
            &secret("v"),
        )
        .await
        .unwrap();
    }
    // V2 was changed outside Rakitra: it no longer opens with key 1. A
    // row with a name Rakitra never accepts comes first, and is passed.
    tamper(&f.db, flip_byte_45("V2")).await;
    tamper(
        &f.db,
        "INSERT INTO env_vars SELECT app_id, '1BAD', key_id, value, 0, 0 \
         FROM env_vars WHERE name = 'V0'"
            .to_owned(),
    )
    .await;
    // Key 3 is missing, so V1 does not open either. One row per batch:
    // the two batches left with nothing to write write nothing.
    let without_3 = ring(&[1, 4]);
    let before = audit(&f.db).await.len();

    let first =
        f.db.rekey_env_in(&without_3, (1, 1 << 20), 10)
            .await
            .unwrap();
    let again =
        f.db.rekey_env_in(&without_3, (1, 1 << 20), 10)
            .await
            .unwrap();

    assert_eq!(
        (first, again),
        (
            crate::Rekeyed {
                resealed: 2,
                unopened: 3,
                complete: true
            },
            crate::Rekeyed {
                resealed: 0,
                unopened: 3,
                complete: true
            }
        )
    );
    assert_eq!(
        f.db.env_key_counts().await.unwrap(),
        vec![(id(1), 2), (id(3), 1), (id(4), 2)]
    );
    assert_eq!(open(&f, &ring(&[4]), "V3").await.unwrap(), "v");
    assert_eq!(audit(&f.db).await.len().checked_sub(before), Some(2));
}

#[tokio::test]
async fn key_counts_start_empty_and_follow_each_key() {
    let f = fixture().await;
    assert_eq!(f.db.env_key_counts().await.unwrap(), []);

    for (text, key) in [("A", 1), ("B", 2), ("C", 2)] {
        f.db.set_env_var(&owner(), &ring(&[key]), f.app.id, &name(text), &secret("v"))
            .await
            .unwrap();
    }

    assert_eq!(
        f.db.env_key_counts().await.unwrap(),
        vec![(id(1), 1), (id(2), 2)]
    );
    // Nothing to re-seal for the active key: no batch, no event.
    let before = audit(&f.db).await.len();
    let all = f.db.rekey_env(&ring(&[1, 2, 3])).await.unwrap();
    let none = f.db.rekey_env(&ring(&[1, 2, 3])).await.unwrap();
    assert_eq!((all.resealed, none.resealed), (3, 0));
    assert_eq!(audit(&f.db).await.len().checked_sub(before), Some(1));
}

#[tokio::test]
async fn a_key_that_does_not_open_its_env_vars_is_found() {
    let f = fixture().await;
    assert_eq!(f.db.env_keys_that_fail(&ring(&[1])).await.unwrap(), []);
    for (text, key) in [("A", 1), ("B", 2), ("C", 2), ("D", 3)] {
        f.db.set_env_var(&owner(), &ring(&[key]), f.app.id, &name(text), &secret("v"))
            .await
            .unwrap();
    }
    // Key 2 under its own id but with other bytes, as a wrong key file
    // restored would be.
    let wrong = MasterKey::from_bytes(id(2), &[9; 32]).unwrap();
    let wrong_two = Keyring::new([key(1), wrong, key(3)]).unwrap();

    assert_eq!(
        f.db.env_keys_that_fail(&ring(&[1, 2, 3])).await.unwrap(),
        []
    );
    assert_eq!(f.db.env_keys_that_fail(&wrong_two).await.unwrap(), [id(2)]);
    assert_eq!(
        f.db.env_keys_that_fail(&ring(&[3])).await.unwrap(),
        [id(1), id(2)]
    );
    // One value of key 2 changed outside Rakitra: the other still opens,
    // so the key is good. Once both are changed it is reported.
    tamper(&f.db, flip_byte_45("B")).await;
    assert_eq!(
        f.db.env_keys_that_fail(&ring(&[1, 2, 3])).await.unwrap(),
        []
    );
    tamper(&f.db, flip_byte_45("C")).await;
    assert_eq!(
        f.db.env_keys_that_fail(&ring(&[1, 2, 3])).await.unwrap(),
        [id(2)]
    );
    // A row changed so that its header or its name no longer decodes
    // does not open either; it does not stop the check.
    tamper(
        &f.db,
        "UPDATE env_vars SET value = zeroblob(45) WHERE name = 'A'".to_owned(),
    )
    .await;
    tamper(
        &f.db,
        "INSERT INTO env_vars SELECT app_id, '1D', key_id, value, 0, 0 \
         FROM env_vars WHERE name = 'D'; DELETE FROM env_vars WHERE name = 'D'"
            .to_owned(),
    )
    .await;
    assert_eq!(
        f.db.env_keys_that_fail(&ring(&[1, 2, 3])).await.unwrap(),
        [id(1), id(2), id(3)]
    );
    tamper(
        &f.db,
        "UPDATE env_vars SET key_id = 0 WHERE name = 'A'".to_owned(),
    )
    .await;
    assert_eq!(
        corrupt(f.db.env_keys_that_fail(&ring(&[1, 2, 3])).await),
        "env var key id"
    );
}

#[test]
fn errors_name_the_problem_never_the_value() {
    let full = DbError::Full {
        what: "app",
        of: "env vars",
        max: 256,
    };
    let crypto = DbError::from(CryptoError::Tampered);

    assert_eq!(
        full.to_string(),
        "app already has 256 env vars, the most allowed"
    );
    assert_eq!(crypto.to_string(), "sealing or opening a secret failed");
    let source = std::error::Error::source(&crypto).unwrap().to_string();
    assert_eq!(
        source,
        "the sealed value does not match its app and name, or was changed"
    );
}

#[tokio::test]
async fn a_missing_table_fails_every_use_of_env_vars() {
    for sql in ["DROP TABLE env_vars", "DROP TABLE audit_log"] {
        let f = fixture().await;
        let keyring = std::sync::Arc::new(ring(&[1]));
        let (actor, app, token) = (owner(), f.app.id, name("TOKEN"));
        f.db.set_env_var(&actor, &keyring, app, &token, &secret("v"))
            .await
            .unwrap();
        f.db.write(move |conn| Ok(conn.execute_batch(sql)?))
            .await
            .unwrap();

        let set =
            f.db.set_env_var(&actor, &keyring, app, &name("OTHER"), &secret("v"))
                .await;
        let deleted = f.db.delete_env_var(&actor, app, &token).await;
        let revealed = f.db.reveal_env_var(&actor, &keyring, app, &token).await;
        assert!(
            set.is_err() && deleted.is_err() && revealed.is_err(),
            "{sql}"
        );

        let kept = f.db.env_values(&keyring, app).await;
        if sql == "DROP TABLE audit_log" {
            // Nothing is changed without its audit event.
            assert_eq!(kept.unwrap().len(), 1);
            continue;
        }
        assert!(kept.is_err());
        assert!(f.db.env_var(&keyring, app, &token).await.is_err());
        assert!(f.db.env_vars(app).await.is_err());
        assert!(
            f.db.server_env_values(&keyring, f.app.server_id)
                .await
                .is_err()
        );
        assert!(f.db.env_key_counts().await.is_err());
        assert!(f.db.env_keys_that_fail(&keyring).await.is_err());
        assert!(f.db.rekey_env(&keyring).await.is_err());
    }
}
