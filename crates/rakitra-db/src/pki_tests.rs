//! The internal CA, join tokens and worker certificates.

use rakitra_core::ServerId;
use rakitra_crypto::Keyring;
use zeroize::Zeroizing;

use crate::accounts_tests::ring;
use crate::certificates_tests::{fixture, owner};
use crate::{Database, DbError, ServerRole};

const SERIAL: &str = "0123456789abcdef0123456789abcdef";
const OTHER_SERIAL: &str = "fedcba9876543210fedcba9876543210";
const HOUR: i64 = 3_600_000;

fn keyring() -> Keyring {
    ring(&[1])
}

fn key_pem() -> Zeroizing<String> {
    Zeroizing::new("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n".to_owned())
}

const CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

async fn worker(db: &Database, name: &str) -> ServerId {
    db.add_server(&owner(), &name.parse().unwrap(), ServerRole::Worker)
        .await
        .unwrap()
        .id
}

fn now() -> i64 {
    crate::database::now_unix_ms()
}

#[tokio::test]
async fn there_is_no_ca_before_one_is_stored() {
    let f = fixture().await;

    assert!(f.db.ca(&keyring()).await.unwrap().is_none());
}

#[tokio::test]
async fn a_stored_ca_comes_back_with_its_key_opened() {
    let f = fixture().await;
    let stored =
        f.db.store_ca(&owner(), &keyring(), CERTIFICATE, &key_pem())
            .await
            .unwrap();

    let ca = f.db.ca(&keyring()).await.unwrap().unwrap();

    assert!(stored);
    assert_eq!(ca.certificate_pem, CERTIFICATE);
    assert_eq!(ca.key_pem.as_str(), key_pem().as_str());
}

#[tokio::test]
async fn the_ca_key_is_not_stored_in_the_clear() {
    let f = fixture().await;
    f.db.store_ca(&owner(), &keyring(), CERTIFICATE, &key_pem())
        .await
        .unwrap();

    let sealed: Vec<u8> =
        f.db.read(|conn| Ok(conn.query_row("SELECT sealed_key FROM ca", [], |row| row.get(0))?))
            .await
            .unwrap();

    assert!(!sealed.windows(4).any(|w| w == b"AAAA"));
}

#[tokio::test]
async fn a_second_ca_does_not_replace_the_first() {
    let f = fixture().await;
    f.db.store_ca(&owner(), &keyring(), CERTIFICATE, &key_pem())
        .await
        .unwrap();
    let other = "-----BEGIN CERTIFICATE-----\nBBBB\n-----END CERTIFICATE-----\n";

    let stored =
        f.db.store_ca(&owner(), &keyring(), other, &key_pem())
            .await
            .unwrap();

    assert!(!stored);
    let ca = f.db.ca(&keyring()).await.unwrap().unwrap();
    assert_eq!(ca.certificate_pem, CERTIFICATE);
}

#[tokio::test]
async fn a_ca_key_does_not_open_under_another_master_key() {
    let f = fixture().await;
    f.db.store_ca(&owner(), &keyring(), CERTIFICATE, &key_pem())
        .await
        .unwrap();
    let other = ring(&[2]);

    assert!(f.db.ca(&other).await.is_err());
}

#[tokio::test]
async fn a_ca_key_with_a_wrong_id_in_its_row_is_corrupt() {
    let f = fixture().await;
    f.db.store_ca(&owner(), &keyring(), CERTIFICATE, &key_pem())
        .await
        .unwrap();

    // The CHECK refuses a row whose id and sealed header differ.
    let changed =
        f.db.write(|conn| Ok(conn.execute("UPDATE ca SET key_id = key_id + 1", [])))
            .await
            .unwrap();

    assert!(changed.is_err());
}

#[tokio::test]
async fn a_join_token_names_its_worker_until_it_expires() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    let hash = [1; 32];
    f.db.set_join_token(&owner(), id, hash, now() + HOUR)
        .await
        .unwrap();

    let found = f.db.join_token_server(hash, now()).await.unwrap().unwrap();
    let expired =
        f.db.join_token_server(hash, now() + 2 * HOUR)
            .await
            .unwrap();
    let unknown = f.db.join_token_server([2; 32], now()).await.unwrap();

    assert_eq!(found.id, id);
    assert!(expired.is_none());
    assert!(unknown.is_none());
}

#[tokio::test]
async fn a_new_token_replaces_the_pending_one() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.set_join_token(&owner(), id, [2; 32], now() + HOUR)
        .await
        .unwrap();

    assert!(
        f.db.join_token_server([1; 32], now())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.db.join_token_server([2; 32], now())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn the_main_server_takes_no_join_token() {
    let f = fixture().await;
    let main = f.db.servers().await.unwrap()[0].id;

    let refused =
        f.db.set_join_token(&owner(), main, [1; 32], now() + HOUR)
            .await;

    assert!(matches!(refused, Err(DbError::Invalid { .. })));
}

#[tokio::test]
async fn an_unknown_server_takes_no_join_token() {
    let f = fixture().await;

    let refused =
        f.db.set_join_token(&owner(), ServerId::generate(), [1; 32], now() + HOUR)
            .await;

    assert!(matches!(refused, Err(DbError::NotFound { .. })));
}

#[tokio::test]
async fn a_token_that_ends_before_it_starts_is_refused() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;

    let refused =
        f.db.set_join_token(&owner(), id, [1; 32], now() - HOUR)
            .await;

    assert!(refused.is_err());
}

#[tokio::test]
async fn redeeming_a_token_spends_it_and_records_the_certificate() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();

    let server =
        f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
            .await
            .unwrap();

    assert_eq!(server.id, id);
    assert!(
        f.db.join_token_server([1; 32], now())
            .await
            .unwrap()
            .is_none()
    );
    let holder = f.db.worker_of_certificate(SERIAL, now()).await.unwrap();
    assert_eq!(holder.unwrap().id, id);
}

#[tokio::test]
async fn a_token_works_once() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();

    let again =
        f.db.redeem_join_token(&owner(), [1; 32], OTHER_SERIAL, now() + 24 * HOUR, [7; 32])
            .await;

    assert!(matches!(again, Err(DbError::NotFound { .. })));
    assert!(
        f.db.worker_of_certificate(OTHER_SERIAL, now())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_expired_token_cannot_be_redeemed() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + 1)
        .await
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));

    let late =
        f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
            .await;

    assert!(matches!(late, Err(DbError::NotFound { .. })));
}

#[tokio::test]
async fn a_joined_worker_takes_no_new_token() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();

    let refused =
        f.db.set_join_token(&owner(), id, [2; 32], now() + HOUR)
            .await;

    assert!(matches!(refused, Err(DbError::Duplicate { .. })));
}

#[tokio::test]
async fn an_expired_certificate_names_no_worker() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();

    let later =
        f.db.worker_of_certificate(SERIAL, now() + 25 * HOUR)
            .await
            .unwrap();

    assert!(later.is_none());
}

#[tokio::test]
async fn an_unknown_serial_names_no_worker() {
    let f = fixture().await;

    assert!(
        f.db.worker_of_certificate(SERIAL, now())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn removing_a_worker_revokes_its_certificate_and_token() {
    let f = fixture().await;
    let joined = worker(&f.db, "edge-1").await;
    let pending = worker(&f.db, "edge-2").await;
    f.db.set_join_token(&owner(), joined, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();
    f.db.set_join_token(&owner(), pending, [2; 32], now() + HOUR)
        .await
        .unwrap();

    f.db.remove_server(&owner(), joined).await.unwrap();
    f.db.remove_server(&owner(), pending).await.unwrap();

    assert!(
        f.db.worker_of_certificate(SERIAL, now())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.db.join_token_server([2; 32], now())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn workers_list_how_far_their_joining_got() {
    let f = fixture().await;
    let joined = worker(&f.db, "edge-1").await;
    let pending = worker(&f.db, "edge-2").await;
    let bare = worker(&f.db, "edge-3").await;
    f.db.set_join_token(&owner(), joined, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();
    f.db.set_join_token(&owner(), pending, [2; 32], now() + HOUR)
        .await
        .unwrap();

    let workers = f.db.workers().await.unwrap();

    let names: Vec<_> = workers.iter().map(|w| w.server.name.to_string()).collect();
    assert_eq!(names, ["edge-1", "edge-2", "edge-3"]);
    assert!(workers[0].certificate_not_after_unix_ms.is_some());
    assert!(workers[0].token_expires_unix_ms.is_none());
    assert!(workers[1].certificate_not_after_unix_ms.is_none());
    assert!(workers[1].token_expires_unix_ms.is_some());
    assert_eq!(workers[2].server.id, bare);
    assert!(workers[2].token_expires_unix_ms.is_none());
}

#[tokio::test]
async fn pki_changes_are_audited() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.store_ca(&owner(), &keyring(), CERTIFICATE, &key_pem())
        .await
        .unwrap();
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();

    let events = f.db.audit_events(0, 1000).await.unwrap();
    let actions: Vec<_> = events.iter().map(|e| e.action.as_str()).collect();

    assert!(actions.contains(&"ca.create"));
    assert!(actions.contains(&"server.token"));
    assert!(actions.contains(&"server.join"));
}

#[tokio::test]
async fn redeeming_a_token_stores_the_workers_box_key() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    assert_eq!(f.db.worker_box_key(id).await.unwrap(), None);

    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [9; 32])
        .await
        .unwrap();

    assert_eq!(f.db.worker_box_key(id).await.unwrap(), Some([9; 32]));
}

#[tokio::test]
async fn a_refused_redemption_stores_no_box_key() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;

    let refused =
        f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [9; 32])
            .await;

    assert!(refused.is_err());
    assert_eq!(f.db.worker_box_key(id).await.unwrap(), None);
}

#[tokio::test]
async fn removing_a_worker_removes_its_box_key() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [9; 32])
        .await
        .unwrap();

    f.db.remove_server(&owner(), id).await.unwrap();

    assert_eq!(f.db.worker_box_key(id).await.unwrap(), None);
}

#[tokio::test]
async fn a_renewal_adds_a_certificate_and_keeps_the_old_one() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.set_join_token(&owner(), id, [1; 32], now() + HOUR)
        .await
        .unwrap();
    f.db.redeem_join_token(&owner(), [1; 32], SERIAL, now() + 24 * HOUR, [7; 32])
        .await
        .unwrap();

    f.db.renew_certificate(&owner(), id, OTHER_SERIAL, now() + 48 * HOUR)
        .await
        .unwrap();

    for serial in [SERIAL, OTHER_SERIAL] {
        let holder = f.db.worker_of_certificate(serial, now()).await.unwrap();
        assert_eq!(holder.unwrap().id, id);
    }
    assert_eq!(
        f.db.certificate_not_after(SERIAL)
            .await
            .unwrap()
            .map(|ms| ms > now()),
        Some(true)
    );
}

#[tokio::test]
async fn an_unknown_serial_has_no_end_and_a_removed_worker_cannot_renew() {
    let f = fixture().await;
    let id = worker(&f.db, "edge-1").await;
    f.db.remove_server(&owner(), id).await.unwrap();

    let renewed =
        f.db.renew_certificate(&owner(), id, SERIAL, now() + HOUR)
            .await;

    assert!(matches!(renewed, Err(DbError::NotFound { .. })));
    assert!(f.db.certificate_not_after(SERIAL).await.unwrap().is_none());
}
