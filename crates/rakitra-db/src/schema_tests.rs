//! Migration 0002's workload tables and migration 0005's usernames, held
//! to the rules `rakitra_core` parses with: what Rust accepts the database
//! accepts, and the other way round. Every probe runs on a hardened writer
//! connection (so the CHECKs are known to work with `trusted_schema=OFF`)
//! inside a savepoint that is rolled back, so probes never see each other.

use std::cell::RefCell;

use proptest::prelude::*;
use rakitra_core::{
    AppName, AppPort, CpuQuota, EnvironmentName, Hostname, MemorySize, ProjectId, ProjectName,
    ServerName, Username, WildcardHost,
};
use rusqlite::{Connection, ErrorCode, ffi, params};

use crate::{connection, files, migrate};

const PROJECT: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01";
const ENVIRONMENT: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e02";
const SERVER: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e03";
const APP: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04";
const PROBE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8eff";

/// A migrated database holding one project, environment, main server and
/// app for the probes to hang off.
struct Fixture {
    _dir: tempfile::TempDir,
    conn: Connection,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
        .unwrap()
        .database;
    let mut conn = connection::open_writer(&path).unwrap();
    migrate::run(&mut conn, migrate::MIGRATIONS, |_, _| Ok(())).unwrap();
    conn.execute_batch(&format!(
        "INSERT INTO projects VALUES ('{PROJECT}', 'fixture', 0);
         INSERT INTO environments VALUES ('{ENVIRONMENT}', '{PROJECT}', 'fixture', 0);
         INSERT INTO servers VALUES ('{SERVER}', 'fixture', 'main', 0);
         INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES ('{APP}', '{ENVIRONMENT}', '{SERVER}', 'fixture', NULL, NULL, 0, 'native', NULL, NULL);"
    ))
    .unwrap();
    Fixture { _dir: dir, conn }
}

thread_local! {
    static SHARED: RefCell<Option<Fixture>> = const { RefCell::new(None) };
}

/// Runs `probe` on this thread's fixture, made on first use.
fn with_fixture<R>(probe: impl FnOnce(&Connection) -> R) -> R {
    SHARED.with(|cell| {
        let mut slot = cell.borrow_mut();
        probe(&slot.get_or_insert_with(fixture).conn)
    })
}

/// How the database answered a write.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Written,
    /// A CHECK refused it.
    Refused,
    /// A UNIQUE index refused it: the CHECKs, which run first, passed.
    Duplicate,
    /// A foreign key refused it.
    InUse,
}

/// Runs `sql` with `params` inside a savepoint that is rolled back.
fn probe(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Answer {
    conn.execute_batch("SAVEPOINT probe").unwrap();
    let result = conn.execute(sql, params);
    conn.execute_batch("ROLLBACK TO probe; RELEASE probe")
        .unwrap();
    match result {
        Ok(_) => Answer::Written,
        // ON DELETE RESTRICT reports through SQLite's trigger machinery,
        // so its code is SQLITE_CONSTRAINT_TRIGGER; the message tells.
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if message == "FOREIGN KEY constraint failed" =>
        {
            Answer::InUse
        }
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == ErrorCode::ConstraintViolation =>
        {
            match error.extended_code {
                ffi::SQLITE_CONSTRAINT_CHECK => Answer::Refused,
                ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
                    Answer::Duplicate
                }
                other => panic!("unexpected constraint {other}"),
            }
        }
        Err(other) => panic!("unexpected error {other}"),
    }
}

/// Whether the CHECKs let `answer` through.
fn passes(answer: &Answer) -> bool {
    matches!(answer, Answer::Written | Answer::Duplicate)
}

fn project_name(conn: &Connection, name: &str) -> Answer {
    probe(
        conn,
        "INSERT INTO projects VALUES (?1, ?2, 0)",
        params![PROBE, name],
    )
}

fn environment_name(conn: &Connection, name: &str) -> Answer {
    probe(
        conn,
        "INSERT INTO environments VALUES (?1, ?2, ?3, 0)",
        params![PROBE, PROJECT, name],
    )
}

fn server_name(conn: &Connection, name: &str) -> Answer {
    probe(
        conn,
        "INSERT INTO servers VALUES (?1, ?2, 'worker', 0)",
        params![PROBE, name],
    )
}

fn app_name(conn: &Connection, name: &str) -> Answer {
    probe(
        conn,
        "INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES (?1, ?2, ?3, ?4, NULL, NULL, 0, 'native', NULL, NULL)",
        params![PROBE, ENVIRONMENT, SERVER, name],
    )
}

fn username(conn: &Connection, name: &str) -> Answer {
    probe(
        conn,
        "INSERT INTO users VALUES (?1, ?2, 'owner', 0)",
        params![PROBE, name],
    )
}

fn domain(conn: &Connection, host: &str, wildcard: bool) -> Answer {
    probe(
        conn,
        "INSERT INTO domains VALUES (?1, ?2, ?3, ?4, 0, NULL)",
        params![PROBE, APP, host, wildcard],
    )
}

fn limits(conn: &Connection, memory: Option<i64>, cpu: Option<i64>) -> Answer {
    probe(
        conn,
        "INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES (?1, ?2, ?3, 'probe', ?4, ?5, 0, 'native', NULL, NULL)",
        params![PROBE, ENVIRONMENT, SERVER, memory, cpu],
    )
}

#[test]
fn only_a_container_app_has_an_image_and_a_port() {
    let longest = "a".repeat(255);
    let too_long = "a".repeat(256);
    let cases: &[(&str, Option<&str>, Option<i64>, Answer)] = &[
        ("native", None, None, Answer::Written),
        ("podman", Some("a.io/app"), Some(1), Answer::Written),
        ("docker", Some(&longest), Some(65535), Answer::Written),
        ("lxc", Some("a.io/app"), Some(80), Answer::Refused),
        ("native", Some("a.io/app"), None, Answer::Refused),
        ("native", None, Some(80), Answer::Refused),
        // Built from its source, so it has no image to pull (0027).
        ("podman", None, Some(80), Answer::Written),
        ("podman", Some("a.io/app"), None, Answer::Refused),
        ("podman", Some(""), Some(80), Answer::Refused),
        ("podman", Some(&too_long), Some(80), Answer::Refused),
        ("podman", Some("a.io/app"), Some(0), Answer::Refused),
        ("podman", Some("a.io/app"), Some(65536), Answer::Refused),
    ];
    for &(runtime, image, port, ref expected) in cases {
        let answer = with_fixture(|conn| {
            probe(
                conn,
                "INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES (?1, ?2, ?3, 'probe', NULL, NULL, 0, ?4, ?5, ?6)",
                params![PROBE, ENVIRONMENT, SERVER, runtime, image, port],
            )
        });
        assert_eq!(&answer, expected, "{runtime} {image:?} {port:?}");
    }
}

/// Asserts the database and Rust agree on every name column for `text`.
fn names_agree(text: &str) {
    with_fixture(|conn| {
        let cases = [
            (
                "project",
                text.parse::<ProjectName>().is_ok(),
                project_name(conn, text),
            ),
            (
                "environment",
                text.parse::<EnvironmentName>().is_ok(),
                environment_name(conn, text),
            ),
            (
                "server",
                text.parse::<ServerName>().is_ok(),
                server_name(conn, text),
            ),
            ("app", text.parse::<AppName>().is_ok(), app_name(conn, text)),
            (
                "user",
                text.parse::<Username>().is_ok(),
                username(conn, text),
            ),
        ];
        for (column, rust, answer) in cases {
            assert_eq!(passes(&answer), rust, "{column} name {text:?}: {answer:?}");
        }
    });
}

/// Asserts the database and Rust agree on `text` as a host and, after
/// `*.`, as a wildcard. The database holds canonical text only, so Rust
/// agrees when it parses `text` and writes it back unchanged.
fn hosts_agree(text: &str) {
    with_fixture(|conn| {
        let exact = text
            .parse::<Hostname>()
            .is_ok_and(|host| host.as_str() == text);
        let star = format!("*.{text}")
            .parse::<WildcardHost>()
            .is_ok_and(|wildcard| wildcard.base().as_str() == text);
        let answer = domain(conn, text, false);
        assert_eq!(passes(&answer), exact, "host {text:?}: {answer:?}");
        let answer = domain(conn, text, true);
        assert_eq!(passes(&answer), star, "wildcard over {text:?}: {answer:?}");
    });
}

#[test]
fn names_agree_at_the_edges_of_every_rule() {
    let cases = [
        "",
        "a",
        "web",
        "api-v2",
        "a1",
        "Web",
        "1web",
        "-web",
        "web-",
        "web--app",
        "web_app",
        "web.app",
        "wéb",
        "web\0",
        "web\0X",
        "\0",
        "web\n",
        "root",
        "rakitrad",
        "rakitrad-x",
    ];
    for text in cases {
        names_agree(text);
    }
    for length in [28, 29, 30, 31, 32, 33, 62, 63, 64] {
        names_agree(&"a".repeat(length));
        names_agree(&format!("{}é", "a".repeat(length)));
    }
}

#[test]
fn hosts_agree_at_the_edges_of_every_rule() {
    let full = "a".repeat(63);
    let cases = [
        "example.com".to_owned(),
        "a.b".to_owned(),
        "xn--bcher-kva.example".to_owned(),
        "x---.example".to_owned(),
        "ab--cd.example".to_owned(),
        "a.ab--cd.example".to_owned(),
        "a.xn--cd.example".to_owned(),
        "xn--a.ab--c".to_owned(),
        "a-b--c.example".to_owned(),
        "Example.com".to_owned(),
        "example.com.".to_owned(),
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "a.1b".to_owned(),
        "a.b1".to_owned(),
        "a.0".to_owned(),
        "1.a".to_owned(),
        "-a.com".to_owned(),
        "a-.com".to_owned(),
        "a.-com".to_owned(),
        "a..com".to_owned(),
        ".a.com".to_owned(),
        "*.a.com".to_owned(),
        "a_b.com".to_owned(),
        "exämple.com".to_owned(),
        "example.com\0".to_owned(),
        "exa\0mple.com".to_owned(),
        format!("{full}.com"),
        format!("{full}a.com"),
        format!("{full}.{full}.{full}.{}", "b".repeat(61)),
        format!("{full}.{full}.{full}.{}", "b".repeat(62)),
        format!("{full}.{full}.{full}.{}", "b".repeat(59)),
        format!("{full}.{full}.{full}.{}", "b".repeat(60)),
    ];
    for text in &cases {
        hosts_agree(text);
    }
}

#[test]
fn ids_must_be_canonical_uuidv7() {
    let cases = [
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f",
        "0190f3c4-7a1b-7c2d-be3f-4a5b6c7d8e9f",
        "0190F3C4-7A1B-7C2D-8E3F-4A5B6C7D8E9F",
        "0190f3c4-7a1b-4c2d-8e3f-4a5b6c7d8e9f",
        "0190f3c4-7a1b-7c2d-ce3f-4a5b6c7d8e9f",
        "0190f3c47a1b7c2d8e3f4a5b6c7d8e9f0000",
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9",
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f0",
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e-f",
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9\0",
        "{190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9}",
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9g",
    ];
    with_fixture(|conn| {
        for id in cases {
            let answer = probe(conn, "INSERT INTO projects VALUES (?1, 'probe', 0)", [id]);
            assert_eq!(
                passes(&answer),
                id.parse::<ProjectId>().is_ok(),
                "{id:?}: {answer:?}"
            );
        }
    });
}

#[test]
fn limits_agree_at_their_edges() {
    let memory = [
        None,
        Some(0),
        Some(-1),
        Some(16 * 1024 * 1024 - 1024),
        Some(16 * 1024 * 1024),
        Some(16 * 1024 * 1024 + 1),
        Some(16 * 1024 * 1024 + 1024),
        Some(1 << 40),
        Some((1 << 40) + 1024),
        Some(i64::MAX),
        Some(i64::MIN),
    ];
    let cpu = [
        None,
        Some(0),
        Some(-1),
        Some(1),
        Some(10_000),
        Some(10_001),
        Some(i64::MAX),
    ];
    with_fixture(|conn| {
        for bytes in memory {
            let answer = limits(conn, bytes, None);
            assert_eq!(
                passes(&answer),
                memory_ok(bytes),
                "memory {bytes:?}: {answer:?}"
            );
        }
        for percent in cpu {
            let answer = limits(conn, None, percent);
            assert_eq!(
                passes(&answer),
                cpu_ok(percent),
                "cpu {percent:?}: {answer:?}"
            );
        }
    });
}

/// Whether Rust has a [`MemorySize`] of `bytes`; `None` means no limit.
fn memory_ok(bytes: Option<i64>) -> bool {
    let Some(bytes) = bytes else { return true };
    let Ok(bytes) = u64::try_from(bytes) else {
        return false;
    };
    bytes.checked_rem(1024) == Some(0)
        && bytes
            .checked_div(1024)
            .is_some_and(|kib| format!("{kib}K").parse::<MemorySize>().is_ok())
}

/// Whether Rust has a [`CpuQuota`] of `percent`; `None` means no limit.
fn cpu_ok(percent: Option<i64>) -> bool {
    percent.is_none_or(|percent| format!("{percent}%").parse::<CpuQuota>().is_ok())
}

#[test]
fn there_is_at_most_one_main_server() {
    with_fixture(|conn| {
        let main = probe(
            conn,
            "INSERT INTO servers VALUES (?1, 'second', 'main', 0)",
            [PROBE],
        );
        assert_eq!(main, Answer::Duplicate);
        let worker = probe(
            conn,
            "INSERT INTO servers VALUES (?1, 'worker-a', 'worker', 0)",
            [PROBE],
        );
        assert_eq!(worker, Answer::Written);
        let other = probe(
            conn,
            "INSERT INTO servers VALUES (?1, 'other', 'proxy', 0)",
            [PROBE],
        );
        assert_eq!(other, Answer::Refused);
    });
}

#[test]
fn names_are_unique_where_they_must_be() {
    with_fixture(|conn| {
        assert_eq!(project_name(conn, "fixture"), Answer::Duplicate);
        assert_eq!(server_name(conn, "fixture"), Answer::Duplicate);
        // Unique per project: another project may use the same name.
        assert_eq!(environment_name(conn, "fixture"), Answer::Duplicate);
        conn.execute_batch("SAVEPOINT other").unwrap();
        conn.execute("INSERT INTO projects VALUES (?1, 'other', 0)", [PROBE])
            .unwrap();
        let same_name = conn.execute(
            "INSERT INTO environments VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8efe', ?1, 'fixture', 0)",
            [PROBE],
        );
        conn.execute_batch("ROLLBACK TO other; RELEASE other")
            .unwrap();
        assert_eq!(same_name.unwrap(), 1);
        // Unique across the installation, whatever the environment.
        assert_eq!(app_name(conn, "fixture"), Answer::Duplicate);
    });
}

#[test]
fn a_host_belongs_to_one_app_and_may_also_have_a_wildcard() {
    with_fixture(|conn| {
        conn.execute_batch("SAVEPOINT hosts").unwrap();
        conn.execute(
            "INSERT INTO domains VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e10', ?1, 'example.com', 0, 0, NULL)",
            [APP],
        )
        .unwrap();
        let again = domain(conn, "example.com", false);
        let wildcard = domain(conn, "example.com", true);
        conn.execute_batch("ROLLBACK TO hosts; RELEASE hosts")
            .unwrap();
        assert_eq!(again, Answer::Duplicate);
        assert_eq!(wildcard, Answer::Written);
        assert_eq!(
            probe(
                conn,
                "INSERT INTO domains VALUES (?1, ?2, 'example.com', 2, 0, NULL)",
                params![PROBE, APP]
            ),
            Answer::Refused
        );
    });
}

#[test]
fn references_must_exist() {
    with_fixture(|conn| {
        let cases = [
            (
                "INSERT INTO environments VALUES (?1, ?2, 'probe', 0)",
                PROBE,
            ),
            (
                "INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES (?1, ?2, ?3, 'probe', NULL, NULL, 0, 'native', NULL, NULL)",
                PROBE,
            ),
            (
                "INSERT INTO domains VALUES (?1, ?2, 'example.com', 0, 0, NULL)",
                PROBE,
            ),
        ];
        for (sql, missing) in cases {
            let answer = match sql.matches('?').count() {
                2 => probe(conn, sql, params![PROBE, missing]),
                _ => probe(conn, sql, params![PROBE, missing, SERVER]),
            };
            assert_eq!(answer, Answer::InUse, "{sql}");
        }
        let no_server = probe(
            conn,
            "INSERT INTO apps
             (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at,
              runtime, image, container_port)
             VALUES (?1, ?2, ?3, 'probe', NULL, NULL, 0, 'native', NULL, NULL)",
            params![PROBE, ENVIRONMENT, PROBE],
        );
        assert_eq!(no_server, Answer::InUse);
    });
}

#[test]
fn nothing_in_use_can_be_deleted_and_nothing_cascades() {
    let fixture = fixture();
    let conn = &fixture.conn;
    conn.execute(
        "INSERT INTO domains VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e10', ?1, 'example.com', 0, 0, NULL)",
        [APP],
    )
    .unwrap();
    let delete =
        |table: &str, id: &str| probe(conn, &format!("DELETE FROM {table} WHERE id = ?1"), [id]);
    assert_eq!(delete("projects", PROJECT), Answer::InUse);
    assert_eq!(delete("environments", ENVIRONMENT), Answer::InUse);
    assert_eq!(delete("servers", SERVER), Answer::InUse);
    assert_eq!(delete("apps", APP), Answer::InUse);

    // Children first, then each parent goes.
    for (table, id) in [
        ("domains", "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e10"),
        ("apps", APP),
        ("environments", ENVIRONMENT),
        ("projects", PROJECT),
        ("servers", SERVER),
    ] {
        let removed = conn
            .execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])
            .unwrap();
        assert_eq!(removed, 1, "{table}");
    }
}

#[test]
fn a_version_1_database_keeps_its_data_through_migration_2() {
    let dir = tempfile::tempdir().unwrap();
    let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
        .unwrap()
        .database;
    let mut conn = connection::open_writer(&path).unwrap();
    let (first, rest) = migrate::MIGRATIONS.split_first().unwrap();
    migrate::run(&mut conn, std::slice::from_ref(first), |_, _| Ok(())).unwrap();
    conn.execute_batch(
        "INSERT INTO settings VALUES ('panel.mode', 'private', 1);
         INSERT INTO audit_log (id, at, actor, action, target, source)
         VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f', 2, 'owner', 'setup', NULL, 'socket');",
    )
    .unwrap();
    let mut seen = Vec::new();

    let found = migrate::run(&mut conn, migrate::MIGRATIONS, |_, version| {
        seen.push(version);
        Ok(())
    })
    .unwrap();

    assert_eq!(found, 1);
    assert_eq!(
        seen,
        [1],
        "the upgrade of a database with data is announced"
    );
    assert!(!rest.is_empty());
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, migrate::latest(migrate::MIGRATIONS));
    let setting: String = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'panel.mode'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(setting, "private");
    let actor: String = conn
        .query_row("SELECT actor FROM audit_log", [], |row| row.get(0))
        .unwrap();
    assert_eq!(actor, "owner");
    for table in ["servers", "projects", "environments", "apps", "domains"] {
        let rows: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    // Events still cannot be changed after the migrations.
    assert!(
        conn.execute("UPDATE audit_log SET actor = 'forged'", [])
            .is_err()
    );
}

#[test]
fn a_version_2_database_keeps_its_audit_log_through_migration_3() {
    let dir = tempfile::tempdir().unwrap();
    let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
        .unwrap()
        .database;
    let mut conn = connection::open_writer(&path).unwrap();
    let (before, _) = migrate::MIGRATIONS.split_at(2);
    migrate::run(&mut conn, before, |_, _| Ok(())).unwrap();
    conn.execute_batch(
        "INSERT INTO audit_log (id, at, actor, action, target, source)
         VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f', 2, 'owner', 'setup', NULL, 'socket'),
                ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8ea0', 3, 'owner', 'setup', NULL, 'socket');",
    )
    .unwrap();
    assert!(
        conn.execute("DELETE FROM audit_log", []).is_err(),
        "version 2 refuses every delete"
    );

    assert_eq!(
        migrate::run(&mut conn, migrate::MIGRATIONS, |_, _| Ok(())).unwrap(),
        2
    );

    let kept: i64 = conn
        .query_row("SELECT count(*) FROM audit_log", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, 2);
    // Both events are decades old, so they may now go, oldest first.
    assert!(
        conn.execute("DELETE FROM audit_log WHERE seq = 2", [])
            .is_err()
    );
    assert_eq!(conn.execute("DELETE FROM audit_log", []).unwrap(), 2);
}

#[test]
fn a_domain_redirects_only_to_another_that_stays() {
    const TARGET: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e10";
    const INSERT: &str = "INSERT INTO domains VALUES (?1, ?2, ?3, 0, 0, ?4)";
    with_fixture(|conn| {
        conn.execute_batch("SAVEPOINT redirects").unwrap();
        let none: Option<&str> = None;
        conn.execute(INSERT, params![TARGET, APP, "example.com", none])
            .unwrap();
        let redirect =
            |target: &str| probe(conn, INSERT, params![PROBE, APP, "www.example.com", target]);
        let answers = [redirect(PROBE), redirect(SERVER), redirect(TARGET)];
        conn.execute(INSERT, params![PROBE, APP, "www.example.com", TARGET])
            .unwrap();
        let delete = |id: &str| probe(conn, "DELETE FROM domains WHERE id = ?1", [id]);
        let deleted = [delete(TARGET), delete(PROBE)];
        conn.execute_batch("ROLLBACK TO redirects; RELEASE redirects")
            .unwrap();

        assert_eq!(answers, [Answer::Refused, Answer::InUse, Answer::Written]);
        assert_eq!(deleted, [Answer::InUse, Answer::Written]);
    });
}

#[test]
fn a_version_14_database_keeps_its_domains_through_migration_15() {
    let dir = tempfile::tempdir().unwrap();
    let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
        .unwrap()
        .database;
    let mut conn = connection::open_writer(&path).unwrap();
    let (before, _) = migrate::MIGRATIONS.split_at(14);
    migrate::run(&mut conn, before, |_, _| Ok(())).unwrap();
    conn.execute_batch(&format!(
        "INSERT INTO projects VALUES ('{PROJECT}', 'fixture', 0);
         INSERT INTO environments VALUES ('{ENVIRONMENT}', '{PROJECT}', 'fixture', 0);
         INSERT INTO servers VALUES ('{SERVER}', 'fixture', 'main', 0);
         INSERT INTO apps VALUES ('{APP}', '{ENVIRONMENT}', '{SERVER}', 'fixture', NULL, NULL, 0);
         INSERT INTO domains VALUES ('{PROBE}', '{APP}', 'example.com', 1, 7);"
    ))
    .unwrap();

    migrate::run(&mut conn, migrate::MIGRATIONS, |_, _| Ok(())).unwrap();

    let kept: (String, String, i64, i64, Option<String>) = conn
        .query_row(
            "SELECT id, host, wildcard, created_at, redirect_to FROM domains",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        kept,
        (PROBE.to_owned(), "example.com".to_owned(), 1, 7, None)
    );
}

#[test]
fn app_ports_are_not_stored_yet() {
    // The port on the host belongs to a running instance, not to the app.
    // The only port an app has is the one inside its container (0025).
    with_fixture(|conn| {
        let columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('apps')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let ports: Vec<&String> = columns.iter().filter(|c| c.contains("port")).collect();
        assert_eq!(ports, ["container_port"], "{columns:?}");
        assert!(AppPort::MIN < AppPort::MAX);
    });
}

/// Labels the host rules allow, some of them punycode.
fn label() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?",
        1 => "xn--[a-z0-9]{1,10}",
        1 => "[a-z0-9]{2}--[a-z0-9]{1,4}",
    ]
}

proptest! {
    #[test]
    fn names_agree_on_any_text(
        text in prop_oneof![
            "[a-z0-9-]{0,70}",
            "[a-zA-Z0-9_. -]{0,30}",
            rakitra_testkit::strategy::weird_text(),
            rakitra_testkit::strategy::around(29),
            rakitra_testkit::strategy::around(63),
        ],
    ) {
        names_agree(&text);
    }

    #[test]
    fn hosts_agree_on_any_text(
        text in prop_oneof![
            prop::collection::vec(label(), 1..5).prop_map(|labels| labels.join(".")),
            "[a-z0-9.-]{0,20}",
            "[a-zA-Z0-9.*_-]{0,30}",
            rakitra_testkit::strategy::weird_text(),
        ],
    ) {
        hosts_agree(&text);
    }

    #[test]
    fn limits_agree_on_any_number(memory in any::<i64>(), kib in 0_i64..=(1 << 31), cpu in -5_i64..=10_005) {
        with_fixture(|conn| {
            for bytes in [memory, kib.saturating_mul(1024)] {
                let answer = limits(conn, Some(bytes), None);
                assert_eq!(passes(&answer), memory_ok(Some(bytes)), "memory {bytes}: {answer:?}");
            }
            let answer = limits(conn, None, Some(cpu));
            assert_eq!(passes(&answer), cpu_ok(Some(cpu)), "cpu {cpu}: {answer:?}");
        });
    }
}

/// No table's foreign key still points at the table the rebuild copied from.
fn foreign_keys_name_domains(conn: &Connection) {
    for table in ["domains", "certificate_attempts", "certificates"] {
        let targets: Vec<String> = conn
            .prepare(&format!(
                "SELECT \"table\" FROM pragma_foreign_key_list('{table}')"
            ))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            targets.iter().all(|target| target != "domains_new"),
            "{table}: {targets:?}"
        );
    }
}

#[test]
fn the_panel_domain_migration_keeps_every_row_and_rule() {
    let dir = tempfile::tempdir().unwrap();
    let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
        .unwrap()
        .database;
    let mut conn = connection::open_writer(&path).unwrap();
    migrate::run(&mut conn, &migrate::MIGRATIONS[..19], |_, _| Ok(())).unwrap();
    let (first, second) = (
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e11",
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e12",
    );
    conn.execute_batch(&format!(
        "INSERT INTO projects VALUES ('{PROJECT}', 'fixture', 0);
         INSERT INTO environments VALUES ('{ENVIRONMENT}', '{PROJECT}', 'fixture', 0);
         INSERT INTO servers VALUES ('{SERVER}', 'fixture', 'main', 0);
         INSERT INTO apps VALUES ('{APP}', '{ENVIRONMENT}', '{SERVER}', 'fixture', NULL, NULL, 0);
         INSERT INTO domains VALUES ('{first}', '{APP}', 'shop.test', 0, 1, NULL);
         INSERT INTO domains VALUES ('{second}', '{APP}', 'www.shop.test', 0, 2, '{first}');
         INSERT INTO certificate_attempts VALUES ('{first}', 1, 5, 'no', 6);"
    ))
    .unwrap();

    migrate::run(&mut conn, migrate::MIGRATIONS, |_, _| Ok(())).unwrap();

    // Nothing was lost: not a domain, not its redirect, and not the
    // attempt that `ON DELETE CASCADE` would have deleted with the old table.
    let rows: Vec<(String, String, Option<String>)> = conn
        .prepare("SELECT id, host, redirect_to FROM domains ORDER BY created_at")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            (first.to_owned(), "shop.test".to_owned(), None),
            (
                second.to_owned(),
                "www.shop.test".to_owned(),
                Some(first.to_owned())
            ),
        ]
    );
    let attempts: i64 = conn
        .query_row("SELECT COUNT(*) FROM certificate_attempts", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(attempts, 1);
    // Keys are enforced again, and they point at the table by its name.
    let on: i64 = conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .unwrap();
    assert_eq!(on, 1);
    foreign_keys_name_domains(&conn);
    assert_eq!(
        probe(&conn, "DELETE FROM domains WHERE id = ?1", [first]),
        Answer::InUse,
        "a domain others redirect to stays"
    );

    // The panel's domain: one, exact, redirecting nowhere.
    assert_eq!(
        probe(
            &conn,
            "INSERT INTO domains VALUES (?1, NULL, 'panel.test', 0, 3, NULL)",
            [PROBE]
        ),
        Answer::Written
    );
    for (sql, expected) in [
        (
            "INSERT INTO domains VALUES (?1, NULL, '*.panel.test', 1, 3, NULL)",
            Answer::Refused,
        ),
        (
            "INSERT INTO domains VALUES (?1, NULL, 'panel.test', 0, 3, '0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e11')",
            Answer::Refused,
        ),
    ] {
        assert_eq!(probe(&conn, sql, [PROBE]), expected, "{sql}");
    }
    conn.execute(
        "INSERT INTO domains VALUES (?1, NULL, 'panel.test', 0, 3, NULL)",
        [PROBE],
    )
    .unwrap();
    assert_eq!(
        probe(
            &conn,
            "INSERT INTO domains VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e13', NULL, 'other.test', 0, 4, NULL)",
            [],
        ),
        Answer::Duplicate,
        "a second panel domain"
    );
}
