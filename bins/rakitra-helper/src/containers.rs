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

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::Duration;

use rakitra_core::{AppName, AppPort, ImageDigest, ImageRef, MemorySize};
use rakitra_ipc::helper::{ContainerUnitSpec, HelperFailure, PULL_TIME_LIMIT, unit_name};

use crate::app_dirs::{self, Ids};
use crate::build::{self, Slot};
use crate::manager::Init;
use crate::runner::{Line, OutputLimits, PODMAN, Runner, SYSTEMCTL, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name, write_atomic};
use crate::unit::{APP_LOG_FIELD, ENV_DIR, exec_word, reload, systemctl};
use crate::{subids, users};

/// The directory under `/run` that holds the runtime state of every
/// container app.
pub(crate) const RUN_DIR: &str = "rakitra-containers";

/// The directory under the app's data directory that Podman stores in.
const STORAGE_DIR: &str = "containers";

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

/// Where one container app keeps its things.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Places {
    /// Podman's storage, and the working directory of its units.
    pub(crate) base: PathBuf,
    /// Its runtime state, made and removed by systemd.
    pub(crate) run: PathBuf,
}

impl Places {
    pub(crate) fn of<R>(system: &System<R>, app: &AppName) -> Self {
        Self {
            base: system.paths.app_data.join(app.as_str()).join(STORAGE_DIR),
            run: system.paths.container_run.join(app.as_str()),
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

/// Refuses when the server cannot run containers: they need systemd and
/// Podman.
pub(crate) fn require_podman<R>(system: &System<R>) -> Result<(), Failure> {
    if system.init != Init::Systemd {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            "container apps need systemd",
        ));
    }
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
         RuntimeDirectory={RUN_DIR}/{app}\n\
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
    if system.init != Init::Systemd {
        return Ok(());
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
const INSTANCE_TASKS_MAX: u32 = 512;

/// The most processes the container itself may have.
const CONTAINER_PIDS: u32 = 128;

/// The name Podman knows one instance by.
fn container_name(app: &AppName, port: AppPort) -> String {
    format!("rakitra-{app}-{port}")
}

/// The `podman run` arguments of one instance.
fn run_args(spec: &ContainerUnitSpec, places: &Places) -> Vec<String> {
    let name = container_name(&spec.app, spec.port);
    let pid_file = places.run.join(format!("{}.pid", spec.port));
    let mut args = vec![
        "run".to_owned(),
        "--detach".to_owned(),
        "--rm".to_owned(),
        "--replace".to_owned(),
        format!("--name={name}"),
        format!("--conmon-pidfile={}", pid_file.display()),
        format!("--label=io.rakitra.release={}", spec.release),
        "--init".to_owned(),
        "--pull=never".to_owned(),
        "--cgroups=split".to_owned(),
        "--log-driver=journald".to_owned(),
        "--network=slirp4netns:allow_host_loopback=false".to_owned(),
        format!("--publish=127.0.0.1:{}:{}", spec.port, spec.container_port),
        "--cap-drop=all".to_owned(),
    ];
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
    args.push(spec.image.as_str().to_owned());
    args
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
    let name = container_name(app, port);
    // Every argument is quoted, so none can become two, or a specifier.
    let command = |args: Vec<String>| {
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
    let start = command(run_args(spec, places));
    let stop = command(
        ["stop", "--ignore", "--time=10", &name]
            .map(str::to_owned)
            .to_vec(),
    );
    let remove = command(
        ["rm", "--ignore", "--force", &name]
            .map(str::to_owned)
            .to_vec(),
    );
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
         WorkingDirectory={base}\n\
         ExecStart={start}\n\
         ExecStop={stop}\n\
         ExecStopPost={remove}\n\
         TimeoutStartSec=60\n\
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
    require_podman(system)?;
    app_dirs::prepare_private(system, app, user, STORAGE_DIR).await?;
    let version = systemd_version(system).await?;
    // The instance requires the keeper, which may not be there yet.
    start_keeper(system, app, version).await?;
    let dir = system.paths.units.clone();
    let name = unit_name(app, spec.port);
    let text = render_instance(spec, &Places::of(system, app), version);
    blocking(move || write_atomic(&dir, &name, text.as_bytes(), 0o644)).await?;
    reload(system).await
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
        let version = systemd_version(system).await?;
        start_keeper(system, app, version).await?;
        Ok(Self {
            system,
            app,
            places: Places::of(system, app),
            version,
        })
    }

    /// The `systemd-run` command that runs `podman` with `args` as the
    /// app's user. It takes the name of the app's build unit, so
    /// [`build::stop_builds`] stops one left behind.
    fn command(&self, args: &[&str], memory: u64, limit: Duration) -> SystemCommand {
        let user = user_name(self.app);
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
        words.push(format!("--unit={}", build::unit_name(self.app)));
        let mut properties = vec![
            format!("User={user}"),
            format!("Group={user}"),
            "Delegate=yes".to_owned(),
            format!("MemoryMax={memory}"),
            "MemorySwapMax=0".to_owned(),
            format!("TasksMax={TASKS_MAX}"),
            format!("RuntimeMaxSec={}", limit.as_secs()),
            format!("TimeoutStopSec={STOP_TIMEOUT_SEC}"),
            format!("WorkingDirectory={}", self.places.base.display()),
        ];
        properties.extend(
            self.places
                .environment()
                .map(|pair| format!("Environment={pair}")),
        );
        properties.extend(self.places.sandbox(self.version));
        words.extend(
            properties
                .into_iter()
                .map(|property| format!("--property={property}")),
        );
        words.push("--".to_owned());
        words.push(PODMAN.to_owned());
        words.extend(self.places.podman_options());
        words.extend(args.iter().map(|arg| (*arg).to_owned()));
        SystemCommand::new(SYSTEMD_RUN, words).with_timeout(limit.saturating_add(GRACE))
    }

    pub(crate) async fn run(&self, args: &[&str], what: &str) -> Result<(), Failure> {
        let command = self.command(args, SMALL_MEMORY, SMALL_TIME_LIMIT);
        self.system
            .runner
            .run(&command)
            .await
            .map_err(|error| Failure::run(what, &error))
    }

    pub(crate) async fn read(&self, args: &[&str], what: &str) -> Result<Vec<String>, Failure> {
        let command = self.command(args, SMALL_MEMORY, SMALL_TIME_LIMIT);
        output(self.system, &command, what).await
    }
}

/// Downloads `image` into the app's storage, using at most `memory`, and
/// answers with its digest.
pub(crate) async fn pull<R: Runner>(
    system: &System<R>,
    app: &AppName,
    image: &ImageRef,
    memory: MemorySize,
) -> Result<ImageDigest, Failure> {
    let user = users::require_ours(system, app).await?;
    require_podman(system)?;
    // Rootless Podman maps the image's users to the app's subordinate IDs.
    subids::allocate(system, app).await?;
    let slot = Slot::take(&system.building, &format!("pulling an image of app {app}"))?;
    let podman = Podman::set_up(system, app, user, &slot).await?;
    let command = podman.command(
        &["pull", "--quiet", image.as_str()],
        memory.bytes(),
        PULL_TIME_LIMIT,
    );
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("podman pull", &error))?;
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

/// The IDs of the images to remove, from lines of "ID digest". An image with
/// several names has several lines: it stays if any of its digests is kept.
/// Fails on a line that is neither, so nothing is removed on output this
/// module does not understand.
fn unwanted(lines: &[String], keep: &[ImageDigest]) -> Result<Vec<String>, Failure> {
    let mut images: BTreeMap<&str, bool> = BTreeMap::new();
    for line in lines {
        let mut words = line.split_whitespace();
        let (Some(id), Some(digest), None) = (words.next(), words.next(), words.next()) else {
            return Err(unreadable());
        };
        if !is_image_id(id) {
            return Err(unreadable());
        }
        let kept = keep.iter().any(|kept| kept.to_string() == digest);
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
    keep: &[ImageDigest],
) -> Result<(), Failure> {
    let user = users::require_ours(system, app).await?;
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
                "{{.Id}} {{.Digest}}",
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
    use crate::system::tests::{Fixture, app, user_line};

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
            image: image.parse().unwrap(),
            memory: "384M".parse().unwrap(),
        }
    }

    fn remove_request() -> HelperRequest {
        HelperRequest::RemoveImages {
            app: app(),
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
    async fn without_podman_or_systemd_nothing_runs() {
        let fixture = ready();
        std::fs::remove_file(&fixture.system.paths.podman).unwrap();
        for request in [pull_request("docker.io/library/nginx"), remove_request()] {
            assert_eq!(
                fixture.ask(request).await,
                failed(HelperFailure::NotInstalled)
            );
        }

        let mut fixture = ready();
        fixture.system.init = Init::OpenRc;
        assert_eq!(
            fixture.ask(pull_request("docker.io/library/nginx")).await,
            failed(HelperFailure::NotInstalled)
        );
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
    fn the_keeper_holds_the_namespaces_under_the_sandbox_systemd_allows() {
        let places = Places {
            base: PathBuf::from("/var/lib/rakitra-apps/web/containers"),
            run: PathBuf::from("/run/rakitra-containers/web"),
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
            format!("{kept} {OTHER}\n{kept} {DIGEST}\n{old} {OTHER}\n{stubborn} <none>\n"),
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
            format!("{first} {OTHER}\n{second} {OTHER}\n"),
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
        for bad in ["--all x\n", "abc def\n", "one\n"] {
            let fixture = ready();
            store_something(&fixture);
            fixture
                .runner()
                .print_next(" images --all ", format!("{} {OTHER}\n{bad}", id('a')));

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
            port: crate::system::tests::port(),
            release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
            image: format!("docker.io/library/nginx@{DIGEST}").parse().unwrap(),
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
        };
        let mut spec = unit_spec();
        spec.writable_root = true;
        spec.capabilities = [rakitra_core::Capability::NetBindService].into();

        let text = render_instance(&spec, &places, 249);

        let start = line(&text, "ExecStart=");
        assert!(start.contains(r#""--cap-drop=all" "--cap-add=NET_BIND_SERVICE""#));
        assert!(!start.contains("--read-only"));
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
}
