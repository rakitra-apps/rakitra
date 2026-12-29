//! Builds a container app's image from its source with `podman build`
//! (ADR 0045, amendment 1.4).
//!
//! The build runs as `rk-<app>` in a transient unit with the limits of a
//! native build and the sandbox of the app's other `podman` runs. It reaches
//! the internet, never the server's loopback. It holds the build slot, and
//! is stopped once the app's storage or the free space of the disk passes a
//! limit: nothing else bounds what a `Dockerfile` writes.
//!
//! With `OpenRC` it runs in the app's build cgroup without the sandbox, and
//! its output is not kept, as for a native build.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rakitra_core::{AppName, ContainerEngine, DeploymentId, ImageDigest};
use rakitra_ipc::helper::{BUILD_TIME_LIMIT, HelperFailure, ImageBuild};
use tracing::warn;

use crate::build::{self, Slot};
use crate::build_log;
use crate::containers::{self, Podman};
use crate::manager::Init;
use crate::runner::{PODMAN, RunError, Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name};
use crate::{container_openrc, docker, subids, users};

/// The most memory a build may use, as a native build (ADR 0012).
const MEMORY_MAX: &str = "1G";

/// [`MEMORY_MAX`] in bytes, for the build cgroup of `OpenRC`.
const MEMORY_MAX_BYTES: u64 = 1 << 30;

/// The most processes and threads a build may have, as a native build.
const TASKS_MAX: u32 = 1024;

/// How long `systemd-run` may take beyond the unit's own limit.
const GRACE: Duration = Duration::from_secs(60);

/// How long systemd gives a build to stop once its time is up.
const STOP_TIMEOUT_SEC: u32 = 15;

/// The first Podman that takes `allow_host_loopback` for a build.
const DIRECT_NETWORK_PODMAN: u32 = 5;

/// What the name of every instance's container starts with. Any other
/// container in an app's storage was left behind by a build.
const INSTANCE_PREFIX: &str = "rakitra-";

/// The most entries of a storage that are counted: more are too much.
const ENTRIES_MAX: u64 = 2_000_000;

/// How much disk a build may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiskLimits {
    /// The most disk the app's container storage may use, in bytes.
    pub(crate) storage: u64,
    /// The least free space the disk keeps, in bytes.
    pub(crate) free: u64,
    /// How often both are looked at.
    pub(crate) every: Duration,
}

/// 5 GiB of storage, 1 GiB free, looked at every ten seconds.
pub(crate) const DISK_LIMITS: DiskLimits = DiskLimits {
    storage: 5 << 30,
    free: 1 << 30,
    every: Duration::from_secs(10),
};

/// Builds the image of `deployment` from its source and answers with its
/// digest.
pub(crate) async fn run<R: Runner>(
    system: &System<R>,
    app: &AppName,
    engine: ContainerEngine,
    deployment: DeploymentId,
    build: &ImageBuild,
) -> Result<ImageDigest, Failure> {
    run_within(system, app, engine, deployment, build, DISK_LIMITS).await
}

/// [`run`] with the disk limits `limits`.
async fn run_within<R: Runner>(
    system: &System<R>,
    app: &AppName,
    engine: ContainerEngine,
    deployment: DeploymentId,
    request: &ImageBuild,
    limits: DiskLimits,
) -> Result<ImageDigest, Failure> {
    let user = users::require_ours(system, app).await?;
    containers::require_podman(system)?;
    if engine == ContainerEngine::Docker {
        docker::require_docker(system)?;
    }
    // Rootless Podman maps the image's users to the app's subordinate IDs.
    subids::allocate(system, app).await?;
    let source = system
        .paths
        .apps
        .join(app.as_str())
        .join("sources")
        .join(deployment.to_string());
    if !build::is_dir(&source).await? {
        return Err(Failure::new(
            HelperFailure::Io,
            format!("the source {} is not a directory", source.display()),
        ));
    }
    let slot = Slot::take(&system.building, &format!("the build of {app}"))?;
    let podman = Podman::set_up(system, app, user, &slot).await?;
    let major = podman_major(system).await?;
    // A build that was stopped left its containers, which use disk.
    remove_leftovers(&podman).await?;
    let base = podman.places.base.clone();
    if let Some(detail) = short_of_space(base.clone(), limits).await? {
        return Err(Failure::new(HelperFailure::DiskFull, detail));
    }
    let tag = match &request.service {
        Some(service) => format!("localhost/rakitra/{app}/{service}:{deployment}"),
        None => format!("localhost/rakitra/{app}:{deployment}"),
    };
    let command = match system.init {
        Init::Systemd => command(&podman, app, major, &source, request, &tag),
        Init::OpenRc => {
            container_openrc::task(
                system,
                app,
                &podman.places,
                build_args(
                    &source,
                    request,
                    containers::network_flag(Init::OpenRc),
                    &tag,
                ),
                MEMORY_MAX_BYTES,
                TASKS_MAX,
                BUILD_TIME_LIMIT,
            )
            .await?
        }
    };
    let log = build_log::start(system, app, deployment).await?;
    build_log::note(&log, "==> podman build".to_owned()).await;
    let built = tokio::select! {
        outcome = system.runner.record(&command, &log) => outcome.map_err(|error| match error {
            // Podman failed, or systemd stopped it at its limits.
            RunError::Exit(_) => Failure::new(
                HelperFailure::BuildFailed,
                format!("podman build failed: {error}"),
            ),
            RunError::Spawn(_) | RunError::TimedOut => Failure::run("running podman build", &error),
        }),
        failure = watch(base, limits) => {
            // Dropping the run stops `systemd-run`, not the unit.
            build::stop_builds(system, &slot).await.and(Err(failure))
        }
    };
    podman.finish().await?;
    if let Err(failure) = built {
        // The next build removes them too, so a failure here only warns.
        if let Err(cleanup) = remove_leftovers(&podman).await {
            warn!(detail = %cleanup.detail, "a failed build left containers behind");
        }
        return Err(failure);
    }
    if engine == ContainerEngine::Docker {
        return docker::load(system, app, &podman, &tag).await;
    }
    let lines = podman
        .read(
            &["image", "inspect", "--format", "{{.Digest}}", &tag],
            "podman image inspect",
        )
        .await?;
    containers::parse_digest(lines.first().map_or("", String::as_str))
}

/// The major version of the installed Podman.
async fn podman_major<R: Runner>(system: &System<R>) -> Result<u32, Failure> {
    let command = SystemCommand::new(PODMAN, ["--version"]);
    containers::output(system, &command, "reading the version of podman")
        .await?
        .first()
        .and_then(|line| line.split_whitespace().last())
        .and_then(|version| version.split('.').next())
        .and_then(|major| major.parse().ok())
        .ok_or_else(|| {
            Failure::new(
                HelperFailure::CommandFailed,
                "podman --version did not say the version",
            )
        })
}

/// Removes every container of the app's storage that is no instance's: the
/// working containers of builds that did not end by themselves.
async fn remove_leftovers<R: Runner>(podman: &Podman<'_, R>) -> Result<(), Failure> {
    let lines = podman
        .read(
            &[
                "ps",
                "--all",
                "--external",
                "--no-trunc",
                "--format",
                "{{.ID}} {{.Names}}",
            ],
            "podman ps",
        )
        .await?;
    for id in leftovers(&lines) {
        podman.run(&["rm", "--force", id], "podman rm").await?;
    }
    Ok(())
}

/// The IDs to remove, from lines of "ID name". A line whose first word is no
/// ID is left alone.
fn leftovers(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let id = words.next()?;
            let name = words.next().unwrap_or_default();
            let is_id = id.bytes().all(|byte| byte.is_ascii_hexdigit());
            let instance = name.trim_start_matches('[').starts_with(INSTANCE_PREFIX);
            (is_id && !instance).then_some(id)
        })
        .collect()
}

/// The `systemd-run` command that builds `source` as `tag`. Its output goes
/// to the journal of the unit.
fn command<R>(
    podman: &Podman<'_, R>,
    app: &AppName,
    major: u32,
    source: &Path,
    request: &ImageBuild,
    tag: &str,
) -> SystemCommand {
    let user = user_name(app);
    let places = &podman.places;
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let mut words: Vec<String> = [
        "--quiet",
        "--wait",
        "--collect",
        "--no-ask-password",
        "--service-type=exec",
    ]
    .iter()
    .map(|word| (*word).to_owned())
    .collect();
    words.push(format!("--unit={}", build::unit_name(app)));
    let mut properties = vec![
        format!("User={user}"),
        format!("Group={user}"),
        "Delegate=yes".to_owned(),
        format!("MemoryMax={MEMORY_MAX}"),
        "MemorySwapMax=0".to_owned(),
        format!("CPUQuota={}%", cpus.saturating_mul(100)),
        format!("TasksMax={TASKS_MAX}"),
        format!("RuntimeMaxSec={}", BUILD_TIME_LIMIT.as_secs()),
        format!("TimeoutStopSec={STOP_TIMEOUT_SEC}"),
        format!("WorkingDirectory={}", places.base.display()),
    ];
    properties.extend(
        places
            .environment()
            .map(|pair| format!("Environment={pair}")),
    );
    properties.extend(places.sandbox(podman.version));
    words.extend(
        properties
            .into_iter()
            .map(|property| format!("--property={property}")),
    );
    words.push("--".to_owned());
    words.push(PODMAN.to_owned());
    words.extend(places.podman_options());
    // Before Podman 5 a build cannot close the host's loopback itself: it
    // runs inside the network namespace that rootless networks use, which
    // has no way to it, and keeps that network.
    let network = if major >= DIRECT_NETWORK_PODMAN {
        "--network=slirp4netns:allow_host_loopback=false"
    } else {
        let netns = if major < 4 {
            "--rootless-cni"
        } else {
            "--rootless-netns"
        };
        words.extend(["unshare", netns, PODMAN].map(str::to_owned));
        words.extend(places.podman_options());
        "--network=host"
    };
    words.extend(build_args(source, request, network, tag));
    SystemCommand::new(SYSTEMD_RUN, words).with_timeout(BUILD_TIME_LIMIT.saturating_add(GRACE))
}

/// The `podman build` of `source` as `tag`, on `network`.
fn build_args(source: &Path, request: &ImageBuild, network: &str, tag: &str) -> Vec<String> {
    let mut words: Vec<String> = [
        "build",
        "--layers=false",
        "--force-rm",
        network,
        "--cgroup-manager=cgroupfs",
        "--tag",
        tag,
        "--file",
    ]
    .iter()
    .map(|word| (*word).to_owned())
    .collect();
    words.push(
        source
            .join(request.dockerfile.as_str())
            .display()
            .to_string(),
    );
    let context = request.context.as_ref().map_or_else(
        || source.to_owned(),
        |context| source.join(context.as_str()),
    );
    words.push(context.display().to_string());
    words
}

/// Looks at the disk every `limits.every` until a limit is passed, then says
/// which.
async fn watch(base: PathBuf, limits: DiskLimits) -> Failure {
    loop {
        tokio::time::sleep(limits.every).await;
        match short_of_space(base.clone(), limits).await {
            Ok(None) => {}
            Ok(Some(detail)) => return Failure::new(HelperFailure::DiskFull, detail),
            Err(failure) => return failure,
        }
    }
}

/// Which disk limit the storage in `base` passes, if any.
async fn short_of_space(base: PathBuf, limits: DiskLimits) -> Result<Option<String>, Failure> {
    blocking(move || {
        let disk = rustix::fs::statvfs(&base)
            .map_err(|error| Failure::io("looking at the disk of", &base, &error.into()))?;
        if disk.f_bavail.saturating_mul(disk.f_frsize) < limits.free {
            return Ok(Some(format!(
                "less than {} bytes of disk are free",
                limits.free
            )));
        }
        Ok((used(&base, limits.storage) > limits.storage).then(|| {
            format!(
                "the container storage passed {} bytes of disk",
                limits.storage
            )
        }))
    })
    .await
}

/// The disk the tree at `top` uses, counted until it passes `most`. No link
/// is followed. What cannot be looked at, or is gone already, counts as
/// nothing: a build changes the tree while it is counted.
fn used(top: &Path, most: u64) -> u64 {
    let mut bytes = 0_u64;
    let mut entries = 0_u64;
    let mut pending = vec![top.to_owned()];
    while let Some(dir) = pending.pop() {
        let Ok(listing) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in listing.flatten() {
            entries = entries.saturating_add(1);
            // `DirEntry::metadata` does not follow a link.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
            if bytes > most || entries > ENTRIES_MAX {
                return u64::MAX;
            }
            if meta.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    bytes
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
