//! Releases, deployments and instances: the queue, the switch to live in
//! one transaction, failing, retention, and rows changed outside Rakitra.

use std::path::PathBuf;

use rakitra_core::{AppId, DeploymentId, ReleaseId};

use crate::{
    Actor, App, Database, DbError, DeploymentFailure, DeploymentKind, DeploymentState,
    InstanceRole, KEPT_RELEASES, NewApp, Release, ServerRole, StartCommand, StartProgram,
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

/// Queues a rollback to a new release, takes it and opens its instance.
async fn starting(db: &Database, app: AppId) -> (Release, crate::Deployment, crate::Instance) {
    let release = release(db, app).await;
    let queued = db
        .queue_deployment(&owner(), app, DeploymentKind::Rollback, Some(release.id))
        .await
        .unwrap();
    let taken = db.take_queued_deployment(app).await.unwrap().unwrap();
    assert_eq!(taken.id, queued.id);
    let next = db.open_next_instance(queued.id).await.unwrap();
    (release, taken, next)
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

    assert_eq!(added.start, command);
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
    let release = release(&f.db, f.app.id).await;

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
    let theirs = release(&f.db, f.other.id).await;
    let cases = [
        (DeploymentKind::Rollback, None),
        (DeploymentKind::Rollback, Some(ReleaseId::generate())),
        (DeploymentKind::Rollback, Some(theirs.id)),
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
    let release = release(&f.db, f.app.id).await;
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
    let filler = release(&f.db, f.other.id).await;
    tamper(
        &f.db,
        format!(
            "WITH RECURSIVE p(port) AS (SELECT 20000 UNION ALL SELECT port + 1 FROM p \
             WHERE port < 29999) INSERT INTO instances SELECT port, 'app-' || port, \
             '{}', 'live', 0 FROM p",
            filler.id
        ),
    )
    .await;
    let release = release(&f.db, f.app.id).await;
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
    assert_eq!(went.replaced, None);
    assert_eq!(went.live.port, first_next.port);
    assert_eq!(went.live.role, InstanceRole::Live);
    assert_eq!(went.deployment.state, DeploymentState::Live);
    assert!(went.deployment.finished_at_unix_ms.is_some());
    let stored = f.db.release(first_release.id).await.unwrap().unwrap();
    assert!(stored.live_at_unix_ms.is_some());

    let (_, second, second_next) = starting(&f.db, f.app.id).await;
    let went = f.db.go_live(&engine(), second.id).await.unwrap();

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
    let release = release(&f.db, f.app.id).await;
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
async fn going_live_keeps_the_last_5_live_releases() {
    let f = fixture().await;
    let never_live = release(&f.db, f.app.id).await;
    let mut live = Vec::new();
    for _ in 0..=KEPT_RELEASES {
        let (release, deployment, _) = starting(&f.db, f.app.id).await;
        let went = f.db.go_live(&engine(), deployment.id).await.unwrap();
        live.push((release.id, went.pruned));
    }

    // The sixth to go live is the live one; 5 are kept besides it... the
    // first went live longest ago and is the one pruned.
    let (_, pruned_last) = live.last().unwrap();
    assert_eq!(pruned_last, &[live[0].0]);
    let kept: Vec<_> =
        f.db.releases(f.app.id)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
    assert_eq!(kept.len(), KEPT_RELEASES + 1);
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
async fn failing_removes_the_next_instance_and_a_release_built_for_it() {
    let f = fixture().await;
    let built = release(&f.db, f.app.id).await;
    let upload =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, Some(built.id))
            .await
            .unwrap();
    f.db.take_queued_deployment(f.app.id).await.unwrap();

    let failed =
        f.db.fail_deployment(&engine(), upload.id, DeploymentFailure::BuildFailed)
            .await
            .unwrap();

    assert_eq!(failed.next, None);
    assert_eq!(failed.pruned, Some(built.id));
    assert_eq!(failed.deployment.state, DeploymentState::Failed);
    assert_eq!(
        failed.deployment.failure,
        Some(DeploymentFailure::BuildFailed)
    );
    assert_eq!(failed.deployment.release_id, None);
    assert_eq!(f.db.release(built.id).await.unwrap(), None);
    assert_eq!(actions(&f.db).await.last().unwrap(), "deployment.fail");

    // A rollback keeps its release, which went live before.
    let (release, rollback, next) = starting(&f.db, f.app.id).await;
    let failed =
        f.db.fail_deployment(&engine(), rollback.id, DeploymentFailure::Interrupted)
            .await
            .unwrap();
    assert_eq!(failed.next.map(|n| n.port), Some(next.port));
    assert_eq!(failed.pruned, None);
    assert!(f.db.release(release.id).await.unwrap().is_some());
    assert_eq!(f.db.instances().await.unwrap(), []);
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
async fn an_app_with_instances_stays_and_one_without_takes_its_history() {
    let f = fixture().await;
    let (_, deployment, _) = starting(&f.db, f.app.id).await;
    let result = f.db.delete_app(&owner(), f.app.id).await;
    assert!(
        matches!(
            result,
            Err(DbError::InUse {
                by: "instances",
                ..
            })
        ),
        "{result:?}"
    );

    f.db.fail_deployment(&engine(), deployment.id, DeploymentFailure::StartFailed)
        .await
        .unwrap();
    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    assert_eq!(f.db.deployment(deployment.id).await.unwrap(), None);
    assert_eq!(f.db.app(f.app.id).await.unwrap(), None);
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
