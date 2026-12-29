//! Container apps on a host with `OpenRC` (ADR 0045, amendment 1.7c).
//!
//! `OpenRC` has no sandbox and no transient units, so `rakitra-run --podman`
//! takes their place: it sets up the cgroup and becomes the app's user
//! without `no_new_privs`. The helper writes what it reads, a [`PodmanSpec`]
//! only root can write, and a script per instance and per keeper.
//!
//! Podman runs detached and restarts a failed container itself, so no
//! supervisor stays in memory beside it.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;
use std::time::Duration;

use rakitra_core::{AppName, AppPort, MemorySize};
use rakitra_ipc::helper::{
    ContainerUnitSpec, HelperFailure, PodmanCgroup, PodmanSpec, PodmanStep, instance_name,
};

use crate::containers::{self, Places};
use crate::manager::Init;
use crate::openrc::{self, LAUNCHER, LOG_DIR, SPEC_DIR};
use crate::runner::{RC_SERVICE, Runner, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, write_atomic};

/// The most processes of the keeper and of a short run.
pub(crate) const SMALL_PIDS: u32 = 256;

/// The name of the keeper's script, which `OpenRC` also calls its service.
pub(crate) fn keeper_service(app: &AppName) -> String {
    format!("rakitra-ctr-{app}")
}

/// The text of the script that runs the spec file `spec`. `need` are the
/// services it depends on, and `stop` whether the spec has stop commands.
fn script(description: &str, need: &str, spec: &str, app: &AppName, stop: bool) -> String {
    // Only instances stop with commands, and only they wait for the rules.
    let (after, guard) = if stop {
        (
            "\n\tafter rakitra-connections",
            openrc::connection_guard(app),
        )
    } else {
        ("", String::new())
    };
    let log = format!("{LOG_DIR}/{app}.log");
    let stop = if stop {
        format!("\t{LAUNCHER} --podman --stop {SPEC_DIR}/{spec} >>{log} 2>&1\n\teend $?")
    } else {
        "\teend 0".to_owned()
    };
    format!(
        "\
#!/sbin/openrc-run
# Written by rakitra-helper. Changes here are overwritten.
description=\"{description}\"

depend() {{
\tneed {need}{after}
}}
{guard}
start() {{
\tebegin \"Starting ${{RC_SVCNAME}}\"
\t{LAUNCHER} --podman {SPEC_DIR}/{spec} >>{log} 2>&1
\teend $?
}}

stop() {{
\tebegin \"Stopping ${{RC_SVCNAME}}\"
{stop}
}}
"
    )
}

/// The script of one instance.
pub(crate) fn instance_script(app: &AppName, port: AppPort) -> String {
    script(
        &format!("Rakitra container app {app} on port {port}"),
        &format!("net cgroups {}", keeper_service(app)),
        &openrc::spec_name(app, port),
        app,
        true,
    )
}

/// The script of the app's keeper.
pub(crate) fn keeper_script(app: &AppName) -> String {
    script(
        &format!("Rakitra container keeper of app {app}"),
        "cgroups",
        &format!("{}.json", PodmanCgroup::Keeper.name(app)),
        app,
        false,
    )
}

/// A step that runs `podman` with the app's storage and then `args`.
fn step(places: &Places, args: Vec<String>, ignore_failure: bool) -> PodmanStep {
    PodmanStep {
        args: places.podman_options().into_iter().chain(args).collect(),
        ignore_failure,
    }
}

/// A spec of `app` with no commands yet.
fn spec(
    app: &AppName,
    cgroup: PodmanCgroup,
    places: &Places,
    memory: Option<MemorySize>,
    pids: u32,
) -> PodmanSpec {
    PodmanSpec {
        app: app.clone(),
        cgroup,
        memory,
        cpu_percent: None,
        pids,
        home: places.base.display().to_string(),
        env_file: false,
        start: Vec::new(),
        stop: Vec::new(),
    }
}

/// What the launcher reads to start and stop the instance `unit` describes.
pub(crate) fn instance_spec(unit: &ContainerUnitSpec, places: &Places) -> PodmanSpec {
    let (start, stop) = containers::openrc_commands(unit, places);
    let steps = |commands: Vec<(Vec<String>, bool)>| {
        commands
            .into_iter()
            .map(|(args, ignore)| step(places, args, ignore))
            .collect()
    };
    PodmanSpec {
        cpu_percent: unit.cpu.map(|cpu| u32::from(cpu.percent())),
        env_file: true,
        start: steps(start),
        stop: steps(stop),
        ..spec(
            &unit.app,
            PodmanCgroup::Instance(unit.port),
            places,
            unit.memory,
            containers::INSTANCE_TASKS_MAX,
        )
    }
}

/// Writes `spec` where the launcher reads it, and returns its path.
async fn write_spec<R: Runner>(system: &System<R>, spec: &PodmanSpec) -> Result<PathBuf, Failure> {
    let json = serde_json::to_vec(spec)
        .map_err(|error| Failure::new(HelperFailure::Io, format!("encoding the spec: {error}")))?;
    let dir = system.paths.run_specs.clone();
    let name = format!("{}.json", spec.cgroup.name(&spec.app));
    let path = dir.join(&name);
    blocking(move || {
        openrc::make_private_dir(&dir)?;
        write_atomic(&dir, &name, &json, 0o600)
    })
    .await?;
    Ok(path)
}

/// Writes the script `service` and makes the app's log, closed to everyone
/// but root from its first byte.
async fn write_script<R: Runner>(
    system: &System<R>,
    app: &AppName,
    service: String,
    text: String,
) -> Result<(), Failure> {
    let paths = system.paths.clone();
    let log = format!("{app}.log");
    blocking(move || {
        openrc::make_private_dir(&paths.log_dir)?;
        let log = paths.log_dir.join(log);
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log)
            .map_err(Failure::io_with("making", &log))?;
        write_atomic(&paths.init_d, &service, text.as_bytes(), 0o755)
    })
    .await
}

/// Writes the spec and script of one instance. The spec goes first, so a
/// script never points at a spec that is not there.
pub(crate) async fn write_instance<R: Runner>(
    system: &System<R>,
    unit: &ContainerUnitSpec,
    places: &Places,
) -> Result<(), Failure> {
    write_spec(system, &instance_spec(unit, places)).await?;
    write_script(
        system,
        &unit.app,
        instance_name(&unit.app, unit.port),
        instance_script(&unit.app, unit.port),
    )
    .await
}

/// Writes the keeper of `app` and starts it. Starting one that runs does
/// nothing.
pub(crate) async fn start_keeper<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<(), Failure> {
    let places = Places::of(system, app);
    let mut keeper = spec(app, PodmanCgroup::Keeper, &places, None, SMALL_PIDS);
    keeper.start = vec![step(
        &places,
        vec!["unshare".to_owned(), "/bin/true".to_owned()],
        false,
    )];
    write_spec(system, &keeper).await?;
    let service = keeper_service(app);
    write_script(system, app, service.clone(), keeper_script(app)).await?;
    system
        .runner
        .run(&SystemCommand::new(RC_SERVICE, [service.as_str(), "start"]))
        .await
        .map_err(|error| Failure::run("starting the container keeper", &error))
}

/// Stops the keeper of `app`, ends its pause process, and removes it, if it
/// has one.
pub(crate) async fn remove_keeper<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<(), Failure> {
    debug_assert_eq!(system.init, Init::OpenRc);
    let service = keeper_service(app);
    let script = system.paths.init_d.join(&service);
    if script.symlink_metadata().is_err() {
        return Ok(());
    }
    system
        .runner
        .run(&SystemCommand::new(RC_SERVICE, [service.as_str(), "stop"]))
        .await
        .map_err(|error| Failure::run("stopping the container keeper", &error))?;
    let name = PodmanCgroup::Keeper.name(app);
    crate::job::kill_at(system.paths.cgroup.join(&name)).await?;
    let spec = system.paths.run_specs.join(format!("{name}.json"));
    blocking(move || {
        remove_if_present(&script)?;
        remove_if_present(&spec)
    })
    .await
}

/// The command that runs `podman` with `args` as the app's user, in the
/// app's build cgroup, for at most `limit`. The caller kills that cgroup
/// afterwards, with [`crate::job::kill`].
pub(crate) async fn task<R: Runner>(
    system: &System<R>,
    app: &AppName,
    places: &Places,
    args: Vec<String>,
    memory: u64,
    pids: u32,
    limit: Duration,
) -> Result<SystemCommand, Failure> {
    let mut run = spec(
        app,
        PodmanCgroup::Task,
        places,
        MemorySize::try_from(memory).ok(),
        pids,
    );
    run.start = vec![step(places, args, false)];
    let path = write_spec(system, &run).await?;
    Ok(SystemCommand::new(
        LAUNCHER,
        ["--podman".to_owned(), path.display().to_string()],
    )
    .with_timeout(limit))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::ContainerEngine;
    use rakitra_ipc::helper::{ContainerRun, HelperRequest, HelperResponse};

    use super::*;
    use crate::system::tests::{Fixture, app, port, tolerated, user_line};

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// An `OpenRC` server with Podman and the app's user.
    fn ready() -> Fixture {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;
        std::fs::create_dir(&fixture.system.paths.init_d).unwrap();
        std::fs::create_dir(&fixture.system.paths.runlevel).unwrap();
        std::fs::write(&fixture.system.paths.podman, "").unwrap();
        fixture.passwd(&user_line("rakitra app web"));
        for ids in [&fixture.system.paths.subuid, &fixture.system.paths.subgid] {
            std::fs::write(ids, "rk-web:100000:65536\n").unwrap();
        }
        fixture
    }

    fn unit() -> ContainerUnitSpec {
        ContainerUnitSpec {
            app: app(),
            engine: ContainerEngine::Podman,
            port: port(),
            release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            run: ContainerRun::Image(format!("docker.io/library/nginx@{DIGEST}").parse().unwrap()),
            container_port: "80".parse().unwrap(),
            memory: Some("128M".parse().unwrap()),
            cpu: Some("50%".parse().unwrap()),
            env: vec!["DATABASE_URL".parse().unwrap()].try_into().unwrap(),
            writable_root: false,
            capabilities: std::collections::BTreeSet::new(),
        }
    }

    fn read_spec(fixture: &Fixture, file: &str) -> PodmanSpec {
        let path = fixture.system.paths.run_specs.join(file);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn an_instance_needs_its_keeper_and_stops_through_the_launcher() {
        let text = instance_script(&app(), port());

        assert!(text.contains("need net cgroups rakitra-ctr-web\n\tafter rakitra-connections"));
        assert!(text.contains("connections.d/web"));
        assert!(text.contains(
            "rakitra-run --podman /etc/rakitra/run/web--20001.json >>/var/log/rakitra/web.log"
        ));
        assert!(text.contains("--podman --stop /etc/rakitra/run/web--20001.json"));
        assert!(!keeper_script(&app()).contains("--stop"));
    }

    #[tokio::test]
    async fn an_instance_runs_detached_and_restarts_without_a_supervisor() {
        let fixture = ready();

        let answer = fixture
            .ask(HelperRequest::WriteContainerUnit { spec: unit() })
            .await;

        assert_eq!(answer, HelperResponse::Done);
        let spec = read_spec(&fixture, "web--20001.json");
        assert_eq!(spec.cgroup, PodmanCgroup::Instance(port()));
        assert_eq!(spec.cpu_percent, Some(50));
        assert!(spec.env_file);
        let [run] = spec.start.as_slice() else {
            panic!("{:?}", spec.start);
        };
        for wanted in [
            "run",
            "--detach",
            "--restart=on-failure",
            "--log-driver=k8s-file",
            "--network=pasta:--no-map-gw",
            "--publish=127.0.0.1:20001:80",
            "--env=DATABASE_URL",
            "--env=RAKITRA_CONNECT_*",
        ] {
            assert!(run.args.iter().any(|arg| arg == wanted), "{wanted}");
        }
        assert!(!run.args.iter().any(|arg| arg == "--rm"));
        assert!(spec.stop.iter().all(|step| step.ignore_failure));
        assert_eq!(
            read_spec(&fixture, "ctr-web.json").cgroup,
            PodmanCgroup::Keeper
        );
        assert!(
            fixture
                .system
                .paths
                .init_d
                .join("rakitra-ctr-web")
                .is_file()
        );
        assert!(
            fixture
                .system
                .paths
                .init_d
                .join("rakitra-web--20001")
                .is_file()
        );
        assert_eq!(fixture.ran(), ["/sbin/rc-service rakitra-ctr-web start"]);
    }

    #[tokio::test]
    async fn a_short_run_gets_a_spec_of_the_build_cgroup() {
        let fixture = ready();
        let places = Places::of(&fixture.system, &app());

        let command = task(
            &fixture.system,
            &app(),
            &places,
            vec!["images".to_owned()],
            256 << 20,
            SMALL_PIDS,
            Duration::from_secs(60),
        )
        .await
        .unwrap();

        assert_eq!(command.program, LAUNCHER);
        assert_eq!(command.timeout, Some(Duration::from_secs(60)));
        let spec = read_spec(&fixture, "build-web.json");
        assert_eq!(
            spec.start[0].args.last().map(String::as_str),
            Some("images")
        );
        assert!(!spec.env_file);
    }

    #[tokio::test]
    async fn a_keeper_is_removed_with_its_spec_and_only_if_there() {
        let fixture = ready();
        remove_keeper(&fixture.system, &app()).await.unwrap();
        assert_eq!(fixture.ran().len(), 0);
        start_keeper(&fixture.system, &app()).await.unwrap();

        remove_keeper(&fixture.system, &app()).await.unwrap();

        assert!(!fixture.system.paths.init_d.join("rakitra-ctr-web").exists());
        assert!(!fixture.system.paths.run_specs.join("ctr-web.json").exists());
    }

    #[tokio::test]
    async fn a_unit_without_systemd_survives_no_failed_command() {
        let survived =
            tolerated(ready, || HelperRequest::WriteContainerUnit { spec: unit() }).await;

        assert_eq!(survived, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_release_without_systemd_survives_no_failed_command() {
        let engine = ContainerEngine::Podman;
        let stored = || {
            let fixture = ready();
            let base = Places::of(&fixture.system, &app()).base;
            std::fs::create_dir_all(base.join("storage")).unwrap();
            fixture.runner().print_next(
                "images",
                format!("{} {DIGEST} docker.io/library/nginx\n", "c".repeat(64)),
            );
            fixture
        };

        let cases = [
            (
                "pull",
                tolerated(ready, || HelperRequest::PullImage {
                    app: app(),
                    engine,
                    image: "docker.io/library/nginx:1.27".parse().unwrap(),
                    memory: "384M".parse().unwrap(),
                })
                .await,
            ),
            (
                "remove images",
                tolerated(stored, || HelperRequest::RemoveImages {
                    app: app(),
                    engine,
                    keep: Vec::new().try_into().unwrap(),
                })
                .await,
            ),
        ];

        for (case, survived) in cases {
            assert_eq!(survived, Vec::<String>::new(), "{case}");
        }
    }
}
