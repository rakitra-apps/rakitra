//! Rakitra's own secrets and configs (migration 0030, ADR 0052): sealed per
//! server, kind and name, listed without their values, rotated.

use rakitra_core::{ServerId, ServerItem, ServerItemKind};
use secrecy::{ExposeSecret, SecretString};

use crate::certificates_tests::{events, fixture, owner, ring, tamper};
use crate::{Database, DbError, MAX_SERVER_ITEMS};

async fn server_of(db: &Database) -> ServerId {
    db.servers().await.unwrap()[0].id
}

fn item(server: ServerId, kind: ServerItemKind, name: &str) -> ServerItem {
    ServerItem {
        server,
        kind,
        name: name.parse().unwrap(),
    }
}

async fn set(db: &Database, item: &ServerItem, value: &str) -> Result<(), DbError> {
    db.set_server_item(&owner(), &ring(&[1]), item, &SecretString::from(value))
        .await
}

async fn value(db: &Database, item: &ServerItem) -> Option<String> {
    db.server_item(&ring(&[1]), item)
        .await
        .unwrap()
        .map(|value| value.expose_secret().to_owned())
}

#[tokio::test]
async fn a_value_is_stored_sealed_replaced_and_removed() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    let secret = item(server, ServerItemKind::Secret, "db");

    set(&f.db, &secret, "first plaintext").await.unwrap();
    set(&f.db, &secret, "second plaintext").await.unwrap();

    assert_eq!(
        value(&f.db, &secret).await.as_deref(),
        Some("second plaintext")
    );
    let listed =
        f.db.server_items(server, ServerItemKind::Secret)
            .await
            .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "db");
    let sealed: Vec<u8> = f
        .db
        .read(|conn| Ok(conn.query_row("SELECT sealed FROM server_items", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert!(!sealed.windows(9).any(|part| part == b"plaintext"));
    assert_eq!(
        events(&f.db).await.pop().unwrap().action,
        "server.secret.set"
    );

    f.db.remove_server_item(&owner(), &secret).await.unwrap();
    assert_eq!(value(&f.db, &secret).await, None);
    assert!(matches!(
        f.db.remove_server_item(&owner(), &secret).await,
        Err(DbError::NotFound { .. })
    ));
}

#[tokio::test]
async fn a_secret_and_a_config_of_one_name_are_apart() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    let secret = item(server, ServerItemKind::Secret, "same");
    let config = item(server, ServerItemKind::Config, "same");

    set(&f.db, &secret, "a").await.unwrap();
    assert_eq!(value(&f.db, &config).await, None);
    set(&f.db, &config, "b").await.unwrap();

    assert_eq!(value(&f.db, &secret).await.as_deref(), Some("a"));
    assert_eq!(value(&f.db, &config).await.as_deref(), Some("b"));
}

#[tokio::test]
async fn a_value_moved_to_another_name_does_not_open() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    set(&f.db, &item(server, ServerItemKind::Secret, "a"), "x")
        .await
        .unwrap();
    set(&f.db, &item(server, ServerItemKind::Secret, "b"), "y")
        .await
        .unwrap();

    tamper(
        &f.db,
        "UPDATE server_items SET sealed = \
         (SELECT sealed FROM server_items WHERE name = 'a') WHERE name = 'b'",
    )
    .await;

    let moved = item(server, ServerItemKind::Secret, "b");
    assert!(matches!(
        f.db.server_item(&ring(&[1]), &moved).await,
        Err(DbError::Crypto(_))
    ));
}

#[tokio::test]
async fn a_server_keeps_a_limited_number_of_each_kind() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    for n in 0..MAX_SERVER_ITEMS {
        let config = item(server, ServerItemKind::Config, &format!("c{n}"));
        set(&f.db, &config, "v").await.unwrap();
    }

    let one_more = item(server, ServerItemKind::Config, "more");
    assert!(matches!(
        set(&f.db, &one_more, "v").await,
        Err(DbError::Full { .. })
    ));
    // Replacing one, and the other kind, still go.
    set(&f.db, &item(server, ServerItemKind::Config, "c0"), "w")
        .await
        .unwrap();
    set(&f.db, &item(server, ServerItemKind::Secret, "more"), "v")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_rotation_seals_every_value_with_the_active_key() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    let secret = item(server, ServerItemKind::Secret, "db");
    set(&f.db, &secret, "kept").await.unwrap();

    let keyring = ring(&[1, 2]);
    let done = f.db.rekey_server_items(&keyring).await.unwrap();

    assert_eq!((done.resealed, done.unopened, done.complete), (1, 0, true));
    let counts = f.db.server_item_key_counts().await.unwrap();
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[0].0.get(), 2);
    let opened =
        f.db.server_item(&ring(&[2]), &secret)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(opened.expose_secret(), "kept");
}
