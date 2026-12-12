//! The deploy engine with a fake runtime: each deployment ends live or
//! failed with what it left removed, and recovery makes disk and systemd
//! match the database.

use std::collections::VecDeque;
use std::fs;
use std::future::{Future, Ready, ready};
use std::path::Path;
use std::sync::Mutex;

use rakitra_core::{AppId, ReleaseId};
use rakitra_db::{Actor, App, Database, DeploymentKind, NewApp, Release, ServerRole, StartCommand};
use rakitra_ipc::helper::{BuildSpec, HelperFailure};
use rakitra_runtime::{InstanceStatus, RuntimeError, StatusError};

use super::*;

/// A runtime that records what it is asked and fails as scripted.
#[derive(Debug, Default)]
pub(crate) struct FakeDriver {
    calls: Mutex<Vec<String>>,
    /// Calls (by name) that fail the next time they are made.
    failing: Mutex<Vec<&'static str>>,
    /// What status says, in turn, with the restart count; `None` is an
    /// error. Active without restarts once empty.
    statuses: Mutex<VecDeque<Option<(InstanceState, u32)>>>,
}

impl FakeDriver {
    fn record(&self, call: &'static str, detail: &str) -> Ready<Result<(), RuntimeError>> {
        self.calls.lock().unwrap().push(format!("{call} {detail}"));
        let mut failing = self.failing.lock().unwrap();
        if let Some(index) = failing.iter().position(|name| *name == call) {
            failing.remove(index);
            return ready(Err(RuntimeError::Refused(HelperFailure::CommandFailed)));
        }
        ready(Ok(()))
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl RuntimeDriver for FakeDriver {
    fn prepare_app(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("prepare", app.as_str())
    }

    fn install_env(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("env", app.as_str())
    }

    fn write_instance(
        &self,
        spec: &UnitSpec,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let args: Vec<_> = spec
            .args
            .as_slice()
            .iter()
            .map(ToString::to_string)
            .collect();
        let detail = format!(
            "{} {} {} {:?} {}",
            spec.app,
            spec.port.get(),
            spec.release,
            spec.program,
            args.join(",")
        );
        self.record("write", &detail)
    }

    fn start(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("start", &format!("{app} {}", port.get()))
    }

    fn stop(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("stop", &format!("{app} {}", port.get()))
    }

    fn restart(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("restart", &format!("{app} {}", port.get()))
    }

    fn remove_instance(
        &self,
        app: &AppName,
        port: AppPort,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("remove", &format!("{app} {}", port.get()))
    }

    fn remove_app(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("remove-app", app.as_str())
    }

    fn build(&self, spec: &BuildSpec) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("build", &format!("{} {}", spec.app, spec.release))
    }

    fn status(
        &self,
        _app: &AppName,
        _port: AppPort,
    ) -> impl Future<Output = Result<InstanceStatus, RuntimeError>> + Send {
        ready(match self.statuses.lock().unwrap().pop_front() {
            Some(None) => Err(RuntimeError::Status(StatusError::TimedOut)),
            Some(Some((state, restarts))) => Ok(status(state, restarts)),
            None => Ok(status(InstanceState::Active, 0)),
        })
    }
}

fn status(state: InstanceState, restarts: u32) -> InstanceStatus {
    InstanceStatus {
        state,
        sub_state: "running".to_owned(),
        main_pid: None,
        restarts,
    }
}

fn script(states: &[InstanceState]) -> VecDeque<Option<(InstanceState, u32)>> {
    states.iter().map(|state| Some((*state, 0))).collect()
}

struct Fixture {
    dir: tempfile::TempDir,
    deployer: Deployer,
    app: App,
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let database = Database::open(&dir.path().join("data")).unwrap();
    let actor = owner();
    let server = database
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = database
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = database
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let new = NewApp {
        environment_id: environment.id,
        server_id: server.id,
        name: "web".parse().unwrap(),
        memory: Some("256M".parse().unwrap()),
        cpu: None,
    };
    let app = database.create_app(&actor, &new).await.unwrap();
    let layout = Layout {
        apps: dir.path().join("apps"),
        units: dir.path().join("units"),
        env_staging: dir.path().join("staging"),
    };
    fs::create_dir_all(layout.apps.join("web").join("releases")).unwrap();
    fs::create_dir_all(&layout.units).unwrap();
    let fake = Driver::Fake(FakeDriver::default());
    let mut deployer = Deployer::new(database, fake, layout).unwrap();
    deployer.patience = Duration::from_millis(500);
    deployer.settle = Duration::from_millis(5);
    deployer.poll = Duration::from_millis(1);
    // Only a wake retries a cleanup within a test, unless it says so.
    deployer.retry = Duration::from_secs(3600);
    Fixture { dir, deployer, app }
}

impl Fixture {
    fn db(&self) -> &Database {
        &self.deployer.database
    }

    fn driver(&self) -> &FakeDriver {
        match &self.deployer.driver {
            Driver::Fake(fake) => fake,
            Driver::Native(_) => unreachable!("the fixture runs the fake"),
        }
    }

    /// A release built and gone live through the database alone, with its
    /// directory, as an earlier deployment would have left it.
    async fn live_release(&self, app: AppId) -> Release {
        let db = self.db();
        let queued = db
            .queue_deployment(&owner(), app, DeploymentKind::Upload, None)
            .await
            .unwrap();
        db.take_queued_deployment(app).await.unwrap();
        let start = StartCommand {
            program: StartProgram::Toolchain("node@22/bin/node".parse().unwrap()),
            args: vec!["server.js".parse().unwrap()],
        };
        let (_, release) = db
            .release_built(&owner(), queued.id, ReleaseId::generate(), &start)
            .await
            .unwrap();
        db.open_next_instance(queued.id).await.unwrap();
        db.go_live(&owner(), queued.id).await.unwrap();
        fs::create_dir_all(self.release_dir(release.id)).unwrap();
        release
    }

    fn release_dir(&self, release: ReleaseId) -> std::path::PathBuf {
        self.dir
            .path()
            .join("apps/web/releases")
            .join(release.to_string())
    }

    async fn rollback(&self, release: ReleaseId) -> Deployment {
        self.db()
            .queue_deployment(
                &owner(),
                self.app.id,
                DeploymentKind::Rollback,
                Some(release),
            )
            .await
            .unwrap()
    }

    async fn stored(&self, deployment: &Deployment) -> Deployment {
        self.db().deployment(deployment.id).await.unwrap().unwrap()
    }

    fn current(&self) -> Option<std::path::PathBuf> {
        fs::read_link(self.dir.path().join("apps/web/current")).ok()
    }
}

#[tokio::test]
async fn a_rollback_goes_live_and_replaces_the_old_instance() {
    let f = fixture().await;
    let old = f.live_release(f.app.id).await;
    let newer = f.live_release(f.app.id).await;
    let deployment = f.rollback(old.id).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live);
    let calls = f.driver().calls();
    assert_eq!(
        calls,
        [
            "prepare web".to_owned(),
            "env web".to_owned(),
            format!(
                "write web 20000 {} Toolchain(ReleasePath(\"node@22/bin/node\")) server.js",
                old.id
            ),
            "start web 20000".to_owned(),
            // The instance the database had live (newer's, on 20001).
            "remove web 20001".to_owned(),
        ]
    );
    assert_eq!(
        f.current(),
        Some(Path::new(&format!("releases/{}", old.id)).to_path_buf())
    );
    assert!(f.dir.path().join("staging/web.env").exists());
    let _ = newer;
}

#[tokio::test]
async fn the_unit_carries_the_apps_limits() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let start = StartCommand {
        program: StartProgram::Release("bin/server".parse().unwrap()),
        args: Vec::new(),
    };

    let spec = unit_spec(&f.app, "20005".parse().unwrap(), release.id, &start);

    assert_eq!(spec.memory, Some("256M".parse().unwrap()));
    assert_eq!(spec.cpu, None);
    assert_eq!(
        spec.program,
        Program::Release("bin/server".parse().unwrap())
    );
    assert_eq!(spec.port.get(), 20005);
}

#[tokio::test]
async fn a_helper_failure_fails_the_deployment_and_removes_its_instance() {
    for (call, removes) in [
        ("prepare", false),
        ("env", false),
        ("write", true),
        ("start", true),
    ] {
        let f = fixture().await;
        let release = f.live_release(f.app.id).await;
        let deployment = f.rollback(release.id).await;
        f.driver().failing.lock().unwrap().push(call);

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Failed, "{call}");
        assert_eq!(
            stored.failure,
            Some(DeploymentFailure::HelperFailed),
            "{call}"
        );
        let removed = f
            .driver()
            .calls()
            .iter()
            .any(|c| c.starts_with("remove web 20001"));
        assert_eq!(removed, removes, "{call}");
        // The release went live before, so it stays.
        assert!(f.db().release(release.id).await.unwrap().is_some());
    }
}

#[tokio::test]
async fn an_instance_that_does_not_come_up_fails_the_start() {
    use InstanceState::{Activating, Active, Broken, Deactivating, Failed, Inactive, NotFound};
    let crash_loop = vec![
        Some((Active, 0)),
        Some((Activating, 1)),
        Some((Active, 1)),
        Some((Active, 2)),
    ];
    let cases = [
        script(&[Failed]),
        script(&[Broken]),
        script(&[NotFound]),
        script(&[Inactive]),
        script(&[Deactivating]),
        // Active at first, then gone.
        script(&[Active, Inactive]),
        // Never active within the patience.
        script(&[Activating; 10_000]),
        // Active, but restarted again and again.
        crash_loop.into_iter().cycle().take(10_000).collect(),
    ];
    for statuses in cases {
        let f = fixture().await;
        let release = f.live_release(f.app.id).await;
        let deployment = f.rollback(release.id).await;
        *f.driver().statuses.lock().unwrap() = statuses;

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.failure, Some(DeploymentFailure::StartFailed));
        assert!(f.driver().calls().contains(&"remove web 20001".to_owned()));
    }
}

#[tokio::test]
async fn a_unit_left_on_the_port_is_removed_first() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    // The database gives 20001 (20000 is live), where an earlier instance's unit stayed.
    fs::write(f.dir.path().join("units/rakitra-web--20001.service"), "").unwrap();
    let deployment = f.rollback(release.id).await;

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    let calls = f.driver().calls();
    let removed = calls.iter().position(|c| c == "remove web 20001").unwrap();
    let written = calls
        .iter()
        .position(|c| c.starts_with("write web 20001"))
        .unwrap();
    assert!(removed < written, "{calls:?}");
}

#[tokio::test]
async fn a_leftover_that_cannot_be_removed_fails_the_deployment() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    fs::write(f.dir.path().join("units/rakitra-web--20001.service"), "").unwrap();
    f.driver().failing.lock().unwrap().push("remove");
    let deployment = f.rollback(release.id).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::HelperFailed));
}

#[tokio::test]
async fn a_status_that_cannot_be_read_is_asked_again() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    *f.driver().statuses.lock().unwrap() = vec![
        None,
        Some((InstanceState::Activating, 0)),
        Some((InstanceState::Reloading, 0)),
        Some((InstanceState::Other, 0)),
    ]
    .into();

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
}

#[tokio::test]
async fn a_build_has_nothing_to_build_with_yet() {
    let f = fixture().await;
    let deployment = f
        .db()
        .queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.driver().calls(), Vec::<String>::new());
}

#[tokio::test]
async fn queued_deployments_run_in_order() {
    let f = fixture().await;
    let first = f.live_release(f.app.id).await;
    let second = f.live_release(f.app.id).await;
    let a = f.rollback(first.id).await;
    let b = f.rollback(second.id).await;

    f.deployer.drain().await;

    let (a, b) = (f.stored(&a).await, f.stored(&b).await);
    assert_eq!(
        (a.state, b.state),
        (DeploymentState::Live, DeploymentState::Live)
    );
    assert!(a.finished_at_unix_ms <= b.finished_at_unix_ms);
    assert_eq!(
        f.current(),
        Some(Path::new(&format!("releases/{}", second.id)).to_path_buf())
    );
}

#[tokio::test]
async fn the_worker_runs_what_it_is_woken_for() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let db = f.db().clone();
    let deployer = Arc::new(f.deployer);
    let deploys = deployer.handle();
    let worker = tokio::spawn(Arc::clone(&deployer).work());
    let deployment = db
        .queue_deployment(
            &owner(),
            f.app.id,
            DeploymentKind::Rollback,
            Some(release.id),
        )
        .await
        .unwrap();

    deploys.wake();
    let live = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let stored = db.deployment(deployment.id).await.unwrap().unwrap();
            if stored.state == DeploymentState::Live {
                return stored;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    assert_eq!(live.state, DeploymentState::Live);
    worker.abort();
}

#[tokio::test]
async fn pruned_releases_leave_the_disk() {
    let f = fixture().await;
    let mut releases = Vec::new();
    for _ in 0..7 {
        releases.push(f.live_release(f.app.id).await);
    }
    // Retention removed the first from the database when the seventh went
    // live; its directory waits for the next deployment or a start.
    let deployment = f.rollback(releases[1].id).await;

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    f.deployer.recover().await;
    assert!(!f.release_dir(releases[0].id).exists());
    assert!(f.release_dir(releases[6].id).exists());
}

#[tokio::test]
async fn recovery_fails_what_was_cut_short_and_matches_the_disk() {
    let f = fixture().await;
    let live = f.live_release(f.app.id).await;
    let other = f.live_release(f.app.id).await;
    // A rollback cut short with its next instance open.
    let cut = f.rollback(live.id).await;
    f.db().take_queued_deployment(f.app.id).await.unwrap();
    let next = f.db().open_next_instance(cut.id).await.unwrap();
    // A unit no instance names, and a release directory nothing names.
    let units = f.dir.path().join("units");
    fs::write(units.join("rakitra-web--29999.service"), "").unwrap();
    fs::write(
        units.join(format!("rakitra-web--{}.service", next.port.get())),
        "",
    )
    .unwrap();
    let stray = ReleaseId::generate();
    fs::create_dir_all(f.release_dir(stray)).unwrap();

    f.deployer.recover().await;

    let stored = f.stored(&cut).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::Interrupted));
    let calls = f.driver().calls();
    assert!(
        calls.contains(&format!("remove web {}", next.port.get())),
        "{calls:?}"
    );
    assert!(calls.contains(&"remove web 29999".to_owned()), "{calls:?}");
    assert_eq!(
        f.current(),
        Some(Path::new(&format!("releases/{}", other.id)).to_path_buf())
    );
    assert!(!f.release_dir(stray).exists());
    assert!(f.release_dir(live.id).exists());
}

#[tokio::test]
async fn recovery_leaves_apps_the_database_does_not_know() {
    let f = fixture().await;
    let units = f.dir.path().join("units");
    fs::write(units.join("rakitra-shop--20000.service"), "").unwrap();
    let theirs = f
        .dir
        .path()
        .join("apps/shop/releases")
        .join(ReleaseId::generate().to_string());
    fs::create_dir_all(&theirs).unwrap();

    f.deployer.recover().await;

    assert_eq!(f.driver().calls(), Vec::<String>::new());
    assert!(theirs.exists());
}

#[tokio::test]
async fn recovery_goes_on_past_a_step_that_fails() {
    let f = fixture().await;
    f.live_release(f.app.id).await;
    let units = f.dir.path().join("units");
    fs::write(units.join("rakitra-web--29998.service"), "").unwrap();
    fs::write(units.join("rakitra-web--29999.service"), "").unwrap();
    f.driver().failing.lock().unwrap().push("remove");
    let stray = ReleaseId::generate();
    fs::create_dir_all(f.release_dir(stray)).unwrap();

    f.deployer.recover().await;

    let calls = f.driver().calls();
    assert!(calls.contains(&"remove web 29999".to_owned()), "{calls:?}");
    assert!(!f.release_dir(stray).exists());
}

#[tokio::test]
async fn recovery_goes_on_when_it_cannot_read_the_disk() {
    let f = fixture().await;
    f.live_release(f.app.id).await;
    let units = f.dir.path().join("units");
    fs::remove_dir(&units).unwrap();
    fs::write(&units, "").unwrap();
    let stray = ReleaseId::generate();
    fs::create_dir_all(f.release_dir(stray)).unwrap();

    f.deployer.recover().await;

    // Units could not be listed; release directories were still put right.
    assert!(!f.release_dir(stray).exists());
    let apps = f.dir.path().join("apps");
    fs::remove_dir_all(&apps).unwrap();
    fs::write(&apps, "").unwrap();
    f.deployer.recover().await;
}

#[tokio::test]
async fn a_failure_that_cannot_be_recorded_is_left_for_recovery() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    let taken = f
        .db()
        .take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    f.db().clone().close().await.unwrap();

    f.deployer
        .fail(&taken, (DeploymentFailure::StartFailed, "test".to_owned()))
        .await;
    f.deployer.recover().await;
    f.deployer.drain().await;

    assert_eq!(taken.id, deployment.id);
}

#[tokio::test]
async fn a_unit_another_app_left_on_the_port_is_removed_too() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    // An app since deleted left its unit on the port the database gives.
    fs::write(f.dir.path().join("units/rakitra-gone--20001.service"), "").unwrap();
    let deployment = f.rollback(release.id).await;

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    assert!(f.driver().calls().contains(&"remove gone 20001".to_owned()));
}

#[tokio::test]
async fn units_that_cannot_be_listed_fail_the_start() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let units = f.dir.path().join("units");
    fs::remove_dir(&units).unwrap();
    fs::write(&units, "").unwrap();
    let deployment = f.rollback(release.id).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::StartFailed));
}

#[tokio::test]
async fn a_deployment_that_cannot_fail_any_more_still_loses_its_instance() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.rollback(release.id).await;
    let taken = f
        .db()
        .take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    let next = f.db().open_next_instance(taken.id).await.unwrap();
    // Something else ended it meanwhile.
    f.db()
        .fail_deployment(&owner(), taken.id, DeploymentFailure::StartFailed)
        .await
        .unwrap();
    let ended = f.stored(&taken).await;

    let started = std::time::Instant::now();
    f.deployer
        .fail(&taken, (DeploymentFailure::StartFailed, "again".to_owned()))
        .await;

    // Not retried: an ended deployment does not fail again.
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(f.stored(&taken).await, ended);
    let _ = next;
}

#[tokio::test]
async fn an_unrecorded_failure_still_removes_the_next_instance() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.rollback(release.id).await;
    let taken = f
        .db()
        .take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    let next = f.db().open_next_instance(taken.id).await.unwrap();
    // The row says live, so failing it is refused, yet its next instance
    // is there.
    f.db()
        .force_deployment_state(taken.id, DeploymentState::Live)
        .await
        .unwrap();

    f.deployer
        .fail(&taken, (DeploymentFailure::StartFailed, "test".to_owned()))
        .await;

    let removed = format!("remove web {}", next.port.get());
    assert!(f.driver().calls().contains(&removed));
    // The deployment stays as it was: failing it was refused.
    assert_eq!(f.stored(&taken).await.state, DeploymentState::Live);
}

#[tokio::test]
async fn cleanup_that_fails_after_going_live_is_only_logged() {
    let f = fixture().await;
    let old = f.live_release(f.app.id).await;
    f.live_release(f.app.id).await;
    let deployment = f.rollback(old.id).await;
    // The replaced instance cannot be removed, nor current be pointed.
    f.driver().failing.lock().unwrap().push("remove");
    fs::remove_dir_all(f.dir.path().join("apps/web")).unwrap();

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    assert!(f.driver().calls().contains(&"remove web 20001".to_owned()));
}

#[tokio::test]
async fn a_failed_instance_that_cannot_be_removed_is_left_for_recovery() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    *f.driver().statuses.lock().unwrap() = script(&[InstanceState::Failed]);
    f.driver().failing.lock().unwrap().push("remove");

    f.deployer.drain().await;

    assert_eq!(
        f.stored(&deployment).await.failure,
        Some(DeploymentFailure::StartFailed)
    );
    // Its unit stays until recovery removes the unit nothing names.
    fs::write(f.dir.path().join("units/rakitra-web--20001.service"), "").unwrap();
    f.deployer.recover().await;
    let removals = f
        .driver()
        .calls()
        .iter()
        .filter(|c| *c == "remove web 20001")
        .count();
    assert_eq!(removals, 2);
}

#[tokio::test]
async fn a_unit_of_a_known_app_without_a_directory_is_removed() {
    let f = fixture().await;
    fs::remove_dir_all(f.dir.path().join("apps/web")).unwrap();
    fs::write(f.dir.path().join("units/rakitra-web--29999.service"), "").unwrap();

    f.deployer.recover().await;

    assert_eq!(f.driver().calls(), ["remove web 29999"]);
}

#[tokio::test]
async fn an_instance_must_stay_active_for_the_settle_time() {
    let mut f = fixture().await;
    // Settling never ends within the patience, so a failure read after two
    // active reads still counts.
    f.deployer.settle = Duration::from_secs(3600);
    f.deployer.patience = Duration::from_secs(5);
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    *f.driver().statuses.lock().unwrap() = script(&[
        InstanceState::Active,
        InstanceState::Active,
        InstanceState::Failed,
    ]);

    f.deployer.drain().await;

    assert_eq!(
        f.stored(&deployment).await.failure,
        Some(DeploymentFailure::StartFailed)
    );
}

#[tokio::test]
async fn a_step_that_fails_after_going_live_is_logged() {
    let log = rakitra_testkit::log::capture();
    let f = fixture().await;
    let old = f.live_release(f.app.id).await;
    f.live_release(f.app.id).await;
    f.rollback(old.id).await;
    f.driver().failing.lock().unwrap().push("remove");

    f.deployer.drain().await;

    let text = log.text();
    assert!(
        text.contains("removing instance web on port 20001 failed"),
        "{text}"
    );
}

#[tokio::test(start_paused = true)]
async fn recording_a_failure_waits_between_tries_but_not_after_the_last() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.rollback(release.id).await;
    let taken = f
        .db()
        .take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    f.db().clone().close().await.unwrap();

    let started = tokio::time::Instant::now();
    let recorded = f
        .deployer
        .record_failure(&taken, DeploymentFailure::StartFailed)
        .await;

    assert_eq!(recorded, None);
    // Pauses of 1, 2, 4 and 8 polls between five tries.
    assert_eq!(started.elapsed(), f.deployer.poll.saturating_mul(15));
}

/// Waits until `done` holds, for at most 10 seconds.
async fn until(mut done: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !done().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn waking_the_worker_cleans_up_after_a_deleted_app() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    fs::create_dir_all(f.dir.path().join("staging")).unwrap();
    fs::write(f.dir.path().join("staging/web.env"), "A=1\n").unwrap();
    let db = f.db().clone();
    let deployment = f.rollback(release.id).await;
    let deployer = Arc::new(f.deployer);
    let deploys = deployer.handle();
    let worker = tokio::spawn(Arc::clone(&deployer).work());
    // The worker deploys what was queued, then waits.
    until(async || {
        db.deployment(deployment.id).await.unwrap().unwrap().state == DeploymentState::Live
    })
    .await;
    fs::write(f.dir.path().join("units/rakitra-web--20000.service"), "").unwrap();

    db.delete_app(&owner(), f.app.id).await.unwrap();
    deploys.wake();
    until(async || db.app_cleanups().await.unwrap().is_empty()).await;

    let calls = match &deployer.driver {
        Driver::Fake(fake) => fake.calls(),
        Driver::Native(_) => unreachable!(),
    };
    assert!(calls.contains(&"remove web 20000".to_owned()), "{calls:?}");
    assert!(calls.contains(&"remove-app web".to_owned()), "{calls:?}");
    assert!(!f.dir.path().join("apps/web").exists());
    assert!(!f.dir.path().join("staging/web.env").exists());
    worker.abort();
}

#[tokio::test]
async fn a_cleanup_that_failed_is_tried_again_on_its_own() {
    let mut f = fixture().await;
    f.deployer.retry = Duration::from_millis(5);
    f.db().delete_app(&owner(), f.app.id).await.unwrap();
    f.driver().failing.lock().unwrap().push("remove-app");
    let db = f.db().clone();
    let deployer = Arc::new(f.deployer);
    let worker = tokio::spawn(Arc::clone(&deployer).work());

    // Nobody wakes it: the retry does.
    until(async || db.app_cleanups().await.unwrap().is_empty()).await;

    let calls = match &deployer.driver {
        Driver::Fake(fake) => fake.calls(),
        Driver::Native(_) => unreachable!(),
    };
    let tries = calls.iter().filter(|c| *c == "remove-app web").count();
    assert_eq!(tries, 2, "{calls:?}");
    worker.abort();
}

#[tokio::test]
async fn a_cleanup_that_fails_keeps_the_name_for_the_next_try() {
    let log = rakitra_testkit::log::capture();
    let f = fixture().await;
    f.db().delete_app(&owner(), f.app.id).await.unwrap();
    f.driver().failing.lock().unwrap().push("remove-app");

    assert!(!f.deployer.clean_up().await);

    assert_eq!(
        f.db().app_cleanups().await.unwrap(),
        std::slice::from_ref(&f.app.name)
    );
    assert!(log.text().contains("removing web's data and user failed"));
    // Units that cannot be listed fail it too.
    let units = f.dir.path().join("units");
    fs::remove_dir(&units).unwrap();
    fs::write(&units, "").unwrap();
    f.deployer.clean_up().await;
    assert_eq!(
        f.db().app_cleanups().await.unwrap(),
        std::slice::from_ref(&f.app.name)
    );
    fs::remove_file(&units).unwrap();
    fs::create_dir(&units).unwrap();

    assert!(f.deployer.clean_up().await);

    assert_eq!(f.db().app_cleanups().await.unwrap(), []);
}

#[test]
fn a_detached_handle_wakes_nobody() {
    Deploys::detached().wake();
}

#[tokio::test]
async fn a_cleanup_removes_only_its_apps_units_and_needs_all_of_them_gone() {
    let f = fixture().await;
    let units = f.dir.path().join("units");
    for name in [
        "rakitra-web--20001.service",
        "rakitra-web--20002.service",
        "rakitra-shop--20003.service",
    ] {
        fs::write(units.join(name), "").unwrap();
    }
    f.db().delete_app(&owner(), f.app.id).await.unwrap();
    // The first of web's two units cannot be removed; the second can.
    f.driver().failing.lock().unwrap().push("remove");

    assert!(!f.deployer.clean_up().await);

    let calls = f.driver().calls();
    assert!(calls.contains(&"remove web 20001".to_owned()), "{calls:?}");
    assert!(calls.contains(&"remove web 20002".to_owned()), "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains("shop")), "{calls:?}");
    assert_eq!(
        f.db().app_cleanups().await.unwrap(),
        std::slice::from_ref(&f.app.name)
    );
}

#[tokio::test]
async fn a_staged_env_file_that_cannot_go_keeps_the_cleanup() {
    let f = fixture().await;
    f.db().delete_app(&owner(), f.app.id).await.unwrap();
    // A directory where the env file would be cannot be removed as a file.
    fs::create_dir_all(f.dir.path().join("staging/web.env")).unwrap();

    assert!(!f.deployer.clean_up().await);

    assert_eq!(
        f.db().app_cleanups().await.unwrap(),
        std::slice::from_ref(&f.app.name)
    );
}
