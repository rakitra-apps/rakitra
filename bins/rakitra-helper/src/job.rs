//! Builds and clones on a host without systemd (ADR 0040).
//!
//! With systemd, each step runs in a transient unit that `systemd-run`
//! sets up and stops at its time. On `OpenRC` the helper runs
//! `rakitra-run --job <file>`, which confines the step as it does an
//! instance and becomes it; the helper bounds its time, and what the step
//! left behind is killed through its cgroup (`cgroup.kill`), which holds
//! every process it started, however they detached.

use std::path::PathBuf;
use std::time::Duration;

use rakitra_core::AppName;
use rakitra_ipc::helper::{HelperFailure, JobSpec};
use tracing::warn;

use crate::openrc::{LAUNCHER, degraded_allowed, make_private_dir};
use crate::runner::{Runner, SystemCommand};
use crate::system::{Failure, System, blocking, write_atomic};

/// The cgroup of an app's builds under `rakitra/`, as `rakitra-run` makes it.
fn cgroup_name(app: &AppName) -> String {
    format!("build-{app}")
}

/// The name of an app's job file.
fn file_name(app: &AppName) -> String {
    format!("{}.json", cgroup_name(app))
}

/// How many times the cgroup is looked at for being empty, and how long
/// between looks: the kernel kills its processes at once, but a process
/// in uninterruptible sleep leaves when the sleep does.
const EMPTY_LOOKS: u32 = 50;
const EMPTY_WAIT: Duration = Duration::from_millis(100);

/// Writes `job` for `rakitra-run` and returns the command that runs it for
/// at most `limit`.
pub(crate) async fn prepare<R: Runner>(
    system: &System<R>,
    job: &JobSpec,
    limit: Duration,
) -> Result<SystemCommand, Failure> {
    let degraded = degraded_allowed(system).await?;
    let json = serde_json::to_vec(job)
        .map_err(|error| Failure::new(HelperFailure::Io, format!("encoding the job: {error}")))?;
    let dir = system.paths.run_specs.clone();
    let name = file_name(&job.app);
    let path: PathBuf = dir.join(&name);
    blocking(move || {
        make_private_dir(&dir)?;
        write_atomic(&dir, &name, &json, 0o600)
    })
    .await?;
    let mut args = Vec::new();
    if degraded {
        args.push("--allow-degraded".to_owned());
    }
    args.push("--job".to_owned());
    args.push(path.display().to_string());
    // The timeout is the step's limit itself: nothing else stops it.
    Ok(SystemCommand::new(LAUNCHER, args).with_timeout(limit))
}

/// Kills every process of `app`'s build cgroup and waits for it to empty.
pub(crate) async fn kill<R: Runner>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    kill_at(system.paths.cgroup.join(cgroup_name(app))).await
}

/// Kills every process of the cgroup at `dir` and waits for it to empty.
pub(crate) async fn kill_at(dir: std::path::PathBuf) -> Result<(), Failure> {
    blocking(move || kill_dir(&dir)).await
}

/// Whether `name` is a build cgroup. An instance of an app whose name starts
/// with `build-` is not: its cgroup has `--`, which no app name has.
fn is_build_cgroup(name: &str) -> bool {
    name.starts_with("build-") && !name.contains("--")
}

/// Kills the build cgroups of every app.
pub(crate) async fn kill_all<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    let root = system.paths.cgroup.clone();
    blocking(move || {
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(Failure::io("listing", &root, &error)),
        };
        for entry in entries {
            let entry = entry.map_err(Failure::io_with("listing", &root))?;
            if entry.file_name().to_str().is_some_and(is_build_cgroup) {
                kill_dir(&entry.path())?;
            }
        }
        Ok(())
    })
    .await
}

/// Writes `1` to the cgroup's `cgroup.kill` and waits for `cgroup.procs`
/// to be empty. A cgroup that is not there has nothing to kill.
fn kill_dir(dir: &std::path::Path) -> Result<(), Failure> {
    kill_dir_waiting(dir, EMPTY_LOOKS, EMPTY_WAIT)
}

/// [`kill_dir`], looking `looks` times, `wait` apart.
fn kill_dir_waiting(dir: &std::path::Path, looks: u32, wait: Duration) -> Result<(), Failure> {
    let kill = dir.join("cgroup.kill");
    match std::fs::OpenOptions::new().write(true).open(&kill) {
        Ok(mut file) => {
            std::io::Write::write_all(&mut file, b"1")
                .map_err(Failure::io_with("writing", &kill))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Failure::io("opening", &kill, &error)),
    }
    let procs = dir.join("cgroup.procs");
    for _ in 0..looks {
        match std::fs::read(&procs) {
            Ok(text) if text.iter().all(u8::is_ascii_whitespace) => return Ok(()),
            Ok(_) => std::thread::sleep(wait),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(Failure::io("reading", &procs, &error)),
        }
    }
    warn!(cgroup = %dir.display(), "the cgroup did not empty");
    Err(Failure::new(
        HelperFailure::Io,
        format!("the processes of {} did not stop", dir.display()),
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
