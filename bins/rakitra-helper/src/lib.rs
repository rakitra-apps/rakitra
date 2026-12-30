//! `rakitra-helper`: the only Rakitra process that runs as root.
//!
//! It listens on a Unix socket that only `rakitrad` may use and runs the
//! operations in [`rakitra_ipc::helper::HelperRequest`], nothing else. It
//! never opens a network connection.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Arg, ArgMatches, Command, value_parser};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info, warn};

mod app_dirs;
mod build;
mod build_log;
mod connections;
mod container_openrc;
mod containers;
mod database_dumps;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod database_requests_tests;
mod database_restores;
mod databases;
mod docker;
mod env_file;
mod fetch;
mod filelog;
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;
mod git_auth;
mod hardening;
mod image_build;
mod inventory;
mod job;
mod logs;
mod manage;
mod manager;
mod openrc;
mod runner;
mod server;
mod site;
mod socket;
mod subids;
mod system;
mod unit;
mod usage;
mod users;

// The fuzzing entry points never ship. Fuzz builds keep debug assertions on;
// a release build has them off and stops here.
#[cfg(all(feature = "fuzzing", not(debug_assertions)))]
compile_error!("the `fuzzing` feature is for fuzz/ only and must not be in a release build");

use manager::Init;
use runner::ProcessRunner;
use socket::SocketDir;
use system::{Paths, System};

/// Where the socket directory lives unless `--socket-dir` says otherwise.
const DEFAULT_SOCKET_DIR: &str = "/run/rakitra/helper";

/// Where `rakitrad` stages env files unless `--env-staging-dir` says
/// otherwise: inside its data directory.
const DEFAULT_ENV_STAGING_DIR: &str = "/var/lib/rakitra/env-staging";

/// Connections served at once; more are closed straight away.
const MAX_CONNECTIONS: usize = 16;

/// The smallest id accepted. 0 is root: a `rakitrad` running as root, or
/// with root's group, would make the privilege split pointless.
const MIN_ID: i64 = 1;

/// The largest id accepted: `u32::MAX` is `-1`, which `chown` reads as
/// "leave unchanged" and which no process runs as.
const MAX_ID: i64 = 4_294_967_294;

/// The helper's command-line settings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Config {
    /// The directory that holds `helper.sock`.
    socket_dir: SocketDir,
    /// The uid of `rakitrad`, the only peer accepted.
    allowed_uid: u32,
    /// The group of `rakitrad`, which may enter the socket directory.
    allowed_gid: u32,
    /// Where `rakitrad` stages env files for the helper to install.
    env_staging_dir: PathBuf,
}

fn command() -> Command {
    Command::new("rakitra-helper")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Runs Rakitra's privileged operations for rakitrad over a local socket")
        .arg(
            Arg::new("allowed-uid")
                .long("allowed-uid")
                .value_name("UID")
                .help("uid of rakitrad, the only process allowed to connect (not 0)")
                .required(true)
                .value_parser(value_parser!(u32).range(MIN_ID..=MAX_ID)),
        )
        .arg(
            Arg::new("allowed-gid")
                .long("allowed-gid")
                .value_name("GID")
                .help("group of rakitrad, which may enter the socket directory (not 0)")
                .required(true)
                .value_parser(value_parser!(u32).range(MIN_ID..=MAX_ID)),
        )
        .arg(
            Arg::new("socket-dir")
                .long("socket-dir")
                .value_name("DIR")
                .help("directory for helper.sock: absolute, without . or ..")
                .default_value(DEFAULT_SOCKET_DIR)
                .value_parser(|text: &str| SocketDir::new(Path::new(text))),
        )
        .arg(
            Arg::new("env-staging-dir")
                .long("env-staging-dir")
                .value_name("DIR")
                .help("where rakitrad stages env files: absolute, without . or ..")
                .default_value(DEFAULT_ENV_STAGING_DIR)
                .value_parser(|text: &str| {
                    SocketDir::new(Path::new(text)).map(|dir| dir.as_path().to_owned())
                }),
        )
}

/// Reads the settings from command-line arguments (without the program name).
///
/// # Errors
///
/// clap's error for missing, unknown or malformed arguments, and for
/// `--help` and `--version`, which clap reports as errors that print and
/// exit successfully.
fn parse_args<I>(args: I) -> Result<Config, clap::Error>
where
    I: IntoIterator<Item = OsString>,
{
    let matches = command()
        .try_get_matches_from(std::iter::once(OsString::from("rakitra-helper")).chain(args))?;
    Ok(config_from(&matches))
}

fn config_from(matches: &ArgMatches) -> Config {
    let uid = matches.get_one::<u32>("allowed-uid").copied();
    let gid = matches.get_one::<u32>("allowed-gid").copied();
    let dir = matches.get_one::<SocketDir>("socket-dir").cloned();
    let staging = matches.get_one::<PathBuf>("env-staging-dir").cloned();
    // clap guarantees all four: two are required, two have a default.
    Config {
        socket_dir: dir.unwrap_or_default(),
        allowed_uid: uid.unwrap_or(u32::MAX),
        allowed_gid: gid.unwrap_or(u32::MAX),
        env_staging_dir: staging.unwrap_or_default(),
    }
}

/// Runs the helper until SIGTERM or SIGINT.
///
/// # Errors
///
/// When the signal handlers cannot be installed, or the errors of
/// [`run_until`].
async fn run(config: &Config) -> Result<()> {
    let shutdown = shutdown_signal()?;
    run_until(config, shutdown).await
}

/// A future that completes on SIGTERM or SIGINT.
fn shutdown_signal() -> Result<impl Future<Output = ()>> {
    let mut terminate =
        signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut interrupt = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => info!("SIGTERM received"),
            _ = interrupt.recv() => info!("SIGINT received"),
        }
    })
}

/// How often the apps' log files are looked at for rotation.
const ROTATE_EVERY: Duration = Duration::from_secs(60);

/// Rotates the apps' logs in `dir`, now and then every `every`, for ever.
async fn rotate_logs(dir: PathBuf, every: Duration) {
    let mut ticks = tokio::time::interval(every);
    loop {
        ticks.tick().await;
        let dir = dir.clone();
        if let Err(failure) = system::blocking(move || filelog::rotate_all(&dir)).await {
            warn!(detail = %failure.detail, "rotating the app logs failed");
        }
    }
}

/// Sets up the socket, serves until `shutdown` completes, then removes the
/// socket again.
///
/// # Errors
///
/// When the socket directory or the socket cannot be set up or removed.
/// Connection problems are logged, not returned.
async fn run_until(config: &Config, shutdown: impl Future<Output = ()>) -> Result<()> {
    socket::prepare_dir(&config.socket_dir, config.allowed_gid)?;
    let bound = socket::bind(&config.socket_dir, config.allowed_gid)?;
    info!(socket = %bound.path().display(), allowed_uid = config.allowed_uid, "rakitra-helper listening");
    let settings = server::Settings {
        allowed_uid: config.allowed_uid,
        max_connections: MAX_CONNECTIONS,
        drain_timeout: server::DRAIN_TIMEOUT,
    };
    let system = Arc::new(System {
        init: Init::detect(Path::new("/run")).context("finding the init system")?,
        paths: Paths::system(config.env_staging_dir.clone()),
        rakitrad: app_dirs::Ids {
            uid: config.allowed_uid,
            gid: config.allowed_gid,
        },
        helper_uid: socket::own_uid()?,
        runner: ProcessRunner::default(),
        building: std::sync::atomic::AtomicBool::new(false),
        publishing: std::sync::atomic::AtomicBool::new(false),
        allocating: std::sync::atomic::AtomicBool::new(false),
        log_reads: std::sync::atomic::AtomicUsize::new(0),
        terminals: std::sync::Arc::default(),
    });
    if let Err(failure) = system.tidy().await {
        // Leftovers are hidden files and credentials only root reads;
        // serving matters more than them.
        warn!(detail = %failure.detail, "removing leftover temporary files failed");
    }
    // Only OpenRC writes the logs to files; the journal looks after its own.
    let rotation = (system.init == Init::OpenRc)
        .then(|| tokio::spawn(rotate_logs(system.paths.log_dir.clone(), ROTATE_EVERY)));
    server::serve(bound.listener(), settings, Arc::clone(&system), shutdown).await;
    manage::close_terminals(&system).await;
    if let Some(rotation) = rotation {
        rotation.abort();
    }
    bound.close()?;
    info!("rakitra-helper stopped");
    Ok(())
}

/// The whole program: parse arguments, set up logging, run.
pub fn main_with_args<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let config = match parse_args(args) {
        Ok(config) => config,
        Err(error) => {
            // Prints usage errors to stderr and --help/--version to stdout.
            // If even that write fails there is nowhere left to report it;
            // the exit code still tells.
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    // Fails only when a subscriber is already installed (a test calling
    // this twice); events then go to that one. A log that cannot be written
    // (its reader is gone) is dropped silently: reporting that on stderr
    // would panic, and the release build aborts on panic.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .log_internal_errors(false)
        .try_init();
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")
        .and_then(|runtime| runtime.block_on(run(&config)));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(error = format!("{error:#}"), "rakitra-helper failed");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn required_ids_and_default_socket_dir() {
        let config = parse_args(args(&["--allowed-uid", "998", "--allowed-gid", "997"])).unwrap();

        assert_eq!(
            config,
            Config {
                socket_dir: SocketDir::new(Path::new("/run/rakitra/helper")).unwrap(),
                allowed_uid: 998,
                allowed_gid: 997,
                env_staging_dir: PathBuf::from("/var/lib/rakitra/env-staging"),
            }
        );
    }

    #[test]
    fn env_staging_dir_can_be_changed_and_is_cleaned() {
        let config = parse_args(args(&[
            "--allowed-uid",
            "1",
            "--allowed-gid",
            "2",
            "--env-staging-dir",
            "/srv//staging/",
        ]))
        .unwrap();

        assert_eq!(config.env_staging_dir, Path::new("/srv/staging"));
    }

    #[test]
    fn env_staging_dir_must_be_absolute_and_clean() {
        for dir in ["staging", "/srv/../etc", "/", ""] {
            let result = parse_args(args(&[
                "--allowed-uid",
                "1",
                "--allowed-gid",
                "2",
                "--env-staging-dir",
                dir,
            ]));
            assert!(result.is_err(), "{dir:?} was accepted");
        }
    }

    #[test]
    fn socket_dir_can_be_changed() {
        let config = parse_args(args(&[
            "--allowed-uid",
            "1",
            "--allowed-gid",
            "2",
            "--socket-dir",
            "/tmp/x",
        ]))
        .unwrap();

        assert_eq!(config.socket_dir.as_path(), Path::new("/tmp/x"));
    }

    #[test]
    fn socket_dir_must_be_absolute_and_clean() {
        for value in ["relative", "/etc/ssl/..", "/", ""] {
            let error = parse_args(args(&[
                "--allowed-uid",
                "1",
                "--allowed-gid",
                "2",
                &format!("--socket-dir={value}"),
            ]))
            .unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[test]
    fn ids_are_required() {
        for list in [
            &["--allowed-gid", "1"][..],
            &["--allowed-uid", "1"][..],
            &[][..],
        ] {
            let error = parse_args(args(list)).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument,
                "{list:?}"
            );
        }
    }

    #[test]
    fn ids_must_be_unsigned_32_bit_numbers_other_than_root_and_minus_one() {
        for value in [
            "-1",
            "0",
            "4294967295",
            "4294967296",
            "root",
            "",
            "1.5",
            " 1",
        ] {
            let error = parse_args(args(&[
                &format!("--allowed-uid={value}"),
                "--allowed-gid",
                "1",
            ]))
            .unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
        for value in ["0", "4294967295", "4294967296"] {
            let error =
                parse_args(args(&["--allowed-uid", "1", "--allowed-gid", value])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value}"
            );
        }
        for (uid, gid) in [("1", "1"), ("4294967294", "4294967294")] {
            let config = parse_args(args(&["--allowed-uid", uid, "--allowed-gid", gid])).unwrap();
            assert_eq!(
                (
                    config.allowed_uid.to_string(),
                    config.allowed_gid.to_string()
                ),
                (uid.to_owned(), gid.to_owned())
            );
        }
    }

    #[test]
    fn unknown_arguments_are_refused() {
        let error = parse_args(args(&[
            "--allowed-uid",
            "1",
            "--allowed-gid",
            "1",
            "--listen",
            "0.0.0.0",
        ]))
        .unwrap_err();

        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn help_and_version_are_not_usage_errors() {
        for flag in ["--help", "--version"] {
            let error = parse_args(args(&[flag])).unwrap_err();
            assert!(!error.use_stderr(), "{flag}");
        }
    }

    fn private_parent() -> (rakitra_testkit::PrivateDir, Config) {
        rakitra_testkit::log::init();
        let parent = rakitra_testkit::private_dir().unwrap();
        let config = Config {
            socket_dir: SocketDir::new(&parent.path().join("helper")).unwrap(),
            allowed_uid: parent.uid(),
            allowed_gid: parent.gid(),
            env_staging_dir: parent.path().join("staging"),
        };
        (parent, config)
    }

    #[tokio::test]
    async fn run_until_serves_and_cleans_up() {
        let (_parent, config) = private_parent();
        let socket = config.socket_dir.as_path().join("helper.sock");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(&config, async {
                    // A dropped sender also means stop.
                    let _ = stopped.await;
                })
                .await
            }
        });
        // On this single-threaded runtime the task runs at the first yield,
        // and it binds the socket before its first await.
        tokio::task::yield_now().await;
        let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();

        let limits = rakitra_ipc::helper::helper_limits();
        let id = rakitra_core::RequestId::generate();
        let request = rakitra_ipc::Envelope::new(id, rakitra_ipc::helper::HelperRequest::Ping);
        rakitra_ipc::send(&mut stream, &request, limits)
            .await
            .unwrap();
        let answer =
            rakitra_ipc::receive::<_, rakitra_ipc::helper::HelperResponse>(&mut stream, limits)
                .await
                .unwrap();
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();

        assert_eq!(
            answer.into_body(),
            rakitra_ipc::helper::HelperResponse::Pong
        );
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn run_until_refuses_an_unsafe_parent() {
        use std::os::unix::fs::PermissionsExt;
        let (parent, config) = private_parent();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

        let error = run_until(&config, std::future::ready(()))
            .await
            .unwrap_err();

        assert!(
            error.to_string().contains("writable by group or others"),
            "{error}"
        );
    }

    #[test]
    fn bad_arguments_exit_with_status_2() {
        assert_eq!(main_with_args(args(&["--bogus"])), ExitCode::from(2));
    }

    #[test]
    fn version_flag_exits_successfully() {
        assert_eq!(main_with_args(args(&["--version"])), ExitCode::SUCCESS);
    }

    #[tokio::test(start_paused = true)]
    async fn a_rotation_that_fails_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();

        let rotating = rotate_logs(file, ROTATE_EVERY);

        assert!(
            tokio::time::timeout(ROTATE_EVERY * 2, rotating)
                .await
                .is_err()
        );
    }
}
