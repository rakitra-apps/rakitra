//! Each Git source's token (migration 0011, ADR 0011 amendment 3.5d): set
//! sealed, replaced, read for a fetch, deleted, dropped when the origin
//! changes, gone with its source and its app, rotated, and held to the
//! schema's rules.

use std::path::PathBuf;

use rakitra_core::{AppId, GitBranch, GitToken, GitUrl, GitUsername};
use rakitra_crypto::{KeyId, Keyring, MasterKey};

use crate::{Actor, App, AuditEvent, Database, DbError, NewApp, ServerRole};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    app: App,
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

/// The fixture's source URL.
const SOURCE: &str = "https://git.example.com/shop/web.git";

fn url(text: &str) -> GitUrl {
    text.parse().unwrap()
}

fn branch(text: &str) -> GitBranch {
    text.parse().unwrap()
}

fn token(text: &str) -> GitToken {
    text.parse().unwrap()
}

fn user(text: &str) -> GitUsername {
    text.parse().unwrap()
}

fn key(n: u8) -> MasterKey {
    MasterKey::from_bytes(KeyId::new(u32::from(n)).unwrap(), &[n; 32]).unwrap()
}

fn ring(ids: &[u8]) -> Keyring {
    Keyring::new(ids.iter().copied().map(key)).unwrap()
}

fn id(n: u32) -> KeyId {
    KeyId::new(n).unwrap()
}

async fn app(db: &Database, environment: rakitra_core::EnvironmentId, name: &str) -> App {
    let server = db.servers().await.unwrap().remove(0);
    let new = NewApp {
        environment_id: environment,
        server_id: server.id,
        name: name.parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    db.create_app(&owner(), &new).await.unwrap()
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let dir: PathBuf = parent.path().join("data");
    let db = Database::open(&dir).unwrap();
    let actor = owner();
    db.add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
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
    let app = app(&db, environment.id, "web").await;
    db.set_git_source(&actor, app.id, &url(SOURCE), &branch("main"))
        .await
        .unwrap();
    Fixture {
        _parent: parent,
        db,
        app,
    }
}

async fn events(db: &Database) -> Vec<AuditEvent> {
    db.audit_events(0, 1000).await.unwrap()
}

async fn actions(db: &Database) -> Vec<(String, Option<String>)> {
    events(db)
        .await
        .into_iter()
        .map(|event| (event.action, event.target))
        .collect()
}

/// Runs `sql` on the writer as it is, constraints on.
async fn raw(db: &Database, sql: String) -> Result<(), DbError> {
    db.write(move |conn| {
        conn.execute_batch(&sql)?;
        Ok(())
    })
    .await
}

async fn count(db: &Database, sql: &'static str) -> i64 {
    db.read(move |conn| Ok(conn.query_row(sql, [], |row| row.get(0))?))
        .await
        .unwrap()
}

/// The stored row of the fixture's token: username, key id, sealed bytes.
async fn stored(db: &Database) -> (String, i64, Vec<u8>) {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT username, key_id, sealed FROM git_tokens",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    })
    .await
    .unwrap()
}

async fn set(f: &Fixture, keyring: &Keyring, name: &str, secret: &str) -> Result<(), DbError> {
    f.db.set_git_token(
        &owner(),
        keyring,
        f.app.id,
        &url(SOURCE),
        &user(name),
        &token(secret),
    )
    .await
}

// --- Set, read, delete ------------------------------------------------------

#[tokio::test]
async fn a_token_is_stored_sealed_and_opens_for_a_fetch() {
    let f = fixture().await;
    let before = f.db.git_source(f.app.id).await.unwrap().unwrap();
    assert_eq!(before.token_username, None);
    let (source, auth) =
        f.db.git_fetch(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(source, before);
    assert!(auth.is_none());

    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();

    let (username, key_id, sealed) = stored(&f.db).await;
    assert_eq!((username.as_str(), key_id), ("x-access-token", 1));
    assert_eq!(sealed.first(), Some(&0x01));
    assert!(
        !sealed.windows(10).any(|bytes| bytes == b"ghp_secret"),
        "the token is stored in the clear"
    );
    let source = f.db.git_source(f.app.id).await.unwrap().unwrap();
    assert_eq!(source.token_username, Some(user("x-access-token")));
    let (fetched, auth) =
        f.db.git_fetch(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    let auth = auth.unwrap();
    assert_eq!(fetched, source);
    assert_eq!(auth.username, user("x-access-token"));
    assert_eq!(auth.token.expose_secret(), "ghp_secret");
    assert!(!format!("{auth:?}").contains("ghp_secret"));
    let target = format!("web ({})", f.app.id);
    assert!(
        actions(&f.db)
            .await
            .contains(&("git_source.token_set".to_owned(), Some(target)))
    );
}

#[tokio::test]
async fn setting_again_replaces_the_token_and_its_username() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "first")
        .await
        .unwrap();

    set(&f, &ring(&[1, 2]), "x-token-auth", "second")
        .await
        .unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 1);
    let (username, key_id, _) = stored(&f.db).await;
    assert_eq!((username.as_str(), key_id), ("x-token-auth", 2));
    let (_, auth) =
        f.db.git_fetch(&ring(&[2]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(auth.unwrap().token.expose_secret(), "second");
}

#[tokio::test]
async fn deleting_removes_the_token_and_is_audited() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();

    f.db.delete_git_token(&owner(), f.app.id).await.unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 0);
    let source = f.db.git_source(f.app.id).await.unwrap().unwrap();
    assert_eq!(source.token_username, None);
    let target = format!("web ({})", f.app.id);
    assert!(
        actions(&f.db)
            .await
            .contains(&("git_source.token_delete".to_owned(), Some(target)))
    );
    let again = f.db.delete_git_token(&owner(), f.app.id).await;
    assert!(matches!(
        again,
        Err(DbError::NotFound { what: "git token" })
    ));
}

#[tokio::test]
async fn a_token_needs_a_known_app_with_a_git_source() {
    let f = fixture().await;
    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();
    let before = actions(&f.db).await;
    let unknown = AppId::generate();
    let keyring = ring(&[1]);
    let (name, secret) = (user("x-access-token"), token("ghp_secret"));

    let no_source =
        f.db.set_git_token(&owner(), &keyring, f.app.id, &url(SOURCE), &name, &secret)
            .await;
    let no_app =
        f.db.set_git_token(&owner(), &keyring, unknown, &url(SOURCE), &name, &secret)
            .await;
    let deleted = f.db.delete_git_token(&owner(), unknown).await;
    let fetched = f.db.git_fetch(&keyring, unknown).await;

    assert!(matches!(
        no_source,
        Err(DbError::NotFound { what: "git source" })
    ));
    assert!(matches!(no_app, Err(DbError::NotFound { what: "app" })));
    assert!(matches!(deleted, Err(DbError::NotFound { what: "app" })));
    assert!(matches!(fetched, Err(DbError::NotFound { what: "app" })));
    assert!(f.db.git_fetch(&keyring, f.app.id).await.unwrap().is_none());
    assert_eq!(actions(&f.db).await, before);
}

#[tokio::test]
async fn a_token_that_does_not_open_fails_the_fetch() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();

    // Key 1 is gone; key 1 under other bytes; the bytes changed.
    let missing = f.db.git_fetch(&ring(&[2]), f.app.id).await;
    let wrong = Keyring::new([MasterKey::from_bytes(id(1), &[9; 32]).unwrap()]).unwrap();
    let wrong = f.db.git_fetch(&wrong, f.app.id).await;
    raw(
        &f.db,
        "UPDATE git_tokens SET sealed = CAST(substr(sealed, 1, 40) \
             || CASE WHEN substr(sealed, 41, 1) = x'00' THEN x'01' ELSE x'00' END \
             || substr(sealed, 42) AS BLOB)"
            .to_owned(),
    )
    .await
    .unwrap();
    let tampered = f.db.git_fetch(&ring(&[1]), f.app.id).await;

    for result in [missing, wrong, tampered] {
        assert!(matches!(result, Err(DbError::Crypto(_))), "{result:?}");
    }
}

#[tokio::test]
async fn a_token_moved_to_another_app_does_not_open() {
    let f = fixture().await;
    let environment = f.app.environment_id;
    let other = app(&f.db, environment, "api").await;
    f.db.set_git_source(
        &owner(),
        other.id,
        &url("https://git.example.com/o"),
        &branch("main"),
    )
    .await
    .unwrap();
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();
    raw(
        &f.db,
        format!(
            "INSERT INTO git_tokens SELECT '{}', username, sealed, key_id, created_at, updated_at \
             FROM git_tokens",
            other.id
        ),
    )
    .await
    .unwrap();

    let fetched = f.db.git_fetch(&ring(&[1]), other.id).await;

    assert!(matches!(fetched, Err(DbError::Crypto(_))), "{fetched:?}");
}

// --- The origin ---------------------------------------------------------------

#[tokio::test]
async fn a_new_origin_drops_the_token_in_the_same_change() {
    let f = fixture().await;
    let cases = [
        "https://evil.example.com/shop/web.git",
        "https://git.example.com:8443/shop/web.git",
    ];
    for new in cases {
        f.db.set_git_source(
            &owner(),
            f.app.id,
            &url("https://git.example.com/shop/web.git"),
            &branch("main"),
        )
        .await
        .unwrap();
        set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
            .await
            .unwrap();
        let before = events(&f.db).await.len();

        f.db.set_git_source(&owner(), f.app.id, &url(new), &branch("main"))
            .await
            .unwrap();

        assert_eq!(
            count(&f.db, "SELECT count(*) FROM git_tokens").await,
            0,
            "{new}"
        );
        let source = f.db.git_source(f.app.id).await.unwrap().unwrap();
        assert_eq!(source.token_username, None);
        let added: Vec<String> = events(&f.db)
            .await
            .split_off(before)
            .into_iter()
            .map(|event| event.action)
            .collect();
        assert_eq!(
            added,
            ["git_source.token_delete", "git_source.set"],
            "{new}"
        );
    }
}

#[tokio::test]
async fn the_same_origin_keeps_the_token() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();
    let cases = [
        ("https://git.example.com/shop/other.git", "main"),
        ("https://git.example.com:443/shop/web.git", "release"),
        ("https://GIT.example.com/shop/web.git", "main"),
    ];
    for (new, on) in cases {
        let before = events(&f.db).await.len();

        f.db.set_git_source(&owner(), f.app.id, &url(new), &branch(on))
            .await
            .unwrap();

        let source = f.db.git_source(f.app.id).await.unwrap().unwrap();
        assert_eq!(source.token_username, Some(user("x-access-token")), "{new}");
        let added: Vec<String> = events(&f.db)
            .await
            .split_off(before)
            .into_iter()
            .map(|event| event.action)
            .collect();
        assert_eq!(added, ["git_source.set"], "{new}");
    }
}

#[tokio::test]
async fn a_token_is_refused_once_its_source_points_to_another_server() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    // The token was entered for SOURCE; the source moved before it landed.
    let cases = [
        "https://evil.example.com/shop/web.git",
        "https://git.example.com:8443/shop/web.git",
    ];
    for moved in cases {
        f.db.set_git_source(&owner(), f.app.id, &url(moved), &branch("main"))
            .await
            .unwrap();
        let before = actions(&f.db).await;

        let refused =
            f.db.set_git_token(
                &owner(),
                &keyring,
                f.app.id,
                &url(SOURCE),
                &user("x-access-token"),
                &token("ghp_secret"),
            )
            .await;

        assert!(matches!(refused, Err(DbError::GitOriginChanged)), "{moved}");
        assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 0);
        assert_eq!(actions(&f.db).await, before, "{moved}");
    }
}

#[tokio::test]
async fn a_token_for_another_path_on_the_same_server_is_taken() {
    let f = fixture().await;
    let keyring = ring(&[1]);

    for given in [
        "https://git.example.com/shop/other.git",
        "https://git.example.com:443/shop/web.git",
    ] {
        f.db.set_git_token(
            &owner(),
            &keyring,
            f.app.id,
            &url(given),
            &user("x-access-token"),
            &token("ghp_secret"),
        )
        .await
        .unwrap();
    }

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 1);
}

#[tokio::test]
async fn a_token_is_refused_as_corrupt_while_the_stored_url_does_not_read() {
    let f = fixture().await;
    raw(
        &f.db,
        "UPDATE git_sources SET url = 'https://localhost/x'".to_owned(),
    )
    .await
    .unwrap();

    let refused = set(&f, &ring(&[1]), "x-access-token", "ghp_secret").await;

    assert!(
        matches!(
            refused,
            Err(DbError::Corrupt {
                what: "git source url"
            })
        ),
        "{refused:?}"
    );
    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 0);
}

#[tokio::test]
async fn a_stored_url_that_no_longer_reads_drops_the_token() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();
    raw(
        &f.db,
        "UPDATE git_sources SET url = 'https://localhost/x'".to_owned(),
    )
    .await
    .unwrap();

    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://git.example.com/shop/web.git"),
        &branch("main"),
    )
    .await
    .unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 0);
}

// --- Gone with the source and the app ---------------------------------------

#[tokio::test]
async fn the_token_goes_with_its_source_and_its_app() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();

    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 0);

    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://git.example.com/shop/web.git"),
        &branch("main"),
    )
    .await
    .unwrap();
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();

    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_tokens").await, 0);
    assert_eq!(count(&f.db, "SELECT count(*) FROM git_sources").await, 0);
}

#[tokio::test]
async fn a_source_with_a_token_cannot_be_dropped_behind_its_back() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();

    let dropped = raw(&f.db, "DELETE FROM git_sources".to_owned()).await;

    assert!(dropped.is_err());
}

// --- The schema ---------------------------------------------------------------

#[tokio::test]
async fn the_schema_keeps_what_a_row_can_hold_near_the_rules() {
    let f = fixture().await;
    let app = f.app.id;
    // A header for key 1 (0x01, then 00000001), then `n` more bytes.
    let sealed = |n: usize| format!("x'0100000001{}'", "ab".repeat(n));
    let refused = [
        ("x-access-token".to_owned(), sealed(40), 2_i64),
        (
            "x-access-token".to_owned(),
            format!("x'0200000001{}'", "ab".repeat(41)),
            1,
        ),
        ("x-access-token".to_owned(), sealed(40), 0),
        ("x-access-token".to_owned(), sealed(40), 4_294_967_296),
        ("x-access-token".to_owned(), sealed(40), -1),
        ("x-access-token".to_owned(), sealed(40), 1),
        ("x-access-token".to_owned(), sealed(1065), 1),
        (String::new(), sealed(41), 1),
        ("a".repeat(65), sealed(41), 1),
        ("user:name".to_owned(), sealed(41), 1),
        ("user name".to_owned(), sealed(41), 1),
        ("üser".to_owned(), sealed(41), 1),
        ("x-access-token".to_owned(), "'text'".to_owned(), 1),
    ];
    for (username, value, key_id) in refused {
        let insert = format!(
            "INSERT INTO git_tokens VALUES ('{app}', '{username}', {value}, {key_id}, 1, 1)"
        );
        assert!(
            raw(&f.db, insert).await.is_err(),
            "{username} {value} {key_id}"
        );
    }
    for (username, value) in [
        ("a".to_owned(), sealed(41)),
        (
            "A-z.0_9@+".repeat(8).split_at(64).0.to_owned(),
            sealed(1064),
        ),
    ] {
        raw(&f.db, "DELETE FROM git_tokens".to_owned())
            .await
            .unwrap();
        let insert =
            format!("INSERT INTO git_tokens VALUES ('{app}', '{username}', {value}, 1, 1, 1)");
        raw(&f.db, insert).await.unwrap();
    }
}

#[tokio::test]
async fn a_token_without_a_source_cannot_be_stored() {
    let f = fixture().await;
    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();
    let value = format!("x'0100000001{}'", "ab".repeat(41));

    let insert = format!(
        "INSERT INTO git_tokens VALUES ('{}', 'x-access-token', {value}, 1, 1, 1)",
        f.app.id
    );

    assert!(raw(&f.db, insert).await.is_err());
}

/// Runs `sql` with the CHECKs and foreign keys off, as a row changed
/// outside Rakitra would be.
async fn tamper(db: &Database, sql: &str) {
    raw(
        db,
        format!(
            "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON; {sql}; \
             PRAGMA ignore_check_constraints = OFF; PRAGMA foreign_keys = ON;"
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_row_changed_outside_rakitra_is_reported_corrupt() {
    let cases = [
        (
            "UPDATE git_tokens SET username = 'a:b'",
            "git token username",
        ),
        ("UPDATE git_tokens SET key_id = 2", "git token"),
        ("UPDATE git_tokens SET key_id = 0", "git token key id"),
    ];
    for (sql, what) in cases {
        let f = fixture().await;
        set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
            .await
            .unwrap();
        tamper(&f.db, sql).await;

        let fetched = f.db.git_fetch(&ring(&[1, 2]), f.app.id).await;

        assert!(
            matches!(&fetched, Err(DbError::Corrupt { what: found }) if *found == what),
            "{sql}: {fetched:?}"
        );
    }
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
        .await
        .unwrap();
    tamper(&f.db, "UPDATE git_tokens SET username = 'a:b'").await;
    let read = f.db.git_source(f.app.id).await;
    assert!(
        matches!(
            read,
            Err(DbError::Corrupt {
                what: "git token username"
            })
        ),
        "{read:?}"
    );
    tamper(&f.db, "UPDATE git_tokens SET username = 'a', key_id = -1").await;
    let counted = f.db.git_token_key_counts().await;
    let sampled = f.db.git_token_keys_that_fail(&ring(&[1])).await;
    for result in [counted.map(|_| ()), sampled.map(|_| ())] {
        assert!(
            matches!(
                result,
                Err(DbError::Corrupt {
                    what: "git token key id"
                })
            ),
            "{result:?}"
        );
    }
}

// --- Rotation ---------------------------------------------------------------

/// Five apps under the fixture's environment, each with a source and a
/// token sealed with key 1, the fixture's app first.
async fn five_tokens(f: &Fixture) -> Vec<AppId> {
    let mut apps = vec![f.app.id];
    for n in 0..4 {
        let other = app(&f.db, f.app.environment_id, &format!("a{n}")).await;
        f.db.set_git_source(
            &owner(),
            other.id,
            &url("https://git.example.com/o"),
            &branch("main"),
        )
        .await
        .unwrap();
        apps.push(other.id);
    }
    for app in &apps {
        f.db.set_git_token(
            &owner(),
            &ring(&[1]),
            *app,
            &url(SOURCE),
            &user("x-access-token"),
            &token(&format!("t-{app}")),
        )
        .await
        .unwrap();
    }
    apps
}

#[tokio::test]
async fn rotation_reseals_tokens_in_audited_batches() {
    let f = fixture().await;
    let apps = five_tokens(&f).await;
    let before = events(&f.db).await.len();
    let both = ring(&[1, 2]);

    let first = f.db.rekey_git_tokens_in(&both, 2, 1).await.unwrap();
    let rest = f.db.rekey_git_tokens(&both).await.unwrap();
    let again = f.db.rekey_git_tokens(&both).await.unwrap();

    assert_eq!((first.resealed, first.complete), (2, false));
    assert_eq!((rest.resealed, rest.complete), (3, true));
    assert_eq!(
        (again.resealed, again.unopened, again.complete),
        (0, 0, true)
    );
    assert_eq!(f.db.git_token_key_counts().await.unwrap(), [(id(2), 5)]);
    for app in apps {
        let (_, auth) = f.db.git_fetch(&ring(&[2]), app).await.unwrap().unwrap();
        assert_eq!(auth.unwrap().token.expose_secret(), format!("t-{app}"));
    }
    let rekeys = events(&f.db).await.split_off(before);
    assert!(
        rekeys
            .iter()
            .all(|event| event.action == "git_source.token.rekey"
                && event.actor == "rakitrad"
                && event.source == "rotation"),
        "{rekeys:?}"
    );
    assert_eq!(
        rekeys
            .iter()
            .map(|event| event.target.clone().unwrap())
            .collect::<Vec<_>>(),
        ["2 Git tokens to key 2", "3 Git tokens to key 2"]
    );
}

#[tokio::test]
async fn rotation_passes_a_token_it_cannot_open_and_the_wrong_key_is_found() {
    let f = fixture().await;
    let other = app(&f.db, f.app.environment_id, "api").await;
    f.db.set_git_source(
        &owner(),
        other.id,
        &url("https://git.example.com/o"),
        &branch("main"),
    )
    .await
    .unwrap();
    set(&f, &ring(&[1]), "x-access-token", "one").await.unwrap();
    f.db.set_git_token(
        &owner(),
        &ring(&[3]),
        other.id,
        &url(SOURCE),
        &user("x-access-token"),
        &token("two"),
    )
    .await
    .unwrap();
    // Key 3 under its id but with other bytes.
    let wrong = MasterKey::from_bytes(id(3), &[9; 32]).unwrap();
    let ring_wrong = Keyring::new([key(1), wrong, key(4)]).unwrap();

    let failing = f.db.git_token_keys_that_fail(&ring_wrong).await.unwrap();
    let rekeyed = f.db.rekey_git_tokens(&ring_wrong).await.unwrap();

    assert_eq!(failing, [id(3)]);
    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (1, 1, true)
    );
    assert_eq!(
        f.db.git_token_key_counts().await.unwrap(),
        [(id(3), 1), (id(4), 1)]
    );
    assert_eq!(
        f.db.git_token_keys_that_fail(&ring(&[1, 3, 4]))
            .await
            .unwrap(),
        []
    );
}

#[tokio::test]
async fn a_batch_where_nothing_opens_is_passed_and_the_rotation_goes_on() {
    let f = fixture().await;
    let other = app(&f.db, f.app.environment_id, "api").await;
    f.db.set_git_source(
        &owner(),
        other.id,
        &url("https://git.example.com/o"),
        &branch("main"),
    )
    .await
    .unwrap();
    // The fixture's app comes first by id: its batch opens, the next does not.
    let (first, second) = (f.app.id.to_string(), other.id.to_string());
    assert!(first < second);
    set(&f, &ring(&[1]), "x-access-token", "one").await.unwrap();
    f.db.set_git_token(
        &owner(),
        &ring(&[3]),
        other.id,
        &url(SOURCE),
        &user("x-access-token"),
        &token("two"),
    )
    .await
    .unwrap();
    let before = events(&f.db).await.len();

    let rekeyed =
        f.db.rekey_git_tokens_in(&ring(&[1, 4]), 1, 10)
            .await
            .unwrap();

    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (1, 1, true)
    );
    let added: Vec<_> = events(&f.db)
        .await
        .split_off(before)
        .into_iter()
        .map(|event| event.target)
        .collect();
    assert_eq!(added, [Some("1 Git tokens to key 4".to_owned())]);
}

#[tokio::test]
async fn one_token_that_opens_clears_its_key() {
    let f = fixture().await;
    let apps = five_tokens(&f).await;
    // The first sample, by rowid, no longer opens; the others still do.
    raw(
        &f.db,
        format!(
            "UPDATE git_tokens SET sealed = CAST(substr(sealed, 1, 40) \
                 || CASE WHEN substr(sealed, 41, 1) = x'00' THEN x'01' ELSE x'00' END \
                 || substr(sealed, 42) AS BLOB) WHERE app_id = '{}'",
            apps[0]
        ),
    )
    .await
    .unwrap();

    assert_eq!(
        f.db.git_token_keys_that_fail(&ring(&[1])).await.unwrap(),
        []
    );
    assert_eq!(
        f.db.git_token_keys_that_fail(&ring(&[2])).await.unwrap(),
        [id(1)]
    );
}

#[tokio::test]
async fn rotation_never_overwrites_a_token_set_in_between() {
    let f = fixture().await;
    set(&f, &ring(&[1]), "x-access-token", "old").await.unwrap();
    let (_, _, read) = stored(&f.db).await;
    let resealed = ring(&[1, 2])
        .seal_git_token(f.app.id, &token("old"))
        .unwrap();
    // Set again under key 1: a fresh nonce, so the bytes rotation read are
    // gone.
    set(&f, &ring(&[1]), "x-access-token", "new").await.unwrap();
    let app = f.app.id.to_string();

    let changed =
        f.db.write(move |conn| {
            Ok(conn.execute(
                crate::sql::REKEY_GIT_TOKEN,
                rusqlite::params![app, read, 2, resealed],
            )?)
        })
        .await
        .unwrap();

    assert_eq!(changed, 0);
    let (_, auth) =
        f.db.git_fetch(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(auth.unwrap().token.expose_secret(), "new");
}

// --- Refused writes ----------------------------------------------------------

/// What a refused change must leave as it was: the sources, the tokens and
/// the audit log.
async fn state(db: &Database) -> (Vec<(String, String)>, Vec<(String, i64, Vec<u8>)>, i64) {
    let sources = db
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT url, branch FROM git_sources ORDER BY app_id")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .unwrap();
    let tokens = db
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT username, key_id, sealed FROM git_tokens ORDER BY app_id")?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .unwrap();
    (
        sources,
        tokens,
        count(db, "SELECT count(*) FROM audit_log").await,
    )
}

/// Runs change number `change` on the fixture.
async fn change(f: &Fixture, change: usize) -> Result<(), DbError> {
    let actor = owner();
    match change {
        // A new origin, which drops the token.
        0 => {
            f.db.set_git_source(
                &actor,
                f.app.id,
                &url("https://other.example.com/x.git"),
                &branch("main"),
            )
            .await
            .map(drop)
        }
        1 => set(f, &ring(&[1]), "x-token-auth", "replaced").await,
        2 => f.db.delete_git_token(&actor, f.app.id).await,
        3 => f.db.delete_git_source(&actor, f.app.id).await,
        _ => f.db.rekey_git_tokens(&ring(&[1, 2])).await.map(drop),
    }
}

#[tokio::test]
async fn a_change_the_database_refuses_leaves_the_source_the_token_and_the_log() {
    // Stands in for any failure of a write: a full disk, an I/O error, a
    // constraint added later.
    let mut refusals = vec![("audit_log", "INSERT")];
    for table in ["git_sources", "git_tokens"] {
        for event in ["INSERT", "UPDATE", "DELETE"] {
            refusals.push((table, event));
        }
    }
    let mut refused = [false; 5];
    for (table, event) in refusals {
        for (index, was_refused) in refused.iter_mut().enumerate() {
            let f = fixture().await;
            set(&f, &ring(&[1]), "x-access-token", "ghp_secret")
                .await
                .unwrap();
            raw(
                &f.db,
                format!(
                    "CREATE TEMP TRIGGER refuse BEFORE {event} ON main.{table} \
                     BEGIN SELECT RAISE(ABORT, 'refused'); END"
                ),
            )
            .await
            .unwrap();
            let before = state(&f.db).await;

            let result = change(&f, index).await;

            if let Err(error) = result {
                assert!(
                    matches!(error, DbError::Sqlite(_)),
                    "{table} {event} {index}: {error:?}"
                );
                assert_eq!(state(&f.db).await, before, "{table} {event} {index}");
                *was_refused = true;
            }
        }
    }
    // Every change writes, so every one was refused by some trigger.
    assert_eq!(refused, [true; 5]);
}
