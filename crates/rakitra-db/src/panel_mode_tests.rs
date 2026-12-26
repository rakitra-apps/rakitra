//! The panel mode and its pending revert: switched, confirmed, undone when
//! due, audited, and kept across a reopen.

use crate::certificates_tests::{fixture, owner};
use crate::{Database, DbError, PanelRevert, SettingKey};

const DEADLINE: i64 = 5_000;

async fn with_panel_domain() -> crate::certificates_tests::Fixture {
    let f = fixture().await;
    f.db.set_panel_domain(&owner(), &"panel.example.com".parse().unwrap())
        .await
        .unwrap();
    f
}

#[tokio::test]
async fn the_panel_starts_private_with_nothing_pending() {
    let f = fixture().await;
    assert!(!f.db.panel_is_public().await.unwrap());
    assert_eq!(f.db.panel_revert().await.unwrap(), None);
}

#[tokio::test]
async fn going_public_records_the_way_back_and_the_deadline() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    assert!(f.db.panel_is_public().await.unwrap());
    assert_eq!(
        f.db.panel_revert().await.unwrap(),
        Some(PanelRevert {
            back_to_public: false,
            deadline_unix_ms: DEADLINE
        })
    );
    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.action, "panel.mode");
    assert_eq!(last.target.as_deref(), Some("public"));
}

#[tokio::test]
async fn going_public_needs_a_panel_domain() {
    let f = fixture().await;
    let refused = f.db.set_panel_mode(&owner(), true, Some(DEADLINE)).await;
    assert!(matches!(
        refused,
        Err(DbError::NotFound {
            what: "panel domain"
        })
    ));
    assert!(!f.db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn going_private_needs_no_domain() {
    let f = fixture().await;
    f.db.set_panel_mode(&owner(), false, None).await.unwrap();
    assert!(!f.db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn a_switch_without_a_deadline_stands_and_drops_a_waiting_one() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    f.db.set_panel_mode(&owner(), true, None).await.unwrap();
    assert_eq!(f.db.panel_revert().await.unwrap(), None);
    assert!(f.db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn a_second_switch_keeps_the_first_way_back() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    f.db.set_panel_mode(&owner(), false, Some(DEADLINE + 1))
        .await
        .unwrap();
    assert_eq!(
        f.db.panel_revert().await.unwrap(),
        Some(PanelRevert {
            back_to_public: false,
            deadline_unix_ms: DEADLINE + 1
        })
    );
}

#[tokio::test]
async fn going_private_waits_to_go_back_to_public() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, None).await.unwrap();
    f.db.set_panel_mode(&owner(), false, Some(DEADLINE))
        .await
        .unwrap();
    let waiting = f.db.panel_revert().await.unwrap().unwrap();
    assert!(waiting.back_to_public);
}

#[tokio::test]
async fn confirming_makes_the_switch_stand() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    f.db.confirm_panel_mode(&owner()).await.unwrap();
    assert_eq!(f.db.panel_revert().await.unwrap(), None);
    assert!(f.db.panel_is_public().await.unwrap());
    assert!(
        !f.db
            .revert_panel_mode_if_due(&owner(), DEADLINE * 2, true)
            .await
            .unwrap()
    );
    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.action, "panel.confirm");
    assert_eq!(last.target.as_deref(), Some("public"));
}

#[tokio::test]
async fn confirming_nothing_is_not_found() {
    let f = fixture().await;
    let refused = f.db.confirm_panel_mode(&owner()).await;
    assert!(matches!(
        refused,
        Err(DbError::NotFound {
            what: "pending panel mode change"
        })
    ));
}

#[tokio::test]
async fn a_switch_is_undone_at_its_deadline_and_not_before() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    assert!(
        !f.db
            .revert_panel_mode_if_due(&owner(), DEADLINE - 1, true)
            .await
            .unwrap()
    );
    assert!(f.db.panel_is_public().await.unwrap());

    assert!(
        f.db.revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await
            .unwrap()
    );
    assert!(!f.db.panel_is_public().await.unwrap());
    assert_eq!(f.db.panel_revert().await.unwrap(), None);
    assert!(
        !f.db
            .revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await
            .unwrap()
    );
    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.action, "panel.revert");
    assert_eq!(last.target.as_deref(), Some("private"));
}

#[tokio::test]
async fn a_private_switch_that_is_not_confirmed_goes_back_to_public() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, None).await.unwrap();
    f.db.set_panel_mode(&owner(), false, Some(DEADLINE))
        .await
        .unwrap();
    assert!(
        f.db.revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await
            .unwrap()
    );
    assert!(f.db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn the_pending_revert_survives_a_reopen() {
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join("data");
    {
        let db = Database::open(&path).unwrap();
        db.set_panel_domain(&owner(), &"panel.example.com".parse().unwrap())
            .await
            .unwrap();
        db.set_panel_mode(&owner(), true, Some(DEADLINE))
            .await
            .unwrap();
        db.close().await.unwrap();
    }
    let db = Database::open(&path).unwrap();
    assert!(
        db.revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await
            .unwrap()
    );
    assert!(!db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn a_damaged_pending_value_is_no_revert() {
    let f = with_panel_domain().await;
    let key: SettingKey = "panel.revert".parse().unwrap();
    for damaged in ["", "public", "sideways@1", "public@soon", "@5"] {
        f.db.set_setting(&key, damaged).await.unwrap();
        assert_eq!(f.db.panel_revert().await.unwrap(), None, "{damaged:?}");
        assert!(
            !f.db
                .revert_panel_mode_if_due(&owner(), i64::MAX, true)
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn an_unknown_stored_mode_is_private() {
    let f = fixture().await;
    let key: SettingKey = "panel.mode".parse().unwrap();
    for odd in ["", "Public", "public ", "yes"] {
        f.db.set_setting(&key, odd).await.unwrap();
        assert!(!f.db.panel_is_public().await.unwrap(), "{odd:?}");
    }
}

#[tokio::test]
async fn the_panel_domain_cannot_change_while_the_panel_is_public() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, None).await.unwrap();
    let refused =
        f.db.set_panel_domain(&owner(), &"other.example.com".parse().unwrap())
            .await;
    assert!(matches!(
        refused,
        Err(DbError::InUse {
            what: "panel domain",
            ..
        })
    ));
    let same =
        f.db.set_panel_domain(&owner(), &"panel.example.com".parse().unwrap())
            .await;
    assert!(matches!(same, Err(DbError::InUse { .. })));
}

#[tokio::test]
async fn a_way_back_to_public_is_dropped_when_the_panel_may_not_be_public() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, None).await.unwrap();
    f.db.set_panel_mode(&owner(), false, Some(DEADLINE))
        .await
        .unwrap();

    let done =
        f.db.revert_panel_mode_if_due(&owner(), DEADLINE, false)
            .await
            .unwrap();

    assert!(done);
    assert!(!f.db.panel_is_public().await.unwrap());
    assert_eq!(f.db.panel_revert().await.unwrap(), None);
}

#[tokio::test]
async fn asking_again_for_the_mode_already_set_keeps_the_deadline() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();

    f.db.set_panel_mode(&owner(), true, Some(DEADLINE * 10))
        .await
        .unwrap();

    let waiting = f.db.panel_revert().await.unwrap().unwrap();
    assert_eq!(waiting.deadline_unix_ms, DEADLINE);
    assert!(!waiting.back_to_public);
}

/// Makes statements that match `trigger` fail, on the writer.
async fn make_fail(f: &crate::certificates_tests::Fixture, sql: &'static str) {
    f.db.write(move |conn| Ok(conn.execute_batch(sql)?))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_mode_that_cannot_be_written_leaves_the_panel_as_it_was() {
    let f = with_panel_domain().await;
    make_fail(
        &f,
        "CREATE TRIGGER no_mode BEFORE INSERT ON settings WHEN NEW.key = 'panel.mode' \
         BEGIN SELECT RAISE(ABORT, 'no'); END;",
    )
    .await;

    let refused = f.db.set_panel_mode(&owner(), true, Some(DEADLINE)).await;

    assert!(refused.is_err());
    assert!(!f.db.panel_is_public().await.unwrap());
    assert_eq!(f.db.panel_revert().await.unwrap(), None);
}

#[tokio::test]
async fn a_revert_that_cannot_be_written_fails_the_switch() {
    let f = with_panel_domain().await;
    make_fail(
        &f,
        "CREATE TRIGGER no_revert BEFORE INSERT ON settings WHEN NEW.key = 'panel.revert' \
         BEGIN SELECT RAISE(ABORT, 'no'); END;",
    )
    .await;
    assert!(
        f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
            .await
            .is_err()
    );
    assert!(!f.db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn a_revert_that_cannot_be_dropped_fails_confirm_switch_and_revert() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    make_fail(
        &f,
        "CREATE TRIGGER keep_revert BEFORE DELETE ON settings WHEN OLD.key = 'panel.revert' \
         BEGIN SELECT RAISE(ABORT, 'no'); END;",
    )
    .await;

    assert!(f.db.confirm_panel_mode(&owner()).await.is_err());
    assert!(f.db.set_panel_mode(&owner(), true, None).await.is_err());
    assert!(
        f.db.revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await
            .is_err()
    );
    assert!(f.db.panel_is_public().await.unwrap());
    assert!(f.db.panel_revert().await.unwrap().is_some());
}

#[tokio::test]
async fn a_revert_that_cannot_be_put_back_fails_the_timer() {
    let f = with_panel_domain().await;
    f.db.set_panel_mode(&owner(), true, Some(DEADLINE))
        .await
        .unwrap();
    make_fail(
        &f,
        "CREATE TRIGGER no_mode BEFORE UPDATE ON settings WHEN NEW.key = 'panel.mode' \
         BEGIN SELECT RAISE(ABORT, 'no'); END;",
    )
    .await;

    let failed =
        f.db.revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await;

    assert!(failed.is_err());
    assert!(f.db.panel_is_public().await.unwrap());
}

#[tokio::test]
async fn a_database_without_settings_fails_every_panel_mode_call() {
    let f = with_panel_domain().await;
    make_fail(&f, "DROP TABLE settings").await;

    assert!(f.db.panel_is_public().await.is_err());
    assert!(f.db.panel_revert().await.is_err());
    assert!(f.db.set_panel_mode(&owner(), true, None).await.is_err());
    assert!(f.db.confirm_panel_mode(&owner()).await.is_err());
    assert!(
        f.db.revert_panel_mode_if_due(&owner(), DEADLINE, true)
            .await
            .is_err()
    );
}
