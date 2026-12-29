//! Backups: migration 0036 and the repository (ADR 0063).

use rakitra_core::{DatabaseEngine, DatabaseRuntime, MemorySize};
use secrecy::{ExposeSecret, SecretString};

use crate::certificates_tests::{Fixture, fixture, owner, ring};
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
    assert!(later.is_empty());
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
