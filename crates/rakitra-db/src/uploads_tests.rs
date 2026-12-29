//! Uploads still being received: queued but not taken, received, failed
//! while queued, and failed at start.

use std::path::PathBuf;

use rakitra_core::{AppId, DeploymentId, ReleaseId};

use crate::{
    Actor, App, Database, DbError, DeploymentFailure, DeploymentKind, DeploymentState, NewApp,
    ServerRole, StartCommand, StartProgram,
};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    app: App,
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn engine() -> Actor {
    Actor::new("rakitrad", "deploy").unwrap()
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let dir: PathBuf = parent.path().join("data");
    let db = Database::open(&dir).unwrap();
    let actor = owner();
    let server = db
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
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
    let new = NewApp {
        environment_id: environment.id,
        server_id: server.id,
        name: "web".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    let app = db.create_app(&actor, &new).await.unwrap();
    Fixture {
        _parent: parent,
        db,
        app,
    }
}

async fn actions(db: &Database) -> Vec<(String, Option<String>)> {
    let events = db.audit_events(0, 1000).await.unwrap();
    events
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

/// A release that went live, for a rollback to name.
async fn live_release(db: &Database, app: AppId) -> ReleaseId {
    db.queue_deployment(&owner(), app, DeploymentKind::Upload, None)
        .await
        .unwrap();
    let taken = db.take_queued_deployment(app).await.unwrap().unwrap();
    let release = ReleaseId::generate();
    let start = StartCommand {
        program: StartProgram::Release("app".parse().unwrap()),
        args: Vec::new(),
    };
    db.release_built(&engine(), taken.id, release, &start, None)
        .await
        .unwrap();
    db.open_next_instance(taken.id).await.unwrap();
    db.go_live(&engine(), taken.id).await.unwrap();
    db.finish_switch(taken.id).await.unwrap();
    release
}

#[tokio::test]
async fn an_upload_waits_unseen_until_it_is_received() {
    let f = fixture().await;

    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();

    assert_eq!(upload.kind, DeploymentKind::Upload);
    assert_eq!(upload.state, DeploymentState::Queued);
    assert_eq!(upload.release_id, None);
    assert_eq!(
        f.db.deployment(upload.id).await.unwrap(),
        Some(upload.clone())
    );
    assert_eq!(f.db.take_queued_deployment(f.app.id).await.unwrap(), None);
    let audited = actions(&f.db).await;
    assert_eq!(
        audited.last().unwrap(),
        &(
            "deployment.create".to_owned(),
            Some(format!("web ({})", upload.id))
        )
    );

    f.db.upload_received(upload.id).await.unwrap();

    let taken =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(taken.id, upload.id);
    assert_eq!(taken.state, DeploymentState::Building);
    // Receiving is not audited.
    assert_eq!(actions(&f.db).await, audited);
}

#[tokio::test]
async fn a_deployment_queued_later_goes_first_while_an_upload_is_received() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;
    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    let rollback =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Rollback, Some(release))
            .await
            .unwrap();

    let taken =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();

    assert_eq!(taken.id, rollback.id);
    assert!(upload.id < rollback.id);
}

#[tokio::test]
async fn an_upload_being_received_fills_the_queue_and_holds_its_app() {
    let f = fixture().await;
    for _ in 0..10 {
        f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    }

    let full = f.db.queue_upload(&owner(), f.app.id).await;
    assert!(matches!(full, Err(DbError::Full { .. })), "{full:?}");
    let deleted = f.db.delete_app(&owner(), f.app.id).await;
    assert!(deleted.is_err(), "{deleted:?}");
}

#[tokio::test]
async fn an_upload_for_an_unknown_app_is_not_queued() {
    let f = fixture().await;

    let missing = f.db.queue_upload(&owner(), AppId::generate()).await;

    assert!(
        matches!(missing, Err(DbError::NotFound { what: "app" })),
        "{missing:?}"
    );
}

#[tokio::test]
async fn an_upload_that_never_came_complete_fails_while_queued() {
    let f = fixture().await;
    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();

    let failed =
        f.db.fail_upload(&engine(), upload.id, DeploymentFailure::BuildFailed)
            .await
            .unwrap();

    assert_eq!(failed.state, DeploymentState::Failed);
    assert_eq!(failed.failure, Some(DeploymentFailure::BuildFailed));
    assert!(failed.finished_at_unix_ms.is_some());
    assert_eq!(f.db.deployment(upload.id).await.unwrap(), Some(failed));
    assert_eq!(f.db.take_queued_deployment(f.app.id).await.unwrap(), None);
    assert_eq!(
        actions(&f.db).await.last().unwrap(),
        &(
            "deployment.fail".to_owned(),
            Some(format!("web ({}): build_failed", upload.id))
        )
    );
    // A failed upload holds its app no longer.
    f.db.delete_app(&owner(), f.app.id).await.unwrap();
}

#[tokio::test]
async fn only_an_upload_being_received_is_received_or_failed_so() {
    let f = fixture().await;
    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    f.db.upload_received(upload.id).await.unwrap();
    let other =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();

    for id in [upload.id, other.id] {
        let again = f.db.upload_received(id).await;
        assert!(matches!(again, Err(DbError::Invalid { .. })), "{again:?}");
        let failed =
            f.db.fail_upload(&engine(), id, DeploymentFailure::Interrupted)
                .await;
        assert!(matches!(failed, Err(DbError::Invalid { .. })), "{failed:?}");
    }
    let unknown = DeploymentId::generate();
    let missing = f.db.upload_received(unknown).await;
    assert!(
        matches!(missing, Err(DbError::NotFound { .. })),
        "{missing:?}"
    );
    let missing =
        f.db.fail_upload(&engine(), unknown, DeploymentFailure::Interrupted)
            .await;
    assert!(
        matches!(missing, Err(DbError::NotFound { .. })),
        "{missing:?}"
    );
    assert_eq!(
        f.db.deployment(other.id).await.unwrap().unwrap().state,
        DeploymentState::Queued
    );
}

#[tokio::test]
async fn a_start_fails_every_upload_left_being_received() {
    let f = fixture().await;
    let first = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    let second = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    let received = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    f.db.upload_received(received.id).await.unwrap();

    let failed = f.db.fail_unreceived_uploads(&engine()).await.unwrap();

    let ids: Vec<_> = failed.iter().map(|d| d.id).collect();
    assert_eq!(ids, [first.id, second.id]);
    assert!(
        failed
            .iter()
            .all(|d| d.failure == Some(DeploymentFailure::Interrupted))
    );
    let taken =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(taken.id, received.id);
    assert_eq!(f.db.fail_unreceived_uploads(&engine()).await.unwrap(), []);
}

#[tokio::test]
async fn the_schema_keeps_a_received_upload_queued_and_an_upload() {
    let f = fixture().await;
    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    let id = upload.id;

    let leaves = raw(
        &f.db,
        format!("UPDATE deployments SET state = 'building' WHERE id = '{id}'"),
    )
    .await;
    assert!(leaves.is_err(), "{leaves:?}");

    f.db.upload_received(id).await.unwrap();
    let taken =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    let not_queued = raw(
        &f.db,
        format!(
            "INSERT INTO receiving_uploads (deployment_id) VALUES ('{}')",
            taken.id
        ),
    )
    .await;
    assert!(not_queued.is_err(), "{not_queued:?}");

    let git = raw(
        &f.db,
        format!(
            "INSERT INTO deployments (id, app_id, release_id, kind, state, actor, created_at) \
             VALUES ('{}', '{}', NULL, 'git', 'queued', 'owner', 0); \
             INSERT INTO receiving_uploads (deployment_id) \
             SELECT id FROM deployments WHERE kind = 'git'",
            DeploymentId::generate(),
            f.app.id
        ),
    )
    .await;
    assert!(git.is_err(), "{git:?}");
}

#[tokio::test]
async fn an_upload_failure_the_database_refuses_changes_nothing() {
    let f = fixture().await;
    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    raw(
        &f.db,
        "CREATE TEMP TRIGGER refuse_finish BEFORE UPDATE OF state ON deployments \
         BEGIN SELECT RAISE(ABORT, 'refused'); END;"
            .to_owned(),
    )
    .await
    .unwrap();

    let at_start = f.db.fail_unreceived_uploads(&engine()).await;
    let failed =
        f.db.fail_upload(&engine(), upload.id, DeploymentFailure::Interrupted)
            .await;

    assert!(at_start.is_err(), "{at_start:?}");
    assert!(failed.is_err(), "{failed:?}");
    let stored = f.db.deployment(upload.id).await.unwrap().unwrap();
    assert_eq!(stored.state, DeploymentState::Queued);
    // Still being received: the deploy engine does not take it.
    assert!(
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_closed_database_neither_lists_nor_fails_uploads() {
    let f = fixture().await;
    let upload = f.db.queue_upload(&owner(), f.app.id).await.unwrap();
    f.db.clone().close().await.unwrap();

    assert!(f.db.fail_unreceived_uploads(&engine()).await.is_err());
    assert!(f.db.upload_received(upload.id).await.is_err());
}
