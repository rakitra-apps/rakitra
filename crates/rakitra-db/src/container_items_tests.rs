//! Which container uses which secrets and configs (migration 0031).

use rakitra_core::{ServerId, ServerItem, ServerItemKind};
use secrecy::SecretString;

use crate::certificates_tests::{fixture, owner, ring};
use crate::{ContainerItemsRecord, Database, DbError};

async fn server_of(db: &Database) -> ServerId {
    db.servers().await.unwrap()[0].id
}

fn record(server: ServerId, container: &str, names: &[&str]) -> ContainerItemsRecord {
    ContainerItemsRecord {
        server,
        engine: "docker".to_owned(),
        container: container.to_owned(),
        container_id: "0123456789abcdef".to_owned(),
        pod: None,
        items: names
            .iter()
            .map(|name| (ServerItemKind::Secret, name.parse().unwrap()))
            .collect(),
        restarts: true,
        stopped: false,
    }
}

#[tokio::test]
async fn a_record_is_replaced_stopped_and_forgotten() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    f.db.record_container_items(record(server, "web", &["a", "b"]))
        .await
        .unwrap();
    f.db.record_container_items(record(server, "worker", &["a"]))
        .await
        .unwrap();
    f.db.record_container_items(record(server, "web", &["c"]))
        .await
        .unwrap();

    f.db.set_container_stopped(server, "docker", "web", true)
        .await
        .unwrap();
    let mut web = record(server, "web", &["c"]);
    web.stopped = true;
    assert_eq!(
        f.db.container_items().await.unwrap(),
        [web, record(server, "worker", &["a"])]
    );

    f.db.forget_container_items(server, "podman", "web")
        .await
        .unwrap();
    assert_eq!(f.db.container_items().await.unwrap().len(), 2);
    f.db.forget_container_items(server, "docker", "web")
        .await
        .unwrap();
    // A container with no items leaves nothing.
    f.db.record_container_items(record(server, "worker", &[]))
        .await
        .unwrap();
    assert!(f.db.container_items().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_used_secret_cannot_be_removed() {
    let f = fixture().await;
    let server = server_of(&f.db).await;
    let item = ServerItem {
        server,
        kind: ServerItemKind::Secret,
        name: "a".parse().unwrap(),
    };
    f.db.set_server_item(&owner(), &ring(&[1]), &item, &SecretString::from("v"))
        .await
        .unwrap();
    f.db.record_container_items(record(server, "web", &["a"]))
        .await
        .unwrap();

    assert!(matches!(
        f.db.remove_server_item(&owner(), &item).await,
        Err(DbError::InUse { .. })
    ));

    f.db.forget_container_items(server, "docker", "web")
        .await
        .unwrap();
    f.db.remove_server_item(&owner(), &item).await.unwrap();
}

#[test]
fn a_container_is_named_by_name_or_a_long_enough_id() {
    let record = record(ServerId::generate(), "web", &[]);
    for given in ["web", "0123456789ab", "0123456789abcdef"] {
        assert!(record.is_named(given), "{given}");
    }
    for given in ["we", "0123456789a", "123456789abc", ""] {
        assert!(!record.is_named(given), "{given}");
    }
}
