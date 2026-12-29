use std::os::unix::fs::PermissionsExt as _;

use super::*;
use crate::system::tests::{Fixture, app};

fn job() -> JobSpec {
    serde_json::from_str(
        r#"{"app":"web","program":"/bin/cp","args":[],"workdir":"/tmp","readable":[],"writable":"/var/cache/x","env":[],"env_file":null,"memory":1,"cpu_percent":100,"pids":8}"#,
    )
    .unwrap()
}

#[tokio::test]
async fn the_job_file_is_private_and_the_command_names_it() {
    let fixture = Fixture::new();
    let command = prepare(&fixture.system, &job(), Duration::from_secs(90))
        .await
        .unwrap();
    let path = fixture.system.paths.run_specs.join("build-web.json");
    assert_eq!(command.program, LAUNCHER);
    assert_eq!(
        command.args,
        ["--job".into(), path.clone().into_os_string()]
    );
    assert_eq!(command.timeout, Some(Duration::from_secs(90)));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let written: JobSpec = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written, job());
}

#[tokio::test]
async fn the_degraded_flag_is_passed_on_when_the_owner_made_it() {
    let fixture = Fixture::new();
    let flag = &fixture.system.paths.degraded_flag;
    std::fs::create_dir_all(flag.parent().unwrap()).unwrap();
    std::fs::write(flag, "").unwrap();
    std::fs::set_permissions(flag, std::fs::Permissions::from_mode(0o600)).unwrap();
    let command = prepare(&fixture.system, &job(), Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(command.args[0], "--allow-degraded");
    assert_eq!(command.args[1], "--job");
}

#[tokio::test]
async fn a_cgroup_that_is_not_there_has_nothing_to_kill() {
    let fixture = Fixture::new();
    kill(&fixture.system, &app()).await.unwrap();
    kill_all(&fixture.system).await.unwrap();
}

#[tokio::test]
async fn kill_writes_one_to_cgroup_kill_and_returns_once_procs_is_empty() {
    let fixture = Fixture::new();
    let dir = fixture.system.paths.cgroup.join("build-web");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cgroup.kill"), "").unwrap();
    std::fs::write(dir.join("cgroup.procs"), "").unwrap();
    kill(&fixture.system, &app()).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("cgroup.kill")).unwrap(),
        "1"
    );
}

#[tokio::test]
async fn kill_all_takes_only_the_build_cgroups() {
    let fixture = Fixture::new();
    for name in ["build-web", "build-shop", "web--3000"] {
        let dir = fixture.system.paths.cgroup.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cgroup.kill"), "").unwrap();
        std::fs::write(dir.join("cgroup.procs"), "").unwrap();
    }
    kill_all(&fixture.system).await.unwrap();
    let killed = |name: &str| {
        std::fs::read_to_string(fixture.system.paths.cgroup.join(name).join("cgroup.kill")).unwrap()
    };
    assert_eq!(killed("build-web"), "1");
    assert_eq!(killed("build-shop"), "1");
    assert_eq!(killed("web--3000"), "");
}

#[tokio::test]
async fn a_job_that_cannot_be_written_or_a_flag_that_cannot_be_looked_at_stops_it() {
    let mut fixture = Fixture::new();
    let file = fixture.dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    fixture.system.paths.degraded_flag = file.join("flag");
    let error = prepare(&fixture.system, &job(), Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.reason, HelperFailure::Io);

    fixture.system.paths.degraded_flag = fixture.dir.path().join("no-flag");
    fixture.system.paths.run_specs = file.join("run");
    let error = prepare(&fixture.system, &job(), Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.reason, HelperFailure::Io);
}

#[tokio::test]
async fn a_cgroup_root_that_cannot_be_listed_is_an_error() {
    let mut fixture = Fixture::new();
    let file = fixture.dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    fixture.system.paths.cgroup = file.join("rakitra");
    let error = kill_all(&fixture.system).await.unwrap_err();
    assert!(error.detail.contains("listing"), "{error:?}");
}

#[test]
fn a_kill_file_that_cannot_be_opened_or_written_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("cgroup.kill")).unwrap();
    let error = kill_dir(dir.path()).unwrap_err();
    assert!(error.detail.contains("opening"), "{error:?}");

    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/dev/full", dir.path().join("cgroup.kill")).unwrap();
    let error = kill_dir(dir.path()).unwrap_err();
    assert!(error.detail.contains("writing"), "{error:?}");
}

#[test]
fn processes_that_are_still_there_after_every_look_fail_the_kill() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cgroup.kill"), "").unwrap();
    std::fs::write(dir.path().join("cgroup.procs"), "1234\n").unwrap();
    let error = kill_dir_waiting(dir.path(), 3, Duration::ZERO).unwrap_err();
    assert!(error.detail.contains("did not stop"), "{error:?}");
}

#[test]
fn a_procs_file_that_vanished_or_cannot_be_read_ends_the_wait() {
    let gone = tempfile::tempdir().unwrap();
    std::fs::write(gone.path().join("cgroup.kill"), "").unwrap();
    kill_dir(gone.path()).unwrap();

    let unreadable = tempfile::tempdir().unwrap();
    std::fs::write(unreadable.path().join("cgroup.kill"), "").unwrap();
    std::fs::create_dir(unreadable.path().join("cgroup.procs")).unwrap();
    let error = kill_dir(unreadable.path()).unwrap_err();
    assert!(error.detail.contains("reading"), "{error:?}");
}

#[test]
fn an_app_named_build_something_keeps_its_instances() {
    assert!(is_build_cgroup("build-web"));
    assert!(is_build_cgroup("build-build-web"));
    assert!(!is_build_cgroup("build-web--20001"));
    assert!(!is_build_cgroup("web--20001"));
}
