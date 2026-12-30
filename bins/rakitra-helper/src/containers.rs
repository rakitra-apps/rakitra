//! Container apps: their storage, their keeper unit and their images
//! (ADR 0045, amendment 1.3).
//!
//! Podman runs as `rk-<app>`, without root and without a service of its
//! own. Everything it stores is in `containers/` under the app's data
//! directory, and its runtime state is in `/run/rakitra-containers/<app>`.
//!
//! Rootless Podman holds its user namespace and mounts in a "pause" process,
//! which lives in the mount namespace of the first unit that ran `podman`.
//! The keeper unit, `rakitra-ctr-<app>.service`, is that first unit: it
//! stays active while the app's instances come and go.
//!
//! An image is pulled and removed in a transient unit of the app's user,
//! with the build slot held, so no two of them run at once.
//!
//! With `OpenRC` there are no units: [`crate::container_openrc`] has what
//! takes their place.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rakitra_core::{
    AppName, AppPort, ContainerEngine, ImageDigest, ImageRef, MemorySize, PinnedImage, Service,
    Services,
};
use rakitra_ipc::helper::{
    CONTAINER_RUN_ROOT, ContainerRun, ContainerUnitSpec, HelperFailure, PULL_TIME_LIMIT,
    SHORT_CONTAINER_RUN_ROOT, container_run_root, log_pipe_name, unit_name,
};

use crate::app_dirs::{self, Ids};
use crate::build::{self, Slot};
use crate::connections;
use crate::manager::Init;
use crate::runner::{Line, OutputLimits, PODMAN, Runner, SYSTEMCTL, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name, write_atomic};
use crate::unit::{APP_LOG_FIELD, CONNECT_DIR, ENV_DIR, exec_word, reload, systemctl};
use crate::{container_openrc, docker, subids, users};

/// The directory under `/run` that holds the runtime state of every
/// container app.
pub(crate) const RUN_DIR: &str = "rakitra-containers";

/// The directory under the app's data directory that Podman stores in.
pub(crate) const STORAGE_DIR: &str = "containers";

/// The most processes and threads a pull may have.
const TASKS_MAX: u32 = 256;

/// The memory of the short runs that only read or remove images.
const SMALL_MEMORY: u64 = 256 << 20;

/// How long reading or removing images may take.
const SMALL_TIME_LIMIT: Duration = Duration::from_secs(60);

/// How long `systemd-run` may take beyond the unit's own limit.
const GRACE: Duration = Duration::from_secs(60);

/// How long systemd gives a run to stop once its time is up.
const STOP_TIMEOUT_SEC: u32 = 15;

/// How much of a program's output is read: room for over a thousand images.
const OUTPUT: OutputLimits = OutputLimits {
    total: 256 * 1024,
    line: 1024,
};

/// The first systemd that runs a user namespace under the full sandbox. On
/// older ones these lines stop Podman from starting.
const FULL_SANDBOX_SYSTEMD: u32 = 255;

/// The sandbox of every unit that runs `podman`, on every systemd.
const SANDBOX: &[&str] = &[
    "PrivateTmp=yes",
    "RestrictNamespaces=user mnt pid net ipc uts cgroup",
    "DevicePolicy=closed",
    "DeviceAllow=/dev/net/tun rw",
    "CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SYS_ADMIN CAP_DAC_OVERRIDE",
];

/// What [`FULL_SANDBOX_SYSTEMD`] and later add, besides `ReadWritePaths=`.
const FULL_SANDBOX: &[&str] = &[
    "ProtectSystem=strict",
    "ProtectKernelModules=yes",
    "ProtectClock=yes",
    "RestrictRealtime=yes",
    "LockPersonality=yes",
    "SystemCallArchitectures=native",
    "SystemCallFilter=~@obsolete @raw-io @reboot @swap @clock @module @cpu-emulation @debug",
];

/// The name of the keeper unit of `app`.
pub(crate) fn keeper_unit_name(app: &AppName) -> String {
    format!("rakitra-ctr-{app}.service")
}

/// The runtime directory of `app`, under `root` or, for a long name, beside
/// it.
fn run_dir(root: &Path, app: &AppName) -> PathBuf {
    if container_run_root(app) == CONTAINER_RUN_ROOT {
        root.join(app.as_str())
    } else {
        root.with_file_name(short_run_name()).join(app.as_str())
    }
}

/// [`SHORT_CONTAINER_RUN_ROOT`] as `RuntimeDirectory=` takes it.
fn short_run_name() -> &'static str {
    SHORT_CONTAINER_RUN_ROOT.trim_start_matches("/run/")
}

/// Where one container app keeps its things.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Places {
    /// Podman's storage, and the working directory of its units.
    pub(crate) base: PathBuf,
    /// Its runtime state, made and removed by systemd.
    pub(crate) run: PathBuf,
    /// The connection ports on the host's loopback the container is shown
    /// (ADR 0049); empty for an app without such a connection.
    pub(crate) host_ports: Vec<u16>,
}

impl Places {
    pub(crate) fn of<R>(system: &System<R>, app: &AppName) -> Self {
        Self {
            base: system.paths.app_data.join(app.as_str()).join(STORAGE_DIR),
            run: run_dir(&system.paths.container_run, app),
            host_ports: Vec::new(),
        }
    }

    /// The options every `podman` of the app gets, before its command.
    pub(crate) fn podman_options(&self) -> [String; 6] {
        let (base, run) = (self.base.display(), self.run.display());
        [
            format!("--root={base}/storage"),
            format!("--runroot={run}/runroot"),
            format!("--tmpdir={run}/tmp"),
            "--cgroup-manager=cgroupfs".to_owned(),
            "--storage-driver=overlay".to_owned(),
            "--events-backend=none".to_owned(),
        ]
    }

    /// The `HOME` and `XDG_RUNTIME_DIR` of the app's `podman`.
    pub(crate) fn environment(&self) -> [String; 2] {
        [
            format!("HOME={}", self.base.display()),
            format!("XDG_RUNTIME_DIR={}", self.run.display()),
        ]
    }

    /// The sandbox lines of a unit that runs `podman` under systemd
    /// `version`.
    pub(crate) fn sandbox(&self, version: u32) -> Vec<String> {
        let mut lines: Vec<String> = SANDBOX.iter().map(|line| (*line).to_owned()).collect();
        if version >= FULL_SANDBOX_SYSTEMD {
            lines.extend(FULL_SANDBOX.iter().map(|line| (*line).to_owned()));
            lines.push(format!(
                "ReadWritePaths={} {}",
                self.base.display(),
                self.run.display()
            ));
        }
        lines
    }
}

/// Refuses when the server cannot run containers: they need Podman.
pub(crate) fn require_podman<R>(system: &System<R>) -> Result<(), Failure> {
    if !system.paths.podman.is_file() {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            format!(
                "{} is missing: install Podman to run container apps",
                system.paths.podman.display()
            ),
        ));
    }
    Ok(())
}

/// The lines `command` prints.
pub(crate) async fn output<R: Runner>(
    system: &System<R>,
    command: &SystemCommand,
    what: &str,
) -> Result<Vec<String>, Failure> {
    let mut lines = Vec::new();
    system
        .runner
        .read_lines(command, OUTPUT, |line| {
            // A line too long is none this module asks for.
            if let Line::Whole(bytes) = line {
                lines.push(String::from_utf8_lossy(bytes).into_owned());
            }
            ControlFlow::Continue(())
        })
        .await
        .map_err(|error| Failure::run(what, &error))?;
    Ok(lines)
}

/// The version of the running systemd, from `systemctl --version`.
pub(crate) async fn systemd_version<R: Runner>(system: &System<R>) -> Result<u32, Failure> {
    let command = SystemCommand::new(SYSTEMCTL, ["--version"]);
    let lines = output(system, &command, "reading the version of systemd").await?;
    lines
        .first()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|word| {
            word.split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|number| number.parse().ok())
        })
        .ok_or_else(|| {
            Failure::new(
                HelperFailure::CommandFailed,
                "systemctl --version did not say the version",
            )
        })
}

/// The text of the keeper unit of `app`.
fn render_keeper(app: &AppName, places: &Places, version: u32) -> String {
    let user = user_name(app);
    let [home, runtime] = places.environment();
    let run_dir = if container_run_root(app) == CONTAINER_RUN_ROOT {
        RUN_DIR
    } else {
        short_run_name()
    };
    let base = places.base.display();
    let options = places.podman_options().join(" ");
    let sandbox = places.sandbox(version).join("\n");
    format!(
        "# Written by rakitra-helper (ADR 0045). Do not edit.\n\
         [Unit]\n\
         Description=Rakitra container keeper of app {app}\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         RemainAfterExit=yes\n\
         User={user}\n\
         Group={user}\n\
         Delegate=yes\n\
         Environment={home}\n\
         Environment={runtime}\n\
         RuntimeDirectory={run_dir}/{app}\n\
         RuntimeDirectoryMode=0700\n\
         RuntimeDirectoryPreserve=restart\n\
         WorkingDirectory={base}\n\
         ExecStart={PODMAN} {options} unshare /bin/true\n\
         {sandbox}\n"
    )
}

/// Writes the keeper unit of `app`, when it changed, and starts it.
pub(crate) async fn start_keeper<R: Runner>(
    system: &System<R>,
    app: &AppName,
    version: u32,
) -> Result<(), Failure> {
    if system.init == Init::OpenRc {
        return container_openrc::start_keeper(system, app).await;
    }
    let dir = system.paths.units.clone();
    let name = keeper_unit_name(app);
    let text = render_keeper(app, &Places::of(system, app), version);
    let file = name.clone();
    let changed = blocking(move || {
        let path = dir.join(&file);
        if std::fs::read(&path).is_ok_and(|old| old == text.as_bytes()) {
            return Ok(false);
        }
        write_atomic(&dir, &file, text.as_bytes(), 0o644)?;
        Ok(true)
    })
    .await?;
    if changed {
        reload(system).await?;
    }
    system
        .runner
        .run(&systemctl(["start", "--", &name]))
        .await
        .map_err(|error| Failure::run("starting the container keeper", &error))
}

/// Stops the keeper unit of `app` and removes it, if it has one. Stopping it
/// ends the pause process and releases its mounts.
pub(crate) async fn remove_keeper<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<(), Failure> {
    if system.init == Init::OpenRc {
        return container_openrc::remove_keeper(system, app).await;
    }
    let name = keeper_unit_name(app);
    let path = system.paths.units.join(&name);
    if path.symlink_metadata().is_err() {
        return Ok(());
    }
    system
        .runner
        .run(&systemctl(["stop", "--", &name]))
        .await
        .map_err(|error| Failure::run("stopping the container keeper", &error))?;
    blocking(move || match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::io("removing", &path, &error)),
    })
    .await?;
    reload(system).await
}

/// The most processes and threads of an instance, `conmon` and the network
/// helpers included.
pub(crate) const INSTANCE_TASKS_MAX: u32 = 512;

/// The most processes the container itself may have.
const CONTAINER_PIDS: u32 = 128;

/// The name Podman knows one instance by.
fn container_name(app: &AppName, port: AppPort) -> String {
    format!("rakitra-{app}-{port}")
}

/// What every container of an instance gets and may do, `--read-only`
/// included unless the owner relaxed it.
pub(crate) fn confinement(spec: &ContainerUnitSpec) -> Vec<String> {
    let mut args = vec!["--cap-drop=all".to_owned()];
    args.extend(
        spec.capabilities
            .iter()
            .map(|capability| format!("--cap-add={}", capability.as_str())),
    );
    args.push("--security-opt=no-new-privileges".to_owned());
    if !spec.writable_root {
        args.push("--read-only".to_owned());
    }
    args.push("--tmpfs=/tmp".to_owned());
    args
}

/// Passes the variables of the app's connections into its containers.
const CONNECT_ENV: &str = "--env=RAKITRA_CONNECT_*";

/// The network of a container without a way to the host's loopback:
/// `slirp4netns` with systemd, `pasta` with `OpenRC`, where Alpine has no
/// `slirp4netns`.
pub(crate) const fn network_flag(init: Init) -> &'static str {
    match init {
        Init::Systemd => "--network=slirp4netns:allow_host_loopback=false",
        Init::OpenRc => "--network=pasta:--no-map-gw",
    }
}

/// The network of an instance that has a connection through the host's
/// loopback.
pub(crate) const OPEN_LOOPBACK: &str = "--network=slirp4netns:allow_host_loopback=true";

/// The network of an instance: its own, with one port published on the
/// host's loopback and no way to it, unless it has a connection through it.
/// The rules of the helper then keep it to the declared ports (ADR 0049).
fn network(spec: &ContainerUnitSpec, places: &Places, init: Init) -> [String; 2] {
    let flag = match init {
        _ if places.host_ports.is_empty() => network_flag(init).to_owned(),
        Init::Systemd => OPEN_LOOPBACK.to_owned(),
        Init::OpenRc => {
            places
                .host_ports
                .iter()
                .fold(network_flag(init).to_owned(), |mut flag, port| {
                    let _ = write!(flag, ",-T,{port}");
                    flag
                })
        }
    };
    [
        flag,
        format!("--publish=127.0.0.1:{}:{}", spec.port, spec.container_port),
    ]
}

/// Where the output of a container goes: the journal with systemd, the pipe
/// that `rakitra-run` copies into the app's log with `OpenRC`.
fn log_args(spec: &ContainerUnitSpec, places: &Places, init: Init) -> Vec<String> {
    match init {
        Init::Systemd => vec!["--log-driver=journald".to_owned()],
        Init::OpenRc => vec![
            "--log-driver=k8s-file".to_owned(),
            format!(
                "--log-opt=path={}",
                places.run.join(log_pipe_name(spec.port)).display()
            ),
        ],
    }
}

/// The `podman run` arguments of one instance of one image. With `OpenRC`
/// Podman restarts it itself, so it cannot remove it when it ends.
fn run_args(
    spec: &ContainerUnitSpec,
    image: &PinnedImage,
    places: &Places,
    init: Init,
) -> Vec<String> {
    let name = container_name(&spec.app, spec.port);
    let pid_file = places.run.join(format!("{}.pid", spec.port));
    let mut args = vec![
        "run".to_owned(),
        "--detach".to_owned(),
        match init {
            Init::Systemd => "--rm".to_owned(),
            Init::OpenRc => "--restart=on-failure".to_owned(),
        },
        "--replace".to_owned(),
        format!("--name={name}"),
        format!("--conmon-pidfile={}", pid_file.display()),
        format!("--label=io.rakitra.release={}", spec.release),
        "--init".to_owned(),
        "--pull=never".to_owned(),
        "--cgroups=split".to_owned(),
    ];
    args.extend(log_args(spec, places, init));
    args.extend(network(spec, places, init));
    args.extend(confinement(spec));
    args.push(format!("--pids-limit={CONTAINER_PIDS}"));
    args.push(format!("--env=PORT={}", spec.container_port));
    // A name alone: the value comes from the unit's environment, so it is
    // never written into the unit or shown in a list of processes.
    args.extend(
        spec.env
            .as_slice()
            .iter()
            .map(|name| format!("--env={name}")),
    );
    args.push(CONNECT_ENV.to_owned());
    args.push(image.as_str().to_owned());
    args
}

/// The `podman pod create` arguments of one instance of a Compose app.
fn pod_args(
    spec: &ContainerUnitSpec,
    services: &Services<PinnedImage>,
    places: &Places,
    init: Init,
) -> Vec<String> {
    let pod = container_name(&spec.app, spec.port);
    let pid_file = places.run.join(format!("{}.pid", spec.port));
    let mut args = vec![
        "pod".to_owned(),
        "create".to_owned(),
        format!("--name={pod}"),
        // Named after the pod, so a build does not take it for one of its
        // leftovers. No service name can make this one.
        format!("--infra-name={pod}_infra"),
        format!("--infra-conmon-pidfile={}", pid_file.display()),
    ];
    args.extend(network(spec, places, init));
    args.extend(
        services
            .as_slice()
            .iter()
            .map(|service| format!("--add-host={}:127.0.0.1", service.name.as_str())),
    );
    args
}

/// The `podman create` arguments of one service in the pod.
///
/// The containers stay in the unit's own cgroup, which holds the limits:
/// with a cgroup each, restarts fail on some systems (ADR 0046).
fn service_args(
    spec: &ContainerUnitSpec,
    service: &Service<PinnedImage>,
    places: &Places,
    init: Init,
) -> Vec<String> {
    let pod = container_name(&spec.app, spec.port);
    let mut args = vec![
        "create".to_owned(),
        format!("--pod={pod}"),
        format!("--name={pod}-{}", service.name.as_str()),
        format!("--label=io.rakitra.release={}", spec.release),
        "--init".to_owned(),
        "--pull=never".to_owned(),
        "--cgroups=disabled".to_owned(),
        "--restart=on-failure".to_owned(),
    ];
    args.extend(log_args(spec, places, init));
    args.extend(confinement(spec));
    // A volume the image declares and the file does not name is gone with
    // the container, not left behind without a name.
    args.push("--image-volume=tmpfs".to_owned());
    args.extend(service.volumes.iter().map(|mount| {
        let mode = if mount.read_only { ":ro" } else { "" };
        format!(
            "--volume={}:{}{mode}",
            mount.volume.as_str(),
            mount.path.as_str()
        )
    }));
    args.extend(service.env.iter().map(|var| match &var.value {
        Some(value) => format!("--env={}={}", var.name, value.as_str()),
        None if var.name.as_str() == "PORT" => format!("--env=PORT={}", spec.container_port),
        None => format!("--env={}", var.name),
    }));
    args.push(CONNECT_ENV.to_owned());
    args.push(service.image.as_str().to_owned());
    args.extend(service.command.iter().map(|arg| arg.as_str().to_owned()));
    args
}

/// The lines of a unit that start and stop an instance.
struct Commands {
    before: String,
    start: String,
    stop: String,
    remove: String,
    /// What the unit does when the kernel kills one of its processes.
    oom: &'static str,
    start_seconds: u32,
}

/// The `podman` commands, each with whether it may fail, that start and that
/// stop the instance `spec` describes on `OpenRC`.
#[expect(
    clippy::type_complexity,
    reason = "two lists of arguments, used in one place"
)]
pub(crate) fn openrc_commands(
    spec: &ContainerUnitSpec,
    places: &Places,
) -> (Vec<(Vec<String>, bool)>, Vec<(Vec<String>, bool)>) {
    let init = Init::OpenRc;
    let name = container_name(&spec.app, spec.port);
    let words =
        |words: &[&str]| -> Vec<String> { words.iter().map(|word| (*word).to_owned()).collect() };
    match &spec.run {
        ContainerRun::Image(image) => (
            vec![(run_args(spec, image, places, init), false)],
            vec![
                (words(&["stop", "--ignore", "--time=10", &name]), true),
                (words(&["rm", "--ignore", "--force", &name]), true),
            ],
        ),
        ContainerRun::Services(services) => {
            let remove = words(&["pod", "rm", "--ignore", "--force", &name]);
            // A pod left behind, by a crash of the server, is removed first.
            let mut start = vec![
                (remove.clone(), true),
                (pod_args(spec, services, places, init), false),
            ];
            start.extend(
                services
                    .as_slice()
                    .iter()
                    .map(|service| (service_args(spec, service, places, init), false)),
            );
            start.push((words(&["pod", "start", &name]), false));
            let stop = vec![
                (
                    words(&["pod", "stop", "--ignore", "--time=10", &name]),
                    true,
                ),
                (remove, true),
            ];
            (start, stop)
        }
    }
}

/// The commands of the instance `spec` describes.
fn commands(spec: &ContainerUnitSpec, places: &Places) -> Commands {
    let name = container_name(&spec.app, spec.port);
    // Every argument is quoted, so none can become two, or a specifier.
    let podman = |args: Vec<String>| {
        places
            .podman_options()
            .into_iter()
            .chain(args)
            .fold(PODMAN.to_owned(), |mut line, word| {
                line.push(' ');
                line.push_str(&exec_word(&word));
                line
            })
    };
    let words = |words: &[&str]| podman(words.iter().map(|word| (*word).to_owned()).collect());
    match &spec.run {
        ContainerRun::Image(image) => Commands {
            before: String::new(),
            start: podman(run_args(spec, image, places, Init::Systemd)),
            stop: words(&["stop", "--ignore", "--time=10", &name]),
            remove: words(&["rm", "--ignore", "--force", &name]),
            oom: "",
            start_seconds: 60,
        },
        ContainerRun::Services(services) => {
            let remove = words(&["pod", "rm", "--ignore", "--force", &name]);
            // A pod left behind, by a crash of the server, is removed first.
            let mut before = format!("ExecStartPre=-{remove}\n");
            let create = podman(pod_args(spec, services, places, Init::Systemd));
            let _ = writeln!(before, "ExecStartPre={create}");
            for service in services.as_slice() {
                let create = podman(service_args(spec, service, places, Init::Systemd));
                let _ = writeln!(before, "ExecStartPre={create}");
            }
            Commands {
                before,
                start: words(&["pod", "start", &name]),
                stop: words(&["pod", "stop", "--ignore", "--time=10", &name]),
                remove,
                // Podman restarts the one service that was killed.
                oom: "OOMPolicy=continue\n",
                start_seconds: 120,
            }
        }
    }
}

/// The text of the unit of one instance.
pub(crate) fn render_instance(spec: &ContainerUnitSpec, places: &Places, version: u32) -> String {
    let app = &spec.app;
    let port = spec.port;
    let user = user_name(app);
    let keeper = keeper_unit_name(app);
    let [home, runtime] = places.environment();
    let base = places.base.display();
    let pid_file = places.run.join(format!("{port}.pid"));
    let pid_file = pid_file.display();
    let Commands {
        before,
        start,
        stop,
        remove,
        oom,
        start_seconds,
    } = commands(spec, places);
    let mut limits = String::new();
    if let Some(memory) = spec.memory {
        let _ = writeln!(limits, "MemoryMax={}", memory.bytes());
    }
    if let Some(cpu) = spec.cpu {
        let _ = writeln!(limits, "CPUQuota={}%", cpu.percent());
    }
    let sandbox = places.sandbox(version).join("\n");
    format!(
        "# Written by rakitra-helper. Changes here are overwritten.\n\
         [Unit]\n\
         Description=Rakitra app {app} on port {port}\n\
         Requires={keeper}\n\
         After=network.target {keeper}\n\
         \n\
         [Service]\n\
         Type=forking\n\
         User={user}\n\
         Group={user}\n\
         Delegate=yes\n\
         PIDFile={pid_file}\n\
         Environment={home}\n\
         Environment={runtime}\n\
         EnvironmentFile={ENV_DIR}/{app}.env\n\
         EnvironmentFile=-{CONNECT_DIR}/{app}.env\n\
         WorkingDirectory={base}\n\
         {before}\
         ExecStart={start}\n\
         ExecStop={stop}\n\
         ExecStopPost={remove}\n\
         {oom}\
         TimeoutStartSec={start_seconds}\n\
         TimeoutStopSec=30\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         SuccessExitStatus=143\n\
         UMask=0077\n\
         LogExtraFields={APP_LOG_FIELD}={app}\n\
         {limits}TasksMax={INSTANCE_TASKS_MAX}\n\
         {sandbox}\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// Writes the unit of one instance of a container app and reloads systemd.
pub(crate) async fn write_unit<R: Runner>(
    system: &System<R>,
    spec: &ContainerUnitSpec,
) -> Result<(), Failure> {
    let app = &spec.app;
    let user = users::require_ours(system, app).await?;
    if spec.engine == ContainerEngine::Docker {
        return docker::write_unit(system, spec, user).await;
    }
    require_podman(system)?;
    app_dirs::prepare_private(system, app, user, STORAGE_DIR).await?;
    let version = version(system).await?;
    // The instance requires the keeper, which may not be there yet.
    start_keeper(system, app, version).await?;
    let mut places = Places::of(system, app);
    places.host_ports = connections::loopback_ports(system, app).await?;
    if system.init == Init::OpenRc {
        return container_openrc::write_instance(system, spec, &places).await;
    }
    let dir = system.paths.units.clone();
    let name = unit_name(app, spec.port);
    let text = render_instance(spec, &places, version);
    blocking(move || write_atomic(&dir, &name, text.as_bytes(), 0o644)).await?;
    reload(system).await
}

/// The version of systemd, which shapes the sandbox of the units. `OpenRC`
/// has neither.
async fn version<R: Runner>(system: &System<R>) -> Result<u32, Failure> {
    match system.init {
        Init::Systemd => systemd_version(system).await,
        Init::OpenRc => Ok(0),
    }
}

/// Everything a run of the app's `podman` needs, once set up.
pub(crate) struct Podman<'a, R> {
    system: &'a System<R>,
    app: &'a AppName,
    pub(crate) places: Places,
    pub(crate) version: u32,
}

impl<'a, R: Runner> Podman<'a, R> {
    /// Makes the app's storage and starts its keeper. The caller holds the
    /// build slot.
    pub(crate) async fn set_up(
        system: &'a System<R>,
        app: &'a AppName,
        user: Ids,
        slot: &Slot<'_>,
    ) -> Result<Self, Failure> {
        build::stop_builds(system, slot).await?;
        app_dirs::prepare_private(system, app, user, STORAGE_DIR).await?;
        let version = version(system).await?;
        start_keeper(system, app, version).await?;
        Ok(Self {
            system,
            app,
            places: Places::of(system, app),
            version,
        })
    }

    /// The command that runs `podman` with `args` as the app's user. It
    /// takes the name of the app's build unit or cgroup, so
    /// [`build::stop_builds`] stops one left behind. The caller calls
    /// [`Self::finish`] once it ran.
    pub(crate) async fn command(
        &self,
        args: &[&str],
        memory: u64,
        limit: Duration,
    ) -> Result<SystemCommand, Failure> {
        if self.system.init == Init::OpenRc {
            let args = args.iter().map(|arg| (*arg).to_owned()).collect();
            return container_openrc::task(
                self.system,
                self.app,
                &self.places,
                args,
                memory,
                container_openrc::SMALL_PIDS,
                limit,
            )
            .await;
        }
        Ok(transient(
            &user_name(self.app),
            &self.places,
            self.version,
            &build::unit_name(self.app),
            args,
            memory,
            limit,
        ))
    }

    /// Kills what a run left behind. A transient unit does that by itself.
    pub(crate) async fn finish(&self) -> Result<(), Failure> {
        match self.system.init {
            Init::Systemd => Ok(()),
            Init::OpenRc => crate::job::kill(self.system, self.app).await,
        }
    }

    pub(crate) async fn run(&self, args: &[&str], what: &str) -> Result<(), Failure> {
        let command = self.command(args, SMALL_MEMORY, SMALL_TIME_LIMIT).await?;
        let outcome = self.system.runner.run(&command).await;
        self.finish().await?;
        outcome.map_err(|error| Failure::run(what, &error))
    }

    pub(crate) async fn read(&self, args: &[&str], what: &str) -> Result<Vec<String>, Failure> {
        let command = self.command(args, SMALL_MEMORY, SMALL_TIME_LIMIT).await?;
        let lines = output(self.system, &command, what).await;
        self.finish().await?;
        lines
    }
}

/// The transient unit that runs `podman` with `args` as `user`.
pub(crate) fn transient(
    user: &str,
    places: &Places,
    version: u32,
    unit: &str,
    args: &[&str],
    memory: u64,
    limit: Duration,
) -> SystemCommand {
    transient_to(user, places, version, unit, args, (memory, limit), None)
}

/// A file in place of a stream of a transient unit, opened by systemd before
/// it drops to the unit's user.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Redirect<'a> {
    /// The standard input is read from the file.
    Input(&'a std::path::Path),
    /// The standard output is written to the file.
    Output(&'a std::path::Path),
}

/// [`transient`] with a stream redirected, when there is one.
pub(crate) fn transient_to(
    user: &str,
    places: &Places,
    version: u32,
    unit: &str,
    args: &[&str],
    (memory, limit): (u64, Duration),
    redirect: Option<Redirect<'_>>,
) -> SystemCommand {
    let mut words: Vec<String> = [
        "--quiet",
        "--wait",
        "--collect",
        "--pipe",
        "--no-ask-password",
        "--service-type=exec",
    ]
    .iter()
    .map(|word| (*word).to_owned())
    .collect();
    words.push(format!("--unit={unit}"));
    let mut properties = vec![
        format!("User={user}"),
        format!("Group={user}"),
        "Delegate=yes".to_owned(),
        format!("MemoryMax={memory}"),
        "MemorySwapMax=0".to_owned(),
        format!("TasksMax={TASKS_MAX}"),
        format!("RuntimeMaxSec={}", limit.as_secs()),
        format!("TimeoutStopSec={STOP_TIMEOUT_SEC}"),
        format!("WorkingDirectory={}", places.base.display()),
    ];
    properties.extend(
        places
            .environment()
            .map(|pair| format!("Environment={pair}")),
    );
    properties.extend(places.sandbox(version));
    if let Some(redirect) = redirect {
        // The stream is the file's, not one of the helper's.
        words.retain(|word| word != "--pipe");
        match redirect {
            Redirect::Input(path) => {
                properties.push(format!("StandardInput=file:{}", path.display()));
            }
            // Standard error follows standard output unless told otherwise,
            // and a message in the file would spoil it.
            Redirect::Output(path) => properties.extend([
                format!("StandardOutput=file:{}", path.display()),
                "StandardError=journal".to_owned(),
            ]),
        }
    }
    words.extend(
        properties
            .into_iter()
            .map(|property| format!("--property={property}")),
    );
    words.push("--".to_owned());
    words.push(PODMAN.to_owned());
    words.extend(places.podman_options());
    words.extend(args.iter().map(|arg| (*arg).to_owned()));
    SystemCommand::new(SYSTEMD_RUN, words).with_timeout(limit.saturating_add(GRACE))
}

/// Downloads `image` into the app's storage, using at most `memory`, and
/// answers with its digest.
pub(crate) async fn pull<R: Runner>(
    system: &System<R>,
    app: &AppName,
    engine: ContainerEngine,
    image: &ImageRef,
    memory: MemorySize,
) -> Result<ImageDigest, Failure> {
    let user = users::require_ours(system, app).await?;
    if engine == ContainerEngine::Docker {
        // Docker's own daemon pulls, so no memory limit of ours applies.
        return docker::pull(system, app, image).await;
    }
    require_podman(system)?;
    // Rootless Podman maps the image's users to the app's subordinate IDs.
    subids::allocate(system, app).await?;
    let slot = Slot::take(&system.building, &format!("pulling an image of app {app}"))?;
    let podman = Podman::set_up(system, app, user, &slot).await?;
    let command = podman
        .command(
            &["pull", "--quiet", image.as_str()],
            memory.bytes(),
            PULL_TIME_LIMIT,
        )
        .await?;
    let outcome = system.runner.run(&command).await;
    podman.finish().await?;
    outcome.map_err(|error| Failure::run("podman pull", &error))?;
    // A reference by digest already says which image it is.
    if let Some((_, digest)) = image.as_str().split_once('@') {
        return parse_digest(digest);
    }
    let lines = podman
        .read(
            &[
                "image",
                "inspect",
                "--format",
                "{{.Digest}}",
                image.as_str(),
            ],
            "podman image inspect",
        )
        .await?;
    parse_digest(lines.first().map_or("", String::as_str))
}

pub(crate) fn parse_digest(text: &str) -> Result<ImageDigest, Failure> {
    text.trim().parse().map_err(|_| {
        Failure::new(
            HelperFailure::CommandFailed,
            "podman did not say the digest of the image",
        )
    })
}

/// Whether `text` is an image ID: 64 hex digits, with an optional `sha256:`.
fn is_image_id(text: &str) -> bool {
    let hex = text.strip_prefix("sha256:").unwrap_or(text);
    hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The repositories of the image that holds a pod together. Podman builds or
/// downloads it itself, so no release ever names it.
const PAUSE_REPOSITORIES: [&str; 3] = [
    "localhost/podman-pause",
    "k8s.gcr.io/pause",
    "registry.k8s.io/pause",
];

/// The IDs of the images to remove, from lines of "ID digest repository". An
/// image with several names has several lines: it stays if any of its digests
/// is kept, or if it holds pods together. Fails on a line that is neither, so nothing is removed on output this
/// module does not understand.
fn unwanted(lines: &[String], keep: &[ImageDigest]) -> Result<Vec<String>, Failure> {
    let mut images: BTreeMap<&str, bool> = BTreeMap::new();
    for line in lines {
        let mut words = line.split_whitespace();
        let (Some(id), Some(digest), Some(repository), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(unreadable());
        };
        if !is_image_id(id) {
            return Err(unreadable());
        }
        let kept = keep.iter().any(|kept| kept.to_string() == digest)
            || PAUSE_REPOSITORIES.contains(&repository);
        *images.entry(id).or_insert(false) |= kept;
    }
    Ok(images
        .into_iter()
        .filter(|(_, kept)| !kept)
        .map(|(id, _)| id.to_owned())
        .collect())
}

fn unreadable() -> Failure {
    Failure::new(
        HelperFailure::CommandFailed,
        "podman did not list the images as asked",
    )
}

/// Removes the images of `app`, except those with a digest in `keep`. An
/// app that never stored an image has none.
pub(crate) async fn remove_images<R: Runner>(
    system: &System<R>,
    app: &AppName,
    engine: ContainerEngine,
    keep: &[ImageDigest],
) -> Result<(), Failure> {
    let user = users::require_ours(system, app).await?;
    let keep = if engine == ContainerEngine::Docker {
        docker::remove_images(system, app, keep).await?;
        // Podman is only needed to build: a Docker host may not have it.
        if !system.paths.podman.is_file() {
            return Ok(());
        }
        // Podman only built them: nothing in its storage is run.
        &[]
    } else {
        keep
    };
    require_podman(system)?;
    if !Places::of(system, app).base.join("storage").is_dir() {
        return Ok(());
    }
    let slot = Slot::take(&system.building, &format!("removing images of app {app}"))?;
    let podman = Podman::set_up(system, app, user, &slot).await?;
    let lines = podman
        .read(
            &[
                "images",
                "--all",
                "--no-trunc",
                "--format",
                "{{.Id}} {{.Digest}} {{.Repository}}",
            ],
            "podman images",
        )
        .await?;
    // One image that will not go does not keep the others.
    let mut failed = None;
    for id in unwanted(&lines, keep)? {
        // Its names go first: an ID with two names is not removed.
        let removed = match podman.run(&["untag", &id], "podman untag").await {
            Ok(()) => podman.run(&["rmi", &id], "podman rmi").await,
            Err(failure) => Err(failure),
        };
        if let Err(failure) = removed {
            failed.get_or_insert(failure);
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::sync::atomic::Ordering;

    use rakitra_ipc::helper::{HelperRequest, HelperResponse, ImageKeep};

    use super::*;
    use crate::system::tests::{Fixture, app, tolerated, user_line};

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER: &str = "sha256:abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd";

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn id(digit: char) -> String {
        std::iter::repeat_n(digit, 64).collect()
    }

    /// A server with Podman, systemd 255 and the app's user.
    fn ready() -> Fixture {
        let fixture = Fixture::new();
        std::fs::write(&fixture.system.paths.podman, "").unwrap();
        fixture.passwd(&user_line("rakitra app web"));
        for ids in [&fixture.system.paths.subuid, &fixture.system.paths.subgid] {
            std::fs::write(ids, "rk-web:100000:65536\n").unwrap();
        }
        fixture
            .runner()
            .print_next("--version", "systemd 255 (255.4-1ubuntu8)\n+PAM\n");
        fixture
    }

    fn pull_request(image: &str) -> HelperRequest {
        HelperRequest::PullImage {
            app: app(),
            engine: ContainerEngine::Podman,
            image: image.parse().unwrap(),
            memory: "384M".parse().unwrap(),
        }
    }

    fn remove_request() -> HelperRequest {
        HelperRequest::RemoveImages {
            app: app(),
            engine: ContainerEngine::Podman,
            keep: ImageKeep::try_from(vec![DIGEST.parse().unwrap()]).unwrap(),
        }
    }

    fn store_something(fixture: &Fixture) {
        let base = Places::of(&fixture.system, &app()).base;
        std::fs::create_dir_all(base.join("storage")).unwrap();
        set_mode(base.parent().unwrap(), 0o700);
    }

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    fn pulled() -> HelperResponse {
        HelperResponse::Image {
            digest: DIGEST.parse().unwrap(),
        }
    }

    fn keeper(fixture: &Fixture) -> PathBuf {
        fixture.system.paths.units.join("rakitra-ctr-web.service")
    }

    #[tokio::test]
    async fn an_image_is_pulled_as_the_app_and_its_digest_answered() {
        let fixture = ready();
        fixture
            .runner()
            .print_next("image inspect", format!("{DIGEST}\n"));

        let answer = fixture
            .ask(pull_request("docker.io/library/nginx:1.27"))
            .await;

        assert_eq!(answer, pulled());
        let storage = Places::of(&fixture.system, &app()).base;
        let mode = std::fs::metadata(&storage).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(keeper(&fixture).exists());
        let ran = fixture.ran();
        let pull = ran
            .iter()
            .find(|line| line.contains(" pull --quiet "))
            .unwrap();
        for part in [
            "--unit=rakitra--build-web",
            "--property=User=rk-web",
            "--property=MemoryMax=402653184",
            "--property=RuntimeMaxSec=600",
            "--property=ProtectSystem=strict",
            "--events-backend=none",
        ] {
            assert!(pull.contains(part), "{part}: {pull}");
        }
        assert!(pull.ends_with(" pull --quiet docker.io/library/nginx:1.27"));
        let keeper_starts = ran
            .iter()
            .position(|line| line.ends_with("start -- rakitra-ctr-web.service"))
            .unwrap();
        assert!(keeper_starts < ran.iter().position(|line| line == pull).unwrap());
    }

    #[tokio::test]
    async fn nothing_is_pulled_for_a_user_without_subordinate_ids() {
        let fixture = ready();
        std::fs::write(&fixture.system.paths.subuid, "").unwrap();
        fixture.runner().fail_next("usermod", Some(1));

        assert_eq!(
            fixture.ask(pull_request("docker.io/library/nginx")).await,
            failed(HelperFailure::CommandFailed)
        );
        assert!(!fixture.ran().iter().any(|line| line.contains(" pull ")));
    }

    #[tokio::test]
    async fn a_reference_by_digest_is_answered_without_inspecting() {
        let fixture = ready();

        let answer = fixture
            .ask(pull_request(&format!("docker.io/library/nginx@{DIGEST}")))
            .await;

        assert_eq!(answer, pulled());
        assert!(!fixture.ran().iter().any(|line| line.contains("inspect")));
    }

    #[tokio::test]
    async fn a_pull_that_fails_or_says_nothing_is_a_failure() {
        let fixture = ready();
        fixture.runner().fail_next(" pull --quiet ", Some(125));
        assert_eq!(
            fixture.ask(pull_request("docker.io/library/nginx")).await,
            failed(HelperFailure::CommandFailed)
        );

        for printed in ["", "<none>\n", "sha256:short\n"] {
            let fixture = ready();
            fixture.runner().print_next("image inspect", printed);
            assert_eq!(
                fixture.ask(pull_request("docker.io/library/nginx")).await,
                failed(HelperFailure::CommandFailed),
                "{printed:?}"
            );
        }
    }

    #[tokio::test]
    async fn without_podman_nothing_runs() {
        let fixture = ready();
        std::fs::remove_file(&fixture.system.paths.podman).unwrap();
        for request in [pull_request("docker.io/library/nginx"), remove_request()] {
            assert_eq!(
                fixture.ask(request).await,
                failed(HelperFailure::NotInstalled)
            );
        }
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn only_an_app_of_rakitra_gets_storage() {
        for passwd in ["", &user_line("someone else")] {
            let fixture = ready();
            fixture.passwd(passwd);
            assert_eq!(
                fixture.ask(pull_request("docker.io/library/nginx")).await,
                failed(HelperFailure::NotRakitra)
            );
            assert!(!keeper(&fixture).exists());
        }
    }

    #[tokio::test]
    async fn a_pull_waits_for_the_build_slot() {
        let fixture = ready();
        fixture.system.building.store(true, Ordering::Release);

        assert_eq!(
            fixture.ask(pull_request("docker.io/library/nginx")).await,
            failed(HelperFailure::InUse)
        );
    }

    #[tokio::test]
    async fn a_link_in_place_of_the_storage_is_not_followed() {
        let fixture = ready();
        let target = fixture.dir.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        set_mode(&target, 0o755);
        let data = fixture.system.paths.app_data.join("web");
        std::fs::create_dir(&data).unwrap();
        std::os::unix::fs::symlink(&target, data.join("containers")).unwrap();

        let answer = fixture.ask(pull_request("docker.io/library/nginx")).await;

        assert!(matches!(answer, HelperResponse::Failed { .. }));
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(!keeper(&fixture).exists());
    }

    #[test]
    fn a_long_name_keeps_its_runroot_short_enough_for_podman() {
        let root = Path::new("/run/rakitra-containers");
        for (length, parent) in [
            (18, "/run/rakitra-containers"),
            (19, "/run/rkc"),
            (29, "/run/rkc"),
        ] {
            let app: AppName = "a".repeat(length).parse().unwrap();

            let dir = run_dir(root, &app);

            assert_eq!(dir, Path::new(parent).join(app.as_str()), "{length}");
            assert!(dir.join("runroot").as_os_str().len() <= 50, "{length}");
        }
    }

    #[test]
    fn the_keeper_of_a_long_name_has_systemd_make_the_short_directory() {
        let app: AppName = "a".repeat(29).parse().unwrap();
        let places = Places {
            base: "/var/lib/rakitra-apps/a/containers".into(),
            run: run_dir(Path::new("/run/rakitra-containers"), &app),
            host_ports: Vec::new(),
        };

        let text = render_keeper(&app, &places, 255);

        assert!(text.contains(&format!("\nRuntimeDirectory=rkc/{app}\n")));
        assert!(text.contains(&format!("--runroot=/run/rkc/{app}/runroot ")));
    }

    #[test]
    fn the_keeper_holds_the_namespaces_under_the_sandbox_systemd_allows() {
        let places = Places {
            base: PathBuf::from("/var/lib/rakitra-apps/web/containers"),
            run: PathBuf::from("/run/rakitra-containers/web"),
            host_ports: Vec::new(),
        };
        let old = render_keeper(&app(), &places, 249);
        assert!(old.contains("\nType=oneshot\nRemainAfterExit=yes\nUser=rk-web\n"));
        assert!(old.contains("\nRuntimeDirectory=rakitra-containers/web\n"));
        assert!(old.contains(
            "\nExecStart=/usr/bin/podman \
             --root=/var/lib/rakitra-apps/web/containers/storage \
             --runroot=/run/rakitra-containers/web/runroot \
             --tmpdir=/run/rakitra-containers/web/tmp \
             --cgroup-manager=cgroupfs --storage-driver=overlay \
             --events-backend=none unshare /bin/true\n"
        ));
        assert!(old.contains("\nDevicePolicy=closed\n"));
        assert!(!old.contains("ProtectSystem"));
        assert!(!old.contains("SystemCallFilter"));

        let new = render_keeper(&app(), &places, 255);
        assert!(new.contains("\nProtectSystem=strict\n"));
        assert!(new.ends_with(
            "\nReadWritePaths=/var/lib/rakitra-apps/web/containers /run/rakitra-containers/web\n"
        ));
    }

    #[tokio::test]
    async fn an_unchanged_keeper_is_not_written_again() {
        let fixture = ready();
        start_keeper(&fixture.system, &app(), 255).await.unwrap();
        start_keeper(&fixture.system, &app(), 255).await.unwrap();

        let ran = fixture.ran();
        let reloads = ran.iter().filter(|line| line.ends_with("daemon-reload"));
        assert_eq!(reloads.count(), 1);
    }

    #[tokio::test]
    async fn images_that_are_not_kept_are_removed() {
        let fixture = ready();
        store_something(&fixture);
        let (kept, old, stubborn) = (id('a'), id('b'), id('c'));
        fixture.runner().print_next(
            " images --all ",
            format!(
                "{kept} {OTHER} a\n{kept} {DIGEST} b\n{old} {OTHER} a\n{stubborn} <none> <none>\n"
            ),
        );

        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);

        let ran = fixture.ran().join("\n");
        assert!(!ran.contains(&format!("rmi {kept}")));
        for gone in [old, stubborn] {
            assert!(ran.contains(&format!("untag {gone}")));
            assert!(ran.contains(&format!("rmi {gone}")));
        }
    }

    #[tokio::test]
    async fn an_image_that_will_not_go_does_not_keep_the_others() {
        let fixture = ready();
        store_something(&fixture);
        let (first, second) = (id('a'), id('b'));
        fixture.runner().print_next(
            " images --all ",
            format!("{first} {OTHER} a\n{second} {OTHER} a\n"),
        );
        fixture.runner().fail_next(" rmi ", Some(2));

        assert_eq!(
            fixture.ask(remove_request()).await,
            failed(HelperFailure::CommandFailed)
        );

        assert!(fixture.ran().join("\n").contains(&format!("rmi {second}")));
    }

    #[tokio::test]
    async fn nothing_is_removed_on_a_listing_that_is_not_understood() {
        for bad in ["--all x y\n", "abc def ghi\n", "one\n", "two words\n"] {
            let fixture = ready();
            store_something(&fixture);
            fixture
                .runner()
                .print_next(" images --all ", format!("{} {OTHER} a\n{bad}", id('a')));

            assert_eq!(
                fixture.ask(remove_request()).await,
                failed(HelperFailure::CommandFailed),
                "{bad:?}"
            );
            assert!(!fixture.ran().iter().any(|line| line.contains(" rmi ")));
        }
    }

    #[tokio::test]
    async fn an_app_that_stored_no_image_has_none_to_remove() {
        let fixture = ready();

        assert_eq!(fixture.ask(remove_request()).await, HelperResponse::Done);
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    fn unit_spec() -> ContainerUnitSpec {
        ContainerUnitSpec {
            app: app(),
            engine: ContainerEngine::Podman,
            port: crate::system::tests::port(),
            release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            run: ContainerRun::Image(format!("docker.io/library/nginx@{DIGEST}").parse().unwrap()),
            container_port: "80".parse().unwrap(),
            memory: Some("128M".parse().unwrap()),
            cpu: None,
            env: vec!["DATABASE_URL".parse().unwrap()].try_into().unwrap(),
            writable_root: false,
            capabilities: std::collections::BTreeSet::new(),
        }
    }

    fn line<'a>(text: &'a str, key: &str) -> &'a str {
        let mut found = text.lines().filter(|line| line.starts_with(key));
        let first = found.next().unwrap();
        assert_eq!(found.next(), None, "{key}");
        first
    }

    #[test]
    fn an_instance_runs_the_pinned_image_with_nothing_relaxed() {
        let places = Places {
            base: PathBuf::from("/var/lib/rakitra-apps/web/containers"),
            run: PathBuf::from("/run/rakitra-containers/web"),
            host_ports: Vec::new(),
        };

        let text = render_instance(&unit_spec(), &places, 255);

        assert!(text.contains("\nRequires=rakitra-ctr-web.service\n"));
        assert_eq!(line(&text, "User="), "User=rk-web");
        assert_eq!(line(&text, "MemoryMax="), "MemoryMax=134217728");
        assert!(!text.contains("CPUQuota"));
        let start = line(&text, "ExecStart=");
        for word in [
            r#""--publish=127.0.0.1:20001:80""#,
            r#""--network=slirp4netns:allow_host_loopback=false""#,
            r#""--cap-drop=all""#,
            r#""--security-opt=no-new-privileges""#,
            r#""--read-only""#,
            r#""--pull=never""#,
            r#""--env=PORT=80""#,
            r#""--env=DATABASE_URL""#,
            r#""--env=RAKITRA_CONNECT_*""#,
        ] {
            assert!(start.contains(word), "{word}: {start}");
        }
        assert!(start.ends_with(&format!(r#" "docker.io/library/nginx@{DIGEST}""#)));
        assert!(!start.contains("--cap-add"));
        assert!(!start.contains("--privileged"));
    }

    #[test]
    fn only_what_the_owner_relaxed_is_relaxed() {
        let places = Places {
            base: PathBuf::from("/b"),
            run: PathBuf::from("/r"),
            host_ports: Vec::new(),
        };
        let mut spec = unit_spec();
        spec.writable_root = true;
        spec.capabilities = [rakitra_core::Capability::NetBindService].into();

        let text = render_instance(&spec, &places, 249);

        let start = line(&text, "ExecStart=");
        assert!(start.contains(r#""--cap-drop=all" "--cap-add=NET_BIND_SERVICE""#));
        assert!(!start.contains("--read-only"));
    }

    fn pod_spec() -> ContainerUnitSpec {
        let services = serde_json::json!([
            {
                "name": "db",
                "image": format!("docker.io/library/postgres@{DIGEST}"),
                "command": [],
                "env": [{"name": "POSTGRES_PASSWORD", "value": null}],
                "volumes": [{"volume": "data", "path": "/data", "read_only": false}],
            },
            {
                "name": "web",
                "image": format!("localhost/rakitra/web/web@{DIGEST}"),
                "command": ["serve", "a b"],
                "env": [
                    {"name": "PORT", "value": null},
                    {"name": "GREETING", "value": "50% off $HOME"},
                ],
                "volumes": [{"volume": "data", "path": "/seen", "read_only": true}],
            },
        ]);
        ContainerUnitSpec {
            run: ContainerRun::Services(serde_json::from_value(services).unwrap()),
            env: rakitra_ipc::helper::ContainerEnv::default(),
            ..unit_spec()
        }
    }

    #[test]
    fn a_compose_app_runs_its_services_in_one_pod() {
        let places = Places {
            base: PathBuf::from("/b"),
            run: PathBuf::from("/r"),
            host_ports: Vec::new(),
        };

        let text = render_instance(&pod_spec(), &places, 255);

        let before: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("ExecStartPre="))
            .collect();
        assert_eq!(before.len(), 4);
        assert!(before[0].starts_with("ExecStartPre=-"));
        for word in [
            r#""--infra-name=rakitra-web-20001_infra""#,
            r#""--publish=127.0.0.1:20001:80""#,
            r#""--network=slirp4netns:allow_host_loopback=false""#,
            r#""--add-host=db:127.0.0.1""#,
            r#""--add-host=web:127.0.0.1""#,
        ] {
            assert!(before[1].contains(word), "{word}: {}", before[1]);
        }
        for service in &before[2..] {
            for word in [
                r#""--cgroups=disabled""#,
                r#""--cap-drop=all""#,
                r#""--security-opt=no-new-privileges""#,
                r#""--read-only""#,
                r#""--image-volume=tmpfs""#,
            ] {
                assert!(service.contains(word), "{word}: {service}");
            }
            assert!(!service.contains("--publish"));
        }
        assert!(before[2].contains(r#""--volume=data:/data""#));
        assert!(before[2].contains(r#""--env=POSTGRES_PASSWORD""#));
        assert!(before[3].contains(r#""--volume=data:/seen:ro""#));
        assert!(before[3].contains(r#""--env=PORT=80""#));
        // Neither a specifier nor a variable is left to systemd.
        assert!(before[3].contains(r#""--env=GREETING=50%% off $$HOME""#));
        assert!(before[3].ends_with(r#" "serve" "a b""#));
        assert!(line(&text, "ExecStart=").ends_with(r#""pod" "start" "rakitra-web-20001""#));
        assert_eq!(line(&text, "OOMPolicy="), "OOMPolicy=continue");
        assert_eq!(line(&text, "TimeoutStartSec="), "TimeoutStartSec=120");
    }

    #[test]
    fn the_image_of_a_pod_itself_is_never_removed() {
        let lines: Vec<String> = [
            format!("{} {OTHER} localhost/podman-pause", id('a')),
            format!("{} {OTHER} k8s.gcr.io/pause", id('b')),
            format!("{} {OTHER} docker.io/library/nginx", id('c')),
        ]
        .into();

        assert_eq!(unwanted(&lines, &[]).unwrap(), [id('c')]);
    }

    #[tokio::test]
    async fn the_unit_is_written_beside_the_keeper() {
        let fixture = ready();

        let answer = fixture
            .ask(HelperRequest::WriteContainerUnit { spec: unit_spec() })
            .await;

        assert_eq!(answer, HelperResponse::Done);
        assert!(keeper(&fixture).exists());
        let unit = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20001.service");
        let text = std::fs::read_to_string(unit).unwrap();
        assert!(text.contains("\nType=forking\n"));
        assert!(fixture.ran().last().unwrap().ends_with("daemon-reload"));
    }

    #[tokio::test]
    async fn removing_the_apps_data_removes_its_keeper_and_storage() {
        let fixture = ready();
        store_something(&fixture);
        start_keeper(&fixture.system, &app(), 255).await.unwrap();

        let answer = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(answer, HelperResponse::Done);
        assert!(!keeper(&fixture).exists());
        assert!(!fixture.system.paths.app_data.join("web").exists());
        assert!(
            fixture
                .ran()
                .iter()
                .any(|line| line.ends_with("stop -- rakitra-ctr-web.service"))
        );
    }

    #[tokio::test]
    async fn a_release_on_podman_survives_only_the_failures_that_answer_a_question() {
        let write = |spec: ContainerUnitSpec| HelperRequest::WriteContainerUnit { spec };
        let listed = || {
            let fixture = ready();
            store_something(&fixture);
            fixture.runner().print_next(
                "image ls",
                format!("{} {OTHER} docker.io/library/nginx\n", id('c')),
            );
            fixture
        };
        let cases = [
            (
                "pull",
                tolerated(ready, || pull_request("docker.io/library/nginx:1.27")).await,
            ),
            ("remove images", tolerated(listed, remove_request).await),
            (
                "write a unit",
                tolerated(ready, || write(unit_spec())).await,
            ),
            ("write a pod", tolerated(ready, || write(pod_spec())).await),
            (
                "remove the data",
                tolerated(ready, || HelperRequest::RemoveAppData { app: app() }).await,
            ),
        ];

        for (case, survived) in cases {
            assert_eq!(survived, Vec::<String>::new(), "{case}");
        }
    }

    #[test]
    fn a_limit_that_is_not_asked_for_is_not_set_and_one_that_is_holds() {
        let places = Places {
            base: PathBuf::from("/b"),
            run: PathBuf::from("/r"),
            host_ports: vec![5432, 6379],
        };
        let mut spec = unit_spec();
        spec.memory = None;
        spec.cpu = Some("50%".parse().unwrap());

        let text = render_instance(&spec, &places, 255);

        assert!(!text.contains("MemoryMax="), "{text}");
        assert_eq!(line(&text, "CPUQuota="), "CPUQuota=50%");
        assert!(text.contains("allow_host_loopback=true"), "{text}");
        let [flag, _] = network(&spec, &places, Init::OpenRc);
        assert_eq!(
            flag,
            format!("{},-T,5432,-T,6379", network_flag(Init::OpenRc))
        );
    }

    #[tokio::test]
    async fn a_docker_host_without_podman_only_removes_from_docker() {
        let fixture = ready();
        std::fs::write(&fixture.system.paths.docker, "").unwrap();
        std::fs::remove_file(&fixture.system.paths.podman).unwrap();

        let answer = fixture
            .ask(HelperRequest::RemoveImages {
                app: app(),
                engine: ContainerEngine::Docker,
                keep: Vec::new().try_into().unwrap(),
            })
            .await;

        assert_eq!(answer, HelperResponse::Done);
    }

    #[tokio::test]
    async fn a_keeper_that_cannot_be_removed_fails_the_removal() {
        let fixture = ready();
        std::fs::create_dir_all(keeper(&fixture)).unwrap();

        let answer = fixture
            .ask(HelperRequest::RemoveAppData { app: app() })
            .await;

        assert_eq!(answer, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn a_pod_is_written_without_systemd() {
        let mut fixture = ready();
        fixture.system.init = Init::OpenRc;
        std::fs::create_dir_all(&fixture.system.paths.init_d).unwrap();
        std::fs::create_dir_all(&fixture.system.paths.runlevel).unwrap();

        let answer = fixture
            .ask(HelperRequest::WriteContainerUnit { spec: pod_spec() })
            .await;

        assert_eq!(answer, HelperResponse::Done);
        assert!(
            fixture
                .system
                .paths
                .init_d
                .join("rakitra-ctr-web")
                .is_file()
        );
    }
}
