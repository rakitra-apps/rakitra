//! Backups: migration 0036 and the repository (ADR 0063).

use rakitra_core::{DatabaseEngine, DatabaseRuntime, MemorySize};
use secrecy::{ExposeSecret, SecretString};

use crate::certificates_tests::{Fixture, fixture, owner, ring, tamper};
use crate::{
    BackupSchedule, BackupState, BackupSubject, BackupTarget, DbError, NewDatabase, RestoreState,
};

fn storage() -> BackupTarget {
    BackupTarget {
        endpoint: "https://s3.example.com".parse().unwrap(),
        region: "auto".parse().unwrap(),
        bucket: "backups".parse().unwrap(),
        prefix: "rakitra".parse().unwrap(),
        access_key: "AKIAEXAMPLE".parse().unwrap(),
    }
}

async fn configured() -> Fixture {
    let f = fixture().await;
    let secret = SecretString::from("s3-secret");
    f.db.set_backup_target(&owner(), &ring(&[1]), &storage(), &secret)
        .await
        .unwrap();
    f
}

async fn database(f: &Fixture) -> BackupSubject {
    let app = f.db.app(f.app).await.unwrap().unwrap();
    let new = NewDatabase {
        environment_id: app.environment_id,
        server_id: app.server_id,
        name: "shop".parse().unwrap(),
        engine: DatabaseEngine::Postgres,
        runtime: DatabaseRuntime::Container,
        memory: MemorySize::try_from(256 * 1024 * 1024_u64).unwrap(),
    };
    let made =
        f.db.create_database(&owner(), &ring(&[1]), &new)
            .await
            .unwrap();
    BackupSubject::Database(made.id)
}

#[tokio::test]
async fn the_storage_is_kept_with_its_secret_sealed_and_rekeyed() {
    let f = configured().await;

    let found = f.db.backup_target().await.unwrap().unwrap();
    let moved = f.db.rekey_backup_target(&ring(&[1, 2])).await.unwrap();
    let secret = f.db.backup_secret(&ring(&[1, 2])).await.unwrap();
    let counts = f.db.backup_target_key_counts().await.unwrap();
    f.db.remove_backup_target(&owner()).await.unwrap();

    assert_eq!(found, storage());
    assert_eq!(moved.resealed, 1);
    assert_eq!(secret.expose_secret(), "s3-secret");
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[0].0.get(), 2);
    assert!(f.db.backup_target().await.unwrap().is_none());
}

#[tokio::test]
async fn one_backup_of_a_subject_runs_at_a_time_and_needs_a_storage() {
    let without = fixture().await;
    let refused = without
        .db
        .start_backup(&owner(), BackupSubject::Rakitra)
        .await;
    let f = configured().await;

    let first =
        f.db.start_backup(&owner(), BackupSubject::Rakitra)
            .await
            .unwrap();
    let second = f.db.start_backup(&owner(), BackupSubject::Rakitra).await;
    f.db.finish_backup(&owner(), first.id, Ok(42))
        .await
        .unwrap();
    let twice = f.db.finish_backup(&owner(), first.id, Ok(1)).await;
    let stored = f.db.backup_record(first.id).await.unwrap().unwrap();

    assert!(matches!(refused, Err(DbError::NotFound { .. })));
    assert!(matches!(second, Err(DbError::InUse { .. })));
    assert!(matches!(twice, Err(DbError::NotFound { .. })));
    assert_eq!(
        first.object_key,
        format!("rakitra/_rakitra/{}.rkbk", first.id)
    );
    assert_eq!(stored.state, BackupState::Stored);
    assert_eq!(stored.size_bytes, Some(42));
}

#[tokio::test]
async fn a_schedule_is_due_until_a_backup_starts_and_keeps_only_so_many() {
    let f = configured().await;
    let subject = database(&f).await;
    let schedule = BackupSchedule {
        interval_hours: 24,
        keep: 1,
    };
    f.db.set_backup_schedule(&owner(), subject, Some(schedule))
        .await
        .unwrap();
    let due = f.db.due_backups(0).await.unwrap();

    let mut made = Vec::new();
    for _ in 0..2 {
        let backup = f.db.start_backup(&owner(), subject).await.unwrap();
        f.db.finish_backup(&owner(), backup.id, Ok(1))
            .await
            .unwrap();
        made.push(backup.id);
    }
    let later = f.db.due_backups(0).await.unwrap();
    let expired = f.db.expired_backups(subject, 1).await.unwrap();

    assert_eq!(due, [subject]);
    assert_eq!(later, Vec::new());
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, made[0]);
}

#[tokio::test]
async fn schedules_keep_their_limits_and_running_backups_fail_at_a_restart() {
    let f = configured().await;
    for (interval_hours, keep) in [(0, 1), (721, 1), (1, 0), (1, 366)] {
        let schedule = BackupSchedule {
            interval_hours,
            keep,
        };
        let refused =
            f.db.set_backup_schedule(&owner(), BackupSubject::Rakitra, Some(schedule))
                .await;
        assert!(matches!(refused, Err(DbError::Invalid { .. })));
    }
    let backup =
        f.db.start_backup(&owner(), BackupSubject::Rakitra)
            .await
            .unwrap();
    f.db.finish_backup(&owner(), backup.id, Err("é".repeat(600)))
        .await
        .unwrap();
    f.db.start_backup(&owner(), BackupSubject::Rakitra)
        .await
        .unwrap();

    let failed = f.db.fail_running_backups().await.unwrap();

    assert_eq!(failed, 1);
    let records = f.db.backup_records().await.unwrap();
    assert!(
        records
            .iter()
            .all(|record| record.state == BackupState::Failed)
    );
}

#[tokio::test]
async fn a_restore_takes_a_stored_backup_and_runs_one_at_a_time() {
    let f = configured().await;
    let subject = database(&f).await;
    let into = subject.database().unwrap();
    let own =
        f.db.start_backup(&owner(), BackupSubject::Rakitra)
            .await
            .unwrap();
    f.db.finish_backup(&owner(), own.id, Ok(1)).await.unwrap();
    let backup = f.db.start_backup(&owner(), subject).await.unwrap();

    let unfinished = f.db.start_restore(&owner(), into, backup.id).await;
    f.db.finish_backup(&owner(), backup.id, Ok(42))
        .await
        .unwrap();
    let of_rakitra = f.db.start_restore(&owner(), into, own.id).await;
    f.db.start_restore(&owner(), into, backup.id).await.unwrap();
    let twice = f.db.start_restore(&owner(), into, backup.id).await;
    let cut = f.db.fail_running_restores().await.unwrap();
    let late = f.db.finish_restore(&owner(), into, Ok(())).await;
    let failed = f.db.restore_of(into).await.unwrap().unwrap();
    f.db.start_restore(&owner(), into, backup.id).await.unwrap();
    f.db.finish_restore(&owner(), into, Ok(())).await.unwrap();
    let done = f.db.restore_of(into).await.unwrap().unwrap();
    f.db.delete_database(&owner(), into).await.unwrap();

    assert!(matches!(unfinished, Err(DbError::NotFound { .. })));
    assert!(matches!(of_rakitra, Err(DbError::Invalid { .. })));
    assert!(matches!(twice, Err(DbError::InUse { .. })));
    assert_eq!(cut, 1);
    assert!(matches!(late, Err(DbError::NotFound { .. })));
    assert_eq!(failed.state, RestoreState::Failed);
    assert_eq!(done.state, RestoreState::Done);
    assert_eq!(done.backup_id, backup.id);
    assert!(f.db.restore_of(into).await.unwrap().is_none());
}

#[tokio::test]
async fn without_a_storage_there_is_nothing_to_open_rekey_or_remove() {
    let f = fixture().await;

    let secret = f.db.backup_secret(&ring(&[1])).await;
    let removed = f.db.remove_backup_target(&owner()).await;
    let moved = f.db.rekey_backup_target(&ring(&[1])).await.unwrap();
    let failing = f.db.backup_target_keys_that_fail(&ring(&[1])).await;

    assert!(matches!(secret, Err(DbError::NotFound { .. })));
    assert!(matches!(removed, Err(DbError::NotFound { .. })));
    assert_eq!((moved.resealed, moved.unopened), (0, 0));
    assert_eq!(failing.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_secret_under_the_active_key_stays_and_a_lost_key_is_reported() {
    let f = configured().await;

    let same = f.db.rekey_backup_target(&ring(&[1])).await.unwrap();
    let sound = f.db.backup_target_keys_that_fail(&ring(&[1])).await;
    let lost = f.db.backup_target_keys_that_fail(&ring(&[9])).await;
    let unopened = f.db.rekey_backup_target(&ring(&[9])).await.unwrap();
    let secret = f.db.backup_secret(&ring(&[9])).await;

    assert_eq!((same.resealed, same.unopened), (0, 0));
    assert_eq!(sound.unwrap(), Vec::new());
    assert_eq!(lost.unwrap().len(), 1);
    assert_eq!((unopened.resealed, unopened.unopened), (0, 1));
    assert!(matches!(secret, Err(DbError::Crypto(_))));
}

#[tokio::test]
async fn a_schedule_is_read_back_and_removed_and_needs_a_database() {
    let f = configured().await;
    let subject = database(&f).await;
    let schedule = BackupSchedule {
        interval_hours: 1,
        keep: 365,
    };
    let unknown = BackupSubject::Database(rakitra_core::DatabaseId::generate());

    let refused =
        f.db.set_backup_schedule(&owner(), unknown, Some(schedule))
            .await;
    f.db.set_backup_schedule(&owner(), subject, Some(schedule))
        .await
        .unwrap();
    let set = f.db.backup_schedule(subject).await.unwrap();
    f.db.set_backup_schedule(&owner(), subject, None)
        .await
        .unwrap();
    let removed = f.db.backup_schedule(subject).await.unwrap();

    assert!(matches!(refused, Err(DbError::NotFound { .. })));
    assert_eq!(set, Some(schedule));
    assert_eq!(removed, None);
}

#[tokio::test]
async fn a_record_is_deleted_only_when_its_backup_has_ended() {
    let f = configured().await;
    let backup =
        f.db.start_backup(&owner(), BackupSubject::Rakitra)
            .await
            .unwrap();

    let running = f.db.delete_backup_record(&owner(), backup.id).await;
    f.db.finish_backup(&owner(), backup.id, Ok(u64::MAX))
        .await
        .unwrap();
    let stored = f.db.backup_record(backup.id).await.unwrap().unwrap();
    f.db.delete_backup_record(&owner(), backup.id)
        .await
        .unwrap();
    let again = f.db.delete_backup_record(&owner(), backup.id).await;

    assert!(matches!(running, Err(DbError::InUse { .. })));
    assert_eq!(stored.size_bytes, Some(i64::MAX.unsigned_abs()));
    assert!(matches!(again, Err(DbError::NotFound { .. })));
    assert!(f.db.backup_record(backup.id).await.unwrap().is_none());
}

fn corrupt<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::Corrupt { what }) => what,
        other => panic!("not reported as corrupt: {other:?}"),
    }
}

#[tokio::test]
async fn a_row_of_the_storage_changed_outside_rakitra_is_reported() {
    for (set, what) in [
        ("endpoint = 'ftp://x'", "backup endpoint"),
        ("region = ''", "backup region"),
        ("bucket = ''", "backup bucket"),
        ("prefix = '../x'", "backup prefix"),
        ("access_key = ''", "backup access key"),
    ] {
        let f = configured().await;
        tamper(&f.db, &format!("UPDATE backup_target SET {set}")).await;

        assert_eq!(corrupt(f.db.backup_target().await), what, "{set}");
    }
    let f = configured().await;
    tamper(&f.db, "UPDATE backup_target SET key_id = 7").await;

    assert_eq!(
        corrupt(f.db.backup_secret(&ring(&[1])).await),
        "backup secret key"
    );
}

#[tokio::test]
async fn a_backup_or_restore_row_changed_outside_rakitra_is_reported() {
    for (set, what) in [
        ("id = 'x'", "backup id"),
        ("database_id = 'x'", "backup database id"),
        ("engine = 'oracle'", "backup engine"),
        ("state = 'lost'", "backup"),
        ("size_bytes = -1", "backup"),
    ] {
        let f = configured().await;
        let subject = database(&f).await;
        f.db.start_backup(&owner(), subject).await.unwrap();
        tamper(&f.db, &format!("UPDATE backups SET {set}")).await;

        assert_eq!(corrupt(f.db.backup_records().await), what, "{set}");
    }
    for (set, what) in [
        ("backup_id = 'x'", "restore backup id"),
        ("state = 'lost'", "restore"),
    ] {
        let f = configured().await;
        let subject = database(&f).await;
        let into = subject.database().unwrap();
        let backup = f.db.start_backup(&owner(), subject).await.unwrap();
        f.db.finish_backup(&owner(), backup.id, Ok(1))
            .await
            .unwrap();
        f.db.start_restore(&owner(), into, backup.id).await.unwrap();
        tamper(&f.db, &format!("UPDATE restores SET {set}")).await;

        assert_eq!(corrupt(f.db.restore_of(into).await), what, "{set}");
    }
}
