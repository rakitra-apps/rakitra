//! Running rootless `podman` for a container app on a host without systemd
//! (ADR 0045).
//!
//! It does what the app's units do with systemd: a cgroup with the limits,
//! handed over to the app's user, a runtime directory, and the user's
//! identity. It does not set `no_new_privs`, which would stop `newuidmap`
//! from mapping the container's users, so it installs neither seccomp nor
//! Landlock either. The program is always `podman`; a spec gives only its
//! arguments.
//!
//! Container logs go through a named pipe that the user owns: Podman writes
//! to it, also after it restarted a container, and `cat` copies it into the
//! app's log, which stays root's.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, chown};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rakitra_ipc::helper::{
    CONTAINER_RUN_ROOT, PodmanCgroup, PodmanSpec, PodmanStep, log_pipe_name,
};
use zeroize::Zeroizing;

use crate::envfile::{self, Var};
use crate::passwd::Account;
use crate::plan::{CGROUP_ROOT, CONNECT_DIR, ENV_DIR, user_name};
use crate::{cgroup, identity};

/// The one program a spec runs.
const PODMAN: &str = "/usr/bin/podman";

/// What copies the container logs.
const CAT: &str = "/bin/cat";

/// The `PATH` of `podman`, where its helpers are.
const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// Where the log of each app is, as the helper reads it.
const LOG_DIR: &str = "/var/log/rakitra";

/// The CPU period of `cpu.max`, in microseconds.
const CPU_PERIOD_US: u64 = 100_000;

/// Why `podman` was not run, or did not do its work.
#[derive(Debug, thiserror::Error)]
pub enum PodmanError {
    /// A file, directory, or process could not be used.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: String,
        /// What the system said.
        source: io::Error,
    },
    /// A command of `podman` failed.
    #[error("podman {command} failed: {status}")]
    Failed {
        /// The command, without its arguments.
        command: String,
        /// How it ended.
        status: std::process::ExitStatus,
    },
}

fn io_error(what: impl Into<String>) -> impl FnOnce(io::Error) -> PodmanError {
    let what = what.into();
    move |source| PodmanError::Io { what, source }
}

/// The `cpu.max` line of `percent` of one CPU.
fn cpu_max(percent: Option<u32>) -> String {
    match percent {
        Some(percent) => format!(
            "{} {CPU_PERIOD_US}",
            u64::from(percent).saturating_mul(CPU_PERIOD_US / 100)
        ),
        None => format!("max {CPU_PERIOD_US}"),
    }
}

/// The runtime directory of the app of `spec`.
fn runtime_dir(spec: &PodmanSpec) -> PathBuf {
    Path::new(CONTAINER_RUN_ROOT).join(spec.app.as_str())
}

/// The whole environment of `podman`. As in a systemd unit, the app's env
/// file wins over the defaults.
fn environment(
    spec: &PodmanSpec,
    vars: &[Var],
    runtime: &Path,
) -> Vec<(String, Zeroizing<String>)> {
    let user = user_name(&spec.app);
    let fixed = [
        ("PATH", PATH.to_owned()),
        ("HOME", spec.home.clone()),
        ("XDG_RUNTIME_DIR", runtime.display().to_string()),
        ("USER", user.clone()),
        ("LOGNAME", user),
    ];
    let mut out: Vec<(String, Zeroizing<String>)> = Vec::new();
    let all = fixed
        .into_iter()
        .map(|(name, value)| (name.to_owned(), Zeroizing::new(value)))
        .chain(vars.iter().cloned());
    for (name, value) in all {
        out.retain(|(existing, _)| *existing != name);
        out.push((name, value));
    }
    out
}

/// `podman` with the arguments of `step`.
fn command(spec: &PodmanSpec, step: &PodmanStep, env: &[(String, Zeroizing<String>)]) -> Command {
    let mut command = Command::new(PODMAN);
    command
        .args(&step.args)
        .env_clear()
        .envs(
            env.iter()
                .map(|(name, value)| (name, OsStr::new(value.as_str()))),
        )
        .current_dir(&spec.home);
    command
}

/// The command of `step` without its options and arguments, for a message:
/// those may hold values of the app.
fn verb(step: &PodmanStep) -> String {
    step.args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .cloned()
        .unwrap_or_default()
}

/// Runs `step` and waits for it.
fn wait(
    spec: &PodmanSpec,
    step: &PodmanStep,
    env: &[(String, Zeroizing<String>)],
) -> Result<(), PodmanError> {
    let status = command(spec, step, env)
        .status()
        .map_err(io_error("starting podman"))?;
    if status.success() || step.ignore_failure {
        Ok(())
    } else {
        Err(PodmanError::Failed {
            command: verb(step),
            status,
        })
    }
}

/// Makes the app's runtime directory, owned by its user, under a directory
/// only root can write.
fn make_runtime_dir(dir: &Path, account: &Account) -> Result<(), PodmanError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(CONTAINER_RUN_ROOT)
        .map_err(io_error(format!("making {CONTAINER_RUN_ROOT}")))?;
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io_error(format!("making {}", dir.display()))(error)),
    }
    chown(dir, Some(account.uid), Some(account.gid))
        .map_err(io_error(format!("handing over {}", dir.display())))
}

/// Opens the app's log for appending, while still root.
fn open_log(spec: &PodmanSpec) -> Result<File, PodmanError> {
    let path = Path::new(LOG_DIR).join(format!("{}.log", spec.app));
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .map_err(io_error(format!("opening {}", path.display())))
}

/// Makes the pipe `path` anew and leaves `cat` copying it into `log`. It is
/// opened for writing too, so that it does not end when a container does.
#[expect(
    clippy::zombie_processes,
    reason = "cat outlives the launcher, which becomes podman; the cgroup ends it"
)]
fn forward_logs(path: &Path, log: File) -> Result<(), PodmanError> {
    let making = || format!("making the log pipe {}", path.display());
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(making())(error)),
    }
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .map_err(|errno| io_error(making())(errno.into()))?;
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(io_error(making()))?;
    Command::new(CAT)
        .env_clear()
        .stdin(pipe)
        .stdout(log)
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(io_error("starting the log copy"))
}

/// Runs the commands of `spec` as `account`. When starting, the last one
/// replaces this process, so it returns only on failure.
///
/// # Errors
///
/// A [`crate::RunError`] for the first step that fails.
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) fn run(spec: &PodmanSpec, account: &Account, stop: bool) -> Result<(), crate::RunError> {
    let runtime = runtime_dir(spec);
    let vars = if spec.env_file && !stop {
        let mut vars = envfile::load(&Path::new(ENV_DIR).join(format!("{}.env", spec.app)))?;
        vars.extend(envfile::load_connections(
            Path::new(CONNECT_DIR),
            spec.app.as_str(),
        )?);
        vars
    } else {
        Vec::new()
    };
    let env = environment(spec, &vars, &runtime);
    make_runtime_dir(&runtime, account)?;
    let mut log = None;
    if !stop {
        let root = Path::new(CGROUP_ROOT);
        cgroup::ensure_unified(root)?;
        let name = spec.cgroup.name(&spec.app);
        // The keeper's cgroup holds the pause process, which must stay.
        if spec.cgroup != PodmanCgroup::Keeper {
            cgroup::reset(root, OsStr::new(&name))?;
        }
        let memory = spec.memory.map(rakitra_core::MemorySize::bytes);
        let dir = cgroup::join(
            root,
            OsStr::new(&name),
            memory,
            &cpu_max(spec.cpu_percent),
            spec.pids,
        )?;
        cgroup::hand_over(&dir, account.uid, account.gid)?;
        if let PodmanCgroup::Instance(port) = spec.cgroup {
            log = Some((port, open_log(spec)?));
        }
    }
    identity::drop_to_podman_user(account)?;
    if let Some((port, log)) = log {
        forward_logs(&runtime.join(log_pipe_name(port)), log)?;
    }
    if stop {
        for step in &spec.stop {
            wait(spec, step, &env)?;
        }
        return Ok(());
    }
    let Some((last, first)) = spec.start.split_last() else {
        return Ok(());
    };
    for step in first {
        wait(spec, step, &env)?;
    }
    let source = command(spec, last, &env).exec();
    Err(io_error("starting podman")(source).into())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn spec() -> PodmanSpec {
        serde_json::from_str(
            r#"{"app":"web","cgroup":"task","memory":null,"cpu_percent":null,"pids":64,"home":"/h","env_file":false,"start":[],"stop":[]}"#,
        )
        .unwrap()
    }

    fn step(args: &[&str], ignore_failure: bool) -> PodmanStep {
        PodmanStep {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            ignore_failure,
        }
    }

    #[test]
    fn cpu_percent_becomes_a_quota_per_period() {
        assert_eq!(cpu_max(None), "max 100000");
        assert_eq!(cpu_max(Some(50)), "50000 100000");
        assert_eq!(cpu_max(Some(200)), "200000 100000");
    }

    #[test]
    fn the_environment_names_the_app_and_its_env_file_wins() {
        let vars = vec![("PATH".to_owned(), Zeroizing::new("/x".to_owned()))];

        let env = environment(&spec(), &vars, Path::new("/run/r"));

        let get = |name: &str| {
            env.iter()
                .find(|(existing, _)| existing == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(get("PATH"), Some("/x"));
        assert_eq!(get("HOME"), Some("/h"));
        assert_eq!(get("XDG_RUNTIME_DIR"), Some("/run/r"));
        assert_eq!(get("USER"), Some("rk-web"));
        assert_eq!(env.len(), 5);
    }

    #[test]
    fn a_command_is_podman_with_the_arguments_and_nothing_else() {
        let command = command(&spec(), &step(&["--root=/r", "ps"], false), &[]);

        assert_eq!(command.get_program(), PODMAN);
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--root=/r", "ps"]);
        assert_eq!(command.get_current_dir(), Some(Path::new("/h")));
    }

    #[test]
    fn a_failure_names_the_command_without_its_values() {
        assert_eq!(
            verb(&step(&["--root=/r", "run", "--env=A=secret"], false)),
            "run"
        );
        assert_eq!(verb(&step(&[], false)), "");
    }
}
