//! `rakitra-helper`: the only Rakitra process that runs as root.
//!
//! It listens on a Unix socket that only `rakitrad` may use and runs the
//! operations in [`rakitra_ipc::helper::HelperRequest`], nothing else. It
//! never opens a network connection.

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Arg, ArgMatches, Command, value_parser};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info};

pub mod server;
pub mod socket;

/// Where the socket directory lives unless `--socket-dir` says otherwise.
pub const DEFAULT_SOCKET_DIR: &str = "/run/rakitra/helper";

/// Connections served at once; more are closed straight away.
pub const MAX_CONNECTIONS: usize = 8;

/// The helper's command-line settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The directory that holds `helper.sock`.
    pub socket_dir: PathBuf,
    /// The uid of `rakitrad`, the only peer accepted.
    pub allowed_uid: u32,
    /// The group of `rakitrad`, which may enter the socket directory.
    pub allowed_gid: u32,
}

fn command() -> Command {
    Command::new("rakitra-helper")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Runs Rakitra's privileged operations for rakitrad over a local socket")
        .arg(
            Arg::new("allowed-uid")
                .long("allowed-uid")
                .value_name("UID")
                .help("uid of rakitrad, the only process allowed to connect")
                .required(true)
                .value_parser(value_parser!(u32)),
        )
        .arg(
            Arg::new("allowed-gid")
                .long("allowed-gid")
                .value_name("GID")
                .help("group of rakitrad, which may enter the socket directory")
                .required(true)
                .value_parser(value_parser!(u32)),
        )
        .arg(
            Arg::new("socket-dir")
                .long("socket-dir")
                .value_name("DIR")
                .help("directory for helper.sock")
                .default_value(DEFAULT_SOCKET_DIR)
                .value_parser(value_parser!(PathBuf)),
        )
}

/// Reads the settings from command-line arguments (without the program name).
///
/// # Errors
///
/// clap's error for missing, unknown or malformed arguments, and for
/// `--help` and `--version`, which clap reports as errors that print and
/// exit successfully.
pub fn parse_args<I>(args: I) -> Result<Config, clap::Error>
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
    let dir = matches.get_one::<PathBuf>("socket-dir").cloned();
    // clap guarantees all three: two are required, one has a default.
    Config {
        socket_dir: dir.unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_DIR)),
        allowed_uid: uid.unwrap_or(u32::MAX),
        allowed_gid: gid.unwrap_or(u32::MAX),
    }
}

/// Runs the helper until SIGTERM or SIGINT.
///
/// # Errors
///
/// When the signal handlers cannot be installed, or the errors of
/// [`run_until`].
pub async fn run(config: &Config) -> Result<()> {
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

/// Sets up the socket, serves until `shutdown` completes, then removes the
/// socket again.
///
/// # Errors
///
/// When the socket directory or the socket cannot be set up or removed.
/// Connection problems are logged, not returned.
pub async fn run_until(config: &Config, shutdown: impl Future<Output = ()>) -> Result<()> {
    socket::prepare_dir(&config.socket_dir, config.allowed_gid)?;
    let bound = socket::bind(&config.socket_dir, config.allowed_gid)?;
    info!(socket = %bound.path().display(), allowed_uid = config.allowed_uid, "rakitra-helper listening");
    let settings = server::Settings {
        allowed_uid: config.allowed_uid,
        max_connections: MAX_CONNECTIONS,
    };
    server::serve(bound.listener(), settings, shutdown).await;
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
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .init();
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
                socket_dir: PathBuf::from("/run/rakitra/helper"),
                allowed_uid: 998,
                allowed_gid: 997
            }
        );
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

        assert_eq!(config.socket_dir, PathBuf::from("/tmp/x"));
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
    fn ids_must_be_unsigned_32_bit_numbers() {
        for value in ["-1", "4294967296", "root", "", "1.5", " 1"] {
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
        assert_eq!(
            parse_args(args(&["--allowed-uid", "4294967295", "--allowed-gid", "0"]))
                .unwrap()
                .allowed_uid,
            u32::MAX
        );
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

    fn private_parent() -> (tempfile::TempDir, Config) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let parent = tempfile::tempdir().unwrap();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let meta = std::fs::metadata(parent.path()).unwrap();
        let config = Config {
            socket_dir: parent.path().join("helper"),
            allowed_uid: meta.uid(),
            allowed_gid: meta.gid(),
        };
        (parent, config)
    }

    #[tokio::test]
    async fn run_until_serves_and_cleans_up() {
        let (_parent, config) = private_parent();
        let socket = config.socket_dir.join("helper.sock");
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
}
