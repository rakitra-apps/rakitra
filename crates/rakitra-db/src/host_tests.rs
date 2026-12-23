//! The audit trail of changes to the host.

use crate::certificates_tests::{fixture, owner};

#[tokio::test]
async fn a_host_change_is_audited_with_its_actor_and_target() {
    let f = fixture().await;

    f.db.record_host_change(&owner(), "host.harden", "ssh")
        .await
        .unwrap();

    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.action, "host.harden");
    assert_eq!(last.target.as_deref(), Some("ssh"));
}

#[tokio::test]
async fn a_database_without_an_audit_table_fails_the_record() {
    let f = fixture().await;
    f.db.write(|conn| Ok(conn.execute_batch("DROP TABLE audit_log")?))
        .await
        .unwrap();

    assert!(
        f.db.record_host_change(&owner(), "host.firewall", "22")
            .await
            .is_err()
    );
}
