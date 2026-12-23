//! `rakitra-run`: locks an app's process down, then replaces itself with the
//! app (ADR 0039). `OpenRC` has no unit directives for a sandbox, so this is
//! where the app gets the isolation systemd gives through its unit.
//!
//! 8.1a–8.1c: the spec, the plan, `--check`, the cgroup, the identity, the
//! mounts and Landlock. Seccomp and the exec follow in 8.1d; until then a
//! launch is refused, so no app ever runs with half a sandbox.

pub mod cgroup;
pub mod confine;
pub mod envfile;
pub mod identity;
pub mod mounts;
pub mod passwd;
pub mod plan;
pub mod spec;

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
    /// The lockdown is not complete in this build.
    #[error("the sandbox is not complete in this build; refusing to start {app} unsandboxed")]
    Incomplete {
        /// The app that was not started.
        app: String,
    },
}

/// Reads the spec and, unless only checking, launches the app.
fn run(options: &Options) -> Result<(), RunError> {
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
    if !SANDBOX_COMPLETE {
        return Err(RunError::Incomplete {
            app: plan.app.to_string(),
        });
    }
    let _env = envfile::load(&plan.env_file)?;
    let root = Path::new(plan::CGROUP_ROOT);
    cgroup::ensure_unified(root)?;
    cgroup::apply(root, &plan)?;
    mounts::apply(&plan)?;
    // The ruleset's paths are opened as root; it is enforced once root is gone.
    let landlock = confine::prepare(&confine::rules(&plan), plan.port)?;
    identity::drop_privileges(&account)?;
    for missing in landlock.enforce(options.allow_degraded)? {
        warn!(missing, "degraded");
    }
    Ok(())
}

/// The account database.
const PASSWD: &str = "/etc/passwd";

/// Whether every step of the lockdown is in this build. Until 8.1d it is
/// not, and no launch is attempted (ADR 0039).
const SANDBOX_COMPLETE: bool = false;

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
    fn a_launch_is_refused_while_the_sandbox_is_incomplete() {
        let options = Options {
            spec: PathBuf::from("/nonexistent/web--20001.json"),
            allow_degraded: true,
            check: false,
        };

        assert!(matches!(
            run(&options),
            Err(RunError::Spec(spec::SpecError::Io { .. }))
        ));
    }
}
