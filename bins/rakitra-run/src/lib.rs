//! `rakitra-run`: locks an app's process down, then replaces itself with the
//! app (ADR 0039). `OpenRC` has no unit directives for a sandbox, so this is
//! where the app gets the isolation systemd gives through its unit.
//!
//! The spec, the plan, `--check`, the cgroup, the identity, the mounts,
//! Landlock, seccomp, and the exec. A step that fails stops the launch, so
//! no app ever runs with half a sandbox.
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

pub mod cgroup;
pub mod confine;
pub mod envfile;
pub mod exec;
pub mod filter;
pub mod identity;
pub mod mounts;
pub mod passwd;
pub mod plan;
pub mod podman;
pub mod spec;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod nstests;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Arg, ArgAction, ArgMatches, Command};
use tracing::{error, info, warn};

use crate::plan::Plan;

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The spec file.
    pub spec: PathBuf,
    /// Run even when the kernel lacks a feature that is not essential
    /// (Landlock), logging what is missing.
    pub allow_degraded: bool,
    /// Only read and check the spec, without launching anything.
    pub check: bool,
    /// What the file describes.
    pub kind: Kind,
}

/// What a spec file describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An instance of an app.
    Instance,
    /// A job: a build step or a clone.
    Job,
    /// A run of `podman` (ADR 0045), or of its stop commands.
    Podman {
        /// Run the stop commands.
        stop: bool,
    },
}

fn command() -> Command {
    Command::new("rakitra-run")
        .about("Runs a native app inside Rakitra's sandbox (OpenRC)")
        .version(env!("CARGO_PKG_VERSION"))
        .arg(
            Arg::new("spec")
                .required(true)
                .value_parser(clap::value_parser!(PathBuf))
                .help("The instance's spec file, written by rakitra-helper"),
        )
        .arg(
            Arg::new("allow-degraded")
                .long("allow-degraded")
                .action(ArgAction::SetTrue)
                .help("Launch without Landlock when the kernel lacks it"),
        )
        .arg(
            Arg::new("job")
                .long("job")
                .action(ArgAction::SetTrue)
                .help("The file is a build or clone job, not an instance's spec"),
        )
        .arg(
            Arg::new("podman")
                .long("podman")
                .action(ArgAction::SetTrue)
                .conflicts_with("job")
                .help("The file is a run of podman, without no_new_privs"),
        )
        .arg(
            Arg::new("stop")
                .long("stop")
                .action(ArgAction::SetTrue)
                .requires("podman")
                .help("Run the stop commands of a podman spec"),
        )
        .arg(
            Arg::new("check")
                .long("check")
                .action(ArgAction::SetTrue)
                .help("Check the spec and stop"),
        )
}

/// Reads the options from `args`, which exclude the program's name.
///
/// # Errors
///
/// clap's error for a missing or unknown argument, and for `--help` and
/// `--version`, which clap reports as errors that print and exit.
pub fn parse_args<I>(args: I) -> Result<Options, clap::Error>
where
    I: IntoIterator<Item = OsString>,
{
    let matches: ArgMatches = command()
        .try_get_matches_from(std::iter::once(OsString::from("rakitra-run")).chain(args))?;
    Ok(Options {
        spec: matches
            .get_one::<PathBuf>("spec")
            .cloned()
            .unwrap_or_default(),
        allow_degraded: matches.get_flag("allow-degraded"),
        check: matches.get_flag("check"),
        // clap refuses --podman with --job, and --stop without --podman.
        kind: if matches.get_flag("podman") {
            Kind::Podman {
                stop: matches.get_flag("stop"),
            }
        } else if matches.get_flag("job") {
            Kind::Job
        } else {
            Kind::Instance
        },
    })
}

/// The whole program.
pub fn main_with_args<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(error) => {
            // Usage errors go to stderr and --help/--version to stdout; if
            // even that write fails the exit code still tells.
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    // Fails only when a subscriber is already installed (a test calling this
    // twice). A log that cannot be written is dropped: the release build
    // aborts on panic.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .log_internal_errors(false)
        .try_init();
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            error!(error = %failure, "rakitra-run refused to launch");
            ExitCode::FAILURE
        }
    }
}

/// Why a launch stopped.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The spec was refused.
    #[error(transparent)]
    Spec(#[from] spec::SpecError),
    /// The app's account is missing or unusable.
    #[error(transparent)]
    Account(#[from] passwd::AccountError),
    /// The env file was refused.
    #[error(transparent)]
    Env(#[from] envfile::EnvFileError),
    /// The cgroup could not be set up.
    #[error(transparent)]
    Cgroup(#[from] cgroup::CgroupError),
    /// The mount namespace could not be arranged.
    #[error(transparent)]
    Mounts(#[from] mounts::MountError),
    /// Landlock could not be set up, or the kernel enforces too little.
    #[error(transparent)]
    Confine(#[from] confine::ConfineError),
    /// Root could not be given up.
    #[error(transparent)]
    Identity(#[from] identity::IdentityError),
    /// The seccomp filter could not be installed.
    #[error(transparent)]
    Filter(#[from] filter::FilterError),
    /// The app could not be started.
    #[error(transparent)]
    Exec(#[from] exec::ExecError),
    /// `podman` could not be set up or failed.
    #[error(transparent)]
    Podman(#[from] podman::PodmanError),
}

/// Reads the spec and, unless only checking, launches the app. Returns only
/// on failure: on success the process has become the app.
fn run(options: &Options) -> Result<(), RunError> {
    if let Kind::Podman { stop } = options.kind {
        let spec = spec::load_podman(&options.spec)?;
        let user = plan::user_name(&spec.app);
        info!(app = %spec.app, cgroup = %spec.cgroup.name(&spec.app), "podman spec accepted");
        let account = passwd::lookup(Path::new(PASSWD), &user)?;
        if options.check {
            return Ok(());
        }
        return podman::run(&spec, &account, stop);
    }
    if options.kind == Kind::Job {
        let job = spec::load_job(&options.spec)?;
        let plan = Plan::job(&job);
        info!(
            app = %plan.app,
            program = %plan.program.display(),
            cgroup = %plan.cgroup.display(),
            "job accepted"
        );
        let account = passwd::lookup(Path::new(PASSWD), &plan.user)?;
        if options.check {
            return Ok(());
        }
        // The job's own variables, then the env file's, as in a unit.
        let mut env: Vec<envfile::Var> = job
            .env
            .into_iter()
            .map(|(name, value)| (name, zeroize::Zeroizing::new(value)))
            .collect();
        if job.env_file.is_some() {
            env.extend(envfile::load(&plan.env_file)?);
        }
        return launch(options, &plan, &account, &env);
    }
    let spec = spec::load(&options.spec)?;
    let plan = Plan::new(&spec);
    info!(
        app = %plan.app,
        port = plan.port,
        program = %plan.program.display(),
        cgroup = %plan.cgroup.display(),
        "spec accepted"
    );
    let account = passwd::lookup(Path::new(PASSWD), &plan.user)?;
    if options.check {
        return Ok(());
    }
    let mut env = envfile::load(&plan.env_file)?;
    env.extend(envfile::load_connections(
        std::path::Path::new(plan::CONNECT_DIR),
        spec.app.as_str(),
    )?);
    launch(options, &plan, &account, &env)
}

/// Confines the process as `plan` says and becomes the program.
#[cfg_attr(coverage_nightly, coverage(off))]
fn launch(
    options: &Options,
    plan: &Plan,
    account: &passwd::Account,
    env: &[envfile::Var],
) -> Result<(), RunError> {
    let root = Path::new(plan::CGROUP_ROOT);
    cgroup::ensure_unified(root)?;
    cgroup::apply(root, plan)?;
    mounts::apply(plan)?;
    // The ruleset's paths are opened as root; it is enforced once root is gone.
    let landlock = confine::prepare(&confine::rules(plan), plan.port)?;
    identity::drop_privileges(account)?;
    for missing in landlock.enforce(options.allow_degraded)? {
        warn!(missing, "degraded");
    }
    filter::install()?;
    Err(exec::exec(plan, account, env).into())
}

/// The account database.
const PASSWD: &str = "/etc/passwd";

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_spec_is_required_and_flags_default_off() {
        let options = parse_args(args(&["/etc/rakitra/run/web--20001.json"])).unwrap();

        assert_eq!(
            options.spec,
            PathBuf::from("/etc/rakitra/run/web--20001.json")
        );
        assert!(!options.allow_degraded);
        assert!(!options.check);
        assert_eq!(options.kind, Kind::Instance);
        assert!(parse_args(args(&[])).is_err());
    }

    #[test]
    fn flags_are_read_and_unknown_ones_refused() {
        let options = parse_args(args(&["--allow-degraded", "--check", "spec.json"])).unwrap();

        assert!(options.allow_degraded);
        assert!(options.check);
        assert!(parse_args(args(&["--shell", "spec.json"])).is_err());
        assert!(parse_args(args(&["a.json", "b.json"])).is_err());
    }

    #[test]
    fn job_is_a_flag_and_a_missing_job_is_refused() {
        let options = parse_args(args(&["--job", "/etc/rakitra/run/build-web.json"])).unwrap();
        assert_eq!(options.kind, Kind::Job);
        let options = Options {
            spec: PathBuf::from("/nonexistent/build-web.json"),
            allow_degraded: false,
            check: false,
            kind: Kind::Job,
        };
        assert!(matches!(
            run(&options),
            Err(RunError::Spec(spec::SpecError::Io { .. }))
        ));
    }

    #[test]
    fn a_launch_with_a_missing_spec_is_refused() {
        let options = Options {
            spec: PathBuf::from("/nonexistent/web--20001.json"),
            allow_degraded: true,
            check: false,
            kind: Kind::Instance,
        };

        assert!(matches!(
            run(&options),
            Err(RunError::Spec(spec::SpecError::Io { .. }))
        ));
    }

    #[test]
    fn help_and_version_succeed_and_a_usage_error_exits_with_two() {
        assert_eq!(main_with_args(args(&["--help"])), ExitCode::SUCCESS);
        assert_eq!(main_with_args(args(&["--version"])), ExitCode::SUCCESS);
        assert_eq!(main_with_args(args(&[])), ExitCode::from(2));
        assert_eq!(main_with_args(args(&["--shell", "x"])), ExitCode::from(2));
    }

    #[test]
    fn a_launch_that_is_refused_exits_with_failure() {
        assert_eq!(
            main_with_args(args(&["--check", "/nonexistent/web--20001.json"])),
            ExitCode::FAILURE
        );
    }
}
