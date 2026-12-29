//! The deploy engine with a fake runtime: each deployment ends live or
//! failed with what it left removed, and recovery makes disk and systemd
//! match the database.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs;
use std::future::{Future, Ready, ready};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Mutex;

use rakitra_core::{AppId, ContainerEngine, LogCursor, LogLines, ReleaseId};
use rakitra_db::{Actor, App, Database, DeploymentKind, NewApp, Release, ServerRole, StartCommand};
use rakitra_ipc::helper::{BuildSpec, ContainerRun, FetchSpec, HelperFailure, SiteKeep};
use rakitra_runtime::{AppLog, InstanceStatus, RuntimeError, StatusError};

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::watch;

use super::*;
use crate::proxy_routes::RoutesChanged;
use rakitra_build::Curl;
use rakitra_ipc::network::Network;

/// What health checks find and what they were asked.
#[derive(Debug, Default)]
struct Health {
    /// How many of the next checks fail.
    unhealthy: AtomicUsize,
    /// The checks made: port and path, `-` for TCP alone.
    checked: Mutex<Vec<String>>,
}

/// A runtime that records what it is asked and fails as scripted.
#[derive(Debug, Default)]
pub(crate) struct FakeDriver {
    calls: Mutex<Vec<String>>,
    /// Calls (by name) that fail the next time they are made.
    failing: Mutex<Vec<&'static str>>,
    /// Why a failing call is refused; a failed command while `None`.
    refusal: Mutex<Option<HelperFailure>>,
    /// What status says, in turn, with the restart count; `None` is an
    /// error. Active without restarts once empty.
    statuses: Mutex<VecDeque<Option<(InstanceState, u32)>>>,
    /// A deployment the next build puts back in the queue behind the
    /// deployer's back, as another process could.
    requeue_during_build: Mutex<Option<(Database, DeploymentId)>>,
    /// Where env files are staged, to read as the helper would.
    env_staging: std::path::PathBuf,
    /// The env files installed, in turn.
    installed_env: Mutex<Vec<String>>,
    /// The connection rules applied, in turn: apart from `calls`, which
    /// they would otherwise run through.
    networks: Mutex<Vec<Network>>,
    /// What reads of the log find, in turn: a failure is the helper's.
    /// Nothing new after the read's cursor once empty.
    logs: Mutex<VecDeque<Result<AppLog, HelperFailure>>>,
    health: Health,
    /// The digit the digests of the next pulls repeat; `a` while `None`.
    pulled: Mutex<Option<char>>,
}

impl FakeDriver {
    fn record(&self, call: &'static str, detail: &str) -> Ready<Result<(), RuntimeError>> {
        self.calls.lock().unwrap().push(format!("{call} {detail}"));
        let mut failing = self.failing.lock().unwrap();
        if let Some(index) = failing.iter().position(|name| *name == call) {
            failing.remove(index);
            let reason = self
                .refusal
                .lock()
                .unwrap()
                .unwrap_or(HelperFailure::CommandFailed);
            return ready(Err(RuntimeError::Refused(reason)));
        }
        ready(Ok(()))
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    pub(super) fn check(
        &self,
        port: AppPort,
        path: Option<&HealthPath>,
        published: bool,
    ) -> Result<(), String> {
        let path = match path {
            Some(path) => path.as_str(),
            None if published => "published",
            None => "-",
        };
        self.health
            .checked
            .lock()
            .unwrap()
            .push(format!("{} {path}", port.get()));
        let left = self.health.unhealthy.load(Ordering::SeqCst);
        if left > 0 {
            self.health
                .unhealthy
                .store(left.saturating_sub(1), Ordering::SeqCst);
            return Err("scripted".to_owned());
        }
        Ok(())
    }

    fn checked(&self) -> Vec<String> {
        self.health.checked.lock().unwrap().clone()
    }

    fn installed_env(&self) -> Vec<String> {
        self.installed_env.lock().unwrap().clone()
    }

    /// Makes the next reads of the log find `reads`, in turn.
    pub(crate) fn script_logs(
        &self,
        reads: impl IntoIterator<Item = Result<AppLog, HelperFailure>>,
    ) {
        self.logs.lock().unwrap().extend(reads);
    }
}

/// The digest whose hex digits are all `digit`.
fn digest_of(digit: char) -> ImageDigest {
    format!("sha256:{}", digit.to_string().repeat(64))
        .parse()
        .unwrap()
}

/// How the fake's record names an engine other than the usual one.
fn of_engine(engine: ContainerEngine) -> &'static str {
    match engine {
        ContainerEngine::Podman => "",
        ContainerEngine::Docker => " docker",
    }
}

impl RuntimeDriver for FakeDriver {
    fn apply_connections(
        &self,
        network: Network,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let mut failing = self.failing.lock().unwrap();
        let failed = failing.iter().position(|call| *call == "apply_connections");
        ready(if let Some(at) = failed {
            failing.remove(at);
            Err(RuntimeError::UnexpectedAnswer)
        } else {
            self.networks.lock().unwrap().push(network);
            Ok(())
        })
    }

    fn pull_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        image: &ImageRef,
    ) -> impl Future<Output = Result<ImageDigest, RuntimeError>> + Send {
        let answer = self.record("pull", &format!("{app}{} {image}", of_engine(engine)));
        let digest = digest_of(self.pulled.lock().unwrap().unwrap_or('a'));
        async move { answer.await.map(|()| digest) }
    }

    fn build_image(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        _deployment: DeploymentId,
        build: &ImageBuild,
    ) -> impl Future<Output = Result<ImageDigest, RuntimeError>> + Send {
        let detail = format!("{app}{} {}", of_engine(engine), build.dockerfile);
        let answer = self.record("build-image", &detail);
        let digest = digest_of(self.pulled.lock().unwrap().unwrap_or('a'));
        async move { answer.await.map(|()| digest) }
    }

    fn write_container(
        &self,
        spec: &ContainerUnitSpec,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let env: Vec<_> = spec
            .env
            .as_slice()
            .iter()
            .map(ToString::to_string)
            .collect();
        let runs = match &spec.run {
            ContainerRun::Image(image) => image.to_string(),
            ContainerRun::Services(services) => {
                let services: Vec<_> = services
                    .as_slice()
                    .iter()
                    .map(|service| format!("{}={}", service.name.as_str(), service.image))
                    .collect();
                services.join(";")
            }
        };
        let detail = format!(
            "{}{} {} {} {} {} {}",
            spec.app,
            of_engine(spec.engine),
            spec.port.get(),
            spec.release,
            runs,
            spec.container_port,
            env.join(",")
        );
        self.record("container", &detail)
    }

    fn remove_images(
        &self,
        app: &AppName,
        engine: ContainerEngine,
        keep: ImageKeep,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let kept: Vec<_> = keep.as_slice().iter().map(ToString::to_string).collect();
        let detail = format!("{app}{} {}", of_engine(engine), kept.join(","));
        self.record("images", &detail)
    }

    fn prepare_app(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("prepare", app.as_str())
    }

    fn install_env(&self, app: &AppName) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let staged = self.env_staging.join(format!("{app}.env"));
        let answer = self.record("env", app.as_str());
        if let Ok(contents) = fs::read_to_string(staged) {
            self.installed_env.lock().unwrap().push(contents);
        }
        answer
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
        let refused = {
            let mut failing = self.failing.lock().unwrap();
            let found = failing
                .iter()
                .position(|name| matches!(*name, "build-step" | "build-in-use"));
            found.map(|index| match failing.remove(index) {
                "build-step" => HelperFailure::BuildFailed,
                _ => HelperFailure::InUse,
            })
        };
        let steps: Vec<_> = spec
            .steps
            .as_slice()
            .iter()
            .map(|step| format!("{step:?}"))
            .collect();
        let detail = format!(
            "{} {} {} {}",
            spec.app,
            spec.deployment,
            spec.toolchain,
            steps.join(",")
        );
        let recorded = self.record("build", &detail);
        let during = self.requeue_during_build.lock().unwrap().take();
        async move {
            if let Some((database, id)) = during {
                database
                    .force_deployment_state(id, DeploymentState::Queued)
                    .await
                    .unwrap();
            }
            if let Some(reason) = refused {
                return Err(RuntimeError::Refused(reason));
            }
            recorded.await
        }
    }

    fn fetch_git(&self, spec: &FetchSpec) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let refused = {
            let mut failing = self.failing.lock().unwrap();
            let found = failing
                .iter()
                .position(|name| matches!(*name, "fetch-failed" | "fetch-in-use"));
            found.map(|index| match failing.remove(index) {
                "fetch-failed" => HelperFailure::FetchFailed,
                _ => HelperFailure::InUse,
            })
        };
        let mut detail = format!(
            "{} {} {} {}",
            spec.app, spec.deployment, spec.url, spec.branch
        );
        if let Some(auth) = &spec.auth {
            write!(
                detail,
                " as {}:{}",
                auth.username.as_str(),
                auth.token.expose_secret()
            )
            .unwrap();
        }
        let recorded = self.record("fetch", &detail);
        async move {
            if let Some(reason) = refused {
                return Err(RuntimeError::Refused(reason));
            }
            recorded.await
        }
    }

    fn publish_site(
        &self,
        app: &AppName,
        deployment: DeploymentId,
        release: ReleaseId,
        dir: Option<&ReleasePath>,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let refused = {
            let mut failing = self.failing.lock().unwrap();
            let found = failing
                .iter()
                .position(|name| matches!(*name, "site-invalid" | "site-too-large"));
            found.map(|index| match failing.remove(index) {
                "site-invalid" => HelperFailure::SiteInvalid,
                _ => HelperFailure::SiteTooLarge,
            })
        };
        let detail = format!(
            "{app} {deployment} {release} {}",
            dir.map_or("-", ReleasePath::as_str)
        );
        let recorded = self.record("publish", &detail);
        async move {
            if let Some(reason) = refused {
                return Err(RuntimeError::Refused(reason));
            }
            recorded.await
        }
    }

    fn remove_site(
        &self,
        release: ReleaseId,
    ) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        self.record("remove-site", &release.to_string())
    }

    fn prune_sites(&self, keep: SiteKeep) -> impl Future<Output = Result<(), RuntimeError>> + Send {
        let keep: Vec<String> = keep.as_slice().iter().map(ToString::to_string).collect();
        self.record("prune-sites", &keep.join(","))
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

    fn logs(
        &self,
        app: &AppName,
        after: Option<LogCursor>,
        max: LogLines,
    ) -> impl Future<Output = Result<AppLog, RuntimeError>> + Send {
        let after_text = after.as_ref().map_or("-", LogCursor::as_str);
        self.calls
            .lock()
            .unwrap()
            .push(format!("logs {app} after={after_text} max={max}"));
        ready(match self.logs.lock().unwrap().pop_front() {
            Some(Ok(read)) => Ok(read),
            Some(Err(reason)) => Err(RuntimeError::Refused(reason)),
            None => Ok(AppLog {
                entries: Vec::new(),
                cursor: after,
            }),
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

/// A keyring of one key, `id`, whose bytes are all `id`.
fn test_keyring(id: u8) -> Keyring {
    let key_id = rakitra_crypto::KeyId::new(u32::from(id)).unwrap();
    Keyring::new([rakitra_crypto::MasterKey::from_bytes(key_id, &[id; 32]).unwrap()]).unwrap()
}

/// An engine over `database` that drives a fake runtime, with its
/// layout under `root` and the app `web`'s directories made.
pub(crate) fn fake_engine(database: Database, root: &Path) -> Deployer {
    let layout = Layout {
        apps: root.join("apps"),
        units: root.join("units"),
        env_staging: root.join("staging"),
        toolchains: root.join("toolchains"),
        build_cache: root.join("cache"),
    };
    fs::create_dir_all(layout.apps.join("web").join("releases")).unwrap();
    fs::create_dir_all(&layout.units).unwrap();
    let fake = Driver::Fake(Box::new(FakeDriver {
        env_staging: layout.env_staging.clone(),
        ..FakeDriver::default()
    }));
    let mut deployer = Deployer::new(database, Arc::new(test_keyring(1)), fake, layout).unwrap();
    deployer.patience = Duration::from_millis(500);
    deployer.settle = Duration::from_millis(5);
    deployer.poll = Duration::from_millis(1);
    deployer.accept = Duration::from_millis(100);
    deployer.drain = Duration::from_millis(1);
    // Only a wake retries a cleanup within a test, unless it says so.
    deployer.retry = Duration::from_secs(3600);
    deployer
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
        runtime: rakitra_core::AppRuntime::Native,
    };
    let app = database.create_app(&actor, &new).await.unwrap();
    let deployer = fake_engine(database, dir.path());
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
        self.live_release_checked(app, None).await
    }

    async fn live_release_checked(&self, app: AppId, health: Option<&str>) -> Release {
        let health = health.map(|path| path.parse::<HealthPath>().unwrap());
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
            .release_built(
                &owner(),
                queued.id,
                ReleaseId::generate(),
                &start,
                health.as_ref(),
            )
            .await
            .unwrap();
        db.open_next_instance(queued.id).await.unwrap();
        db.go_live(&owner(), queued.id).await.unwrap();
        db.finish_switch(queued.id).await.unwrap();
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

    /// Gives the engine a proxy to tell, which never takes a table.
    fn listen(&mut self) -> watch::Receiver<u64> {
        let routes = RoutesChanged::default();
        let told = routes.subscribe();
        self.deployer.routes = Some(routes);
        told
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
    // The app had no env vars; what was staged went once installed.
    assert_eq!(f.driver().installed_env(), [String::new()]);
    assert!(!f.dir.path().join("staging/web.env").exists());
    let _ = newer;
}

#[tokio::test]
async fn the_routes_given_are_the_ones_told_on_going_live() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let routes = crate::proxy_routes::RoutesChanged::default();
    let told = routes.subscribe();
    let deployer = fake_engine(f.db().clone(), f.dir.path()).with_routes(Some(routes));
    f.rollback(release.id).await;

    deployer.drain().await;

    assert!(told.has_changed().unwrap());
}

#[tokio::test]
async fn going_live_tells_the_route_table_and_failing_does_not() {
    let mut f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let routes = f.listen();
    f.driver().failing.lock().unwrap().push("start");
    f.rollback(release.id).await;

    f.deployer.drain().await;
    let failed = routes.has_changed().unwrap();
    f.rollback(release.id).await;
    f.deployer.drain().await;

    assert!(!failed);
    assert!(routes.has_changed().unwrap());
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
        // Whatever failed, no staged copy of the values is left.
        assert!(!f.dir.path().join("staging/web.env").exists(), "{call}");
        // The release went live before, so it stays.
        assert!(f.db().release(release.id).await.unwrap().is_some());
    }
}

impl Fixture {
    async fn set_env(&self, name: &str, value: &str) {
        self.db()
            .set_env_var(
                &owner(),
                &self.deployer.keyring,
                self.app.id,
                &name.parse().unwrap(),
                &secrecy::SecretString::from(value),
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_start_installs_the_env_vars_as_they_are_now() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.set_env("TOKEN", "a\"b$c\nd").await;
    f.set_env("API_URL", "https://example.test").await;
    let first = f.rollback(release.id).await;
    f.deployer.drain().await;
    // A change after a deployment reaches the next one, a rollback too.
    f.set_env("TOKEN", "new").await;
    let second = f.rollback(release.id).await;
    f.deployer.drain().await;

    assert_eq!(f.stored(&first).await.state, DeploymentState::Live);
    assert_eq!(f.stored(&second).await.state, DeploymentState::Live);
    assert_eq!(
        f.driver().installed_env(),
        [
            "API_URL=\"https://example.test\"\nTOKEN=\"a\\\"b\\$c\nd\"\n",
            "API_URL=\"https://example.test\"\nTOKEN=\"new\"\n",
        ]
    );
    assert!(!f.dir.path().join("staging/web.env").exists());
}

#[tokio::test]
async fn env_vars_that_do_not_open_fail_the_start_before_any_unit() {
    let mut f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.set_env("TOKEN", "secret").await;
    // The key the value was sealed with is gone.
    f.deployer.keyring = Arc::new(test_keyring(2));
    let deployment = f.rollback(release.id).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Failed);
    assert_eq!(stored.failure, Some(DeploymentFailure::StartFailed));
    assert_eq!(f.driver().calls(), ["prepare web"]);
    assert!(!f.dir.path().join("staging").exists());
}

#[tokio::test]
async fn an_env_file_that_cannot_be_staged_fails_the_start() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    fs::write(f.dir.path().join("staging"), "").unwrap();
    let deployment = f.rollback(release.id).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::StartFailed));
    assert_eq!(f.driver().calls(), ["prepare web"]);
}

#[tokio::test]
async fn recovery_clears_what_was_left_staged() {
    let f = fixture().await;
    let staging = f.dir.path().join("staging");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("web.env"), "TOKEN=\"secret\"\n").unwrap();
    fs::write(staging.join(".web.env.3.tmp"), "TOKEN=").unwrap();
    // An app the database does not know is cleared too: staging is ours.
    fs::write(staging.join("shop.env"), "").unwrap();

    f.deployer.recover().await;

    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    // A staging directory that cannot be cleared does not stop recovery.
    fs::create_dir(staging.join("web.env")).unwrap();
    let stray = ReleaseId::generate();
    fs::create_dir_all(f.release_dir(stray)).unwrap();
    f.deployer.recover().await;
    assert!(!f.release_dir(stray).exists());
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

const NODE_APP: &[(&str, &str)] = &[
    ("package.json", r#"{"scripts":{"start":"node server.js"}}"#),
    ("package-lock.json", "{}"),
    ("server.js", "listen()"),
];

const GO_APP: &[(&str, &str)] = &[
    ("go.mod", "module example.com/web\n\ngo 1.22\n"),
    ("main.go", "package main\n\nfunc main() {}\n"),
];

fn node() -> rakitra_build::Toolchain {
    rakitra_build::Toolchain::node(None)
}

impl Fixture {
    async fn upload(&self) -> Deployment {
        self.db()
            .queue_deployment(&owner(), self.app.id, DeploymentKind::Upload, None)
            .await
            .unwrap()
    }

    fn source_dir(&self, deployment: &Deployment) -> std::path::PathBuf {
        self.deployer.layout.source(&self.app.name, deployment.id)
    }

    /// Puts files in a deployment's source.
    fn source(&self, deployment: &Deployment, files: &[(&str, &str)]) {
        write_files(&self.source_dir(deployment), files);
    }

    /// What the helper's build leaves for rakitrad to copy.
    fn built(&self, files: &[(&str, &str)]) {
        write_files(&self.dir.path().join("cache/web/work"), files);
    }

    /// Installs a toolchain, so no build downloads one.
    fn installed(&self, toolchain: rakitra_build::Toolchain) {
        fs::create_dir_all(
            self.dir
                .path()
                .join("toolchains")
                .join(toolchain.dir_name()),
        )
        .unwrap();
    }

    fn releases(&self) -> Vec<ReleaseId> {
        self.deployer.layout.releases(&self.app.name).unwrap()
    }

    /// A Node upload whose build will succeed, ready to be drained.
    async fn node_upload(&self) -> Deployment {
        let deployment = self.upload().await;
        self.source(&deployment, NODE_APP);
        self.installed(node());
        self.built(NODE_APP);
        deployment
    }
}

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    for (name, content) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

#[tokio::test]
async fn a_node_upload_is_built_copied_and_goes_live() {
    let f = fixture().await;
    let deployment = f.node_upload().await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = stored.release_id.unwrap();
    assert_eq!(f.releases(), [release]);
    let dir = f.release_dir(release);
    assert_eq!(
        fs::read_to_string(dir.join("server.js")).unwrap(),
        "listen()"
    );
    let recorded = f.db().release(release).await.unwrap().unwrap();
    let node_bin = node().dir_name() + "/bin/node";
    assert_eq!(
        command_of(&recorded),
        &StartCommand {
            program: StartProgram::Toolchain(node_bin.parse().unwrap()),
            args: vec!["server.js".parse().unwrap()],
        }
    );
    assert_eq!(
        f.driver().calls(),
        [
            "prepare web".to_owned(),
            format!("build web {} {} NpmCi", deployment.id, node().dir_name()),
            "prepare web".to_owned(),
            "env web".to_owned(),
            format!("write web 20000 {release} Toolchain(ReleasePath(\"{node_bin}\")) server.js"),
            "start web 20000".to_owned(),
        ]
    );
    // The source went with the build; the build directory is the helper's.
    assert!(!f.source_dir(&deployment).exists());
    assert!(f.dir.path().join("cache/web/work/server.js").exists());
    assert_eq!(
        f.current(),
        Some(Path::new(&format!("releases/{release}")).to_path_buf())
    );
}

#[tokio::test]
async fn a_go_upload_builds_its_module_and_runs_what_it_built() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, GO_APP);
    f.installed(rakitra_build::Toolchain::go());
    f.built(&[(".keep", "")]);

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = f
        .db()
        .release(stored.release_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        command_of(&release).program,
        StartProgram::Release(rakitra_build::GO_OUTPUT.parse().unwrap())
    );
    let calls = f.driver().calls();
    assert_eq!(
        calls[1],
        format!(
            "build web {} {} GoBuild {{ package: None }}",
            deployment.id,
            rakitra_build::Toolchain::go().dir_name()
        )
    );
}

#[tokio::test]
async fn a_source_that_cannot_be_built_fails_before_the_helper() {
    let unknown: &[(&str, &str)] = &[("README", "hi")];
    for (case, files) in [("no source", None), ("unrecognized", Some(unknown))] {
        let f = fixture().await;
        let deployment = f.upload().await;
        if let Some(files) = files {
            f.source(&deployment, files);
        }
        f.installed(node());

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(
            stored.failure,
            Some(DeploymentFailure::BuildFailed),
            "{case}"
        );
        assert_eq!(f.driver().calls(), Vec::<String>::new(), "{case}");
        assert!(!f.source_dir(&deployment).exists(), "{case}");
        assert_eq!(f.releases(), [], "{case}");
    }
}

#[tokio::test]
async fn a_source_that_cannot_be_read_fails_the_build() {
    let f = fixture().await;
    let deployment = f.upload().await;
    let app_dir = f.dir.path().join("apps/web");
    let _ = fs::remove_dir_all(&app_dir);
    fs::create_dir_all(app_dir.parent().unwrap()).unwrap();
    fs::write(&app_dir, "").unwrap();
    f.installed(node());

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.driver().calls(), Vec::<String>::new());
    assert!(app_dir.is_file());
}

#[tokio::test]
async fn a_toolchain_that_cannot_be_had_fails_the_build() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, NODE_APP);
    let no_curl = f.dir.path().join("no-curl");
    let arch = rakitra_build::Arch::current().unwrap();
    let mut deployer = f.deployer;
    deployer.toolchains = Some(Toolchains::new(
        f.dir.path().join("toolchains"),
        arch,
        Curl::new(no_curl, Duration::from_secs(5)),
    ));

    deployer.drain().await;

    let stored = deployer
        .database
        .deployment(deployment.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert!(
        !f.dir
            .path()
            .join("toolchains")
            .join(node().dir_name())
            .exists()
    );

    // No toolchain is pinned for this server's architecture.
    deployer.toolchains = None;
    let second = deployer
        .database
        .queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    write_files(&deployer.layout.source(&f.app.name, second.id), NODE_APP);
    deployer.drain().await;
    let stored = deployer
        .database
        .deployment(second.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    match &deployer.driver {
        Driver::Fake(fake) => assert_eq!(fake.calls(), Vec::<String>::new()),
        Driver::Native(_) => unreachable!(),
    }
}

#[tokio::test]
async fn a_failed_step_is_the_builds_fault_and_a_failed_request_the_helpers() {
    for (call, failure, builds) in [
        ("build-step", DeploymentFailure::BuildFailed, true),
        ("build", DeploymentFailure::HelperFailed, true),
        ("prepare", DeploymentFailure::HelperFailed, false),
    ] {
        let f = fixture().await;
        let deployment = f.node_upload().await;
        f.driver().failing.lock().unwrap().push(call);

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.failure, Some(failure), "{call}");
        let calls = f.driver().calls();
        assert_eq!(
            calls.iter().any(|c| c.starts_with("build ")),
            builds,
            "{call}"
        );
        assert!(!calls.iter().any(|c| c.starts_with("write ")), "{call}");
        assert!(!f.source_dir(&deployment).exists(), "{call}");
        assert_eq!(f.releases(), [], "{call}");
    }
}

const BINARY_TOML: &str = "[app]\nbuild = \"binary\"\nstart = \"bin/app --port-env PORT\"\n";

impl Fixture {
    /// An upload of a finished program, `bin/app`.
    async fn binary_upload(&self) -> Deployment {
        let deployment = self.upload().await;
        self.source(&deployment, &[("rakitra.toml", BINARY_TOML)]);
        let program = self.source_dir(&deployment).join("bin/app");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "\x7fELF").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        deployment
    }
}

#[tokio::test]
async fn a_binary_upload_is_copied_without_a_build_and_goes_live() {
    let f = fixture().await;
    let deployment = f.binary_upload().await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = stored.release_id.unwrap();
    assert_eq!(f.releases(), [release]);
    let program = f.release_dir(release).join("bin/app");
    assert_eq!(fs::read_to_string(&program).unwrap(), "\x7fELF");
    assert_eq!(
        fs::metadata(&program).unwrap().permissions().mode() & 0o111,
        0o111
    );
    let recorded = f.db().release(release).await.unwrap().unwrap();
    assert_eq!(
        command_of(&recorded),
        &StartCommand {
            program: StartProgram::Release("bin/app".parse().unwrap()),
            args: vec!["--port-env".parse().unwrap(), "PORT".parse().unwrap()],
        }
    );
    // No toolchain and no build: the helper only prepares the app.
    assert_eq!(
        f.driver().calls(),
        [
            "prepare web".to_owned(),
            "prepare web".to_owned(),
            "env web".to_owned(),
            format!("write web 20000 {release} Release(ReleasePath(\"bin/app\")) --port-env,PORT"),
            "start web 20000".to_owned(),
        ]
    );
    assert!(!f.source_dir(&deployment).exists());
    assert!(!f.dir.path().join("toolchains").exists());
}

#[tokio::test]
async fn a_binary_that_cannot_be_copied_or_prepared_fails_with_no_release() {
    // A link out of the source is not copied.
    let f = fixture().await;
    let deployment = f.binary_upload().await;
    std::os::unix::fs::symlink("/etc/passwd", f.source_dir(&deployment).join("passwd")).unwrap();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.releases(), []);
    assert_eq!(f.driver().calls(), ["prepare web"]);
    assert!(!f.source_dir(&deployment).exists());

    // The helper cannot prepare the app.
    let f = fixture().await;
    let deployment = f.binary_upload().await;
    f.driver().failing.lock().unwrap().push("prepare");

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::HelperFailed));
    assert_eq!(f.releases(), []);
}

#[tokio::test]
async fn a_build_that_cannot_be_copied_leaves_no_release() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, NODE_APP);
    f.installed(node());
    // The helper built nothing rakitrad can find.

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(stored.release_id, None);
    assert_eq!(f.releases(), []);
}

#[tokio::test]
async fn a_release_the_database_refuses_is_removed() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, NODE_APP);
    f.installed(node());
    f.built(NODE_APP);
    // The deployment leaves building while the helper builds, so the
    // database refuses its release.
    *f.driver().requeue_during_build.lock().unwrap() = Some((f.db().clone(), deployment.id));

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(stored.release_id, None);
    assert_eq!(f.releases(), []);
    // Built once: the requeued deployment is not taken again.
    let builds = f
        .driver()
        .calls()
        .iter()
        .filter(|c| c.starts_with("build "))
        .count();
    assert_eq!(builds, 1);
}

#[tokio::test]
async fn the_longest_start_rakitra_toml_allows_is_one_a_release_keeps() {
    let f = fixture().await;
    let deployment = f.binary_upload().await;
    // The program and 64 arguments, the most rakitra.toml takes.
    let args: Vec<String> = (0..64).map(|n| format!("\"a{n}\"")).collect();
    let toml = format!(
        "[app]\nbuild = \"binary\"\nstart = [\"bin/app\", {}]\n",
        args.join(", ")
    );
    f.source(&deployment, &[("rakitra.toml", &toml)]);

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = f
        .db()
        .release(stored.release_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(command_of(&release).args.len(), 64);
}

#[tokio::test]
async fn a_deployment_not_at_work_is_left_as_it_is() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let live = f
        .db()
        .deployments(f.app.id, None, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.release_id == Some(release.id))
        .unwrap();

    f.deployer.run(&live).await;

    assert_eq!(f.stored(&live).await.state, DeploymentState::Live);
    assert_eq!(f.driver().calls(), Vec::<String>::new());
}

#[tokio::test]
async fn recovery_removes_the_sources_no_queued_deployment_builds() {
    let f = fixture().await;
    let done = f.node_upload().await;
    f.deployer.drain().await;
    let queued = f.upload().await;
    let building = f.upload().await;
    f.source(&done, NODE_APP);
    f.source(&queued, NODE_APP);
    f.source(&building, NODE_APP);
    let unknown = f
        .deployer
        .layout
        .source(&f.app.name, rakitra_core::DeploymentId::generate());
    write_files(&unknown, NODE_APP);
    let odd = f.dir.path().join("apps/web/sources/not-an-id");
    fs::create_dir_all(&odd).unwrap();
    // `building` was taken, and rakitrad stopped while it built.
    f.db()
        .force_deployment_state(building.id, DeploymentState::Building)
        .await
        .unwrap();

    f.deployer.recover().await;

    assert!(f.source_dir(&queued).exists());
    assert!(!f.source_dir(&done).exists());
    assert!(!f.source_dir(&building).exists());
    assert!(!unknown.exists());
    assert!(odd.exists());
    assert_eq!(
        f.stored(&building).await.failure,
        Some(DeploymentFailure::Interrupted)
    );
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
async fn recovery_prunes_the_site_files_no_release_owns() {
    let f = fixture().await;
    let mut releases = Vec::new();
    for _ in 0..2 {
        let deployment = f.upload().await;
        f.source(&deployment, SITE);
        f.deployer.drain().await;
        releases.push(f.stored(&deployment).await.release_id.unwrap());
    }

    f.deployer.recover().await;

    let kept: Vec<String> = f
        .driver()
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("prune-sites "))
        .collect();
    let mut ids: Vec<String> = releases.iter().map(ToString::to_string).collect();
    ids.sort();
    assert_eq!(kept, [format!("prune-sites {}", ids.join(","))]);
}

#[tokio::test]
async fn recovery_prunes_nothing_when_the_database_knows_no_site() {
    let f = fixture().await;
    f.live_release(f.app.id).await;

    f.deployer.recover().await;

    let calls = f.driver().calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("prune-sites")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn recovery_goes_on_when_the_helper_cannot_prune() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, SITE);
    f.deployer.drain().await;
    f.driver().failing.lock().unwrap().push("prune-sites");

    f.deployer.recover().await;

    let calls = f.driver().calls();
    assert!(
        calls.iter().any(|c| c.starts_with("prune-sites ")),
        "{calls:?}"
    );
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
async fn an_unrecorded_failure_with_no_next_instance_removes_nothing() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.rollback(release.id).await;
    let taken = f
        .db()
        .take_queued_deployment(f.app.id)
        .await
        .unwrap()
        .unwrap();
    f.db()
        .force_deployment_state(taken.id, DeploymentState::Live)
        .await
        .unwrap();

    f.deployer
        .fail(&taken, (DeploymentFailure::StartFailed, "test".to_owned()))
        .await;

    assert!(
        !f.driver()
            .calls()
            .iter()
            .any(|call| call.starts_with("remove web ")),
        "{:?}",
        f.driver().calls()
    );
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

/// The names of the apps still to be cleaned up after.
async fn cleaning(db: &Database) -> Vec<AppName> {
    let cleanups = db.app_cleanups().await.unwrap();
    cleanups.into_iter().map(|cleanup| cleanup.name).collect()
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

    assert_eq!(cleaning(f.db()).await, std::slice::from_ref(&f.app.name));
    assert!(log.text().contains("removing web's data and user failed"));
    // Units that cannot be listed fail it too.
    let units = f.dir.path().join("units");
    fs::remove_dir(&units).unwrap();
    fs::write(&units, "").unwrap();
    f.deployer.clean_up().await;
    assert_eq!(cleaning(f.db()).await, std::slice::from_ref(&f.app.name));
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
    assert_eq!(cleaning(f.db()).await, std::slice::from_ref(&f.app.name));
}

#[tokio::test]
async fn a_staged_env_file_that_cannot_go_keeps_the_cleanup() {
    let f = fixture().await;
    f.db().delete_app(&owner(), f.app.id).await.unwrap();
    // A directory where the env file would be cannot be removed as a file.
    fs::create_dir_all(f.dir.path().join("staging/web.env")).unwrap();

    assert!(!f.deployer.clean_up().await);

    assert_eq!(cleaning(f.db()).await, std::slice::from_ref(&f.app.name));
}

#[test]
fn a_build_plan_becomes_the_helpers_request() {
    let deployment = rakitra_core::DeploymentId::generate();
    let go = |package: &str| rakitra_build::Step::GoBuild {
        package: Some(package.parse().unwrap()),
    };

    let spec = build_spec(
        &"web".parse().unwrap(),
        deployment,
        rakitra_build::Toolchain::go(),
        &[go("cmd/server")],
    )
    .unwrap();
    assert_eq!(spec.deployment, deployment);
    assert_eq!(
        spec.toolchain.to_string(),
        rakitra_build::Toolchain::go().dir_name()
    );
    assert_eq!(
        format!("{:?}", spec.steps.as_slice()),
        r#"[GoBuild { package: Some(GoPackage("cmd/server")) }]"#
    );

    // A package Go cannot name, and a build with nothing to run.
    let odd = build_spec(
        &"web".parse().unwrap(),
        deployment,
        rakitra_build::Toolchain::go(),
        &[go("cmd/my server")],
    );
    assert_eq!(
        odd.unwrap_err(),
        "the Go package: a Go package is a relative path of letters, digits and ._-"
    );
    let npm = build_spec(
        &"web".parse().unwrap(),
        deployment,
        node(),
        &[rakitra_build::Step::NpmCi, rakitra_build::Step::NpmRunBuild],
    )
    .unwrap();
    assert_eq!(
        format!("{:?}", npm.steps.as_slice()),
        "[NpmCi, NpmRunBuild]"
    );
    let none = build_spec(&"web".parse().unwrap(), deployment, node(), &[]);
    assert_eq!(none.unwrap_err(), "the steps: a build has 1 to 8 steps");
}

#[tokio::test]
async fn sources_stay_when_the_queue_cannot_be_read() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, NODE_APP);
    f.db().clone().close().await.unwrap();

    f.deployer.recover_sources(&f.app.name, f.app.id).await;

    assert!(f.source_dir(&deployment).exists());
}

#[tokio::test]
async fn sources_that_cannot_be_listed_are_left_alone() {
    let f = fixture().await;
    let deployment = f.upload().await;
    let sources = f.dir.path().join("apps/web/sources");
    fs::create_dir_all(sources.parent().unwrap()).unwrap();
    fs::write(&sources, "").unwrap();

    f.deployer.recover_sources(&f.app.name, f.app.id).await;

    assert!(sources.is_file());
    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Queued);
}

#[tokio::test]
async fn a_source_is_kept_only_for_its_own_apps_queue() {
    let f = fixture().await;
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: f.app.server_id,
        name: "api".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    let api = f.db().create_app(&owner(), &new).await.unwrap();
    let theirs = f
        .db()
        .queue_deployment(&owner(), api.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    let misplaced = f.deployer.layout.source(&f.app.name, theirs.id);
    write_files(&misplaced, NODE_APP);
    let kept = f.deployer.layout.source(&api.name, theirs.id);
    write_files(&kept, NODE_APP);

    f.deployer.recover_sources(&f.app.name, f.app.id).await;
    f.deployer.recover_sources(&api.name, api.id).await;

    assert!(!misplaced.exists());
    assert!(kept.exists());
}

#[tokio::test(start_paused = true)]
async fn a_build_waits_while_the_helper_is_busy_with_another() {
    let f = fixture().await;
    let deployment = f.node_upload().await;
    f.driver()
        .failing
        .lock()
        .unwrap()
        .extend(["build-in-use", "build-in-use"]);
    let started = tokio::time::Instant::now();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let waited = started.elapsed();
    assert!(
        waited >= BUILD_SLOT_POLL * 2 && waited < BUILD_SLOT_POLL * 3,
        "{waited:?}"
    );
    let builds = f
        .driver()
        .calls()
        .iter()
        .filter(|c| c.starts_with("build "))
        .count();
    assert_eq!(builds, 3);
}

#[tokio::test(start_paused = true)]
async fn a_helper_busy_for_longer_than_any_build_fails_the_deployment() {
    let f = fixture().await;
    let deployment = f.node_upload().await;
    f.driver()
        .failing
        .lock()
        .unwrap()
        .extend(std::iter::repeat_n("build-in-use", 500));
    let started = tokio::time::Instant::now();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::HelperFailed));
    let waited = started.elapsed();
    assert!(waited >= BUILD_ANSWER_TIMEOUT, "{waited:?}");
    assert!(
        waited < BUILD_ANSWER_TIMEOUT + BUILD_SLOT_POLL,
        "{waited:?}"
    );
    assert_eq!(f.releases(), []);
}

mod git;
pub(crate) mod upload;
mod worker;

pub(crate) use upload::app_go;

const SITE: &[(&str, &str)] = &[("index.html", "<p>hi</p>")];
const SITE_DIR_TOML: &str = "[static]\ndir = \"public\"\n";

#[tokio::test]
async fn a_static_upload_is_published_and_goes_live_without_an_instance() {
    let mut f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, SITE);
    let routes = f.listen();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = stored.release_id.unwrap();
    assert_eq!(f.db().app_site(f.app.id).await.unwrap(), Some(release));
    assert_eq!(f.db().site_dir(release).await.unwrap(), Some(None));
    assert_eq!(
        f.driver().calls(),
        [format!("publish web {} {release} -", deployment.id)]
    );
    assert!(routes.has_changed().unwrap());
}

#[tokio::test]
async fn a_static_dir_is_published_by_its_name() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(
        &deployment,
        &[
            ("rakitra.toml", SITE_DIR_TOML),
            ("public/index.html", "<p>hi</p>"),
        ],
    );

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = stored.release_id.unwrap();
    assert_eq!(
        f.driver().calls(),
        [format!("publish web {} {release} public", deployment.id)]
    );
}

#[tokio::test]
async fn a_static_folder_without_an_index_is_refused_at_detection() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(
        &deployment,
        &[
            ("rakitra.toml", SITE_DIR_TOML),
            ("public/other.html", "x"),
            ("index.html", "<p>hi</p>"),
        ],
    );

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.driver().calls(), Vec::<String>::new());
    assert_eq!(f.db().app_site(f.app.id).await.unwrap(), None);
}

#[tokio::test]
async fn the_helper_refusing_a_site_fails_the_build_and_other_errors_the_helper() {
    for (failing, expected) in [
        ("site-invalid", DeploymentFailure::BuildFailed),
        ("site-too-large", DeploymentFailure::BuildFailed),
        ("publish", DeploymentFailure::HelperFailed),
    ] {
        let f = fixture().await;
        let deployment = f.upload().await;
        f.source(&deployment, SITE);
        f.driver().failing.lock().unwrap().push(failing);

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.failure, Some(expected), "{failing}");
        assert_eq!(f.db().app_site(f.app.id).await.unwrap(), None, "{failing}");
    }
}

#[tokio::test]
async fn retention_removes_the_sites_it_prunes_and_keeps_the_served_one() {
    let f = fixture().await;
    let mut releases = Vec::new();
    for _ in 0..8 {
        let deployment = f.upload().await;
        f.source(&deployment, SITE);
        f.deployer.drain().await;
        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
        releases.push(stored.release_id.unwrap());
    }

    let live = *releases.last().unwrap();
    assert_eq!(f.db().app_site(f.app.id).await.unwrap(), Some(live));
    let removed: Vec<String> = f
        .driver()
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("remove-site "))
        .collect();
    assert_ne!(removed, Vec::<String>::new());
    assert!(!removed.contains(&format!("remove-site {live}")));
}

#[tokio::test]
async fn a_site_replaces_a_program_and_its_instance_is_removed() {
    let f = fixture().await;
    f.live_release(f.app.id).await;
    assert_eq!(f.db().instances().await.unwrap().len(), 1);
    let deployment = f.upload().await;
    f.source(&deployment, SITE);

    f.deployer.drain().await;

    let site = f.stored(&deployment).await.release_id.unwrap();
    assert_eq!(f.db().app_site(f.app.id).await.unwrap(), Some(site));
    assert_eq!(f.db().instances().await.unwrap(), []);
    assert!(
        f.driver()
            .calls()
            .iter()
            .any(|c| c.starts_with("remove web")),
        "{:?}",
        f.driver().calls()
    );
}

#[tokio::test]
async fn a_program_going_live_removes_the_sites_retention_prunes() {
    let f = fixture().await;
    for _ in 0..8 {
        let deployment = f.upload().await;
        f.source(&deployment, SITE);
        f.deployer.drain().await;
    }
    let before = f.removed_sites();
    let deployment = f.binary_upload().await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    assert!(f.removed_sites().len() > before.len(), "{before:?}");
}

#[tokio::test]
async fn a_failed_publish_removes_what_the_copy_may_have_left() {
    let f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, SITE);
    f.driver().failing.lock().unwrap().push("publish");

    f.deployer.drain().await;

    let published = f.driver().calls();
    let release = published[0].split(' ').nth(3).unwrap().to_owned();
    assert_eq!(published[1], format!("remove-site {release}"));
}

#[tokio::test]
async fn a_rollback_to_a_site_serves_it_again_and_removes_no_files() {
    let f = fixture().await;
    let mut sites = Vec::new();
    for _ in 0..2 {
        let deployment = f.upload().await;
        f.source(&deployment, SITE);
        f.deployer.drain().await;
        sites.push(f.stored(&deployment).await.release_id.unwrap());
    }
    let rollback = f.rollback(sites[0]).await;

    f.deployer.drain().await;

    let stored = f.stored(&rollback).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    assert_eq!(f.db().app_site(f.app.id).await.unwrap(), Some(sites[0]));
    assert_eq!(f.removed_sites(), Vec::<String>::new());
}

impl Fixture {
    /// The `remove-site` calls the helper has had.
    fn removed_sites(&self) -> Vec<String> {
        self.driver()
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("remove-site "))
            .collect()
    }
}

// Switching over (ADR 0021).

fn removals(calls: &[String]) -> Vec<&String> {
    calls.iter().filter(|c| c.starts_with("remove ")).collect()
}

#[tokio::test]
async fn the_releases_health_path_is_asked_of_the_new_instance() {
    let f = fixture().await;
    let release = f.live_release_checked(f.app.id, Some("/healthz")).await;
    f.rollback(release.id).await;

    f.deployer.drain().await;

    assert_eq!(f.driver().checked(), ["20001 /healthz"]);
}

#[tokio::test]
async fn a_failing_health_check_leaves_the_old_instance_serving() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    f.driver()
        .health
        .unhealthy
        .store(usize::MAX, Ordering::SeqCst);

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::StartFailed));
    let calls = f.driver().calls();
    // Only the new instance went.
    assert_eq!(removals(&calls), ["remove web 20001"]);
}

#[tokio::test]
async fn a_health_check_that_fails_at_first_is_asked_again() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    f.driver().health.unhealthy.store(2, Ordering::SeqCst);

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    assert_eq!(f.driver().checked(), ["20001 -", "20001 -", "20001 -"]);
}

#[tokio::test]
async fn the_old_instance_stays_until_the_proxy_takes_the_new_table() {
    let mut f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    let mut told = f.listen();
    f.deployer.accept = Duration::from_secs(3600);
    let routes = f.deployer.routes.clone().unwrap();

    let proxy = async {
        told.changed().await.unwrap();
        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Switching);
        assert_eq!(removals(&f.driver().calls()), Vec::<&String>::new());
        let number = *told.borrow();
        routes.accept(number);
    };
    // Bounded: an engine that tells nobody, or never stops waiting, fails.
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(f.deployer.drain(), proxy);
    })
    .await
    .unwrap();

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    assert_eq!(removals(&f.driver().calls()), ["remove web 20000"]);
}

#[tokio::test]
async fn a_replaced_instance_is_drained_before_it_is_removed() {
    let mut f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let deployment = f.rollback(release.id).await;
    f.listen();
    f.deployer.drain = Duration::from_secs(3600);

    // The drain outlasts the wait, so the engine is still in it.
    let ended = tokio::time::timeout(Duration::from_secs(2), f.deployer.drain()).await;

    assert!(ended.is_err());
    assert_eq!(removals(&f.driver().calls()), Vec::<&String>::new());
    assert_eq!(
        f.stored(&deployment).await.state,
        DeploymentState::Switching
    );
}

#[tokio::test]
async fn a_first_deploy_has_nothing_to_drain() {
    let mut f = fixture().await;
    let deployment = f.upload().await;
    f.source(&deployment, SITE);
    f.listen();
    f.deployer.drain = Duration::from_secs(3600);

    tokio::time::timeout(Duration::from_secs(60), f.deployer.drain())
        .await
        .unwrap();

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
}

#[tokio::test]
async fn a_static_site_replacing_a_program_drops_current() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    f.deployer
        .layout
        .point_current(&f.app.name, release.id)
        .unwrap();
    let deployment = f.upload().await;
    f.source(&deployment, SITE);

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Live);
    assert_eq!(f.current(), None);
    assert_eq!(removals(&f.driver().calls()), ["remove web 20000"]);
}

/// A deployment whose switch a stop cut short.
async fn cut_switching(f: &Fixture, release: ReleaseId) -> Deployment {
    let cut = f.rollback(release).await;
    f.db().take_queued_deployment(f.app.id).await.unwrap();
    f.db().open_next_instance(cut.id).await.unwrap();
    f.db().go_live(&owner(), cut.id).await.unwrap();
    cut
}

#[tokio::test]
async fn recovery_finishes_a_switch_cut_short() {
    let mut f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let cut = cut_switching(&f, release.id).await;
    let units = f.dir.path().join("units");
    for port in [20000, 20001] {
        fs::write(units.join(format!("rakitra-web--{port}.service")), "").unwrap();
    }
    let told = f.listen();

    f.deployer.recover().await;

    assert!(told.has_changed().unwrap());
    assert_eq!(f.stored(&cut).await.state, DeploymentState::Live);
    assert_eq!(removals(&f.driver().calls()), ["remove web 20000"]);
    assert_eq!(
        f.current(),
        Some(Path::new(&format!("releases/{}", release.id)).to_path_buf())
    );
}

#[tokio::test]
async fn recovery_tells_no_proxy_when_no_switch_was_cut_short() {
    let mut f = fixture().await;
    f.live_release(f.app.id).await;
    let told = f.listen();

    f.deployer.finish_switches().await;

    assert!(!told.has_changed().unwrap());
}

#[tokio::test]
async fn recovery_drops_current_of_an_app_that_runs_no_program() {
    let f = fixture().await;
    f.deployer
        .layout
        .point_current(&f.app.name, ReleaseId::generate())
        .unwrap();

    f.deployer.recover().await;

    assert_eq!(f.current(), None);
}

#[tokio::test]
async fn a_switch_that_is_over_is_not_finished_again() {
    let f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let done = f.rollback(release.id).await;
    f.deployer.drain().await;
    let before = f.stored(&done).await;

    f.deployer.finish(done.id).await;

    assert_eq!(f.stored(&done).await, before);
}

#[tokio::test]
async fn a_switch_is_left_to_the_next_start_without_the_database() {
    let mut f = fixture().await;
    let release = f.live_release(f.app.id).await;
    let cut = cut_switching(&f, release.id).await;
    let told = f.listen();
    f.db().clone().close().await.unwrap();

    f.deployer.finish_switches().await;
    f.deployer.finish(cut.id).await;

    assert!(!told.has_changed().unwrap());
}

/// Whichever database call fails while a rollback runs, the deployment is
/// left queued, live or failed, never half way, and the engine goes on.
#[tokio::test]
async fn a_database_call_that_fails_never_leaves_a_rollback_half_done() {
    let mut walked = false;
    for n in 0..200 {
        let f = fixture().await;
        let old = f.live_release(f.app.id).await;
        let _newer = f.live_release(f.app.id).await;
        let deployment = f.rollback(old.id).await;

        f.db().fail_call(n);
        f.deployer.drain().await;
        if f.db().calls_made() <= n {
            walked = true;
            break;
        }

        let state = f.stored(&deployment).await.state;
        assert!(
            matches!(
                state,
                DeploymentState::Queued | DeploymentState::Live | DeploymentState::Failed
            ),
            "call {n} left the deployment {state:?}"
        );
    }
    assert!(walked, "the rollback made more than 200 database calls");
}

/// Whichever database call fails while an upload is built and started, the
/// deployment ends live, failed or still queued.
#[tokio::test]
async fn a_database_call_that_fails_never_leaves_an_upload_half_done() {
    let mut walked = false;
    for n in 0..300 {
        let f = fixture().await;
        let deployment = f.node_upload().await;

        f.db().fail_call(n);
        f.deployer.drain().await;
        if f.db().calls_made() <= n {
            walked = true;
            break;
        }

        let state = f.stored(&deployment).await.state;
        assert!(
            matches!(
                state,
                DeploymentState::Queued | DeploymentState::Live | DeploymentState::Failed
            ),
            "call {n} left the deployment {state:?}"
        );
    }
    assert!(walked, "the upload made more than 300 database calls");
}

/// The same for an upload that needs no build.
#[tokio::test]
async fn a_database_call_that_fails_never_leaves_a_binary_upload_half_done() {
    let mut walked = false;
    for n in 0..300 {
        let f = fixture().await;
        let deployment = f.binary_upload().await;

        f.db().fail_call(n);
        f.deployer.drain().await;
        if f.db().calls_made() <= n {
            walked = true;
            break;
        }

        let state = f.stored(&deployment).await.state;
        assert!(
            matches!(
                state,
                DeploymentState::Queued | DeploymentState::Live | DeploymentState::Failed
            ),
            "call {n} left the deployment {state:?}"
        );
    }
    assert!(walked, "the upload made more than 300 database calls");
}

/// Recovery goes through whatever database call fails, and a second round
/// with a sound database finishes the job.
#[tokio::test]
async fn a_database_call_that_fails_does_not_stop_recovery_for_good() {
    let mut walked = false;
    for n in 0..300 {
        let f = fixture().await;
        let live = f.live_release(f.app.id).await;
        let _other = f.live_release(f.app.id).await;
        let cut = f.rollback(live.id).await;
        f.db().take_queued_deployment(f.app.id).await.unwrap();
        let _next = f.db().open_next_instance(cut.id).await.unwrap();
        let stray = ReleaseId::generate();
        fs::create_dir_all(f.release_dir(stray)).unwrap();

        f.db().fail_call(n);
        f.deployer.recover().await;
        let reached = f.db().calls_made() > n;
        f.deployer.recover().await;

        let stored = f.stored(&cut).await;
        assert_eq!(
            stored.failure,
            Some(DeploymentFailure::Interrupted),
            "call {n}"
        );
        assert!(!f.release_dir(stray).exists(), "call {n}");
        if !reached {
            walked = true;
            break;
        }
    }
    assert!(walked, "recovery made more than 300 database calls");
}

/// The start command of a release that is not an image.
fn command_of(release: &rakitra_db::Release) -> &StartCommand {
    match &release.run {
        rakitra_db::ReleaseRun::Program(command) => command,
        rakitra_db::ReleaseRun::Image(image) => panic!("an image, not a program: {image}"),
        rakitra_db::ReleaseRun::Services(_) => panic!("services, not a program"),
    }
}

// --- containers ------------------------------------------------------------

const NGINX: &str = "docker.io/library/nginx:1.27";

impl Fixture {
    /// An app `box` beside `web`, which runs `NGINX` in a container.
    async fn container_app(&self) -> App {
        let new = NewApp {
            environment_id: self.app.environment_id,
            server_id: self.app.server_id,
            name: "box".parse().unwrap(),
            memory: Some("128M".parse().unwrap()),
            cpu: None,
            runtime: rakitra_core::AppRuntime::Container(rakitra_core::Container {
                engine: rakitra_core::ContainerEngine::Podman,
                image: Some(NGINX.parse().unwrap()),
                compose: false,
                port: "80".parse().unwrap(),
                options: rakitra_core::ContainerOptions::default(),
            }),
        };
        self.db().create_app(&owner(), &new).await.unwrap()
    }

    async fn image_deployment(&self, app: &App, image: Option<&str>) -> Deployment {
        let image = image.map(|image| image.parse().unwrap());
        self.db()
            .queue_image_deployment(&owner(), app.id, image)
            .await
            .unwrap()
    }

    async fn give_env(&self, app: &App, name: &str) {
        self.db()
            .set_env_var(
                &owner(),
                &self.deployer.keyring,
                app.id,
                &name.parse().unwrap(),
                &secrecy::SecretString::from("value"),
            )
            .await
            .unwrap();
    }
}

fn pinned(digit: char) -> String {
    format!("docker.io/library/nginx@{}", digest_of(digit))
}

#[tokio::test]
async fn a_container_app_runs_the_image_it_pulled_without_a_release_directory() {
    let f = fixture().await;
    let app = f.container_app().await;
    f.give_env(&app, "TOKEN").await;
    let deployment = f.image_deployment(&app, None).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = stored.release_id.unwrap();
    assert_eq!(
        f.driver().calls(),
        [
            "prepare box".to_owned(),
            format!("pull box {NGINX}"),
            "prepare box".to_owned(),
            "env box".to_owned(),
            format!("container box 20000 {release} {} 80 TOKEN", pinned('a')),
            "start box 20000".to_owned(),
            format!("images box {}", digest_of('a')),
        ]
    );
    // Nothing listens behind the published port unless the app does.
    assert_eq!(f.driver().checked().last().unwrap(), "20000 published");
    assert!(fs::read_link(f.dir.path().join("apps/box/current")).is_err());
}

#[tokio::test]
async fn a_rollback_of_a_container_app_runs_the_same_image_without_a_pull() {
    let f = fixture().await;
    let app = f.container_app().await;
    let first = f.image_deployment(&app, None).await;
    f.deployer.drain().await;
    *f.driver().pulled.lock().unwrap() = Some('b');
    f.image_deployment(&app, Some("docker.io/library/nginx:1.28"))
        .await;
    f.deployer.drain().await;
    let release = f.stored(&first).await.release_id.unwrap();
    let before = f.driver().calls().len();
    let rollback = f
        .db()
        .queue_deployment(&owner(), app.id, DeploymentKind::Rollback, Some(release))
        .await
        .unwrap();

    f.deployer.drain().await;

    let stored = f.stored(&rollback).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let calls = f.driver().calls().split_off(before);
    assert!(
        !calls.iter().any(|call| call.starts_with("pull ")),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("container box ") && call.contains(&pinned('a'))),
        "{calls:?}"
    );
    // Both releases are kept, so both images are.
    let images = calls.last().unwrap();
    for digit in ['a', 'b'] {
        assert!(images.contains(&digest_of(digit).to_string()), "{images}");
    }
}

#[tokio::test]
async fn a_container_app_without_an_image_runs_what_was_built_from_its_source() {
    let f = fixture().await;
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: f.app.server_id,
        name: "box".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Container(rakitra_core::Container {
            engine: rakitra_core::ContainerEngine::Podman,
            image: None,
            compose: false,
            port: "80".parse().unwrap(),
            options: rakitra_core::ContainerOptions::default(),
        }),
    };
    let app = f.db().create_app(&owner(), &new).await.unwrap();
    let deployment = f
        .db()
        .queue_deployment(&owner(), app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
    write_files(
        &f.deployer.layout.source(&app.name, deployment.id),
        &[("Dockerfile", "FROM docker.io/library/busybox\n")],
    );

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let calls = f.driver().calls();
    assert!(
        calls.contains(&"build-image box Dockerfile".to_owned()),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|call| call.starts_with("pull ")),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|call| call.starts_with("container box ")
            && call.contains(&format!("localhost/rakitra/box@{}", digest_of('a')))),
        "{calls:?}"
    );
    assert!(!f.deployer.layout.source(&app.name, deployment.id).exists());
}

impl Fixture {
    /// A Compose app `box`: a database with a volume, and a built web app.
    async fn compose_app(&self) -> App {
        let new = NewApp {
            environment_id: self.app.environment_id,
            server_id: self.app.server_id,
            name: "box".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Container(rakitra_core::Container {
                engine: rakitra_core::ContainerEngine::Podman,
                image: None,
                compose: true,
                port: "80".parse().unwrap(),
                options: rakitra_core::ContainerOptions::default(),
            }),
        };
        self.db().create_app(&owner(), &new).await.unwrap()
    }

    async fn compose_deployment(&self, app: &App, volume: &str) -> Deployment {
        let deployment = self
            .db()
            .queue_deployment(&owner(), app.id, DeploymentKind::Upload, None)
            .await
            .unwrap();
        let file = format!(
            "services:\n  db:\n    image: {NGINX}\n{volume}  web:\n    build: .\n\
             \x20   depends_on: [db]\nvolumes:\n  data:\n"
        );
        write_files(
            &self.deployer.layout.source(&app.name, deployment.id),
            &[
                ("compose.yaml", file.as_str()),
                ("Dockerfile", "FROM docker.io/library/busybox\n"),
            ],
        );
        deployment
    }
}

const VOLUME: &str = "    volumes: [\"data:/data\"]\n";

#[tokio::test]
async fn a_compose_app_gets_every_image_and_runs_them_as_one_instance() {
    let f = fixture().await;
    let app = f.compose_app().await;
    let deployment = f.compose_deployment(&app, VOLUME).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let calls = f.driver().calls();
    assert!(calls.contains(&format!("pull box {NGINX}")), "{calls:?}");
    assert!(
        calls.contains(&"build-image box Dockerfile".to_owned()),
        "{calls:?}"
    );
    let runs = format!(
        "db={};web=localhost/rakitra/box/web@{}",
        pinned('a'),
        digest_of('a')
    );
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with("container box ") && call.contains(&runs)),
        "{calls:?}"
    );
}

#[tokio::test]
async fn an_app_with_a_volume_stops_before_it_starts_the_next_instance() {
    let f = fixture().await;
    let app = f.compose_app().await;
    f.compose_deployment(&app, VOLUME).await;
    f.deployer.drain().await;
    let before = f.driver().calls().len();
    f.compose_deployment(&app, VOLUME).await;

    f.deployer.drain().await;

    let calls = f.driver().calls().split_off(before);
    let at = |call: &str| calls.iter().position(|c| c == call);
    assert!(at("stop box 20000").unwrap() < at("start box 20001").unwrap());
}

#[tokio::test]
async fn an_app_without_a_volume_keeps_running_while_the_next_starts() {
    let f = fixture().await;
    let app = f.compose_app().await;
    f.compose_deployment(&app, "").await;
    f.deployer.drain().await;
    f.compose_deployment(&app, "").await;

    f.deployer.drain().await;

    let calls = f.driver().calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("stop ")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_failed_start_brings_the_stopped_instance_back() {
    let f = fixture().await;
    let app = f.compose_app().await;
    f.compose_deployment(&app, VOLUME).await;
    f.deployer.drain().await;
    let before = f.driver().calls().len();
    f.driver().failing.lock().unwrap().push("start");
    let deployment = f.compose_deployment(&app, VOLUME).await;

    f.deployer.drain().await;

    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Failed);
    let calls = f.driver().calls().split_off(before);
    let at = |call: &str| calls.iter().position(|c| c == call);
    assert!(at("start box 20001").unwrap() < at("start box 20000").unwrap());
}

#[tokio::test]
async fn a_pull_that_fails_fails_the_deployment_before_anything_is_started() {
    let f = fixture().await;
    let app = f.container_app().await;
    f.driver().failing.lock().unwrap().push("pull");
    let deployment = f.image_deployment(&app, None).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Failed);
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(stored.release_id, None);
    let calls = f.driver().calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("start ")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn an_env_var_that_steers_podman_fails_the_deployment_before_the_pull() {
    let f = fixture().await;
    let app = f.container_app().await;
    f.give_env(&app, "LD_PRELOAD").await;
    let deployment = f.image_deployment(&app, None).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Failed);
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    // Nothing is pulled or started; a failed deployment only clears the app's
    // unused images, of which it keeps none.
    assert_eq!(f.driver().calls(), ["images box "]);
}

#[tokio::test]
async fn the_rules_are_sent_when_they_change() {
    let fixture = fixture().await;
    let server = fixture.app.server_id;
    fixture.deployer.sync_network(server).await.unwrap();
    fixture.deployer.sync_network(server).await.unwrap();
    assert_eq!(fixture.driver().networks.lock().unwrap().len(), 1);

    let database = &fixture.deployer.database;
    database
        .set_strict(&owner(), fixture.app.id, true)
        .await
        .unwrap();
    fixture
        .driver()
        .failing
        .lock()
        .unwrap()
        .push("apply_connections");
    fixture.deployer.sync_network(server).await.unwrap_err();
    // A send that failed is tried again.
    fixture.deployer.sync_network(server).await.unwrap();
    let sent = {
        let networks = fixture.driver().networks.lock().unwrap();
        let last = networks.last().unwrap();
        assert!(last.app(&fixture.app.name).unwrap().strict);
        networks.len()
    };

    // Removing an instance can change what the helper makes of the same state.
    let port = AppPort::MIN;
    assert!(
        fixture
            .deployer
            .remove_instance(&fixture.app.name, port)
            .await
    );
    fixture.deployer.sync_network(server).await.unwrap();
    assert_eq!(fixture.driver().networks.lock().unwrap().len(), sent + 1);
}

/// An app whose traffic is restricted never starts without its rules; any
/// other goes on and gets them later.
#[tokio::test]
async fn only_an_app_with_rules_needs_them_applied_to_start() {
    for strict in [true, false] {
        let f = fixture().await;
        let app = f.container_app().await;
        f.db().set_strict(&owner(), app.id, strict).await.unwrap();
        // The rules of an unrestricted app change too, so they are sent.
        f.db().set_strict(&owner(), f.app.id, true).await.unwrap();
        f.driver().failing.lock().unwrap().push("apply_connections");
        let deployment = f.image_deployment(&app, None).await;

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        let expected = if strict {
            DeploymentState::Failed
        } else {
            DeploymentState::Live
        };
        assert_eq!(stored.state, expected, "{strict}: {stored:?}");
    }
}

/// Every step the helper can refuse ends a container deployment as failed,
/// with the kind of failure it is.
#[tokio::test]
async fn a_refused_step_fails_a_container_deployment_with_its_reason() {
    use DeploymentFailure::{BuildFailed, HelperFailed};
    for (call, reason, why) in [
        ("prepare", HelperFailure::CommandFailed, HelperFailed),
        ("pull", HelperFailure::NotInstalled, BuildFailed),
        ("pull", HelperFailure::CommandFailed, BuildFailed),
        ("pull", HelperFailure::NotFound, HelperFailed),
        ("container", HelperFailure::CommandFailed, HelperFailed),
    ] {
        let f = fixture().await;
        let app = f.container_app().await;
        let deployment = f.image_deployment(&app, None).await;
        *f.driver().refusal.lock().unwrap() = Some(reason);
        f.driver().failing.lock().unwrap().push(call);

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Failed, "{call}: {stored:?}");
        assert_eq!(stored.failure, Some(why), "{call} {reason:?}");
    }
}

#[tokio::test]
async fn a_refused_build_of_a_compose_image_fails_the_deployment() {
    use DeploymentFailure::{BuildFailed, HelperFailed};
    for (call, reason, why) in [
        ("build-image", HelperFailure::NotInstalled, BuildFailed),
        ("build-image", HelperFailure::BuildFailed, BuildFailed),
        ("build-image", HelperFailure::DiskFull, BuildFailed),
        ("build-image", HelperFailure::NotFound, HelperFailed),
        ("pull", HelperFailure::CommandFailed, BuildFailed),
        ("prepare", HelperFailure::CommandFailed, HelperFailed),
    ] {
        let f = fixture().await;
        let app = f.compose_app().await;
        let deployment = f.compose_deployment(&app, "").await;
        *f.driver().refusal.lock().unwrap() = Some(reason);
        f.driver().failing.lock().unwrap().push(call);

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Failed, "{call}: {stored:?}");
        assert_eq!(stored.failure, Some(why), "{call} {reason:?}");
    }
}

#[tokio::test]
async fn an_env_var_a_container_cannot_have_stops_it_before_the_pull() {
    let f = fixture().await;
    let app = f.container_app().await;
    f.give_env(&app, "PATH").await;
    let deployment = f.image_deployment(&app, None).await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Failed, "{stored:?}");
    let calls = f.driver().calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("pull")),
        "{calls:?}"
    );
}

/// Whichever database call fails while a container app is pulled or a
/// Compose app is built, the deployment ends live, failed or still queued.
#[tokio::test]
async fn a_database_call_that_fails_never_leaves_a_container_deployment_half_done() {
    for compose in [false, true] {
        let mut walked = false;
        for n in 0..300 {
            let f = fixture().await;
            let deployment = if compose {
                let app = f.compose_app().await;
                f.compose_deployment(&app, VOLUME).await
            } else {
                let app = f.container_app().await;
                f.image_deployment(&app, None).await
            };

            f.db().fail_call(n);
            f.deployer.drain().await;
            if f.db().calls_made() <= n {
                walked = true;
                break;
            }

            let state = f.stored(&deployment).await.state;
            assert!(
                matches!(
                    state,
                    DeploymentState::Queued | DeploymentState::Live | DeploymentState::Failed
                ),
                "compose {compose}, call {n} left the deployment {state:?}"
            );
        }
        assert!(walked, "more than 300 database calls");
    }
}
