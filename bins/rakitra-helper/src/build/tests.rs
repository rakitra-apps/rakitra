use rakitra_ipc::helper::{HelperRequest, HelperResponse};

use super::*;
use crate::system::tests::{Fixture, app, user_line};

const DEPLOYMENT: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";
const STOP: &str = "/usr/bin/systemctl stop --no-ask-password -- rakitra--build-*.service";

fn spec(steps: Vec<BuildStep>) -> BuildSpec {
    BuildSpec {
        app: app(),
        deployment: DEPLOYMENT.parse().unwrap(),
        toolchain: "node@24.24.0".parse().unwrap(),
        steps: steps.try_into().unwrap(),
    }
}

fn go(package: Option<&str>) -> BuildStep {
    BuildStep::GoBuild {
        package: package.map(|package| package.parse().unwrap()),
    }
}

#[tokio::test]
async fn a_build_makes_the_app_directories_it_needs() {
    let fixture = ready();
    let cache = fixture.system.paths.build_cache.join("web");

    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        HelperResponse::Done
    );

    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::symlink_metadata(&cache).unwrap().permissions(),
    );
    assert_eq!(mode & 0o7777, 0o750);
}

#[tokio::test]
async fn a_build_whose_directories_cannot_be_prepared_is_refused() {
    let fixture = ready();
    std::fs::write(fixture.system.paths.build_cache.join("web"), "").unwrap();

    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        HelperResponse::Failed {
            reason: HelperFailure::Io
        }
    );
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

/// A fixture with the user, the toolchain and the source in place.
fn ready() -> Fixture {
    let fixture = Fixture::new();
    fixture.passwd(&user_line("rakitra app web"));
    let paths = &fixture.system.paths;
    std::fs::create_dir(paths.toolchains.join("node@24.24.0")).unwrap();
    // As root would make it, whatever the test's umask.
    std::fs::create_dir(&paths.build_cache).unwrap();
    std::fs::set_permissions(
        &paths.build_cache,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    std::fs::create_dir_all(paths.apps.join("web/sources").join(DEPLOYMENT)).unwrap();
    fixture
}

async fn build(fixture: &Fixture, steps: Vec<BuildStep>) -> HelperResponse {
    fixture
        .ask(HelperRequest::RunBuild { spec: spec(steps) })
        .await
}

fn failed(reason: HelperFailure) -> HelperResponse {
    HelperResponse::Failed { reason }
}

/// The `systemd-run` lines that ran.
fn units_run(fixture: &Fixture) -> Vec<String> {
    fixture
        .ran()
        .into_iter()
        .filter(|line| line.starts_with("/usr/bin/systemd-run "))
        .collect()
}

/// What ran after `--` in each unit: the step's own command line.
fn steps_run(fixture: &Fixture) -> Vec<String> {
    units_run(fixture)
        .iter()
        .map(|line| line.split(" -- ").skip(1).collect::<Vec<_>>().join(" -- "))
        .collect()
}

#[tokio::test]
async fn a_build_cleans_copies_and_runs_its_steps_as_the_app_user() {
    let fixture = ready();
    let response = build(&fixture, vec![BuildStep::NpmCi, BuildStep::NpmRunBuild]).await;
    assert_eq!(response, HelperResponse::Done);
    let paths = &fixture.system.paths;
    let work = paths.build_cache.join("web/work").display().to_string();
    let source = paths
        .apps
        .join("web/sources")
        .join(DEPLOYMENT)
        .display()
        .to_string();
    let npm = paths
        .toolchains
        .join("node@24.24.0/bin/npm")
        .display()
        .to_string();
    assert_eq!(
        steps_run(&fixture),
        [
            format!("/bin/cp -R -- {source} {work}"),
            format!("{npm} ci"),
            format!("{npm} run build"),
        ]
    );
    let ran = fixture.ran();
    assert_eq!(ran[0], STOP);
    assert_eq!(ran.len(), 4);
    let cache = fixture.system.paths.build_cache.join("web");
    let writable = format!("--property=ReadWritePaths={} ", cache.display());
    for line in &ran[1..] {
        assert!(line.contains(&writable), "{line}");
        assert!(!line.contains("CacheDirectory"), "{line}");
        assert!(
            line.starts_with("/usr/bin/systemd-run --quiet --wait --collect"),
            "{line}"
        );
        for property in [
            "--unit=rakitra--build-web ",
            "--property=User=rk-web ",
            "--property=Group=rk-web ",
            "--property=MemoryMax=1G ",
            "--property=ProtectSystem=strict ",
            "--property=NoNewPrivileges=yes ",
            "--property=SystemCallFilter=@system-service ",
            "--property=Environment=GOTOOLCHAIN=local ",
        ] {
            assert!(line.contains(property), "{property} in {line}");
        }
    }
}

#[tokio::test]
async fn go_builds_its_package_or_the_module_root() {
    let fixture = ready();
    let response = build(&fixture, vec![go(None), go(Some("cmd/server"))]).await;
    assert_eq!(response, HelperResponse::Done);
    let go = fixture
        .system
        .paths
        .toolchains
        .join("node@24.24.0/bin/go")
        .display()
        .to_string();
    let ran = steps_run(&fixture);
    assert_eq!(ran[1], format!("{go} build -trimpath -o .rakitra/app ."));
    assert_eq!(
        ran[2],
        format!("{go} build -trimpath -o .rakitra/app ./cmd/server")
    );
}

#[tokio::test]
async fn nothing_runs_as_a_user_rakitra_did_not_make() {
    for passwd in ["", "rk-web:x:1001:1001:someone:/home/rk-web:/bin/bash\n"] {
        let fixture = ready();
        fixture.passwd(passwd);
        assert_eq!(
            build(&fixture, vec![BuildStep::NpmCi]).await,
            failed(HelperFailure::NotRakitra)
        );
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_missing_toolchain_or_source_runs_nothing() {
    let fixture = ready();
    std::fs::remove_dir(fixture.system.paths.toolchains.join("node@24.24.0")).unwrap();
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::Io)
    );

    let fixture = ready();
    let source = fixture
        .system
        .paths
        .apps
        .join("web/sources")
        .join(DEPLOYMENT);
    std::fs::remove_dir(&source).unwrap();
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::Io)
    );
    // A symlink to a directory is not the source.
    std::os::unix::fs::symlink(fixture.dir.path(), &source).unwrap();
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::Io)
    );
    assert_eq!(fixture.ran(), Vec::<String>::new());

    let fixture = ready();
    let blocked = fixture.system.paths.toolchains.join("node@24.24.0");
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(fixture.system.paths.toolchains.join("file"), "").unwrap();
    // Only what is not there is "not a directory"; any other error is one.
    assert!(!is_dir(&blocked).await.unwrap());
    let error = is_dir(&fixture.system.paths.toolchains.join("file/x")).await;
    assert!(matches!(
        error,
        Err(Failure {
            reason: HelperFailure::Io,
            ..
        })
    ));
}

#[tokio::test]
async fn a_failing_step_is_a_build_failure_and_stops_the_build() {
    let fixture = ready();
    fixture.runner().fail_next(" ci", Some(1));
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi, BuildStep::NpmRunBuild]).await,
        failed(HelperFailure::BuildFailed)
    );
    assert_eq!(units_run(&fixture).len(), 2);
}

#[tokio::test]
async fn a_step_systemd_run_cannot_start_or_outlives_is_the_helpers_failure() {
    for (code, reason) in [
        (Some(-1), HelperFailure::CommandFailed),
        (None, HelperFailure::TimedOut),
    ] {
        let fixture = ready();
        fixture.runner().fail_next(" run build", code);
        assert_eq!(
            build(&fixture, vec![BuildStep::NpmCi, BuildStep::NpmRunBuild]).await,
            failed(reason)
        );
    }
}

#[tokio::test]
async fn failing_to_prepare_the_tree_is_the_helpers_failure() {
    let fixture = ready();
    fixture.runner().fail_next("/bin/cp", Some(1));
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::CommandFailed)
    );
    assert_eq!(units_run(&fixture).len(), 1);

    let fixture = ready();
    fixture.runner().fail_next("/bin/cp", None);
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::TimedOut)
    );
}

#[tokio::test]
async fn the_previous_tree_is_removed_by_the_helper_without_following_links() {
    let fixture = ready();
    let work = fixture.system.paths.build_cache.join("web/work");
    std::fs::create_dir_all(work.join("dist")).unwrap();
    let outside = fixture.dir.path().join("outside");
    std::fs::write(&outside, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, work.join("dist/link")).unwrap();
    // As root the helper also removes what the app made read-only; a
    // test, which does not run as root, cannot show that part.

    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        HelperResponse::Done
    );

    assert!(!work.exists());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
}

#[tokio::test]
async fn a_previous_tree_that_cannot_be_removed_runs_nothing() {
    let fixture = ready();
    // A file where the tree should be: removing a directory fails.
    let work = fixture.system.paths.build_cache.join("web/work");
    fixture
        .runner()
        .during_next(" stop ", move || std::fs::write(work, "").unwrap());
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::Io)
    );
    assert_eq!(fixture.ran(), [STOP]);
}

#[tokio::test]
async fn builds_left_behind_are_stopped_before_the_tree_is_touched() {
    let fixture = ready();
    let work = fixture.system.paths.build_cache.join("web/work");
    std::fs::create_dir_all(&work).unwrap();
    fixture.runner().fail_next(" stop ", Some(1));
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::CommandFailed)
    );
    assert_eq!(fixture.ran(), [STOP]);
    assert!(work.exists());
    assert!(
        !fixture
            .system
            .building
            .load(std::sync::atomic::Ordering::Acquire)
    );
}

#[tokio::test]
async fn one_build_runs_at_a_time() {
    let fixture = ready();
    fixture
        .system
        .building
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::InUse)
    );
    assert_eq!(fixture.ran(), Vec::<String>::new());
    // The slot also guards an app's data being removed: nothing is made.
    assert!(!fixture.system.paths.build_cache.join("web").exists());

    fixture
        .system
        .building
        .store(false, std::sync::atomic::Ordering::Release);
    fixture.runner().fail_next(" ci", Some(1));
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        failed(HelperFailure::BuildFailed)
    );
    // The slot is free again after a failed build, and after a good one.
    assert!(
        !fixture
            .system
            .building
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        HelperResponse::Done
    );
    assert!(
        !fixture
            .system
            .building
            .load(std::sync::atomic::Ordering::Acquire)
    );
}

#[tokio::test]
async fn a_build_out_of_time_stops_before_its_next_step() {
    let fixture = ready();
    let work = fixture.system.paths.build_cache.join("web/work");
    std::fs::create_dir_all(&work).unwrap();
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    let result = run_within(
        &fixture.system,
        &spec(vec![BuildStep::NpmCi]),
        &slot,
        Duration::ZERO,
    )
    .await;
    assert!(matches!(
        result,
        Err(Failure {
            reason: HelperFailure::BuildFailed,
            ..
        })
    ));
    assert_eq!(fixture.ran(), [STOP]);
    assert!(work.exists());
}

#[test]
fn the_time_left_counts_from_the_start() {
    let start = Instant::now();
    let left = time_left(Duration::from_secs(3600), start).unwrap();
    assert!(left > Duration::from_secs(3500) && left <= Duration::from_secs(3600));
    let error = time_left(Duration::ZERO, start).unwrap_err();
    assert_eq!(error.reason, HelperFailure::BuildFailed);
    assert_eq!(error.detail, "the build ran out of time");
}

#[test]
fn the_slot_is_refused_while_held_and_free_once_dropped() {
    let building = AtomicBool::new(false);
    let slot = Slot::take(&building, "x").unwrap();
    let error = Slot::take(&building, "the build of web").err().unwrap();
    assert_eq!(error.reason, HelperFailure::InUse);
    assert_eq!(
        error.detail,
        "a build is running; the build of web must wait"
    );
    drop(slot);
    assert!(Slot::take(&building, "x").is_ok());
}

#[test]
fn each_step_gets_the_time_left_and_the_servers_cpus() {
    let fixture = Fixture::new();
    let spec = spec(vec![BuildStep::NpmCi]);
    let step = &spec.steps.as_slice()[0];
    let cmd = command(
        &fixture.system.paths,
        &spec,
        Stage::Step(step),
        Duration::from_secs(90),
        4,
    );
    assert_eq!(cmd.timeout, Some(Duration::from_secs(150)));
    let args: Vec<String> = cmd
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"--property=RuntimeMaxSec=90".to_owned()));
    assert!(args.contains(&"--property=CPUQuota=400%".to_owned()));
    assert!(args.contains(&"--property=TimeoutStopSec=15".to_owned()));
    let work = fixture.system.paths.build_cache.join("web/work");
    assert!(args.contains(&format!("--property=WorkingDirectory={}", work.display())));

    let short = command_for(&fixture, &spec, Duration::from_millis(10), 0);
    assert!(short.contains(&"--property=RuntimeMaxSec=1".to_owned()));
    assert!(short.contains(&"--property=CPUQuota=100%".to_owned()));
    let cache = fixture.system.paths.build_cache.join("web");
    let clean = command(
        &fixture.system.paths,
        &spec,
        Stage::Copy,
        Duration::from_secs(1),
        1,
    );
    assert!(
        clean
            .args
            .iter()
            .any(|arg| *arg == *format!("--property=WorkingDirectory={}", cache.display()))
    );
}

fn command_for(fixture: &Fixture, spec: &BuildSpec, limit: Duration, cpus: usize) -> Vec<String> {
    let step = &spec.steps.as_slice()[0];
    command(&fixture.system.paths, spec, Stage::Step(step), limit, cpus)
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn every_word_is_plain_text_for_systemd_run() {
    let fixture = Fixture::new();
    let spec = spec(vec![go(Some("cmd/a-b.c_d"))]);
    for stage in [
        Stage::Copy,
        Stage::Copy,
        Stage::Step(&spec.steps.as_slice()[0]),
    ] {
        let cmd = command(
            &fixture.system.paths,
            &spec,
            stage,
            Duration::from_secs(5),
            2,
        );
        for arg in &cmd.args {
            let arg = arg.to_string_lossy();
            // A `$` or `%` would be expanded by systemd; only the fixed
            // CPUQuota percent sign is allowed.
            assert!(!arg.contains('$'), "{arg}");
            assert!(
                !arg.contains('%') || arg == "--property=CPUQuota=200%",
                "{arg}"
            );
            assert!(!arg.chars().any(char::is_control), "{arg}");
        }
    }
    assert_eq!(unit_name(&app()), "rakitra--build-web");
}

fn on_openrc() -> Fixture {
    let mut fixture = ready();
    fixture.system.init = crate::manager::Init::OpenRc;
    fixture
}

/// The `rakitra-run` lines that ran.
fn jobs_run(fixture: &Fixture) -> Vec<String> {
    fixture
        .ran()
        .into_iter()
        .filter(|line| line.contains("rakitra-run"))
        .collect()
}

#[tokio::test]
async fn on_openrc_each_step_is_a_rakitra_run_job_and_no_unit_is_made() {
    let fixture = on_openrc();
    let response = build(&fixture, vec![BuildStep::NpmCi, BuildStep::NpmRunBuild]).await;
    assert_eq!(response, HelperResponse::Done);
    assert_eq!(units_run(&fixture), Vec::<String>::new());
    assert!(
        fixture.ran().iter().all(|line| !line.contains("systemctl")),
        "{:?}",
        fixture.ran()
    );
    let jobs = jobs_run(&fixture);
    assert_eq!(jobs.len(), 3, "{jobs:?}");
    let path = fixture.system.paths.run_specs.join("build-web.json");
    for line in &jobs {
        assert!(
            line.ends_with(&format!("--job {}", path.display())),
            "{line}"
        );
    }
}

#[test]
fn a_job_has_the_systemd_builds_user_places_limits_and_environment() {
    let fixture = ready();
    let paths = &fixture.system.paths;
    let cache = paths.build_cache.join("web").display().to_string();
    let spec = spec(vec![BuildStep::NpmCi]);

    let copy = job(paths, &spec, Stage::Copy, 2);
    assert_eq!(copy.program, "/bin/cp");
    assert_eq!(copy.workdir, cache);
    assert_eq!(copy.writable, cache);
    assert_eq!(copy.readable.len(), 1);
    assert_eq!(copy.cpu_percent, 200);
    assert_eq!(copy.memory, 1 << 30);
    assert_eq!(copy.pids, 512);

    let step = job(paths, &spec, Stage::Step(&BuildStep::NpmCi), 0);
    assert!(step.program.ends_with("node@24.24.0/bin/npm"), "{step:?}");
    assert_eq!(step.args, ["ci"]);
    assert_eq!(step.workdir, format!("{cache}/work"));
    assert!(step.readable.is_empty(), "{:?}", step.readable);
    assert_eq!(step.cpu_percent, 100);
    let env = |name: &str| {
        step.env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(env("GOTOOLCHAIN"), Some("local"));
    assert_eq!(env("HOME"), Some(cache.as_str()));
    assert!(env("PATH").is_some_and(|path| path.contains("node@24.24.0/bin:")));
}

#[tokio::test]
async fn on_openrc_a_failing_step_is_a_build_failure_and_a_timeout_is_one_too() {
    for (code, reason) in [
        (Some(1), HelperFailure::BuildFailed),
        (None, HelperFailure::BuildFailed),
        (Some(-1), HelperFailure::CommandFailed),
    ] {
        let fixture = on_openrc();
        fixture.runner().fail_after("--job", 1, code);
        assert_eq!(
            build(&fixture, vec![BuildStep::NpmCi, BuildStep::NpmRunBuild]).await,
            failed(reason),
            "{code:?}"
        );
        assert_eq!(jobs_run(&fixture).len(), 2, "{code:?}");
    }
}

#[tokio::test]
async fn on_openrc_the_cgroup_of_a_step_is_killed_after_it() {
    let fixture = on_openrc();
    let dir = fixture.system.paths.cgroup.join("build-web");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cgroup.kill"), "").unwrap();
    std::fs::write(dir.join("cgroup.procs"), "").unwrap();
    assert_eq!(
        build(&fixture, vec![BuildStep::NpmCi]).await,
        HelperResponse::Done
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("cgroup.kill")).unwrap(),
        "1"
    );
}
