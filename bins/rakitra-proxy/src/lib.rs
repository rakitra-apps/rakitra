//! `rakitra-proxy`: Rakitra's reverse proxy (ADR 0017).
//!
//! It runs as its own unprivileged user. rakitrad sends it the whole route
//! table and the certificates (ADR 0018) over `proxy.sock`; the proxy keeps
//! them on disk, so it serves the same routes and certificates after a
//! restart even while rakitrad is down.
//! Visitors' requests go to the apps in that table; what could be read two
//! ways is refused.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::ffi::OsString;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_core::failpoint;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{error, info};

mod address;
mod agent;
mod certs;
mod challenges;
mod conn;
mod control;
mod date;
mod files;
mod forward;
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub mod fuzzing;
mod http2;
mod pace;
mod route;
mod screen;
mod sips;
mod site;
mod socket;
mod state;
#[cfg(any(test, feature = "fuzzing"))]
mod strict;
mod table;
mod tls;
mod upstream;
mod websocket;

// The fuzzing entry point never ships. Fuzz builds keep debug assertions
// on; a release build has them off and stops here.
#[cfg(all(feature = "fuzzing", not(debug_assertions)))]
compile_error!("the `fuzzing` feature is for fuzz/ only and must not be in a release build");

use certs::Certificates;
use conn::{Limits, Listener};
use forward::Forwarder;
use socket::{CleanDir, ROOT_UID, SOCKET_GROUP};
use state::StateDir;
use table::Routes;

/// Where the socket directory lives unless `--socket-dir` says otherwise.
const DEFAULT_SOCKET_DIR: &str = "/run/rakitra/proxy";

/// Where the last route table and the certificates are kept unless `--state-dir` says otherwise.
const DEFAULT_STATE_DIR: &str = "/var/lib/rakitra-proxy/state";

/// Where `rakitrad` listens for the panel unless `--panel-dir` says otherwise.
const DEFAULT_PANEL_DIR: &str = "/run/rakitra/panel";

/// The name of the panel's socket in `--panel-dir`.
const PANEL_SOCKET_NAME: &str = "panel.sock";

/// Where `rakitrad` listens for workers unless `--agent-dir` says otherwise.
const DEFAULT_AGENT_DIR: &str = "/run/rakitra/agent";

/// The name of the workers' socket in `--agent-dir`.
const AGENT_SOCKET_NAME: &str = "agent.sock";

/// Where the copies of static sites are unless `--sites-dir` says otherwise.
const DEFAULT_SITES_DIR: &str = "/srv/rakitra/sites";

/// Where visitors are served unless `--listen` says otherwise.
const DEFAULT_LISTEN: &str = "0.0.0.0:80";

/// Where visitors are served over TLS unless `--listen-tls` says otherwise.
const DEFAULT_LISTEN_TLS: &str = "0.0.0.0:443";

/// Where local groups are listed.
const GROUP_FILE: &str = "/etc/group";

/// The smallest uid accepted. 0 is root: a rakitrad running as root would
/// make the privilege split pointless.
const MIN_ID: i64 = 1;

/// The largest uid accepted: `u32::MAX` is `-1`, which no process runs as.
const MAX_ID: i64 = 4_294_967_294;

/// The proxy's command-line settings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Config {
    /// The directory that holds `proxy.sock`.
    socket_dir: CleanDir,
    /// The directory that holds `routes.json` and `certificates/`.
    state_dir: CleanDir,
    /// The directory that holds the static sites, a directory for each release.
    sites_dir: CleanDir,
    /// The directory of `panel.sock`, where the panel's requests go (ADR 0022).
    panel_dir: CleanDir,
    agent_dir: CleanDir,
    /// The uid of rakitrad, the only peer accepted.
    allowed_uid: u32,
    /// The addresses visitors are served on.
    listen: Vec<SocketAddr>,
    /// The addresses visitors are served on over TLS.
    listen_tls: Vec<SocketAddr>,
}

fn listen_arg(name: &'static str, help: &'static str, default: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .value_name("ADDR")
        .help(help)
        .action(ArgAction::Append)
        .default_value(default)
        .value_parser(value_parser!(SocketAddr))
}

fn dir_arg(name: &'static str, help: &'static str, default: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .value_name("DIR")
        .help(help)
        .default_value(default)
        .value_parser(|text: &str| CleanDir::new(Path::new(text)))
}

fn command() -> Command {
    Command::new("rakitra-proxy")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Routes visitors' requests to Rakitra's apps, as rakitrad tells it")
        .arg(
            Arg::new("allowed-uid")
                .long("allowed-uid")
                .value_name("UID")
                .help("uid of rakitrad, the only process allowed to connect (not 0)")
                .required(true)
                .value_parser(value_parser!(u32).range(MIN_ID..=MAX_ID)),
        )
        .arg(listen_arg(
            "listen",
            "address:port to serve visitors on; may be given more than once",
            DEFAULT_LISTEN,
        ))
        .arg(listen_arg(
            "listen-tls",
            "address:port to serve visitors on over TLS; may be given more than once",
            DEFAULT_LISTEN_TLS,
        ))
        .arg(dir_arg(
            "socket-dir",
            "directory for proxy.sock: absolute, without . or ..",
            DEFAULT_SOCKET_DIR,
        ))
        .arg(dir_arg(
            "state-dir",
            "directory for the last route table and the certificates: absolute, without . or ..",
            DEFAULT_STATE_DIR,
        ))
        .arg(dir_arg(
            "sites-dir",
            "directory of the static sites, read only: absolute, without . or ..",
            DEFAULT_SITES_DIR,
        ))
        .arg(dir_arg(
            "panel-dir",
            "directory of rakitrad's panel.sock: absolute, without . or ..",
            DEFAULT_PANEL_DIR,
        ))
        .arg(dir_arg(
            "agent-dir",
            "directory of rakitrad's agent.sock: absolute, without . or ..",
            DEFAULT_AGENT_DIR,
        ))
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
        .try_get_matches_from(std::iter::once(OsString::from("rakitra-proxy")).chain(args))?;
    Ok(config_from(&matches))
}

fn config_from(matches: &ArgMatches) -> Config {
    // clap guarantees all seven: one is required, six have a default.
    let dir = |name: &str| {
        matches
            .get_one::<CleanDir>(name)
            .cloned()
            .unwrap_or_else(|| unreachable!("clap gives --{name} a default"))
    };
    let addresses = |name: &str| {
        matches
            .get_many::<SocketAddr>(name)
            .map_or_else(Vec::new, |addresses| addresses.copied().collect())
    };
    Config {
        socket_dir: dir("socket-dir"),
        state_dir: dir("state-dir"),
        sites_dir: dir("sites-dir"),
        panel_dir: dir("panel-dir"),
        agent_dir: dir("agent-dir"),
        allowed_uid: matches
            .get_one::<u32>("allowed-uid")
            .copied()
            .unwrap_or(u32::MAX),
        listen: addresses("listen"),
        listen_tls: addresses("listen-tls"),
    }
}

/// Runs the proxy until SIGTERM or SIGINT.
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
    let injected = || std::io::Error::other("injected failure");
    let mut terminate =
        failpoint::inject("proxy.sigterm", signal(SignalKind::terminate()), injected)
            .context("installing the SIGTERM handler")?;
    let mut interrupt =
        failpoint::inject("proxy.sigint", signal(SignalKind::interrupt()), injected)
            .context("installing the SIGINT handler")?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => info!("SIGTERM received"),
            _ = interrupt.recv() => info!("SIGINT received"),
        }
    })
}

/// The proxy faces the internet: as root, a flaw in it would own the server.
fn refuse_root(uid: u32) -> Result<()> {
    ensure!(
        uid != ROOT_UID,
        "rakitra-proxy must not run as root; start it as its own user"
    );
    Ok(())
}

/// The table kept on disk, or none: a file that cannot be used is logged
/// and left for a person to look at, and the proxy starts without a table
/// rather than not at all (ADR 0017).
fn kept_table(state: &StateDir) -> Option<rakitra_ipc::proxy::RouteTable> {
    state
        .load()
        .inspect_err(|failure| {
            error!(
                error = format!("{failure:#}"),
                "the kept route table cannot be used; starting without one"
            );
        })
        .ok()
        .flatten()
}

/// Sets up the state directory and the socket, serves until `shutdown`
/// completes, then removes the socket again.
///
/// # Errors
///
/// When the proxy runs as root, the kernel has no `openat2`, or the state directory, the socket
/// directory or the socket cannot be set up or removed. Connection problems
/// are logged, not returned.
async fn run_until(config: &Config, shutdown: impl Future<Output = ()>) -> Result<()> {
    let own = socket::own_uid()?;
    refuse_root(own)?;
    site::require_openat2()?;
    let state = StateDir::prepare(&config.state_dir, own)?;
    let routes = Arc::new(Routes::new(kept_table(&state)));
    let certificates = Arc::new(Certificates::open(&state)?);
    let mut visitors =
        Vec::with_capacity(config.listen.len().saturating_add(config.listen_tls.len()));
    for address in &config.listen {
        visitors.push(Listener::plain(bind(*address, false).await?));
    }
    for address in &config.listen_tls {
        let socket = bind(*address, true).await?;
        visitors.push(Listener::tls(socket, Arc::clone(&certificates)));
    }
    socket::prepare_dir(&config.socket_dir, own, || {
        socket::group_id(SOCKET_GROUP, Path::new(GROUP_FILE))
    })?;
    let bound = socket::bind(&config.socket_dir)?;
    let kept = routes.current();
    info!(
        socket = %bound.path().display(),
        allowed_uid = config.allowed_uid,
        revision = kept.as_ref().map(|table| table.revision()),
        routes = kept.map(|table| table.routes().len()),
        certificates = certificates.len(),
        "rakitra-proxy listening"
    );
    let limits = Limits::STANDARD;
    // Without HTTPS here, certificates say nothing about what can be opened.
    let https = (!config.listen_tls.is_empty()).then(|| Arc::clone(&certificates));
    let forwarder = Arc::new(
        Forwarder::new(Arc::clone(&routes), https, limits)
            .with_sites(site::Sites::new(config.sites_dir.as_path()))
            .with_panel(config.panel_dir.as_path().join(PANEL_SOCKET_NAME))
            .with_agent(config.agent_dir.as_path().join(AGENT_SOCKET_NAME)),
    );
    let control = control::Control::new(config.allowed_uid, routes, state, certificates);
    let (stop, stopping) = watch::channel(false);
    let stopped = |mut stopping: watch::Receiver<bool>| async move {
        // Fails only once `stop` is gone, which outlives both servers.
        let _ = stopping.wait_for(|stop| *stop).await;
    };
    tokio::join!(
        async {
            shutdown.await;
            let _ = stop.send(true);
        },
        control::serve(bound.listener(), &control, stopped(stopping.clone())),
        conn::serve(visitors, forwarder, limits, stopped(stopping)),
    );
    bound.close()?;
    info!("rakitra-proxy stopped");
    Ok(())
}

/// Binds one of the visitors' addresses and logs it as bound (a port of 0
/// shows the one the kernel picked).
///
/// # Errors
///
/// When the address cannot be bound: it is in use, or the proxy may not
/// bind a port below 1024.
async fn bind(address: SocketAddr, tls: bool) -> Result<TcpListener> {
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("binding {address} for visitors"))?;
    let local = listener.local_addr().unwrap_or(address);
    info!(address = %local, tls, "serving visitors");
    Ok(listener)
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
            error!(error = format!("{error:#}"), "rakitra-proxy failed");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse, proxy_limits};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::certs::tests::{certificate, visitor};
    use crate::state::tests::table;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_uid_is_required_and_the_dirs_have_defaults() {
        let config = parse_args(args(&["--allowed-uid", "998"])).unwrap();

        assert_eq!(
            config,
            Config {
                socket_dir: CleanDir::new(Path::new("/run/rakitra/proxy")).unwrap(),
                state_dir: CleanDir::new(Path::new("/var/lib/rakitra-proxy/state")).unwrap(),
                sites_dir: CleanDir::new(Path::new("/srv/rakitra/sites")).unwrap(),
                panel_dir: CleanDir::new(Path::new("/run/rakitra/panel")).unwrap(),
                agent_dir: CleanDir::new(Path::new("/run/rakitra/agent")).unwrap(),
                allowed_uid: 998,
                listen: vec!["0.0.0.0:80".parse().unwrap()],
                listen_tls: vec!["0.0.0.0:443".parse().unwrap()],
            }
        );
        assert_eq!(
            parse_args(args(&[])).unwrap_err().kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn the_dirs_can_be_changed_and_are_cleaned() {
        let config = parse_args(args(&[
            "--allowed-uid",
            "1",
            "--socket-dir",
            "/tmp//sock/",
            "--state-dir",
            "/srv/state",
            "--panel-dir",
            "/run//panel/",
        ]))
        .unwrap();

        assert_eq!(config.socket_dir.as_path(), Path::new("/tmp/sock"));
        assert_eq!(config.state_dir.as_path(), Path::new("/srv/state"));
        assert_eq!(config.panel_dir.as_path(), Path::new("/run/panel"));
    }

    #[test]
    fn both_kinds_of_listen_take_several_addresses() {
        let config = parse_args(args(&[
            "--allowed-uid=1",
            "--listen=127.0.0.1:8080",
            "--listen-tls=127.0.0.1:8443",
            "--listen",
            "[::1]:0",
            "--listen-tls",
            "[::1]:1",
        ]))
        .unwrap();

        let addresses = |list: [&str; 2]| list.map(|address| address.parse().unwrap());
        assert_eq!(config.listen, addresses(["127.0.0.1:8080", "[::1]:0"]));
        assert_eq!(config.listen_tls, addresses(["127.0.0.1:8443", "[::1]:1"]));
    }

    #[test]
    fn listen_needs_an_address_and_a_port() {
        for name in ["listen", "listen-tls"] {
            for value in ["127.0.0.1", "localhost:80", ":80", "", "127.0.0.1:65536"] {
                let error = parse_args(args(&["--allowed-uid=1", &format!("--{name}={value}")]))
                    .unwrap_err();
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::ValueValidation,
                    "{name} {value:?}"
                );
            }
        }
    }

    #[test]
    fn the_dirs_must_be_absolute_and_clean() {
        for name in ["socket-dir", "state-dir"] {
            for value in ["relative", "/etc/ssl/..", "/", ""] {
                let error = parse_args(args(&["--allowed-uid", "1", &format!("--{name}={value}")]))
                    .unwrap_err();
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::ValueValidation,
                    "{name} {value:?}"
                );
            }
        }
    }

    #[test]
    fn the_uid_must_not_be_root_minus_one_or_malformed() {
        for value in ["-1", "0", "4294967295", "4294967296", "root", "", " 1"] {
            let error = parse_args(args(&[&format!("--allowed-uid={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
        for value in ["1", "4294967294"] {
            let config = parse_args(args(&["--allowed-uid", value])).unwrap();
            assert_eq!(config.allowed_uid.to_string(), value);
        }
    }

    #[test]
    fn unknown_arguments_are_refused_and_help_is_not_an_error() {
        let error = parse_args(args(&["--allowed-uid", "1", "--allowed-gid", "1"])).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        for flag in ["--help", "--version"] {
            assert!(
                !parse_args(args(&[flag])).unwrap_err().use_stderr(),
                "{flag}"
            );
        }
    }

    #[test]
    fn root_is_refused() {
        let text = refuse_root(0).unwrap_err().to_string();

        assert_eq!(
            text,
            "rakitra-proxy must not run as root; start it as its own user"
        );
        refuse_root(1).unwrap();
    }

    fn private_parent() -> (rakitra_testkit::PrivateDir, Config) {
        rakitra_testkit::log::init();
        let parent = rakitra_testkit::private_dir().unwrap();
        let config = Config {
            socket_dir: CleanDir::new(&parent.path().join("proxy")).unwrap(),
            state_dir: CleanDir::new(&parent.path().join("state")).unwrap(),
            sites_dir: CleanDir::new(&parent.path().join("sites")).unwrap(),
            panel_dir: CleanDir::new(&parent.path().join("panel")).unwrap(),
            agent_dir: CleanDir::new(&parent.path().join("agent")).unwrap(),
            allowed_uid: parent.uid(),
            listen: vec!["127.0.0.1:0".parse().unwrap()],
            listen_tls: vec!["127.0.0.1:0".parse().unwrap()],
        };
        (parent, config)
    }

    async fn status(socket: &Path) -> ProxyResponse {
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let request =
            rakitra_ipc::Envelope::new(rakitra_core::RequestId::generate(), ProxyRequest::Status);
        rakitra_ipc::send(&mut stream, &request, proxy_limits())
            .await
            .unwrap();
        rakitra_ipc::receive::<_, ProxyResponse>(&mut stream, proxy_limits())
            .await
            .unwrap()
            .into_body()
    }

    /// Runs the proxy, asks for its status, stops it.
    async fn status_of_a_run(config: &Config) -> ProxyResponse {
        let socket = config.socket_dir.as_path().join("proxy.sock");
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
        let answer = status(&socket).await;
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
        assert!(!socket.exists());
        answer
    }

    #[tokio::test]
    async fn run_until_serves_the_kept_table_and_cleans_up() {
        let (_parent, config) = private_parent();
        let state =
            StateDir::prepare(&config.state_dir, rakitra_testkit::own_uid().unwrap()).unwrap();
        state.save(&table(4, &["example.com"])).unwrap();

        assert_eq!(
            status_of_a_run(&config).await,
            ProxyResponse::Status {
                revision: Some(4),
                routes: 1
            }
        );
    }

    #[tokio::test]
    async fn run_until_serves_visitors_on_every_listen_address() {
        let (_parent, mut config) = private_parent();
        let ports = [
            crate::forward::tests::closed_port().await,
            crate::forward::tests::closed_port().await,
        ];
        config.listen = ports
            .iter()
            .map(|port| SocketAddr::from(([127, 0, 0, 1], *port)))
            .collect();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(&config, async {
                    let _ = stopped.await;
                })
                .await
            }
        });
        tokio::task::yield_now().await;

        for port in ports {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            // No table was ever sent.
            assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
        }
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn run_until_serves_kept_certificates_on_every_tls_address() {
        let (_parent, mut config) = private_parent();
        let state =
            StateDir::prepare(&config.state_dir, rakitra_testkit::own_uid().unwrap()).unwrap();
        let put = certificate("example.com");
        assert_eq!(
            Certificates::open(&state).unwrap().put(&put),
            certs::Put::Stored
        );
        let ports = [
            crate::forward::tests::closed_port().await,
            crate::forward::tests::closed_port().await,
        ];
        config.listen_tls = ports
            .iter()
            .map(|port| SocketAddr::from(([127, 0, 0, 1], *port)))
            .collect();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(&config, async {
                    let _ = stopped.await;
                })
                .await
            }
        });
        tokio::task::yield_now().await;
        let visitor = visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS);
        let connector = tokio_rustls::TlsConnector::from(Arc::new(visitor));

        for port in ports {
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let name = rustls::pki_types::ServerName::try_from("example.com").unwrap();
            let mut stream = connector.connect(name, stream).await.unwrap();
            stream
                .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            // No table was ever sent.
            assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
            // Only an app or a redirect says to stay on HTTPS.
            assert!(!answer.contains("strict-transport-security"), "{answer}");
        }
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn visitors_move_to_https_only_when_the_proxy_serves_it() {
        let (_parent, mut config) = private_parent();
        let state =
            StateDir::prepare(&config.state_dir, rakitra_testkit::own_uid().unwrap()).unwrap();
        state.save(&table(1, &["example.com"])).unwrap();
        assert_eq!(
            Certificates::open(&state)
                .unwrap()
                .put(&certificate("example.com")),
            certs::Put::Stored
        );
        for https in [true, false] {
            let port = crate::forward::tests::closed_port().await;
            config.listen = vec![SocketAddr::from(([127, 0, 0, 1], port))];
            if !https {
                config.listen_tls.clear();
            }
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let task = tokio::spawn({
                let config = config.clone();
                async move {
                    run_until(&config, async {
                        let _ = stopped.await;
                    })
                    .await
                }
            });
            tokio::task::yield_now().await;

            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(b"GET /a HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();

            let moved = answer.starts_with("HTTP/1.1 308 ")
                && answer.contains("\r\nlocation: https://example.com/a\r\n");
            assert_eq!(moved, https, "{answer}");
            stop.send(()).unwrap();
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn a_listen_address_in_use_stops_the_start_before_the_socket() {
        for tls in [false, true] {
            let (_parent, mut config) = private_parent();
            let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = taken.local_addr().unwrap();
            if tls {
                config.listen_tls = vec![address];
            } else {
                config.listen = vec![address];
            }

            let error = run_until(&config, std::future::ready(()))
                .await
                .unwrap_err();

            assert_eq!(error.to_string(), format!("binding {address} for visitors"));
            assert!(!config.socket_dir.as_path().exists());
        }
    }

    #[tokio::test]
    async fn an_unsafe_certificate_directory_stops_the_start() {
        let (_parent, config) = private_parent();
        let state =
            StateDir::prepare(&config.state_dir, rakitra_testkit::own_uid().unwrap()).unwrap();
        let dir = state.path().join(certs::CERTIFICATES_DIR);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();

        run_until(&config, std::future::ready(()))
            .await
            .unwrap_err();

        assert!(!config.socket_dir.as_path().exists());
    }

    #[tokio::test]
    async fn a_shared_socket_dir_must_belong_to_the_rakitra_group() {
        let (_parent, config) = private_parent();
        let dir = config.socket_dir.as_path();
        fs::create_dir(dir).unwrap();
        // The test user's own group, which is never the rakitra group.
        fs::set_permissions(dir, Permissions::from_mode(0o2750)).unwrap();

        // Stops at once: a check that wrongly passed ends the run, not the test.
        let error = run_until(&config, async {}).await.unwrap_err().to_string();

        assert!(error.contains("only the group rakitra"), "{error}");
        assert!(!dir.join("proxy.sock").exists());
    }

    #[tokio::test]
    async fn a_corrupt_kept_table_is_kept_and_the_proxy_starts_without_a_table() {
        let (_parent, config) = private_parent();
        let state =
            StateDir::prepare(&config.state_dir, rakitra_testkit::own_uid().unwrap()).unwrap();
        fs::write(state.routes_file(), "not json").unwrap();
        let log = rakitra_testkit::log::capture();

        assert_eq!(
            status_of_a_run(&config).await,
            ProxyResponse::Status {
                revision: None,
                routes: 0
            }
        );
        assert_eq!(fs::read_to_string(state.routes_file()).unwrap(), "not json");
        assert!(
            log.text()
                .contains("the kept route table cannot be used; starting without one"),
            "{}",
            log.text()
        );
    }

    #[tokio::test]
    async fn run_until_refuses_an_unsafe_parent_before_making_anything() {
        let (parent, config) = private_parent();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o777)).unwrap();

        let error = run_until(&config, std::future::ready(()))
            .await
            .unwrap_err();
        fs::set_permissions(parent.path(), Permissions::from_mode(0o700)).unwrap();

        assert!(
            error.to_string().contains("writable by group or others"),
            "{error}"
        );
        assert!(!config.state_dir.as_path().exists());
        assert!(!config.socket_dir.as_path().exists());
    }

    #[tokio::test]
    async fn an_unusable_socket_dir_stops_the_start() {
        let (_parent, config) = private_parent();
        fs::write(config.socket_dir.as_path(), "").unwrap();

        let error = run_until(&config, std::future::ready(()))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("is not a directory"), "{error}");
    }

    #[test]
    fn bad_arguments_exit_with_status_2() {
        assert_eq!(main_with_args(args(&["--bogus"])), ExitCode::from(2));
        assert_eq!(main_with_args(args(&["--version"])), ExitCode::SUCCESS);
    }
}
