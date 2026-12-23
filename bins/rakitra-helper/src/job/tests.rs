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
