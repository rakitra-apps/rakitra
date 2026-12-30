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
use std::process::{Child, Command, Stdio};

use rakitra_ipc::helper::{
    CONTAINER_RUN_ROOT, PodmanCgroup, PodmanSpec, PodmanStep, SHORT_CONTAINER_RUN_ROOT,
    container_run_root, log_pipe_name,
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
    Path::new(container_run_root(&spec.app)).join(spec.app.as_str())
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
/// The parent that every app's runtime directory like `dir` shares.
fn runtime_root(dir: &Path) -> &'static str {
    if dir.starts_with(SHORT_CONTAINER_RUN_ROOT) {
        SHORT_CONTAINER_RUN_ROOT
    } else {
        CONTAINER_RUN_ROOT
    }
}

fn make_runtime_dir(dir: &Path, account: &Account) -> Result<(), PodmanError> {
    let root = runtime_root(dir);
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(root)
        .map_err(io_error(format!("making {root}")))?;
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
/// `cat` outlives the launcher, which becomes `podman`; the cgroup ends it.
fn forward_logs(path: &Path, log: File) -> Result<Child, PodmanError> {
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
        // Not waited for: this process becomes podman.
        drop(forward_logs(&runtime.join(log_pipe_name(port)), log)?);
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

    #[test]
    fn a_runtime_directory_is_made_under_the_root_it_is_in() {
        for root in [CONTAINER_RUN_ROOT, SHORT_CONTAINER_RUN_ROOT] {
            assert_eq!(runtime_root(&Path::new(root).join("shop")), root);
        }
    }

    #[test]
    fn the_runtime_directory_of_a_long_name_is_the_short_one() {
        let mut long = spec();
        long.app = "a".repeat(29).parse().unwrap();

        assert_eq!(
            runtime_dir(&spec()),
            Path::new("/run/rakitra-containers/web")
        );
        assert_eq!(
            runtime_dir(&long),
            Path::new("/run/rkc").join(long.app.as_str())
        );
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

    fn account() -> Account {
        Account {
            uid: 1001,
            gid: 1001,
            home: "/".to_owned(),
        }
    }

    #[test]
    fn what_podman_writes_to_the_pipe_reaches_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("web.log.pipe");
        let log = dir.path().join("web.log");
        // A pipe left by the last start is replaced.
        fs::write(&pipe, "stale").unwrap();

        let mut cat = forward_logs(&pipe, File::create(&log).unwrap()).unwrap();
        fs::write(&pipe, "hello\n").unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while fs::read_to_string(&log).unwrap() != "hello\n" {
            assert!(std::time::Instant::now() < until, "nothing was copied");
            std::thread::yield_now();
        }

        cat.kill().unwrap();
        cat.wait().unwrap();
    }

    #[test]
    fn a_pipe_that_cannot_be_made_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let log = || File::create(dir.path().join("web.log")).unwrap();

        let inside_a_file = forward_logs(&dir.path().join("web.log/pipe"), log());
        let nowhere = forward_logs(&dir.path().join("nowhere/pipe"), log());

        for result in [inside_a_file, nowhere] {
            let error = result.map(|_| ()).unwrap_err().to_string();
            assert!(error.starts_with("making the log pipe"), "{error}");
        }
    }

    #[test]
    fn a_command_is_waited_for_and_its_failure_reported() {
        crate::nstests::in_namespace(
            "podman::tests::a_command_is_waited_for_and_its_failure_reported",
            || {
                // A shell stands in for podman, over an empty /usr/bin.
                let shell = fs::read("/bin/sh").unwrap();
                let mut spec = spec();
                spec.home = "/".to_owned();
                crate::nstests::tmpfs_on("/usr/bin");
                let run = |script: &str, ignore| wait(&spec, &step(&["-c", script], ignore), &[]);

                let absent = run("exit 0", false).unwrap_err().to_string();
                fs::write(PODMAN, shell).unwrap();
                fs::set_permissions(PODMAN, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                    .unwrap();
                run("exit 0", false).unwrap();
                run("exit 3", true).unwrap();
                let failed = run("exit 3", false).unwrap_err().to_string();

                assert!(absent.starts_with("starting podman: "), "{absent}");
                assert!(failed.starts_with("podman exit 3 failed: "), "{failed}");
            },
        );
    }

    #[test]
    fn the_runtime_directory_is_the_users_alone_and_may_be_there_already() {
        crate::nstests::in_namespace(
            "podman::tests::the_runtime_directory_is_the_users_alone_and_may_be_there_already",
            || {
                use std::os::unix::fs::MetadataExt as _;
                crate::nstests::tmpfs_on("/run");
                let dir = runtime_dir(&spec());

                make_runtime_dir(&dir, &account()).unwrap();
                make_runtime_dir(&dir, &account()).unwrap();
                let meta = fs::metadata(&dir).unwrap();
                assert_eq!(
                    (meta.uid(), meta.gid(), meta.mode() & 0o777),
                    (1001, 1001, 0o700)
                );

                let deep = make_runtime_dir(&dir.join("a/b"), &account()).unwrap_err();
                assert!(deep.to_string().starts_with("making "), "{deep}");
                let unknown = Account {
                    uid: 4_000_000_000,
                    ..account()
                };
                let owner = make_runtime_dir(&dir, &unknown).unwrap_err();
                assert!(owner.to_string().starts_with("handing over "), "{owner}");

                crate::nstests::tmpfs_on("/run");
                fs::create_dir_all(Path::new(CONTAINER_RUN_ROOT).parent().unwrap()).unwrap();
                fs::write(CONTAINER_RUN_ROOT, "").unwrap();
                let root = make_runtime_dir(&dir, &account()).unwrap_err();
                assert!(root.to_string().contains(CONTAINER_RUN_ROOT), "{root}");
            },
        );
    }

    #[test]
    fn the_log_is_opened_for_appending_and_closed_to_others() {
        crate::nstests::in_namespace(
            "podman::tests::the_log_is_opened_for_appending_and_closed_to_others",
            || {
                use std::os::unix::fs::MetadataExt as _;
                crate::nstests::tmpfs_on("/var/log");

                let missing = open_log(&spec()).unwrap_err().to_string();
                fs::create_dir(LOG_DIR).unwrap();
                open_log(&spec()).unwrap();
                let meta = fs::metadata(Path::new(LOG_DIR).join("web.log")).unwrap();

                assert!(missing.starts_with("opening "), "{missing}");
                assert_eq!(meta.mode() & 0o777, 0o600);
            },
        );
    }
}
