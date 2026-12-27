//! Each Git source's webhook (migration 0012, ADR 0014): set sealed,
//! replaced, read for a delivery, deleted, dropped when the origin moves,
//! gone with its source and its app, pushes recorded once and queued or coalesced,
//! deliveries purged after 7 days, rotated, and held to the schema's rules.

use std::path::PathBuf;

use rakitra_auth::WebhookSecret;
use rakitra_core::{AppId, GitBranch, GitUrl, WebhookDelivery, WebhookProvider};
use rakitra_crypto::{KeyId, Keyring, MasterKey};
use secrecy::SecretBox;

use crate::{
    Actor, App, AuditEvent, Database, DbError, DeploymentKind, DeploymentState,
    MAX_QUEUED_DEPLOYMENTS, NewApp, ServerRole, WEBHOOK_DELIVERY_KEPT_MS, WebhookPush,
};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    app: App,
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn github() -> Actor {
    Actor::new("webhook", "github").unwrap()
}

/// The fixture's source URL.
const SOURCE: &str = "https://git.example.com/shop/web.git";

fn url(text: &str) -> GitUrl {
    text.parse().unwrap()
}

fn branch(text: &str) -> GitBranch {
    text.parse().unwrap()
}

fn delivery(text: &str) -> WebhookDelivery {
    text.parse().unwrap()
}

/// A secret whose every byte is `n`.
fn secret(n: u8) -> WebhookSecret {
    WebhookSecret::new(SecretBox::new(Box::new([n; 32])))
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

/// An app `web` with a Git source but no webhook.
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

/// The fixture with a webhook whose secret is all 7s, sealed with key 1.
async fn hooked() -> Fixture {
    let f = fixture().await;
    f.db.set_git_webhook(&owner(), &ring(&[1]), f.app.id, &secret(7))
        .await
        .unwrap();
    f
}

async fn events(db: &Database) -> Vec<AuditEvent> {
    db.audit_events(0, 1000).await.unwrap()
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

/// The stored row of the fixture's webhook: key id and sealed bytes.
async fn stored(db: &Database) -> (i64, Vec<u8>) {
    db.read(|conn| {
        Ok(
            conn.query_row("SELECT key_id, sealed FROM git_webhooks", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?,
        )
    })
    .await
    .unwrap()
}

async fn push(f: &Fixture, provider: WebhookProvider, id: &str) -> Result<WebhookPush, DbError> {
    let actor = Actor::new("webhook", provider.as_str()).unwrap();
    f.db.record_webhook_push(&actor, f.app.id, provider, &delivery(id))
        .await
}

// --- Set, read, delete ------------------------------------------------------

#[tokio::test]
async fn a_secret_is_stored_sealed_and_opens_for_a_delivery() {
    let f = fixture().await;
    assert!(
        !f.db
            .git_source(f.app.id)
            .await
            .unwrap()
            .unwrap()
            .has_webhook
    );

    f.db.set_git_webhook(&owner(), &ring(&[1]), f.app.id, &secret(7))
        .await
        .unwrap();

    let (key_id, sealed) = stored(&f.db).await;
    assert_eq!(key_id, 1);
    assert_eq!(sealed.len(), rakitra_crypto::SEALED_WEBHOOK_SECRET_LEN);
    assert!(!sealed.windows(32).any(|window| window == [7; 32]));
    let (found, opened) =
        f.db.git_webhook(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(found, branch("main"));
    assert_eq!(opened.expose_secret(), &[7; 32]);
    assert!(
        f.db.git_source(f.app.id)
            .await
            .unwrap()
            .unwrap()
            .has_webhook
    );
    let last = events(&f.db).await.pop().unwrap();
    assert_eq!(last.action, "git_source.webhook_set");
    assert_eq!(last.target.unwrap(), format!("web ({})", f.app.id));
}

#[tokio::test]
async fn setting_again_replaces_the_secret() {
    let f = hooked().await;
    let (_, before) = stored(&f.db).await;

    f.db.set_git_webhook(&owner(), &ring(&[2, 1]), f.app.id, &secret(9))
        .await
        .unwrap();

    let (key_id, after) = stored(&f.db).await;
    assert_eq!(key_id, 2);
    assert_ne!(before, after);
    assert_eq!(count(&f.db, "SELECT count(*) FROM git_webhooks").await, 1);
    let (_, opened) =
        f.db.git_webhook(&ring(&[2]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(opened.expose_secret(), &[9; 32]);
}

#[tokio::test]
async fn a_webhook_needs_a_known_app_with_a_git_source() {
    let f = fixture().await;
    let unknown = AppId::generate();

    let no_app =
        f.db.set_git_webhook(&owner(), &ring(&[1]), unknown, &secret(1))
            .await;
    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();
    let no_source =
        f.db.set_git_webhook(&owner(), &ring(&[1]), f.app.id, &secret(1))
            .await;

    assert!(
        matches!(no_app, Err(DbError::NotFound { what: "app" })),
        "{no_app:?}"
    );
    assert!(
        matches!(no_source, Err(DbError::NotFound { what: "git source" })),
        "{no_source:?}"
    );
    assert_eq!(count(&f.db, "SELECT count(*) FROM git_webhooks").await, 0);
}

#[tokio::test]
async fn a_webhook_is_deleted_once() {
    let f = hooked().await;

    f.db.delete_git_webhook(&owner(), f.app.id).await.unwrap();
    let again = f.db.delete_git_webhook(&owner(), f.app.id).await;
    let unknown = f.db.delete_git_webhook(&owner(), AppId::generate()).await;

    assert!(
        matches!(
            again,
            Err(DbError::NotFound {
                what: "git webhook"
            })
        ),
        "{again:?}"
    );
    assert!(
        matches!(unknown, Err(DbError::NotFound { what: "app" })),
        "{unknown:?}"
    );
    assert!(
        f.db.git_webhook(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !f.db
            .git_source(f.app.id)
            .await
            .unwrap()
            .unwrap()
            .has_webhook
    );
    let last = events(&f.db).await.pop().unwrap();
    assert_eq!(last.action, "git_source.webhook_delete");
}

#[tokio::test]
async fn an_unknown_app_and_one_without_a_webhook_read_the_same() {
    let f = fixture().await;

    assert!(
        f.db.git_webhook(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.db.git_webhook(&ring(&[1]), AppId::generate())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_secret_that_does_not_open_fails_the_read() {
    let f = hooked().await;
    let other = app(&f.db, f.app.environment_id, "api").await;
    f.db.set_git_source(&owner(), other.id, &url(SOURCE), &branch("main"))
        .await
        .unwrap();
    // The fixture's sealed secret moved onto the other app.
    raw(
        &f.db,
        format!(
            "INSERT INTO git_webhooks SELECT '{}', sealed, key_id, created_at FROM git_webhooks",
            other.id
        ),
    )
    .await
    .unwrap();
    let wrong = Keyring::new([MasterKey::from_bytes(id(1), &[9; 32]).unwrap()]).unwrap();

    let moved = f.db.git_webhook(&ring(&[1]), other.id).await;
    let missing = f.db.git_webhook(&ring(&[2]), f.app.id).await;
    let wrong = f.db.git_webhook(&wrong, f.app.id).await;

    for read in [moved, missing, wrong] {
        assert!(matches!(read, Err(DbError::Crypto(_))), "{read:?}");
    }
}

// --- Origins, sources and apps ------------------------------------------------

#[tokio::test]
async fn the_webhook_stays_with_its_repository_and_goes_when_the_url_changes() {
    let f = hooked().await;
    let before = events(&f.db).await.len();

    // Another branch of the same repository keeps it.
    let stayed =
        f.db.set_git_source(&owner(), f.app.id, &url(SOURCE), &branch("release"))
            .await
            .unwrap();

    assert!(stayed.has_webhook);
    let (found, opened) =
        f.db.git_webhook(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(found, branch("release"));
    assert_eq!(opened.expose_secret(), &[7; 32]);

    // Another repository on the same server: its old host still holds
    // the secret, so it goes, while the token for that server stays.
    let other_repo = url("https://git.example.com/shop/other.git");
    let moved =
        f.db.set_git_source(&owner(), f.app.id, &other_repo, &branch("release"))
            .await
            .unwrap();

    assert!(!moved.has_webhook);
    assert!(
        f.db.git_webhook(&ring(&[1]), f.app.id)
            .await
            .unwrap()
            .is_none()
    );

    // Another server drops it too.
    f.db.set_git_webhook(&owner(), &ring(&[1]), f.app.id, &secret(7))
        .await
        .unwrap();
    let elsewhere =
        f.db.set_git_source(
            &owner(),
            f.app.id,
            &url("https://other.example.org/x.git"),
            &branch("release"),
        )
        .await
        .unwrap();

    assert!(!elsewhere.has_webhook);
    let after = events(&f.db).await.split_off(before);
    assert_eq!(
        after
            .iter()
            .map(|event| event.action.as_str())
            .collect::<Vec<_>>(),
        [
            "git_source.set",
            "git_source.webhook_delete",
            "git_source.set",
            "git_source.webhook_set",
            "git_source.webhook_delete",
            "git_source.set"
        ]
    );
    assert_eq!(
        after[1].target.as_deref(),
        Some(format!("web ({})", f.app.id).as_str())
    );

    // Moving again with no webhook writes no delete.
    f.db.set_git_source(&owner(), f.app.id, &url(SOURCE), &branch("main"))
        .await
        .unwrap();
    assert_eq!(events(&f.db).await.len(), before.saturating_add(7));
}

#[tokio::test]
async fn the_webhook_goes_with_its_source_and_with_its_app() {
    let f = hooked().await;

    push(&f, WebhookProvider::Github, "d0").await.unwrap();

    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_webhooks").await, 0);
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        0
    );

    f.db.set_git_source(&owner(), f.app.id, &url(SOURCE), &branch("main"))
        .await
        .unwrap();
    assert!(
        !f.db
            .git_source(f.app.id)
            .await
            .unwrap()
            .unwrap()
            .has_webhook
    );
    f.db.set_git_webhook(&owner(), &ring(&[1]), f.app.id, &secret(7))
        .await
        .unwrap();
    push(&f, WebhookProvider::Github, "d1").await.unwrap();
    // The app goes only without deployments that wait.
    f.db.take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    raw(&f.db, "DELETE FROM deployments".to_owned())
        .await
        .unwrap();

    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    assert_eq!(count(&f.db, "SELECT count(*) FROM git_webhooks").await, 0);
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        0
    );
    assert_eq!(count(&f.db, "SELECT count(*) FROM git_sources").await, 0);
}

#[tokio::test]
async fn rows_cannot_be_dropped_behind_their_back() {
    let f = hooked().await;
    push(&f, WebhookProvider::Github, "d1").await.unwrap();

    let source = raw(&f.db, "DELETE FROM git_sources".to_owned()).await;
    let app = raw(
        &f.db,
        "DELETE FROM git_webhooks; DELETE FROM deployments; DELETE FROM git_sources; \
         DELETE FROM apps"
            .to_owned(),
    )
    .await;

    assert!(source.is_err());
    assert!(app.is_err());
}

// --- Pushes -------------------------------------------------------------------

#[tokio::test]
async fn a_push_queues_a_git_deployment_once() {
    let f = hooked().await;
    let before = events(&f.db).await.len();

    let first = push(&f, WebhookProvider::Github, "72d3162e-cc78").await;
    let again = push(&f, WebhookProvider::Github, "72d3162e-cc78").await;

    let Ok(WebhookPush::Queued(queued)) = first else {
        panic!("{first:?}");
    };
    assert_eq!(again.unwrap(), WebhookPush::Duplicate);
    assert_eq!(queued.kind, DeploymentKind::Git);
    assert_eq!(queued.state, DeploymentState::Queued);
    assert_eq!(queued.actor, "webhook");
    assert_eq!(queued.release_id, None);
    assert_eq!(f.db.deployment(queued.id).await.unwrap().unwrap(), queued);
    let after = events(&f.db).await.split_off(before);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].action, "deployment.create");
    assert_eq!(after[0].actor, "webhook");
    assert_eq!(after[0].source, "github");
    assert_eq!(
        after[0].target.as_deref(),
        Some(format!("web ({})", queued.id).as_str())
    );
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        1
    );
}

#[tokio::test]
async fn a_push_while_a_git_deployment_waits_joins_it() {
    let f = hooked().await;
    let Ok(WebhookPush::Queued(queued)) = push(&f, WebhookProvider::Github, "a").await else {
        panic!("not queued");
    };
    let before = events(&f.db).await.len();

    let second = push(&f, WebhookProvider::Github, "b").await.unwrap();
    // The same id from the other host is another delivery.
    let third = push(&f, WebhookProvider::Gitlab, "a").await.unwrap();

    assert_eq!(second, WebhookPush::Coalesced(queued.id));
    assert_eq!(third, WebhookPush::Coalesced(queued.id));
    assert_eq!(count(&f.db, "SELECT count(*) FROM deployments").await, 1);
    let after = events(&f.db).await.split_off(before);
    assert_eq!(
        after
            .iter()
            .map(|event| (event.action.as_str(), event.source.as_str()))
            .collect::<Vec<_>>(),
        [
            ("deployment.coalesce", "github"),
            ("deployment.coalesce", "gitlab")
        ]
    );
    assert_eq!(
        after[0].target.as_deref(),
        Some(format!("web ({})", queued.id).as_str())
    );

    // Once it started, a push needs a deployment of its own.
    f.db.take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    let fourth = push(&f, WebhookProvider::Github, "c").await.unwrap();

    let WebhookPush::Queued(next) = fourth else {
        panic!("{fourth:?}");
    };
    assert_ne!(next.id, queued.id);
}

#[tokio::test]
async fn a_push_joins_only_a_git_deployment_that_waits_last() {
    let f = hooked().await;
    let upload =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();

    let pushed = push(&f, WebhookProvider::Github, "a").await.unwrap();

    let WebhookPush::Queued(git) = pushed else {
        panic!("{pushed:?}");
    };
    assert_ne!(git.id, upload.id);
    // A second Git deployment asked by hand: the last one takes the push.
    let by_hand =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Git, None)
            .await
            .unwrap();
    assert_eq!(
        push(&f, WebhookProvider::Github, "b").await.unwrap(),
        WebhookPush::Coalesced(by_hand.id)
    );
    // An upload after it would undo the push if the push ran first.
    f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    let after_upload = push(&f, WebhookProvider::Github, "c").await.unwrap();
    let WebhookPush::Queued(last) = after_upload else {
        panic!("{after_upload:?}");
    };
    assert_eq!(
        push(&f, WebhookProvider::Github, "d").await.unwrap(),
        WebhookPush::Coalesced(last.id)
    );
}

#[tokio::test]
async fn a_push_refuses_an_actor_in_sudo_mode() {
    let f = hooked().await;
    let before = events(&f.db).await.len();
    let sudo = github().in_sudo(crate::Keep {
        session: rakitra_core::SessionId::generate(),
        clock: std::sync::Arc::new(|| 0),
    });

    let refused =
        f.db.record_webhook_push(&sudo, f.app.id, WebhookProvider::Github, &delivery("a"))
            .await;

    assert!(
        matches!(
            refused,
            Err(DbError::Invalid {
                what: "actor",
                rule: "a webhook acts without a session"
            })
        ),
        "{refused:?}"
    );
    assert_eq!(events(&f.db).await.len(), before);
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        0
    );
}

#[tokio::test]
async fn a_full_queue_records_nothing_so_the_host_can_retry() {
    let f = hooked().await;
    for _ in 0..MAX_QUEUED_DEPLOYMENTS {
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    }
    let before = events(&f.db).await.len();

    let full = push(&f, WebhookProvider::Github, "a").await;

    assert!(
        matches!(
            full,
            Err(DbError::Full {
                what: "app",
                of: "queued deployments",
                max: 10
            })
        ),
        "{full:?}"
    );
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        0
    );
    assert_eq!(events(&f.db).await.len(), before);

    f.db.take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    let retried = push(&f, WebhookProvider::Github, "a").await.unwrap();

    assert!(matches!(retried, WebhookPush::Queued(_)), "{retried:?}");
}

#[tokio::test]
async fn a_push_needs_the_app_its_source_and_its_webhook() {
    let f = fixture().await;
    let unknown =
        f.db.record_webhook_push(
            &github(),
            AppId::generate(),
            WebhookProvider::Github,
            &delivery("a"),
        )
        .await;
    let no_webhook = push(&f, WebhookProvider::Github, "a").await;
    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();
    let no_source = push(&f, WebhookProvider::Github, "a").await;

    assert!(
        matches!(unknown, Err(DbError::NotFound { what: "app" })),
        "{unknown:?}"
    );
    assert!(
        matches!(
            no_webhook,
            Err(DbError::NotFound {
                what: "git webhook"
            })
        ),
        "{no_webhook:?}"
    );
    assert!(
        matches!(no_source, Err(DbError::NotFound { what: "git source" })),
        "{no_source:?}"
    );
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        0
    );
}

// --- Purge --------------------------------------------------------------------

#[tokio::test]
async fn deliveries_are_forgotten_after_7_days_in_batches() {
    let f = hooked().await;
    let app = f.app.id;
    let now = crate::database::now_unix_ms();
    // 7 days written out, so the constant itself is under test.
    let week = 7 * 24 * 3_600_000;
    assert_eq!(WEBHOOK_DELIVERY_KEPT_MS, week);
    let old = now - week - 60_000;
    let young = now - week + 60_000;
    let mut rows = Vec::new();
    for n in 0..5 {
        rows.push(format!("('{app}', 'github', 'old{n}', {old})"));
    }
    rows.push(format!("('{app}', 'gitlab', 'young', {young})"));
    raw(
        &f.db,
        format!("INSERT INTO webhook_deliveries VALUES {}", rows.join(", ")),
    )
    .await
    .unwrap();

    let first = f.db.purge_webhook_deliveries_in(2, 2).await.unwrap();
    let rest = f.db.purge_webhook_deliveries_in(2, 5).await.unwrap();
    let none = f.db.purge_webhook_deliveries().await.unwrap();
    raw(
        &f.db,
        format!("INSERT INTO webhook_deliveries VALUES ('{app}', 'github', 'late', {old})"),
    )
    .await
    .unwrap();
    let late = f.db.purge_webhook_deliveries().await.unwrap();

    // Full batches go on, the first short one ends the call.
    assert_eq!((first, rest, none, late), ((4, 2), (1, 1), 0, 1));
    assert_eq!(
        count(&f.db, "SELECT count(*) FROM webhook_deliveries").await,
        1
    );
    // A forgotten delivery counts as new again.
    assert!(matches!(
        push(&f, WebhookProvider::Github, "old0").await.unwrap(),
        WebhookPush::Queued(_)
    ));
    assert_eq!(
        push(&f, WebhookProvider::Gitlab, "young").await.unwrap(),
        WebhookPush::Duplicate
    );
}

#[cfg(feature = "testing")]
#[tokio::test]
async fn tests_can_record_a_delivery_received_at_any_time() {
    let f = hooked().await;
    let now = crate::database::now_unix_ms();
    let old = now - WEBHOOK_DELIVERY_KEPT_MS - 60_000;
    f.db.record_webhook_delivery_at(f.app.id, WebhookProvider::Github, &delivery("old"), old)
        .await
        .unwrap();
    f.db.record_webhook_delivery_at(f.app.id, WebhookProvider::Gitlab, &delivery("new"), now)
        .await
        .unwrap();

    assert_eq!(f.db.purge_webhook_deliveries().await.unwrap(), 1);
    // The young one is kept, so it is a duplicate; nothing was queued.
    assert_eq!(
        push(&f, WebhookProvider::Gitlab, "new").await.unwrap(),
        WebhookPush::Duplicate
    );
    let unknown =
        f.db.record_webhook_delivery_at(
            AppId::generate(),
            WebhookProvider::Github,
            &delivery("x"),
            now,
        )
        .await;
    assert!(unknown.is_err(), "{unknown:?}");
}

// --- The schema ---------------------------------------------------------------

#[tokio::test]
async fn the_schema_keeps_what_a_webhook_row_can_hold() {
    let f = fixture().await;
    let app = f.app.id;
    // A header for key 1 (0x01, then 00000001), then `n` more bytes.
    let sealed = |n: usize| format!("x'0100000001{}'", "ab".repeat(n));
    let refused = [
        (sealed(71), 1_i64),
        (sealed(73), 1),
        (format!("x'0200000001{}'", "ab".repeat(72)), 1),
        (sealed(72), 2),
        (sealed(72), 0),
        (sealed(72), 4_294_967_296),
        ("'text'".to_owned(), 1),
    ];
    for (value, key_id) in refused {
        let insert = format!("INSERT INTO git_webhooks VALUES ('{app}', {value}, {key_id}, 1)");
        assert!(raw(&f.db, insert).await.is_err(), "{value} {key_id}");
    }
    let insert = format!(
        "INSERT INTO git_webhooks VALUES ('{app}', {}, 1, 1)",
        sealed(72)
    );
    raw(&f.db, insert).await.unwrap();

    let other = AppId::generate();
    let insert = format!(
        "INSERT INTO git_webhooks VALUES ('{other}', {}, 1, 1)",
        sealed(72)
    );
    assert!(raw(&f.db, insert).await.is_err());
}

#[tokio::test]
async fn the_schema_keeps_what_a_delivery_row_can_hold() {
    let f = fixture().await;
    let app = f.app.id;
    let refused = [
        ("bitbucket".to_owned(), "a".to_owned()),
        ("GitHub".to_owned(), "a".to_owned()),
        ("github".to_owned(), String::new()),
        ("github".to_owned(), "a".repeat(65)),
        ("github".to_owned(), "a b".to_owned()),
        ("github".to_owned(), "a_b".to_owned()),
        ("github".to_owned(), "é".to_owned()),
    ];
    for (provider, id) in refused {
        let insert =
            format!("INSERT INTO webhook_deliveries VALUES ('{app}', '{provider}', '{id}', 1)");
        assert!(raw(&f.db, insert).await.is_err(), "{provider} {id}");
    }
    for id in ["-".to_owned(), "Az-09".repeat(12) + "abcd"] {
        let insert =
            format!("INSERT INTO webhook_deliveries VALUES ('{app}', 'github', '{id}', 1)");
        raw(&f.db, insert).await.unwrap();
    }
    let insert = format!(
        "INSERT INTO webhook_deliveries VALUES ('{}', 'github', 'a', 1)",
        AppId::generate()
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
        ("UPDATE git_webhooks SET key_id = 2", "git webhook"),
        ("UPDATE git_webhooks SET key_id = 0", "git webhook key id"),
        (
            "UPDATE git_sources SET branch = '-bad'",
            "git source branch",
        ),
    ];
    for (sql, what) in cases {
        let f = hooked().await;
        tamper(&f.db, sql).await;

        let read = f.db.git_webhook(&ring(&[1, 2]), f.app.id).await;

        assert!(
            matches!(&read, Err(DbError::Corrupt { what: found }) if *found == what),
            "{sql}: {read:?}"
        );
    }
    let f = hooked().await;
    tamper(&f.db, "UPDATE git_webhooks SET key_id = -1").await;
    let counted = f.db.git_webhook_key_counts().await;
    let sampled = f.db.git_webhook_keys_that_fail(&ring(&[1])).await;
    for result in [counted.map(|_| ()), sampled.map(|_| ())] {
        assert!(
            matches!(
                result,
                Err(DbError::Corrupt {
                    what: "git webhook key id"
                })
            ),
            "{result:?}"
        );
    }
    tamper(
        &f.db,
        &format!(
            "UPDATE deployments SET id = 'x'; INSERT INTO deployments \
             (id, app_id, kind, state, actor, created_at) \
             VALUES ('not-an-id', '{}', 'git', 'queued', 'x', 1)",
            f.app.id
        ),
    )
    .await;
    let pushed = push(&f, WebhookProvider::Github, "a").await;
    assert!(
        matches!(
            pushed,
            Err(DbError::Corrupt {
                what: "deployment id"
            })
        ),
        "{pushed:?}"
    );
}

// --- Rotation -----------------------------------------------------------------

/// Five apps under the fixture's environment, each with a source and a
/// webhook sealed with key 1, the fixture's app first.
async fn five_webhooks(f: &Fixture) -> Vec<AppId> {
    let mut apps = vec![f.app.id];
    for n in 0..4 {
        let other = app(&f.db, f.app.environment_id, &format!("a{n}")).await;
        f.db.set_git_source(&owner(), other.id, &url(SOURCE), &branch("main"))
            .await
            .unwrap();
        apps.push(other.id);
    }
    for (n, app) in (0_u8..).zip(&apps) {
        f.db.set_git_webhook(&owner(), &ring(&[1]), *app, &secret(n))
            .await
            .unwrap();
    }
    apps
}

#[tokio::test]
async fn rotation_reseals_secrets_in_audited_batches() {
    let f = fixture().await;
    let apps = five_webhooks(&f).await;
    let before = events(&f.db).await.len();
    let both = ring(&[1, 2]);

    let first = f.db.rekey_git_webhooks_in(&both, 2, 1).await.unwrap();
    let rest = f.db.rekey_git_webhooks(&both).await.unwrap();
    let again = f.db.rekey_git_webhooks(&both).await.unwrap();

    assert_eq!((first.resealed, first.complete), (2, false));
    assert_eq!((rest.resealed, rest.complete), (3, true));
    assert_eq!(
        (again.resealed, again.unopened, again.complete),
        (0, 0, true)
    );
    assert_eq!(f.db.git_webhook_key_counts().await.unwrap(), [(id(2), 5)]);
    for (n, app) in (0_u8..).zip(apps) {
        let (_, opened) = f.db.git_webhook(&ring(&[2]), app).await.unwrap().unwrap();
        assert_eq!(opened.expose_secret(), &[n; 32]);
    }
    let rekeys = events(&f.db).await.split_off(before);
    assert!(
        rekeys
            .iter()
            .all(|event| event.action == "git_source.webhook.rekey"
                && event.actor == "rakitrad"
                && event.source == "rotation"),
        "{rekeys:?}"
    );
    assert_eq!(
        rekeys
            .iter()
            .map(|event| event.target.clone().unwrap())
            .collect::<Vec<_>>(),
        ["2 webhook secrets to key 2", "3 webhook secrets to key 2"]
    );
}

#[tokio::test]
async fn rotation_passes_a_secret_it_cannot_open_and_the_wrong_key_is_found() {
    let f = hooked().await;
    let other = app(&f.db, f.app.environment_id, "api").await;
    f.db.set_git_source(&owner(), other.id, &url(SOURCE), &branch("main"))
        .await
        .unwrap();
    f.db.set_git_webhook(&owner(), &ring(&[3]), other.id, &secret(8))
        .await
        .unwrap();
    // Key 3 under its id but with other bytes.
    let wrong = MasterKey::from_bytes(id(3), &[9; 32]).unwrap();
    let ring_wrong = Keyring::new([key(1), wrong, key(4)]).unwrap();

    let failing = f.db.git_webhook_keys_that_fail(&ring_wrong).await.unwrap();
    let rekeyed = f.db.rekey_git_webhooks(&ring_wrong).await.unwrap();

    assert_eq!(failing, [id(3)]);
    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (1, 1, true)
    );
    assert_eq!(
        f.db.git_webhook_key_counts().await.unwrap(),
        [(id(3), 1), (id(4), 1)]
    );
    assert_eq!(
        f.db.git_webhook_keys_that_fail(&ring(&[1, 3, 4]))
            .await
            .unwrap(),
        []
    );
}
