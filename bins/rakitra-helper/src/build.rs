//! Runs a build as the app's user (ADR 0012).
//!
//! A build runs the app's own code: `npm ci` runs every package's install
//! script. So each step runs as `rk-<app>`, in a transient unit started
//! with `systemd-run --wait`, under the same sandbox as the app's own
//! units, with a memory limit, all the server's CPUs and no more, and the
//! time left of the build's 30 minutes. The only places it can write are
//! its cache directory, `/var/cache/rakitra-build/<app>`, which systemd
//! makes and gives to the user, and its private `/tmp`.
//!
//! The steps, in order:
//!
//! 1. `rm -rf <cache>/work`, the previous build's tree;
//! 2. `cp -R <source> <cache>/work`, a copy of the source `rakitrad` put in
//!    `/srv/rakitra/apps/<app>/sources/<release>`, made by the app's user so
//!    that nothing the source holds is ever copied as root;
//! 3. the build's own steps, in `<cache>/work`, with the toolchain's `bin`
//!    first in `PATH`.
//!
//! Each command line is fixed here; from `rakitrad` come only typed names.
//! `rakitrad` copies the result into the release afterwards (step 3.4c).

use std::path::Path;
use std::time::Duration;

use rakitra_core::AppName;
use rakitra_ipc::helper::{BUILD_TIME_LIMIT, BuildSpec, BuildStep, HelperFailure};
use tokio::time::Instant;

use crate::runner::{CP, RM, Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name};
use crate::unit::{SANDBOX, SYSTEM_PATH};
use crate::users;

/// The build directories under `/var/cache`, one per app.
pub(crate) const CACHE_DIR: &str = "rakitra-build";

/// The most memory a build may use (ADR 0012).
const MEMORY_MAX: &str = "1G";

/// The most processes and threads a build may have.
const TASKS_MAX: u32 = 1024;

/// How long `systemd-run` may take beyond the step's own limit, which
/// systemd enforces, to stop the step and report.
const GRACE: Duration = Duration::from_secs(60);

/// What one step of a build does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage<'a> {
    /// Removes the previous build's tree.
    Clean,
    /// Copies the source into the build's tree.
    Copy,
    /// One of the build's own steps.
    Step(&'a BuildStep),
}

/// The name of the transient unit an app's build steps run in.
pub(crate) fn unit_name(app: &AppName) -> String {
    format!("rakitra-build-{app}")
}

/// The command that runs `stage` of `spec` for at most `limit`, on a server
/// with `cpus` CPUs.
pub(crate) fn command(
    system_paths: &crate::system::Paths,
    spec: &BuildSpec,
    stage: Stage<'_>,
    limit: Duration,
    cpus: usize,
) -> SystemCommand {
    let app = &spec.app;
    let user = user_name(app);
    let cache = system_paths.build_cache.join(app.as_str());
    let work = cache.join("work");
    let toolchain = system_paths.toolchains.join(spec.toolchain.as_str());
    let source = system_paths
        .apps
        .join(app.as_str())
        .join("sources")
        .join(spec.release.to_string());
    let cache = cache.display().to_string();
    let work = work.display().to_string();
    let toolchain = toolchain.display().to_string();
    let cpu_percent = cpus.max(1).saturating_mul(100);
    let mut args: Vec<String> = [
        "--quiet",
        "--wait",
        "--collect",
        "--no-ask-password",
        "--service-type=exec",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.push(format!("--unit={}", unit_name(app)));
    let working_dir = match stage {
        Stage::Clean | Stage::Copy => &cache,
        Stage::Step(_) => &work,
    };
    let mut properties = vec![
        format!("User={user}"),
        format!("Group={user}"),
        format!("WorkingDirectory={working_dir}"),
        format!("CacheDirectory={CACHE_DIR}/{app}"),
        "CacheDirectoryMode=0755".to_owned(),
        // rakitrad reads the result to copy it into the release.
        "UMask=0022".to_owned(),
        format!("MemoryMax={MEMORY_MAX}"),
        format!("CPUQuota={cpu_percent}%"),
        format!("TasksMax={TASKS_MAX}"),
        format!("RuntimeMaxSec={}", limit.as_secs().max(1)),
    ];
    properties.extend(SANDBOX.iter().map(|line| (*line).to_owned()));
    for (name, value) in [
        ("HOME", cache.clone()),
        ("PATH", format!("{toolchain}/bin:{SYSTEM_PATH}")),
        ("NPM_CONFIG_CACHE", format!("{cache}/npm")),
        ("NPM_CONFIG_UPDATE_NOTIFIER", "false".to_owned()),
        ("NPM_CONFIG_FUND", "false".to_owned()),
        ("NPM_CONFIG_AUDIT", "false".to_owned()),
        ("GOPATH", format!("{cache}/go")),
        ("GOCACHE", format!("{cache}/go-build")),
        // Never download another Go: only the pinned one runs.
        ("GOTOOLCHAIN", "local".to_owned()),
        ("GOTELEMETRY", "off".to_owned()),
        ("CGO_ENABLED", "0".to_owned()),
    ] {
        properties.push(format!("Environment={name}={value}"));
    }
    args.extend(
        properties
            .into_iter()
            .map(|property| format!("--property={property}")),
    );
    args.push("--".to_owned());
    match stage {
        Stage::Clean => args.extend([RM.to_owned(), "-rf".to_owned(), "--".to_owned(), work]),
        Stage::Copy => args.extend([
            CP.to_owned(),
            "-R".to_owned(),
            "--".to_owned(),
            source.display().to_string(),
            work,
        ]),
        Stage::Step(BuildStep::NpmCi) => {
            args.extend([format!("{toolchain}/bin/npm"), "ci".to_owned()]);
        }
        Stage::Step(BuildStep::NpmRunBuild) => args.extend([
            format!("{toolchain}/bin/npm"),
            "run".to_owned(),
            "build".to_owned(),
        ]),
        Stage::Step(BuildStep::GoBuild { package }) => args.extend([
            format!("{toolchain}/bin/go"),
            "build".to_owned(),
            "-trimpath".to_owned(),
            "-o".to_owned(),
            ".rakitra/app".to_owned(),
            package
                .as_ref()
                .map_or_else(|| ".".to_owned(), |package| format!("./{package}")),
        ]),
    }
    SystemCommand::new(SYSTEMD_RUN, args).with_timeout(limit.saturating_add(GRACE))
}

/// Whether `path` is a directory, without following a symlink.
async fn is_dir(path: &Path) -> Result<bool, Failure> {
    let path = path.to_owned();
    blocking(move || match std::fs::symlink_metadata(&path) {
        Ok(meta) => Ok(meta.file_type().is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Failure::io("looking at", &path, &error)),
    })
    .await
}

/// Runs the build `spec` to the end, or to its first failing step.
pub(crate) async fn run<R: Runner>(system: &System<R>, spec: &BuildSpec) -> Result<(), Failure> {
    run_within(system, spec, BUILD_TIME_LIMIT).await
}

/// [`run`], with `total` for the whole build.
async fn run_within<R: Runner>(
    system: &System<R>,
    spec: &BuildSpec,
    total: Duration,
) -> Result<(), Failure> {
    users::require_ours(system, &spec.app).await?;
    let paths = &system.paths;
    let toolchain = paths.toolchains.join(spec.toolchain.as_str());
    if !is_dir(&toolchain).await? {
        return Err(Failure::new(
            HelperFailure::Io,
            format!("the toolchain {} is not installed", spec.toolchain),
        ));
    }
    let source = paths
        .apps
        .join(spec.app.as_str())
        .join("sources")
        .join(spec.release.to_string());
    if !is_dir(&source).await? {
        return Err(Failure::new(
            HelperFailure::Io,
            format!("the source {} is not a directory", source.display()),
        ));
    }
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let start = Instant::now();
    let stages = [Stage::Clean, Stage::Copy]
        .into_iter()
        .chain(spec.steps.as_slice().iter().map(Stage::Step));
    for stage in stages {
        let left = total.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(Failure::new(
                HelperFailure::BuildFailed,
                "the build ran out of time",
            ));
        }
        let command = command(paths, spec, stage, left, cpus);
        if let Err(error) = system.runner.run(&command).await {
            return Err(match stage {
                // Preparing the tree is the helper's work, not the app's.
                Stage::Clean | Stage::Copy => Failure::run("preparing the build", &error),
                Stage::Step(step) => Failure::new(
                    HelperFailure::BuildFailed,
                    format!("the build step {step:?} failed: {error}"),
                ),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
