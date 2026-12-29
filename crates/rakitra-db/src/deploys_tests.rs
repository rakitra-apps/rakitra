//! Releases, deployments and instances: the queue, the switch to live in
//! one transaction, failing, retention, and rows changed outside Rakitra.

use std::path::PathBuf;

use rakitra_core::{
    AppId, AppRuntime, Container, ContainerEngine, ContainerOptions, DeploymentId, HealthPath,
    ImageRef, PinnedImage, ReleaseId,
};

use crate::{
    Actor, App, Database, DbError, DeploymentFailure, DeploymentKind, DeploymentState,
    InstanceRole, KEPT_RELEASES, NewApp, Release, ReleaseRun, ServerRole, StartCommand,
    StartProgram,
};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    app: App,
    other: App,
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
    let mut apps = Vec::new();
    for name in ["web", "api"] {
        let new = NewApp {
            environment_id: environment.id,
            server_id: server.id,
            name: name.parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        apps.push(db.create_app(&actor, &new).await.unwrap());
    }
    let other = apps.pop().unwrap();
    let app = apps.pop().unwrap();
    Fixture {
        _parent: parent,
        db,
        app,
        other,
    }
}

fn start(args: &[&str]) -> StartCommand {
    StartCommand {
        program: StartProgram::Toolchain("node@22/bin/node".parse().unwrap()),
        args: args.iter().map(|arg| arg.parse().unwrap()).collect(),
    }
}

async fn release(db: &Database, app: AppId) -> Release {
    db.add_release(
        &engine(),
        ReleaseId::generate(),
        app,
        &start(&["server.js"]),
    )
    .await
    .unwrap()
}

/// Runs `sql` on the writer with CHECKs and foreign keys off.
async fn tamper(db: &Database, sql: String) {
    db.write(move |conn| {
        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON; {sql}; \
             PRAGMA ignore_check_constraints = OFF; PRAGMA foreign_keys = ON;"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
}

/// Runs `sql` on the writer as it is, constraints on.
async fn raw(db: &Database, sql: String) -> Result<(), DbError> {
    db.write(move |conn| {
        conn.execute_batch(&sql)?;
        Ok(())
    })
    .await
}

async fn actions(db: &Database) -> Vec<String> {
    let events = db.audit_events(0, 1000).await.unwrap();
    events.into_iter().map(|event| event.action).collect()
}

/// Queues an upload, takes it, records a new release as built and opens
/// its instance.
async fn starting(db: &Database, app: AppId) -> (Release, crate::Deployment, crate::Instance) {
    let queued = db
        .queue_deployment(&owner(), app, DeploymentKind::Upload, None)
        .await
        .unwrap();
    let taken = db.take_queued_deployment(app).await.unwrap().unwrap();
    assert_eq!(taken.id, queued.id);
    let (started, release) = db
        .release_built(
            &engine(),
            queued.id,
            ReleaseId::generate(),
            &start(&["server.js"]),
            None,
        )
        .await
        .unwrap();
    let next = db.open_next_instance(queued.id).await.unwrap();
    (release, started, next)
}

/// A release that went live, and is live now.
async fn live_release(db: &Database, app: AppId) -> Release {
    let (release, deployment, _) = starting(db, app).await;
    db.go_live(&engine(), deployment.id).await.unwrap();
    db.finish_switch(deployment.id).await.unwrap();
    db.release(release.id).await.unwrap().unwrap()
}

/// Queues a rollback to `release`, takes it and opens its instance.
async fn rolling_back(
    db: &Database,
    app: AppId,
    release: ReleaseId,
) -> (crate::Deployment, crate::Instance) {
    let queued = db
        .queue_deployment(&owner(), app, DeploymentKind::Rollback, Some(release))
        .await
        .unwrap();
    let taken = db.take_queued_deployment(app).await.unwrap().unwrap();
    assert_eq!(taken.state, DeploymentState::Starting);
    let next = db.open_next_instance(queued.id).await.unwrap();
    (taken, next)
}

#[tokio::test]
async fn a_release_keeps_its_start_command() {
    let f = fixture().await;
    let id = ReleaseId::generate();
    let command = StartCommand {
        program: StartProgram::Release("bin/my server".parse().unwrap()),
        args: vec!["--port=$PORT".parse().unwrap(), "a b".parse().unwrap()],
    };

    let added =
        f.db.add_release(&engine(), id, f.app.id, &command)
            .await
            .unwrap();

    assert_eq!(added.run, ReleaseRun::Program(command));
    assert_eq!(added.live_at_unix_ms, None);
    assert_eq!(f.db.release(id).await.unwrap(), Some(added.clone()));
    assert_eq!(f.db.releases(f.app.id).await.unwrap(), [added]);
    assert_eq!(f.db.release(ReleaseId::generate()).await.unwrap(), None);
    assert_eq!(actions(&f.db).await.last().unwrap(), "release.add");
}

#[tokio::test]
async fn releases_are_listed_newest_first_per_app() {
    let f = fixture().await;
    let first = release(&f.db, f.app.id).await;
    let second = release(&f.db, f.app.id).await;
    release(&f.db, f.other.id).await;

    let ids: Vec<_> =
        f.db.releases(f.app.id)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();

    assert_eq!(ids, [second.id, first.id]);
    let missing = f.db.releases(AppId::generate()).await;
    assert!(
        matches!(missing, Err(DbError::NotFound { what: "app" })),
        "{missing:?}"
    );
}

#[tokio::test]
async fn a_release_is_refused_for_bad_input() {
    let f = fixture().await;
    let id = ReleaseId::generate();
    let missing =
        f.db.add_release(&engine(), id, AppId::generate(), &start(&[]))
            .await;
    assert!(
        matches!(missing, Err(DbError::NotFound { what: "app" })),
        "{missing:?}"
    );

    f.db.add_release(&engine(), id, f.app.id, &start(&[]))
        .await
        .unwrap();
    let again = f.db.add_release(&engine(), id, f.app.id, &start(&[])).await;
    assert!(
        matches!(again, Err(DbError::Duplicate { what: "release" })),
        "{again:?}"
    );

    let most = vec!["a"; 64];
    f.db.add_release(&engine(), ReleaseId::generate(), f.app.id, &start(&most))
        .await
        .unwrap();
    let over = vec!["a"; 65];
    let result =
        f.db.add_release(&engine(), ReleaseId::generate(), f.app.id, &start(&over))
            .await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
}

#[tokio::test]
async fn a_deployment_waits_in_its_apps_queue() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;

    let queued =
        f.db.queue_deployment(
            &owner(),
            f.app.id,
            DeploymentKind::Rollback,
            Some(release.id),
        )
        .await
        .unwrap();

    assert_eq!(queued.state, DeploymentState::Queued);
    assert_eq!(queued.actor, "owner");
    assert_eq!(queued.failure, None);
    assert_eq!(
        f.db.deployment(queued.id).await.unwrap(),
        Some(queued.clone())
    );
    assert_eq!(
        f.db.deployment(DeploymentId::generate()).await.unwrap(),
        None
    );
    assert_eq!(actions(&f.db).await.last().unwrap(), "deployment.create");
}

#[tokio::test]
async fn a_deployment_is_refused_for_a_release_it_cannot_run() {
    let f = fixture().await;
    let never_live = release(&f.db, f.app.id).await;
    let theirs = release(&f.db, f.other.id).await;
    let cases = [
        (DeploymentKind::Rollback, None),
        (DeploymentKind::Rollback, Some(ReleaseId::generate())),
        (DeploymentKind::Rollback, Some(theirs.id)),
        (DeploymentKind::Rollback, Some(never_live.id)),
        (DeploymentKind::Upload, Some(theirs.id)),
    ];
    for (kind, release) in cases {
        let result =
            f.db.queue_deployment(&owner(), f.app.id, kind, release)
                .await;
        assert!(
            matches!(
                result,
                Err(DbError::Invalid { .. } | DbError::NotFound { what: "release" })
            ),
            "{release:?}: {result:?}"
        );
    }
    let missing =
        f.db.queue_deployment(&owner(), AppId::generate(), DeploymentKind::Upload, None)
            .await;
    assert!(
        matches!(missing, Err(DbError::NotFound { what: "app" })),
        "{missing:?}"
    );
    let deployments = f.db.deployments(f.app.id, None, 100).await.unwrap();
    assert_eq!(deployments, []);
}

#[tokio::test]
async fn at_most_10_deployments_wait() {
    let f = fixture().await;
    for _ in 0..10 {
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    }

    let eleventh =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await;

    assert!(
        matches!(eleventh, Err(DbError::Full { max: 10, .. })),
        "{eleventh:?}"
    );
    // Another app has its own queue.
    f.db.queue_deployment(&owner(), f.other.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    // The trigger holds the same line for SQL that skips the check.
    let id = DeploymentId::generate();
    let sql = format!(
        "INSERT INTO deployments (id, app_id, release_id, kind, state, failure, actor, \
         created_at, finished_at) VALUES ('{id}', '{}', NULL, 'upload', 'queued', NULL, 'x', 0, NULL)",
        f.app.id
    );
    let refused = raw(&f.db, sql).await;
    assert!(refused.is_err(), "{refused:?}");
}

#[tokio::test]
async fn the_queue_is_taken_oldest_first_one_at_a_time() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;
    let first =
        f.db.queue_deployment(
            &owner(),
            f.app.id,
            DeploymentKind::Rollback,
            Some(release.id),
        )
        .await
        .unwrap();
    let second =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();

    let taken =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(taken.id, first.id);
    assert_eq!(taken.state, DeploymentState::Starting);
    // The first is at work, so the second waits.
    assert_eq!(f.db.take_queued_deployment(f.app.id).await.unwrap(), None);

    f.db.fail_deployment(&engine(), first.id, DeploymentFailure::StartFailed)
        .await
        .unwrap();
    let next =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(next.id, second.id);
    assert_eq!(next.state, DeploymentState::Building);
    assert_eq!(
        f.db.deployments_in(DeploymentState::Building)
            .await
            .unwrap(),
        [next]
    );
    assert_eq!(f.db.take_queued_deployment(f.other.id).await.unwrap(), None);
}

#[tokio::test]
async fn one_deployment_per_app_is_at_work_even_past_the_code() {
    let f = fixture().await;
    let (_, taken, _) = starting(&f.db, f.app.id).await;
    let id = DeploymentId::generate();
    let sql = format!(
        "INSERT INTO deployments (id, app_id, release_id, kind, state, failure, actor, \
         created_at, finished_at) VALUES ('{id}', '{}', NULL, 'upload', 'building', NULL, 'x', 0, NULL)",
        f.app.id
    );

    assert!(raw(&f.db, sql).await.is_err());
    assert_eq!(taken.state, DeploymentState::Starting);
}

#[tokio::test]
async fn instances_get_the_lowest_free_port() {
    let f = fixture().await;
    let (_, _, web) = starting(&f.db, f.app.id).await;
    let (_, _, api) = starting(&f.db, f.other.id).await;

    assert_eq!(web.port.get(), 20000);
    assert_eq!(web.role, InstanceRole::Next);
    assert_eq!(api.port.get(), 20001);
    assert_eq!(f.db.instances().await.unwrap(), [web.clone(), api]);

    // A freed port is given again.
    let queued = f.db.deployments(f.app.id, None, 1).await.unwrap();
    f.db.fail_deployment(&engine(), queued[0].id, DeploymentFailure::StartFailed)
        .await
        .unwrap();
    let (_, _, again) = starting(&f.db, f.app.id).await;
    assert_eq!(again.port.get(), 20000);
}

#[tokio::test]
async fn only_a_starting_deployment_gets_an_instance() {
    let f = fixture().await;
    let waiting =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    let result = f.db.open_next_instance(waiting.id).await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
    let building =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    let result = f.db.open_next_instance(building.id).await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
    let result = f.db.open_next_instance(DeploymentId::generate()).await;
    assert!(
        matches!(result, Err(DbError::NotFound { what: "deployment" })),
        "{result:?}"
    );
}

#[tokio::test]
async fn when_every_port_is_taken_there_is_none_to_give() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;
    tamper(
        &f.db,
        format!(
            "WITH RECURSIVE p(port) AS (SELECT 20000 UNION ALL SELECT port + 1 FROM p \
             WHERE port < 29999) INSERT OR IGNORE INTO instances SELECT port, \
             'app-' || port, '{}', 'live', 0 FROM p",
            release.id
        ),
    )
    .await;
    let queued =
        f.db.queue_deployment(
            &owner(),
            f.app.id,
            DeploymentKind::Rollback,
            Some(release.id),
        )
        .await
        .unwrap();
    f.db.take_queued_deployment(f.app.id).await.unwrap();

    let result = f.db.open_next_instance(queued.id).await;

    assert!(
        matches!(result, Err(DbError::Full { max: 10_000, .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn going_live_swaps_the_instances_in_one_step() {
    let f = fixture().await;
    let (first_release, first, first_next) = starting(&f.db, f.app.id).await;
    let went = f.db.go_live(&engine(), first.id).await.unwrap();
    f.db.finish_switch(first.id).await.unwrap();
    assert_eq!(went.replaced, None);
    assert_eq!(went.live.port, first_next.port);
    assert_eq!(went.live.role, InstanceRole::Live);
    assert_eq!(went.deployment.state, DeploymentState::Switching);
    assert_eq!(went.deployment.finished_at_unix_ms, None);
    let stored = f.db.release(first_release.id).await.unwrap().unwrap();
    assert!(stored.live_at_unix_ms.is_some());

    let (_, second, second_next) = starting(&f.db, f.app.id).await;
    let went = f.db.go_live(&engine(), second.id).await.unwrap();
    f.db.finish_switch(second.id).await.unwrap();

    assert_eq!(went.replaced.map(|old| old.port), Some(first_next.port));
    assert_eq!(went.live.port, second_next.port);
    let instances = f.db.instances().await.unwrap();
    assert_eq!(instances, [went.live]);
    assert_eq!(
        f.db.deployment(first.id).await.unwrap().unwrap().state,
        DeploymentState::Live
    );
    assert_eq!(actions(&f.db).await.last().unwrap(), "deployment.live");
}

#[tokio::test]
async fn going_live_needs_a_starting_deployment_with_an_instance() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;
    let queued =
        f.db.queue_deployment(
            &owner(),
            f.app.id,
            DeploymentKind::Rollback,
            Some(release.id),
        )
        .await
        .unwrap();
    let result = f.db.go_live(&engine(), queued.id).await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
    f.db.take_queued_deployment(f.app.id).await.unwrap();
    let result = f.db.go_live(&engine(), queued.id).await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
    let result = f.db.go_live(&engine(), DeploymentId::generate()).await;
    assert!(
        matches!(result, Err(DbError::NotFound { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn going_live_keeps_5_releases_besides_the_live_one() {
    let f = fixture().await;
    let never_live = release(&f.db, f.app.id).await;
    let mut live = Vec::new();
    for _ in 0..KEPT_RELEASES + 2 {
        let (release, deployment, _) = starting(&f.db, f.app.id).await;
        let went = f.db.go_live(&engine(), deployment.id).await.unwrap();
        f.db.finish_switch(deployment.id).await.unwrap();
        live.push((release.id, went.pruned));
    }

    // Going live the sixth time, the 5 before are kept; the seventh time,
    // the first is one too many.
    assert_eq!(live[KEPT_RELEASES].1, []);
    assert_eq!(live[KEPT_RELEASES + 1].1, [live[0].0]);
    let kept: Vec<_> =
        f.db.releases(f.app.id)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
    assert_eq!(kept.len(), KEPT_RELEASES + 2);
    assert!(!kept.contains(&live[0].0));
    // A release that never went live is not retention's.
    assert!(kept.contains(&never_live.id));
    // The deployment that ran the pruned release forgets it.
    let first =
        f.db.deployments(f.app.id, None, 100)
            .await
            .unwrap()
            .pop()
            .unwrap();
    assert_eq!(first.release_id, None);
}

#[tokio::test]
async fn a_release_rolled_back_to_counts_as_live_just_now() {
    let f = fixture().await;
    let mut live = Vec::new();
    for _ in 0..=KEPT_RELEASES {
        live.push(live_release(&f.db, f.app.id).await.id);
    }
    // Distinct times, oldest first, so the order does not hang on the clock.
    for (index, id) in live.iter().enumerate() {
        tamper(
            &f.db,
            format!(
                "UPDATE releases SET live_at = {} WHERE id = '{id}'",
                1000 + index
            ),
        )
        .await;
    }
    let (rollback, _) = rolling_back(&f.db, f.app.id, live[0]).await;
    let back = f.db.go_live(&engine(), rollback.id).await.unwrap();
    f.db.finish_switch(rollback.id).await.unwrap();
    assert_eq!(back.pruned, []);

    let (_, newer, _) = starting(&f.db, f.app.id).await;
    let went = f.db.go_live(&engine(), newer.id).await.unwrap();
    f.db.finish_switch(newer.id).await.unwrap();

    // The first release went live last but one, so the second goes.
    assert_eq!(went.pruned, [live[1]]);
}

#[tokio::test]
async fn a_release_a_waiting_rollback_names_is_not_pruned() {
    let f = fixture().await;
    let mut live = Vec::new();
    for _ in 0..=KEPT_RELEASES {
        live.push(live_release(&f.db, f.app.id).await.id);
    }
    let (_, newer, _) = starting(&f.db, f.app.id).await;
    let waiting =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Rollback, Some(live[0]))
            .await
            .unwrap();

    let went = f.db.go_live(&engine(), newer.id).await.unwrap();
    f.db.finish_switch(newer.id).await.unwrap();

    assert_eq!(went.pruned, []);
    let named = f.db.deployment(waiting.id).await.unwrap().unwrap();
    assert_eq!(named.release_id, Some(live[0]));
}

#[tokio::test]
async fn failing_removes_the_next_instance_and_a_release_built_for_it() {
    let f = fixture().await;
    let (built, upload, next) = starting(&f.db, f.app.id).await;

    let failed =
        f.db.fail_deployment(&engine(), upload.id, DeploymentFailure::StartFailed)
            .await
            .unwrap();

    assert_eq!(failed.next.map(|n| n.port), Some(next.port));
    assert_eq!(failed.pruned, Some(built.id));
    assert_eq!(failed.deployment.state, DeploymentState::Failed);
    assert_eq!(
        failed.deployment.failure,
        Some(DeploymentFailure::StartFailed)
    );
    assert_eq!(failed.deployment.release_id, None);
    assert_eq!(f.db.release(built.id).await.unwrap(), None);
    assert_eq!(actions(&f.db).await.last().unwrap(), "deployment.fail");

    // A rollback keeps its release, which went live before.
    let release = live_release(&f.db, f.app.id).await;
    let (rollback, next) = rolling_back(&f.db, f.app.id, release.id).await;
    let failed =
        f.db.fail_deployment(&engine(), rollback.id, DeploymentFailure::Interrupted)
            .await
            .unwrap();
    assert_eq!(failed.next.map(|n| n.port), Some(next.port));
    assert_eq!(failed.pruned, None);
    assert!(f.db.release(release.id).await.unwrap().is_some());
    let roles: Vec<_> =
        f.db.instances()
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.role)
            .collect();
    assert_eq!(roles, [InstanceRole::Live]);
}

#[tokio::test]
async fn only_a_deployment_at_work_can_fail() {
    let f = fixture().await;
    let queued =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    let actor = engine();
    let fail = || {
        f.db.fail_deployment(&actor, queued.id, DeploymentFailure::Interrupted)
    };
    // Waiting: not at work yet.
    let result = fail().await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
    f.db.take_queued_deployment(f.app.id).await.unwrap();
    fail().await.unwrap();
    // Failed: already ended.
    let result = fail().await;
    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
    let result =
        f.db.fail_deployment(
            &engine(),
            DeploymentId::generate(),
            DeploymentFailure::Interrupted,
        )
        .await;
    assert!(
        matches!(result, Err(DbError::NotFound { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn deployments_are_paged_newest_first() {
    let f = fixture().await;
    let mut ids = Vec::new();
    for _ in 0..5 {
        let queued =
            f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
                .await
                .unwrap();
        ids.push(queued.id);
    }
    ids.reverse();

    let page = |before, limit| f.db.deployments(f.app.id, before, limit);
    let first: Vec<_> = page(None, 2)
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.id)
        .collect();
    let second: Vec<_> = page(Some(ids[1]), 2)
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.id)
        .collect();
    let last: Vec<_> = page(Some(ids[4]), 100)
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.id)
        .collect();

    assert_eq!(first, ids[..2]);
    assert_eq!(second, ids[2..4]);
    assert_eq!(last, Vec::<DeploymentId>::new());
    for limit in [0, 101] {
        let result = page(None, limit).await;
        assert!(
            matches!(result, Err(DbError::Invalid { .. })),
            "{limit}: {result:?}"
        );
    }
    let missing = f.db.deployments(AppId::generate(), None, 10).await;
    assert!(
        matches!(missing, Err(DbError::NotFound { what: "app" })),
        "{missing:?}"
    );
}

#[tokio::test]
async fn a_deleted_app_takes_its_instances_and_history_and_waits_for_cleanup() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;

    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    assert_eq!(f.db.app(f.app.id).await.unwrap(), None);
    assert_eq!(f.db.release(release.id).await.unwrap(), None);
    assert_eq!(f.db.instances().await.unwrap(), []);
    let waiting = f.db.app_cleanups().await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].name, f.app.name);
    assert_eq!(waiting[0].server_id, Some(f.app.server_id));
    // The name stays taken until the cleanup is done.
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: f.app.server_id,
        name: f.app.name.clone(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    let early = f.db.create_app(&owner(), &new).await;
    assert!(matches!(early, Err(DbError::Duplicate { .. })), "{early:?}");

    f.db.finish_app_cleanup(&engine(), &f.app.name)
        .await
        .unwrap();

    assert_eq!(f.db.app_cleanups().await.unwrap(), []);
    f.db.create_app(&owner(), &new).await.unwrap();
    assert_eq!(actions(&f.db).await.last().unwrap(), "app.create");
}

#[tokio::test]
async fn releases_come_with_the_live_one() {
    let f = fixture().await;
    let older = live_release(&f.db, f.app.id).await;
    let newer = live_release(&f.db, f.app.id).await;

    let (releases, live) = f.db.releases_and_live(f.app.id).await.unwrap();

    let ids: Vec<_> = releases.iter().map(|r| r.id).collect();
    assert_eq!(ids, [newer.id, older.id]);
    assert_eq!(live, Some(newer.id));
    let missing = f.db.releases_and_live(AppId::generate()).await;
    assert!(
        matches!(missing, Err(DbError::NotFound { .. })),
        "{missing:?}"
    );
    tamper(&f.db, "UPDATE instances SET release_id = 'x'".to_owned()).await;
    let corrupt = f.db.releases_and_live(f.app.id).await;
    assert!(
        matches!(corrupt, Err(DbError::Corrupt { .. })),
        "{corrupt:?}"
    );
}

#[tokio::test]
async fn a_cleanup_name_changed_outside_rakitra_is_reported() {
    let f = fixture().await;
    tamper(
        &f.db,
        "INSERT INTO app_cleanups (name, deleted_at) VALUES ('Bad Name', 0)".to_owned(),
    )
    .await;

    let result = f.db.app_cleanups().await;

    assert!(matches!(result, Err(DbError::Corrupt { .. })), "{result:?}");
}

#[tokio::test]
async fn rows_changed_outside_rakitra_are_reported() {
    // Each edit gets the release id, deployment id and port to change.
    type Edit = fn(&str, &str, u16) -> String;
    let cases: [(Edit, &str); 11] = [
        (
            |rel, _, _| format!("UPDATE releases SET program_kind = 'x' WHERE id = '{rel}'"),
            "release program kind",
        ),
        (
            |rel, _, _| format!("UPDATE releases SET program = '/x' WHERE id = '{rel}'"),
            "release program",
        ),
        (
            |rel, _, _| format!("UPDATE release_args SET position = 5 WHERE release_id = '{rel}'"),
            "release arguments",
        ),
        (
            |rel, _, _| {
                format!("UPDATE release_args SET arg = 'a' || char(10) WHERE release_id = '{rel}'")
            },
            "release argument",
        ),
        (
            |rel, _, _| format!("UPDATE releases SET app_id = 'x' WHERE id = '{rel}'"),
            "release app id",
        ),
        (
            |_, dep, _| format!("UPDATE deployments SET kind = 'x' WHERE id = '{dep}'"),
            "deployment kind",
        ),
        (
            |_, dep, _| format!("UPDATE deployments SET state = 'x' WHERE id = '{dep}'"),
            "deployment state",
        ),
        (
            |_, dep, _| format!("UPDATE deployments SET failure = 'x' WHERE id = '{dep}'"),
            "deployment failure",
        ),
        (
            |_, dep, _| format!("UPDATE deployments SET release_id = 'x' WHERE id = '{dep}'"),
            "deployment release id",
        ),
        (
            |_, _, port| format!("UPDATE instances SET role = 'x' WHERE port = {port}"),
            "instance role",
        ),
        (
            |_, _, port| format!("UPDATE instances SET port = 80 WHERE port = {port}"),
            "instance port",
        ),
    ];
    for (edit, what) in cases {
        let fixture = fixture().await;
        let db = &fixture.db;
        let (release, deployment, instance) = starting(db, fixture.app.id).await;
        let sql = edit(
            &release.id.to_string(),
            &deployment.id.to_string(),
            instance.port.get(),
        );
        tamper(db, sql).await;
        let found = if what.starts_with("release") {
            db.release(release.id).await.map(|_| ())
        } else if what.starts_with("deployment") {
            db.deployment(deployment.id).await.map(|_| ())
        } else {
            db.instances().await.map(|_| ())
        };
        assert!(
            matches!(found, Err(DbError::Corrupt { what: w }) if w == what),
            "{what}: {found:?}"
        );
    }
}

#[tokio::test]
async fn the_schema_holds_the_shape_of_a_release() {
    let f = fixture().await;
    let ok = release(&f.db, f.app.id).await;
    for program in [
        "/abs", "a//b", "a/", ".", "..", "./a", "../a", "a/.", "a/..", "a/./b", "a/../b", "",
    ] {
        let sql = format!(
            "INSERT INTO releases (id, app_id, program_kind, program, created_at, live_at) \
             VALUES ('{}', '{}', 'release', '{program}', 0, NULL)",
            ReleaseId::generate(),
            f.app.id
        );
        assert!(raw(&f.db, sql).await.is_err(), "{program:?}");
    }
    for (position, arg) in [(64, "'a'"), (-1, "'a'"), (0, "''"), (0, "'a' || char(0)")] {
        let sql = format!(
            "INSERT INTO release_args (release_id, position, arg) VALUES ('{}', {position}, {arg})",
            ok.id
        );
        assert!(raw(&f.db, sql).await.is_err(), "{position} {arg}");
    }
}

#[tokio::test]
async fn an_app_with_a_deployment_under_way_stays() {
    let f = fixture().await;
    f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();

    let result = f.db.delete_app(&owner(), f.app.id).await;

    assert!(
        matches!(
            result,
            Err(DbError::InUse {
                by: "deployments under way",
                ..
            })
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_deployment_opens_one_next_instance() {
    let f = fixture().await;
    let (_, deployment, _) = starting(&f.db, f.app.id).await;

    let again = f.db.open_next_instance(deployment.id).await;

    assert!(matches!(again, Err(DbError::Invalid { .. })), "{again:?}");
}

#[tokio::test]
async fn going_live_needs_the_next_instance_to_run_its_release() {
    let f = fixture().await;
    let other = release(&f.db, f.app.id).await;
    let (_, deployment, next) = starting(&f.db, f.app.id).await;
    tamper(
        &f.db,
        format!(
            "UPDATE instances SET release_id = '{}' WHERE port = {}",
            other.id,
            next.port.get()
        ),
    )
    .await;

    let result = f.db.go_live(&engine(), deployment.id).await;

    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
}

#[tokio::test]
async fn a_switching_deployment_is_left_to_step_5_6() {
    let f = fixture().await;
    let (_, deployment, _) = starting(&f.db, f.app.id).await;
    tamper(
        &f.db,
        format!(
            "UPDATE deployments SET state = 'switching' WHERE id = '{}'",
            deployment.id
        ),
    )
    .await;

    let result =
        f.db.fail_deployment(&engine(), deployment.id, DeploymentFailure::Interrupted)
            .await;

    assert!(matches!(result, Err(DbError::Invalid { .. })), "{result:?}");
}

#[tokio::test]
async fn a_built_release_is_stored_with_its_deployment() {
    let f = fixture().await;
    let queued =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    let (actor, command) = (engine(), start(&["a"]));
    let built = |id| {
        f.db.release_built(&actor, id, ReleaseId::generate(), &command, None)
    };
    // Still queued: not building yet.
    let early = built(queued.id).await;
    assert!(matches!(early, Err(DbError::Invalid { .. })), "{early:?}");
    f.db.take_queued_deployment(f.app.id).await.unwrap();
    let missing = built(DeploymentId::generate()).await;
    assert!(
        matches!(missing, Err(DbError::NotFound { .. })),
        "{missing:?}"
    );
    let taken = release(&f.db, f.app.id).await;
    let duplicate =
        f.db.release_built(&engine(), queued.id, taken.id, &start(&[]), None)
            .await;
    assert!(
        matches!(duplicate, Err(DbError::Duplicate { .. })),
        "{duplicate:?}"
    );
    let over = vec!["a"; 65];
    let long =
        f.db.release_built(
            &engine(),
            queued.id,
            ReleaseId::generate(),
            &start(&over),
            None,
        )
        .await;
    assert!(matches!(long, Err(DbError::Invalid { .. })), "{long:?}");

    let (started, release) = built(queued.id).await.unwrap();

    assert_eq!(started.state, DeploymentState::Starting);
    assert_eq!(started.release_id, Some(release.id));
    assert_eq!(release.app_id, f.app.id);
    assert_eq!(f.db.deployment(queued.id).await.unwrap(), Some(started));
    assert_eq!(f.db.release(release.id).await.unwrap(), Some(release));
    assert_eq!(actions(&f.db).await.last().unwrap(), "release.add");
}

#[tokio::test]
async fn deployment_events_name_the_app() {
    let f = fixture().await;
    let (_, deployment, _) = starting(&f.db, f.app.id).await;
    f.db.go_live(&engine(), deployment.id).await.unwrap();
    f.db.finish_switch(deployment.id).await.unwrap();

    let events = f.db.audit_events(0, 1000).await.unwrap();
    let live = events
        .iter()
        .find(|event| event.action == "deployment.live")
        .unwrap();

    let release = deployment.release_id.unwrap();
    assert_eq!(
        live.target.as_deref(),
        Some(format!("web ({}), release {release}", deployment.id).as_str())
    );
    let (_, failing, _) = starting(&f.db, f.app.id).await;
    f.db.fail_deployment(&engine(), failing.id, DeploymentFailure::StartFailed)
        .await
        .unwrap();
    let events = f.db.audit_events(0, 1000).await.unwrap();
    let fail = events
        .iter()
        .find(|event| event.action == "deployment.fail")
        .unwrap();
    assert_eq!(
        fail.target.as_deref(),
        Some(format!("web ({}): start_failed", failing.id).as_str())
    );
}

#[tokio::test]
async fn every_kind_reads_back() {
    let f = fixture().await;
    let release = live_release(&f.db, f.app.id).await;
    let (url, branch) = (
        "https://git.example.com/shop/web".parse().unwrap(),
        "main".parse().unwrap(),
    );
    f.db.set_git_source(&owner(), f.app.id, &url, &branch)
        .await
        .unwrap();
    let cases = [
        (DeploymentKind::Rollback, Some(release.id)),
        (DeploymentKind::Upload, None),
        (DeploymentKind::Git, None),
    ];
    for (kind, release) in cases {
        let queued =
            f.db.queue_deployment(&owner(), f.app.id, kind, release)
                .await
                .unwrap();
        let stored = f.db.deployment(queued.id).await.unwrap().unwrap();
        assert_eq!(stored.kind, kind);
    }
}

#[cfg(feature = "testing")]
#[tokio::test]
async fn tests_can_force_a_state_only_a_crash_leaves() {
    let f = fixture().await;
    let (_, deployment, _) = starting(&f.db, f.app.id).await;

    f.db.force_deployment_state(deployment.id, DeploymentState::Live)
        .await
        .unwrap();

    let stored = f.db.deployment(deployment.id).await.unwrap().unwrap();
    assert_eq!(stored.state, DeploymentState::Live);
    assert!(stored.finished_at_unix_ms.is_some());
    f.db.force_deployment_state(deployment.id, DeploymentState::Starting)
        .await
        .unwrap();
    let stored = f.db.deployment(deployment.id).await.unwrap().unwrap();
    assert_eq!(stored.finished_at_unix_ms, None);
}

#[tokio::test]
async fn a_deleted_apps_ports_stay_reserved_until_its_cleanup() {
    let f = fixture().await;
    live_release(&f.db, f.app.id).await;
    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    // web ran on 20000, which its unit may still hold.
    let (_, waiting, next) = starting(&f.db, f.other.id).await;
    assert_eq!(next.port.get(), 20001);
    f.db.fail_deployment(&engine(), waiting.id, DeploymentFailure::StartFailed)
        .await
        .unwrap();
    f.db.finish_app_cleanup(&engine(), &f.app.name)
        .await
        .unwrap();

    let (_, _, freed) = starting(&f.db, f.other.id).await;
    assert_eq!(freed.port.get(), 20000);
}

#[tokio::test]
async fn served_domains_name_the_live_port_of_their_app_by_host() {
    let f = fixture().await;
    let wildcard: rakitra_core::DomainHost = "*.shop.test".parse().unwrap();
    let exact: rakitra_core::DomainHost = "shop.test".parse().unwrap();
    let other: rakitra_core::DomainHost = "api.test".parse().unwrap();
    for (app, host) in [
        (f.app.id, &wildcard),
        (f.app.id, &exact),
        (f.other.id, &other),
    ] {
        f.db.add_domain(&owner(), app, host).await.unwrap();
    }
    assert!(
        f.db.served_domains()
            .await
            .unwrap()
            .iter()
            .all(|served| served.live.is_none()),
        "no app has a live instance yet"
    );
    live_release(&f.db, f.app.id).await;
    // A starting instance is not live, so it is not served.
    starting(&f.db, f.other.id).await;
    let live = f.db.instances().await.unwrap();
    let live = live
        .iter()
        .find(|instance| instance.app_id == f.app.id)
        .unwrap();

    let served = f.db.served_domains().await.unwrap();

    let seen: Vec<_> = served
        .iter()
        .map(|served| {
            (
                served.domain.host.clone(),
                served.domain.app_id,
                served.live,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (other, Some(f.other.id), None),
            (exact, Some(f.app.id), Some(live.port)),
            (wildcard, Some(f.app.id), Some(live.port)),
        ]
    );
}

#[tokio::test]
async fn served_domains_name_the_worker_their_app_runs_on() {
    let f = fixture().await;
    let worker =
        f.db.add_server(&owner(), &"edge-1".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
    let environment = f.db.app(f.other.id).await.unwrap().unwrap().environment_id;
    let far =
        f.db.create_app(
            &owner(),
            &NewApp {
                environment_id: environment,
                server_id: worker.id,
                name: "far".parse().unwrap(),
                memory: None,
                cpu: None,
                runtime: rakitra_core::AppRuntime::Native,
            },
        )
        .await
        .unwrap();
    for (app, host) in [(f.app.id, "near.test"), (far.id, "far.test")] {
        let host: rakitra_core::DomainHost = host.parse().unwrap();
        f.db.add_domain(&owner(), app, &host).await.unwrap();
    }

    let served = f.db.served_domains().await.unwrap();

    let seen: Vec<_> = served
        .iter()
        .map(|served| (served.domain.host.to_string(), served.worker))
        .collect();
    assert_eq!(
        seen,
        [
            ("far.test".to_owned(), Some(worker.id)),
            ("near.test".to_owned(), None)
        ]
    );
}

#[tokio::test]
async fn served_domains_name_the_host_they_redirect_to() {
    let f = fixture().await;
    let target: rakitra_core::Hostname = "shop.test".parse().unwrap();
    f.db.add_domain(&owner(), f.app.id, &"shop.test".parse().unwrap())
        .await
        .unwrap();
    f.db.add_redirect(
        &owner(),
        f.app.id,
        &"www.shop.test".parse().unwrap(),
        &target,
    )
    .await
    .unwrap();
    live_release(&f.db, f.app.id).await;

    let served = f.db.served_domains().await.unwrap();

    let seen: Vec<_> = served
        .iter()
        .map(|served| (served.domain.redirect_to.as_ref(), served.live.is_some()))
        .collect();
    assert_eq!(seen, [(None, true), (Some(&target), true)]);
}

#[tokio::test]
async fn served_domains_report_a_live_port_changed_outside_rakitra() {
    let f = fixture().await;
    f.db.add_domain(&owner(), f.app.id, &"shop.test".parse().unwrap())
        .await
        .unwrap();
    live_release(&f.db, f.app.id).await;
    tamper(&f.db, "UPDATE domains SET host = 'Shop.test'".to_owned()).await;

    let error = f.db.served_domains().await.unwrap_err();

    assert!(
        matches!(
            error,
            DbError::Corrupt {
                what: "domain host"
            }
        ),
        "{error:?}"
    );
}

// Static sites (ADR 0020).

/// Queues an upload, takes it and records a static release as built.
async fn site_starting(
    db: &Database,
    app: AppId,
    dir: Option<&str>,
) -> (Release, crate::Deployment) {
    let queued = db
        .queue_deployment(&owner(), app, DeploymentKind::Upload, None)
        .await
        .unwrap();
    db.take_queued_deployment(app).await.unwrap().unwrap();
    db.site_built(
        &engine(),
        queued.id,
        ReleaseId::generate(),
        dir.map(|dir| dir.parse().unwrap()),
    )
    .await
    .map(|(deployment, release)| (release, deployment))
    .unwrap()
}

/// A static release that went live, and is the site now.
async fn live_site(db: &Database, app: AppId) -> Release {
    let (release, deployment) = site_starting(db, app, None).await;
    db.go_live_site(&engine(), deployment.id).await.unwrap();
    db.finish_switch(deployment.id).await.unwrap();
    db.release(release.id).await.unwrap().unwrap()
}

#[tokio::test]
async fn the_site_release_ids_are_those_of_static_releases_only() {
    let f = fixture().await;
    assert_eq!(
        f.db.site_release_ids().await.unwrap(),
        Vec::<ReleaseId>::new()
    );
    let (first, _) = site_starting(&f.db, f.app.id, Some("dist")).await;
    let (second, _) = site_starting(&f.db, f.other.id, None).await;
    self::release(&f.db, f.app.id).await;

    let mut expected = vec![first.id, second.id];
    expected.sort_by_key(ToString::to_string);

    assert_eq!(f.db.site_release_ids().await.unwrap(), expected);
}

#[tokio::test]
async fn a_built_site_is_a_release_of_index_html_with_its_folder() {
    let f = fixture().await;

    let (release, deployment) = site_starting(&f.db, f.app.id, Some("public/dist")).await;
    let (plain, _) = site_starting(&f.db, f.other.id, None).await;

    assert_eq!(deployment.state, DeploymentState::Starting);
    assert_eq!(deployment.release_id, Some(release.id));
    assert_eq!(
        release.run,
        ReleaseRun::Program(StartCommand {
            program: StartProgram::Release("index.html".parse().unwrap()),
            args: vec![],
        })
    );
    assert_eq!(
        f.db.site_dir(release.id).await.unwrap(),
        Some(Some("public/dist".parse().unwrap()))
    );
    assert_eq!(f.db.site_dir(plain.id).await.unwrap(), Some(None));
    let program = self::release(&f.db, f.app.id).await;
    assert_eq!(f.db.site_dir(program.id).await.unwrap(), None);
    assert_eq!(f.db.site_dir(ReleaseId::generate()).await.unwrap(), None);
    assert!(actions(&f.db).await.contains(&"release.add".to_owned()));
}

#[tokio::test]
async fn only_a_building_deployment_gets_a_built_site() {
    let f = fixture().await;
    let queued =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();

    let waiting =
        f.db.site_built(&engine(), queued.id, ReleaseId::generate(), None)
            .await;
    assert!(
        matches!(waiting, Err(DbError::Invalid { .. })),
        "{waiting:?}"
    );
    let unknown =
        f.db.site_built(
            &engine(),
            DeploymentId::generate(),
            ReleaseId::generate(),
            None,
        )
        .await;
    assert!(
        matches!(unknown, Err(DbError::NotFound { .. })),
        "{unknown:?}"
    );

    f.db.take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    let id = ReleaseId::generate();
    f.db.site_built(&engine(), queued.id, id, None)
        .await
        .unwrap();
    let again = f.db.site_built(&engine(), queued.id, id, None).await;
    assert!(matches!(again, Err(DbError::Invalid { .. })), "{again:?}");
    assert_eq!(f.db.releases(f.app.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_taken_release_id_refuses_a_built_site_and_leaves_no_row() {
    let f = fixture().await;
    let taken = release(&f.db, f.other.id).await;
    let queued =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    f.db.take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();

    let refused = f.db.site_built(&engine(), queued.id, taken.id, None).await;

    assert!(
        matches!(refused, Err(DbError::Duplicate { what: "release" })),
        "{refused:?}"
    );
    assert_eq!(f.db.site_dir(taken.id).await.unwrap(), None);
    let found = f.db.deployment(queued.id).await.unwrap().unwrap();
    assert_eq!(found.state, DeploymentState::Building);
}

#[tokio::test]
async fn going_live_with_a_site_serves_it_and_drops_the_live_instance() {
    let f = fixture().await;
    let before = live_release(&f.db, f.app.id).await;
    let instance = f.db.instances().await.unwrap().pop().unwrap();
    assert_eq!(instance.release_id, before.id);
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), None);
    let (release, deployment) = site_starting(&f.db, f.app.id, None).await;

    let went = f.db.go_live_site(&engine(), deployment.id).await.unwrap();
    f.db.finish_switch(deployment.id).await.unwrap();

    assert_eq!(went.deployment.state, DeploymentState::Switching);
    assert_eq!(went.deployment.finished_at_unix_ms, None);
    assert_eq!(went.replaced, Some(instance));
    assert_eq!(went.pruned, []);
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), Some(release.id));
    assert_eq!(f.db.app_site(f.other.id).await.unwrap(), None);
    assert_eq!(f.db.instances().await.unwrap().len(), 0);
    let stored = f.db.release(release.id).await.unwrap().unwrap();
    assert!(stored.live_at_unix_ms.is_some());
    assert_eq!(actions(&f.db).await.last().unwrap(), "deployment.live");
}

#[tokio::test]
async fn a_second_site_replaces_the_first_and_a_program_replaces_the_site() {
    let f = fixture().await;
    let first = live_site(&f.db, f.app.id).await;
    let second = live_site(&f.db, f.app.id).await;
    assert_ne!(first.id, second.id);
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), Some(second.id));

    let program = live_release(&f.db, f.app.id).await;

    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), None);
    let instances = f.db.instances().await.unwrap();
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].release_id, program.id);
}

#[tokio::test]
async fn going_live_as_a_site_needs_a_starting_static_release() {
    let f = fixture().await;
    let (_, program, _) = starting(&f.db, f.app.id).await;

    let not_a_site = f.db.go_live_site(&engine(), program.id).await;
    assert!(
        matches!(not_a_site, Err(DbError::Invalid { .. })),
        "{not_a_site:?}"
    );
    let unknown = f.db.go_live_site(&engine(), DeploymentId::generate()).await;
    assert!(
        matches!(unknown, Err(DbError::NotFound { .. })),
        "{unknown:?}"
    );
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), None);

    let queued =
        f.db.queue_deployment(&owner(), f.other.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    let waiting = f.db.go_live_site(&engine(), queued.id).await;
    assert!(
        matches!(waiting, Err(DbError::Invalid { .. })),
        "{waiting:?}"
    );
}

#[tokio::test]
async fn a_site_with_a_next_instance_does_not_go_live() {
    let f = fixture().await;
    let (_, deployment) = site_starting(&f.db, f.app.id, None).await;
    starting(&f.db, f.other.id).await;
    tamper(
        &f.db,
        format!(
            "UPDATE instances SET app_id = '{}' WHERE role = 'next'",
            f.app.id
        ),
    )
    .await;

    let refused = f.db.go_live_site(&engine(), deployment.id).await;

    assert!(
        matches!(refused, Err(DbError::Invalid { .. })),
        "{refused:?}"
    );
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), None);
}

#[tokio::test]
async fn retention_keeps_the_site_that_is_live_and_the_last_few() {
    let f = fixture().await;
    let mut ids = Vec::new();
    for _ in 0..KEPT_RELEASES + 2 {
        ids.push(live_site(&f.db, f.app.id).await.id);
    }

    let kept: Vec<_> =
        f.db.releases(f.app.id)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();

    // The site being served plus KEPT_RELEASES older ones.
    assert_eq!(kept.len(), KEPT_RELEASES + 1);
    assert_eq!(kept[0], *ids.last().unwrap());
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), ids.last().copied());
    assert_eq!(f.db.site_dir(ids[0]).await.unwrap(), None);
}

#[tokio::test]
async fn the_last_deploy_names_the_releases_retention_removed() {
    let f = fixture().await;
    let mut first = None;
    for _ in 0..=KEPT_RELEASES {
        first.get_or_insert(live_site(&f.db, f.app.id).await.id);
    }
    let (_, deployment) = site_starting(&f.db, f.app.id, None).await;

    let went = f.db.go_live_site(&engine(), deployment.id).await.unwrap();
    f.db.finish_switch(deployment.id).await.unwrap();

    assert_eq!(went.pruned, [first.unwrap()]);
}

#[tokio::test]
async fn failing_a_built_site_removes_its_release_and_folder_row() {
    let f = fixture().await;
    let (release, deployment) = site_starting(&f.db, f.app.id, Some("dist")).await;

    f.db.fail_deployment(&engine(), deployment.id, DeploymentFailure::HelperFailed)
        .await
        .unwrap();

    assert_eq!(f.db.release(release.id).await.unwrap(), None);
    assert_eq!(f.db.site_dir(release.id).await.unwrap(), None);
}

#[tokio::test]
async fn served_domains_name_the_site_release_of_their_app() {
    let f = fixture().await;
    let host: rakitra_core::DomainHost = "docs.test".parse().unwrap();
    f.db.add_domain(&owner(), f.app.id, &host).await.unwrap();
    assert_eq!(f.db.served_domains().await.unwrap()[0].site, None);
    let site = live_site(&f.db, f.app.id).await;

    let served = f.db.served_domains().await.unwrap();

    assert_eq!(served.len(), 1);
    assert_eq!(served[0].site, Some(site.id));
    assert_eq!(served[0].live, None);
}

#[tokio::test]
async fn deleting_an_app_takes_its_site_with_it() {
    let f = fixture().await;
    let site = live_site(&f.db, f.app.id).await;

    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    assert_eq!(f.db.release(site.id).await.unwrap(), None);
    assert_eq!(f.db.site_dir(site.id).await.unwrap(), None);
    assert_eq!(f.db.app_site(f.app.id).await.unwrap(), None);
}

#[tokio::test]
async fn the_schema_refuses_a_bad_folder_and_a_site_without_its_release() {
    let f = fixture().await;
    let (release, _) = site_starting(&f.db, f.app.id, None).await;
    for dir in ["/abs", "a/", "..", "a/../b", "./a", "a//b", "a/.", ""] {
        let bad = raw(
            &f.db,
            format!(
                "INSERT INTO site_releases (release_id, dir) VALUES ('{}', '{dir}')",
                ReleaseId::generate()
            ),
        )
        .await;
        assert!(bad.is_err(), "{dir:?} was accepted");
    }
    let program = self::release(&f.db, f.other.id).await;
    let orphan = raw(
        &f.db,
        format!(
            "INSERT INTO sites VALUES ('{}', '{}', 0)",
            f.other.id, program.id
        ),
    )
    .await;
    assert!(orphan.is_err(), "a program release was served as a site");
    let held = raw(
        &f.db,
        format!("DELETE FROM releases WHERE id = '{}'", release.id),
    )
    .await;
    assert!(held.is_ok(), "a release with no site can go");
}

#[tokio::test]
async fn a_release_keeps_the_health_check_path_it_was_built_with() {
    let f = fixture().await;
    let plain = release(&f.db, f.app.id).await;
    f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    let building =
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .unwrap();
    let path: HealthPath = "/health".parse().unwrap();

    let (_, built) =
        f.db.release_built(
            &engine(),
            building.id,
            ReleaseId::generate(),
            &start(&[]),
            Some(&path),
        )
        .await
        .unwrap();

    assert_eq!(f.db.release_health(built.id).await.unwrap(), Some(path));
    assert_eq!(f.db.release_health(plain.id).await.unwrap(), None);
    assert_eq!(
        f.db.release_health(ReleaseId::generate()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_switch_finishes_once_and_only_from_switching() {
    let f = fixture().await;
    let (_, deployment, next) = starting(&f.db, f.app.id).await;
    let early = f.db.finish_switch(deployment.id).await;
    assert!(matches!(early, Err(DbError::Invalid { .. })), "{early:?}");
    f.db.go_live(&engine(), deployment.id).await.unwrap();
    // Switching: the database serves the new instance already, the app's
    // queue still waits, and it cannot fail any more.
    assert_eq!(f.db.instances().await.unwrap()[0].port, next.port);
    let failed =
        f.db.fail_deployment(&engine(), deployment.id, DeploymentFailure::Interrupted)
            .await;
    assert!(matches!(failed, Err(DbError::Invalid { .. })), "{failed:?}");
    f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    assert_eq!(f.db.take_queued_deployment(f.app.id).await.unwrap(), None);
    let audited = actions(&f.db).await.len();

    let finished = f.db.finish_switch(deployment.id).await.unwrap();

    assert_eq!(finished.state, DeploymentState::Live);
    assert!(finished.finished_at_unix_ms.is_some());
    assert_eq!(
        f.db.deployment(deployment.id).await.unwrap(),
        Some(finished)
    );
    assert_eq!(actions(&f.db).await.len(), audited);
    assert!(
        f.db.take_queued_deployment(f.app.id)
            .await
            .unwrap()
            .is_some()
    );
    let again = f.db.finish_switch(deployment.id).await;
    assert!(matches!(again, Err(DbError::Invalid { .. })), "{again:?}");
    let unknown = f.db.finish_switch(DeploymentId::generate()).await;
    assert!(
        matches!(unknown, Err(DbError::NotFound { .. })),
        "{unknown:?}"
    );
}

/// A container app beside the fixture's native ones.
async fn container_app(f: &Fixture) -> App {
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: f.app.server_id,
        name: "boxed".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: AppRuntime::Container(Container {
            engine: ContainerEngine::Podman,
            image: Some(image("docker.io/library/nginx:1.27")),
            compose: false,
            port: 80_u16.try_into().unwrap(),
            options: ContainerOptions::default(),
        }),
    };
    f.db.create_app(&owner(), &new).await.unwrap()
}

fn image(text: &str) -> ImageRef {
    text.parse().unwrap()
}

fn pinned(digit: char) -> PinnedImage {
    let digest = digit.to_string().repeat(64);
    image("docker.io/library/nginx").pinned(&format!("sha256:{digest}").parse().unwrap())
}

/// Deploys the app's image and takes it live as `pinned(digit)`.
async fn live_image(db: &Database, app: AppId, digit: char) -> Release {
    let queued = db
        .queue_image_deployment(&owner(), app, None)
        .await
        .unwrap();
    db.take_queued_deployment(app).await.unwrap().unwrap();
    let (_, release) = db
        .release_image_built(&engine(), queued.id, ReleaseId::generate(), &pinned(digit))
        .await
        .unwrap();
    db.open_next_instance(queued.id).await.unwrap();
    db.go_live(&engine(), queued.id).await.unwrap();
    db.finish_switch(queued.id).await.unwrap();
    release
}

#[tokio::test]
async fn an_image_deployment_asks_for_the_apps_image_or_a_new_one_it_keeps() {
    let f = fixture().await;
    let app = container_app(&f).await;

    let kept =
        f.db.queue_image_deployment(&owner(), app.id, None)
            .await
            .unwrap();
    let new = image("ghcr.io/me/web:2");
    let changed =
        f.db.queue_image_deployment(&owner(), app.id, Some(new.clone()))
            .await
            .unwrap();

    assert_eq!(kept.kind, DeploymentKind::Image);
    assert_eq!(kept.image, Some(image("docker.io/library/nginx:1.27")));
    assert_eq!(changed.image, Some(new.clone()));
    assert_eq!(f.db.deployment(kept.id).await.unwrap(), Some(kept));
    let stored = f.db.app(app.id).await.unwrap().unwrap();
    assert_eq!(stored.runtime.container().unwrap().image, Some(new));
}

#[tokio::test]
async fn a_container_app_without_an_image_is_built_from_its_source() {
    let f = fixture().await;
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: f.app.server_id,
        name: "built".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: AppRuntime::Container(Container {
            engine: ContainerEngine::Podman,
            image: None,
            compose: false,
            port: 80_u16.try_into().unwrap(),
            options: ContainerOptions::default(),
        }),
    };
    let app = f.db.create_app(&owner(), &new).await.unwrap();
    assert_eq!(
        f.db.app(app.id).await.unwrap().unwrap().runtime,
        new.runtime
    );

    for given in [None, Some(image("a.io/app"))] {
        let refused = f.db.queue_image_deployment(&owner(), app.id, given).await;
        assert!(
            matches!(refused, Err(DbError::BuiltFromSource)),
            "{refused:?}"
        );
    }

    let queued =
        f.db.queue_deployment(&owner(), app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    f.db.take_queued_deployment(app.id).await.unwrap().unwrap();
    let (built, release) =
        f.db.release_image_built(&engine(), queued.id, ReleaseId::generate(), &pinned('c'))
            .await
            .unwrap();
    assert_eq!(built.state, DeploymentState::Starting);
    assert_eq!(release.run, ReleaseRun::Image(pinned('c')));
}

#[tokio::test]
async fn a_native_app_is_not_deployed_from_an_image() {
    let f = fixture().await;

    for given in [None, Some(image("a.io/app"))] {
        let refused = f.db.queue_image_deployment(&owner(), f.app.id, given).await;
        assert!(
            matches!(refused, Err(DbError::Invalid { .. })),
            "{refused:?}"
        );
    }
    assert_eq!(f.db.deployments(f.app.id, None, 10).await.unwrap(), []);
}

#[tokio::test]
async fn a_pulled_image_is_the_release_and_a_rollback_runs_it_again() {
    let f = fixture().await;
    let app = container_app(&f).await;

    let first = live_image(&f.db, app.id, 'a').await;
    let second = live_image(&f.db, app.id, 'b').await;

    assert_eq!(first.run, ReleaseRun::Image(pinned('a')));
    let stored = f.db.release(first.id).await.unwrap().unwrap();
    assert_eq!(stored.run, ReleaseRun::Image(pinned('a')));
    let (_, live) = f.db.releases_and_live(app.id).await.unwrap();
    assert_eq!(live, Some(second.id));

    let back =
        f.db.queue_deployment(&owner(), app.id, DeploymentKind::Rollback, Some(first.id))
            .await
            .unwrap();
    let taken = f.db.take_queued_deployment(app.id).await.unwrap().unwrap();
    assert_eq!(taken.id, back.id);
    assert_eq!(taken.state, DeploymentState::Starting);
    assert_eq!(taken.image, None);
}

#[tokio::test]
async fn only_a_building_image_deployment_gets_an_image_and_no_program() {
    let f = fixture().await;
    let app = container_app(&f).await;
    let queued =
        f.db.queue_image_deployment(&owner(), app.id, None)
            .await
            .unwrap();
    let release = ReleaseId::generate();

    let early =
        f.db.release_image_built(&engine(), queued.id, release, &pinned('a'))
            .await;
    assert!(matches!(early, Err(DbError::Invalid { .. })));
    f.db.take_queued_deployment(app.id).await.unwrap().unwrap();
    let program =
        f.db.release_built(&engine(), queued.id, release, &start(&[]), None)
            .await;
    assert!(matches!(program, Err(DbError::Invalid { .. })));
    assert_eq!(f.db.release(release).await.unwrap(), None);

    let upload =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
    f.db.take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    let native =
        f.db.release_image_built(&engine(), upload.id, release, &pinned('a'))
            .await;
    assert!(matches!(native, Err(DbError::Invalid { .. })));
}
