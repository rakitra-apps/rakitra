//! Runs a build as the app's user (ADR 0012).
//!
//! A build runs the app's own code: `npm ci` runs every package's install
//! script. So each step runs as `rk-<app>`, in a transient unit started
//! with `systemd-run --wait`, under the same sandbox as the app's own
//! units, with a memory limit, all the server's CPUs and no more, and the
//! time left of the build's 30 minutes. The only places it can write are
//! its cache directory, `/var/cache/rakitra-build/<app>`, which the helper
//! makes for the user and closes to other apps (see `app_dirs`), and its
//! private `/tmp`.
//!
//! On a host without systemd (`OpenRC`, ADR 0040) each step is instead a
//! `rakitra-run --job` under the same user, places and limits; see `job`.
//!
//! The steps, in order:
//!
//! 0. with the build slot held, so that removing an app's data never races
//!    the build, the helper makes or fixes the app's directories, as it does
//!    when it makes the user;
//! 1. the helper stops every build unit still running: with the build slot
//!    held, any such unit was left behind, by a helper that stopped during
//!    a build or by a step that outlived its limit;
//! 2. the helper removes `<cache>/work`, the previous build's tree, with
//!    `remove_dir_all`, which never follows a symlink: the app's user could
//!    not remove a directory it had made read-only, and nothing of the app
//!    runs any more;
//! 3. `cp -R <source> <cache>/work`, a copy of the source `rakitrad` put in
//!    `/srv/rakitra/apps/<app>/sources/<deployment>`, made by the app's user so
//!    that nothing the source holds is ever copied as root;
//! 4. the build's own steps, in `<cache>/work`, with the toolchain's `bin`
//!    first in `PATH`.
//!
//! One build runs at a time on the whole server (ADR 0012). Another one
//! asked for meanwhile is refused as `in_use`, so a build that `rakitrad`
//! gave up on (it restarted, say) never shares its tree with the next, and
//! builds never take more than one of the helper's connection slots.
//! Removing an app's data holds the same slot.
//!
//! Each command line is fixed here; from `rakitrad` come only typed names.
//! `rakitrad` copies the result into the release afterwards (step 3.4c).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rakitra_core::AppName;
use rakitra_ipc::helper::{BUILD_TIME_LIMIT, BuildSpec, BuildStep, HelperFailure, JobSpec};
use tokio::time::Instant;

use crate::app_dirs;
use crate::build_log;
use crate::runner::{CP, RunError, Runner, SYSTEMCTL, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name};
use crate::unit::{SANDBOX, SYSTEM_PATH};
use crate::users;

/// The build directories under `/var/cache`, one per app.
pub(crate) const CACHE_DIR: &str = "rakitra-build";

/// The most memory a build may use (ADR 0012).
const MEMORY_MAX: &str = "1G";

/// The most processes and threads a build may have.
const TASKS_MAX: u32 = 1024;

/// [`MEMORY_MAX`] in bytes, for `memory.max`.
const MEMORY_BYTES: u64 = 1 << 30;

/// The most processes and threads a build may have under `rakitra-run`,
/// the instances' limit (ADR 0040).
const JOB_PIDS_MAX: u32 = 512;

/// How long `systemd-run` may take beyond the step's own limit, which
/// systemd enforces, to stop the step and report.
const GRACE: Duration = Duration::from_secs(60);

/// How long systemd gives a step to stop once its time is up, before it
/// kills it: well inside [`GRACE`].
const STOP_TIMEOUT_SEC: u32 = 15;

/// Every build unit, whatever its app. No instance unit can match: an app
/// name never starts with a hyphen.
const ALL_BUILDS: &str = "rakitra--build-*.service";

/// The one build slot, held for as long as a build runs, or an app's build
/// directory is removed.
pub(crate) struct Slot<'a>(&'a AtomicBool);

impl<'a> Slot<'a> {
    /// Takes the slot, or refuses with `in_use` while it is held: `what`
    /// says what must wait.
    pub(crate) fn take(building: &'a AtomicBool, what: &str) -> Result<Self, Failure> {
        building
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self(building))
            .map_err(|_| {
                Failure::new(
                    HelperFailure::InUse,
                    format!("a build is running; {what} must wait"),
                )
            })
    }
}

/// Stops every build unit still running. Called with the slot held, so each
/// one was left behind and nothing waits for it.
pub(crate) async fn stop_builds<R: Runner>(
    system: &System<R>,
    _slot: &Slot<'_>,
) -> Result<(), Failure> {
    if system.init == crate::manager::Init::OpenRc {
        return crate::job::kill_all(system).await;
    }
    let command = SystemCommand::new(SYSTEMCTL, ["stop", "--no-ask-password", "--", ALL_BUILDS]);
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("stopping the builds left behind", &error))
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// What one step of a build does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage<'a> {
    /// Copies the source into the build's tree.
    Copy,
    /// One of the build's own steps.
    Step(&'a BuildStep),
}

/// The name of the transient unit an app's build steps run in.
pub(crate) fn unit_name(app: &AppName) -> String {
    format!("rakitra--build-{app}")
}

/// The environment of every step, as name and value, for the cache
/// directory `cache` and the toolchain at `toolchain`.
fn environment(cache: &str, toolchain: &str) -> Vec<(&'static str, String)> {
    vec![
        ("HOME", cache.to_owned()),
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
    ]
}

/// The program and arguments of `stage`.
fn argv(stage: Stage<'_>, toolchain: &str, source: &str, work: &str) -> Vec<String> {
    match stage {
        Stage::Copy => vec![
            CP.to_owned(),
            "-R".to_owned(),
            "--".to_owned(),
            source.to_owned(),
            work.to_owned(),
        ],
        Stage::Step(BuildStep::NpmCi) => vec![format!("{toolchain}/bin/npm"), "ci".to_owned()],
        Stage::Step(BuildStep::NpmRunBuild) => vec![
            format!("{toolchain}/bin/npm"),
            "run".to_owned(),
            "build".to_owned(),
        ],
        Stage::Step(BuildStep::GoBuild { package }) => vec![
            format!("{toolchain}/bin/go"),
            "build".to_owned(),
            "-trimpath".to_owned(),
            "-o".to_owned(),
            ".rakitra/app".to_owned(),
            package
                .as_ref()
                .map_or_else(|| ".".to_owned(), |package| format!("./{package}")),
        ],
    }
}

/// The job that runs `stage` of `spec` under `rakitra-run` on `OpenRC`: the
/// same user, places, limits and environment as [`command`] gives the
/// transient unit.
pub(crate) fn job(
    system_paths: &crate::system::Paths,
    spec: &BuildSpec,
    stage: Stage<'_>,
    cpus: usize,
) -> JobSpec {
    let app = &spec.app;
    let cache = system_paths.build_cache.join(app.as_str());
    let work = cache.join("work").display().to_string();
    let toolchain = system_paths
        .toolchains
        .join(spec.toolchain.as_str())
        .display()
        .to_string();
    let source = system_paths
        .apps
        .join(app.as_str())
        .join("sources")
        .join(spec.deployment.to_string())
        .display()
        .to_string();
    let cache = cache.display().to_string();
    let mut words = argv(stage, &toolchain, &source, &work).into_iter();
    let program = words.next().unwrap_or_default();
    let (workdir, readable) = match stage {
        Stage::Copy => (cache.clone(), vec![source]),
        Stage::Step(_) => (work, Vec::new()),
    };
    JobSpec {
        app: app.clone(),
        program,
        args: words.collect(),
        workdir,
        readable,
        writable: cache.clone(),
        env: environment(&cache, &toolchain)
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
        env_file: None,
        memory: MEMORY_BYTES,
        cpu_percent: u32::try_from(cpus.max(1).saturating_mul(100)).unwrap_or(u32::MAX),
        pids: JOB_PIDS_MAX,
    }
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
        .join(spec.deployment.to_string());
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
        Stage::Copy => &cache,
        Stage::Step(_) => &work,
    };
    let mut properties = vec![
        format!("User={user}"),
        format!("Group={user}"),
        format!("WorkingDirectory={working_dir}"),
        // The helper made it for the app's user, closed to other apps.
        format!("ReadWritePaths={cache}"),
        // rakitrad reads the result, through the directory's group, to copy
        // it into the release.
        "UMask=0022".to_owned(),
        format!("MemoryMax={MEMORY_MAX}"),
        format!("CPUQuota={cpu_percent}%"),
        format!("TasksMax={TASKS_MAX}"),
        format!("RuntimeMaxSec={}", limit.as_secs().max(1)),
        format!("TimeoutStopSec={STOP_TIMEOUT_SEC}"),
    ];
    properties.extend(SANDBOX.iter().map(|line| (*line).to_owned()));
    for (name, value) in environment(&cache, &toolchain) {
        properties.push(format!("Environment={name}={value}"));
    }
    args.extend(
        properties
            .into_iter()
            .map(|property| format!("--property={property}")),
    );
    args.push("--".to_owned());
    args.extend(argv(
        stage,
        &toolchain,
        &source.display().to_string(),
        &work,
    ));
    SystemCommand::new(SYSTEMD_RUN, args).with_timeout(limit.saturating_add(GRACE))
}

/// Whether `path` is a directory, without following a symlink.
pub(crate) async fn is_dir(path: &Path) -> Result<bool, Failure> {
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
    let user = users::require_ours(system, &spec.app).await?;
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
        .join(spec.deployment.to_string());
    if !is_dir(&source).await? {
        return Err(Failure::new(
            HelperFailure::Io,
            format!("the source {} is not a directory", source.display()),
        ));
    }
    let slot = Slot::take(&system.building, &format!("the build of {}", spec.app))?;
    // With the slot held, so an app's data being removed is never made again.
    app_dirs::prepare(system, &spec.app, user).await?;
    run_within(system, spec, &slot, BUILD_TIME_LIMIT).await
}

/// The time left of `total` since `start`, or a build failure once none is.
fn time_left(total: Duration, start: Instant) -> Result<Duration, Failure> {
    let left = total.saturating_sub(start.elapsed());
    if left.is_zero() {
        return Err(Failure::new(
            HelperFailure::BuildFailed,
            "the build ran out of time",
        ));
    }
    Ok(left)
}

/// [`run`] once the slot is held, with `total` for the whole build,
/// removing the previous tree included.
async fn run_within<R: Runner>(
    system: &System<R>,
    spec: &BuildSpec,
    slot: &Slot<'_>,
    total: Duration,
) -> Result<(), Failure> {
    let start = Instant::now();
    stop_builds(system, slot).await?;
    let paths = &system.paths;
    let work = paths.build_cache.join(spec.app.as_str()).join("work");
    let remove = blocking(move || match std::fs::remove_dir_all(&work) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::io("removing the previous build", &work, &error)),
    });
    tokio::time::timeout(time_left(total, start)?, remove)
        .await
        .map_err(|_| Failure::run("removing the previous build", &RunError::TimedOut))??;
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let stages = [Stage::Copy]
        .into_iter()
        .chain(spec.steps.as_slice().iter().map(Stage::Step));
    let openrc = system.init == crate::manager::Init::OpenRc;
    let log = build_log::start(system, &spec.app, spec.deployment).await?;
    for stage in stages {
        let title = match stage {
            Stage::Copy => "==> copying the source".to_owned(),
            Stage::Step(step) => format!("==> {step:?}"),
        };
        build_log::note(&log, title).await;
        let left = time_left(total, start)?;
        let outcome = if openrc {
            let job = job(paths, spec, stage, cpus);
            let command = crate::job::prepare(system, &job, left).await?;
            let outcome = system.runner.record(&command, &log).await;
            // Whatever the step started and left running goes with it.
            crate::job::kill(system, &spec.app).await?;
            outcome
        } else {
            system
                .runner
                .record(&command(paths, spec, stage, left, cpus), &log)
                .await
        };
        if let Err(error) = outcome {
            return Err(match (stage, &error) {
                // Without systemd the helper's own timeout is the limit.
                (Stage::Step(_), RunError::TimedOut) if openrc => {
                    Failure::new(HelperFailure::BuildFailed, "the build ran out of time")
                }
                // A step that ran and failed, or that systemd stopped at its
                // limit, is the app's build failing.
                (Stage::Step(step), RunError::Exit(_)) => Failure::new(
                    HelperFailure::BuildFailed,
                    format!("the build step {step:?} failed: {error}"),
                ),
                // Copying the source, a systemd-run that cannot start, or
                // one that outlived the step's limit: the host's problem.
                // A unit left running is stopped before the next build.
                (Stage::Copy, _) => Failure::run("copying the source", &error),
                (Stage::Step(_), RunError::Spawn(_) | RunError::TimedOut) => {
                    Failure::run("running a build step", &error)
                }
            });
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
