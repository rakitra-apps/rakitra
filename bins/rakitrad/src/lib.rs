//! `rakitrad`: Rakitra's control plane.
//!
//! It loads the master keys that seal env vars (ADR 0008), opens the
//! database, keeps the audit log within its retention (ADR 0007), and
//! serves the local API (ADR 0004) on a Unix socket that
//! only rakitrad's own user and root may use. There is no TCP
//! listener. rakitrad refuses to run as root: the privileged work belongs
//! to `rakitra-helper`.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::ffi::OsString;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_core::failpoint;
use rakitra_crypto::Keyring;
use rakitra_db::{AuditRetention, Database};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info, warn};

pub mod access;
pub mod account;
pub mod acme;
mod acme_control;
mod acme_scheduler;
mod agent;
mod agent_endpoint;
mod api;
pub mod app_config;
mod backups;
mod challenge_relay;
mod databases;
mod deploy;
pub mod deployments;
mod desired;
mod dns_providers;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the deploy engine asks workers from step 7.5b")
)]
mod fleet;
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;
mod hooks;
mod keys;
pub mod login;
mod members;
mod panel;
mod passkey;
mod proxy_routes;
mod renewals;
mod retention;
mod server;
mod servers;
pub mod session;
mod socket;
pub mod throttle;
pub mod users;
mod web;
mod worker_disk;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the channel sends these from step 7.5")
)]
mod worker_secrets;
mod worker_upload;
pub mod workloads;

// The fuzzing entry points never ship. Fuzz builds keep debug assertions on;
// a release build has them off and stops here.
#[cfg(all(feature = "fuzzing", not(debug_assertions)))]
compile_error!("the `fuzzing` feature is for fuzz/ only and must not be in a release build");

use keys::KeyDir;
use rakitra_runtime::NativeDriver;
use socket::{ROOT_UID, SocketDir};

/// Where the database lives unless `--data-dir` says otherwise.
const DEFAULT_DATA_DIR: &str = "/var/lib/rakitra";

/// Where the socket directory lives unless `--socket-dir` says otherwise.
const DEFAULT_SOCKET_DIR: &str = "/run/rakitra/rakitrad";

/// The directory that holds `panel.sock` (ADR 0022).
const DEFAULT_PANEL_DIR: &str = "/run/rakitra/panel";

/// Where the proxy hands the connections of workers to rakitrad unless
/// `--agent-dir` says otherwise.
const DEFAULT_AGENT_DIR: &str = "/run/rakitra/agent";

/// Where `--role agent` keeps its credentials and the desired state unless
/// `--agent-state-dir` says otherwise.
const DEFAULT_AGENT_STATE_DIR: &str = "/var/lib/rakitra-agent";

/// What a rakitrad does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The control plane: database, API, deploys.
    Main,
    /// A worker's end of the channel to main (ADR 0028).
    Agent,
}

/// Connections served at once; more are closed straight away.
const MAX_CONNECTIONS: usize = 64;

/// How long a client may take to send its request headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the routes may take to answer one request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one connection may stay open in all.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the groups are, for the socket's group (ADR 0009).
const GROUP_FILE: &str = "/etc/group";

/// How long open connections may still run once shutdown starts.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The smallest uid accepted for `--proxy-uid`: 0 is root, which the
/// proxy must never run as.
const MIN_ID: i64 = 1;

/// The largest uid accepted: `u32::MAX` is `-1`, which no process runs as.
const MAX_ID: i64 = 4_294_967_294;

/// Threads for blocking work (database reads, file I/O). The database has
/// four readers, so more would only wait.
const BLOCKING_THREADS: usize = 8;

/// Completes when rakitrad should stop.
type Shutdown = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Runs once the socket accepts connections.
type Ready = Box<dyn FnOnce() + Send>;

/// rakitrad's command-line settings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Config {
    /// What this rakitrad does.
    role: Role,
    /// For [`Role::Agent`]: the directory of its credentials and desired
    /// state.
    agent_state_dir: SocketDir,
    /// The directory that holds `rakitra.db`.
    data_dir: PathBuf,
    /// The directory that holds `api.sock`.
    socket_dir: SocketDir,
    /// The directory that holds `panel.sock`, served only with a proxy.
    panel_dir: SocketDir,
    /// The directory that holds `agent.sock`, served only with a proxy
    /// (ADR 0027).
    agent_dir: SocketDir,
    /// How long the audit log keeps an event.
    audit_retention: AuditRetention,
    /// The directory that holds `master-<id>.key`.
    key_dir: KeyDir,
    /// Where releases, units and staged env files are.
    layout: deploy::Layout,
    /// The proxy to keep the route table of, if any (ADR 0017).
    proxy: Option<proxy_routes::ProxyLink>,
    /// Where certificates are ordered from, if the owner agreed to the CA's
    /// terms (ADR 0019).
    acme: Option<AcmeSettings>,
}

/// The CA that certificates are ordered from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AcmeSettings {
    /// The CA's directory URL; always `https://`.
    directory: String,
    /// The contact address sent to the CA only.
    email: Option<String>,
    /// A root to trust besides the operating system's, for a test CA.
    ca_file: Option<PathBuf>,
}

/// Let's Encrypt's production directory, the default of `--acme-directory`.
const DEFAULT_ACME_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";

/// Let's Encrypt's staging directory, for trying things out.
const STAGING_ACME_DIRECTORY: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

/// The longest `--acme-directory` or `--acme-email` accepted.
const MAX_ACME_TEXT: usize = 254;

/// Whether `text` fits and is all printable ASCII, without a space.
fn plain(text: &str) -> bool {
    text.len() <= MAX_ACME_TEXT && text.chars().all(|c| c.is_ascii_graphic())
}

/// A directory URL that is `https://`, with a host. No userinfo, query or
/// fragment: the URL is logged, and a credential in it would end up in the
/// journal.
fn acme_directory(text: &str) -> Result<String, &'static str> {
    let rest = text
        .strip_prefix("https://")
        .ok_or("the ACME directory must be an https:// URL")?;
    let host_starts = rest
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    if host_starts && !rest.contains(['@', '?', '#']) && plain(text) {
        Ok(text.to_owned())
    } else {
        Err("not a usable ACME directory URL")
    }
}

/// An address with one `@`, a name of plain characters and a dotted host.
fn acme_email(text: &str) -> Result<String, &'static str> {
    let mut parts = text.split('@');
    let valid = match (parts.next(), parts.next(), parts.next()) {
        (Some(name), Some(host), None) => {
            let plain_part = |part: &str| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            };
            text.len() <= MAX_ACME_TEXT
                && plain_part(name)
                && plain_part(host)
                && host.contains('.')
                && host.trim_matches(['.', '-']) == host
        }
        _ => false,
    };
    if valid {
        Ok(text.to_owned())
    } else {
        Err("not a usable email address")
    }
}

fn command() -> Command {
    Command::new("rakitrad")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Rakitra's control plane; serves the local API on a Unix socket")
        .after_help("`rakitrad open-backup --help` tells how to open a backup file.")
        .arg(
            Arg::new("data-dir")
                .long("data-dir")
                .value_name("DIR")
                .help("directory for rakitra.db: absolute, without links")
                .default_value(DEFAULT_DATA_DIR)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("socket-dir")
                .long("socket-dir")
                .value_name("DIR")
                .help("directory for api.sock: absolute, without . or .., private to rakitrad")
                .default_value(DEFAULT_SOCKET_DIR)
                .value_parser(|text: &str| SocketDir::new(Path::new(text))),
        )
        .arg(
            Arg::new("role")
                .long("role")
                .value_name("ROLE")
                .help("main (the control plane) or agent (a worker's end of the channel)")
                .default_value("main")
                .value_parser(["main", "agent"]),
        )
        .arg(
            Arg::new("agent-state-dir")
                .long("agent-state-dir")
                .value_name("DIR")
                .help("with --role agent: directory of its credentials and desired state")
                .default_value(DEFAULT_AGENT_STATE_DIR)
                .value_parser(|text: &str| SocketDir::new(Path::new(text))),
        )
        .arg(panel_dir_arg())
        .arg(agent_dir_arg())
        .args(service_args())
        .args(acme_args())
}

/// The audit, key and proxy options.
fn service_args() -> [Arg; 4] {
    [
        Arg::new("audit-retention-days")
            .long("audit-retention-days")
            .value_name("DAYS")
            .help("days the audit log keeps an event: 90 to 3650")
            .default_value("365")
            .value_parser(|text: &str| text.parse::<AuditRetention>()),
        Arg::new("key-dir")
            .long("key-dir")
            .value_name("DIR")
            .help(
                "directory of master-<id>.key files: absolute, without . or ..; \
                     defaults to $CREDENTIALS_DIRECTORY, set by systemd's LoadCredentialEncrypted=",
            )
            .value_parser(|text: &str| KeyDir::given(Path::new(text))),
        Arg::new("proxy-uid")
            .long("proxy-uid")
            .value_name("UID")
            .help(
                "uid of rakitra-proxy, the only process given the route table (not 0); \
                     without it no table is sent",
            )
            .value_parser(value_parser!(u32).range(MIN_ID..=MAX_ID)),
        Arg::new("proxy-socket")
            .long("proxy-socket")
            .value_name("PATH")
            .help("rakitra-proxy's socket: absolute, without . or ..")
            .default_value(proxy_routes::DEFAULT_PROXY_SOCKET)
            .value_parser(|text: &str| {
                SocketDir::new(Path::new(text)).map(|path| path.as_path().to_path_buf())
            }),
    ]
}

/// The ACME options.
fn acme_args() -> [Arg; 4] {
    [
        Arg::new("acme-terms-agreed")
            .long("acme-terms-agreed")
            .action(ArgAction::SetTrue)
            .help(
                "agree to the CA's terms of service and order certificates (ADR 0019); \
                     without it nothing is ordered",
            ),
        Arg::new("acme-directory")
            .long("acme-directory")
            .value_name("URL")
            .requires("acme-terms-agreed")
            .default_value(DEFAULT_ACME_DIRECTORY)
            .help("the CA's ACME directory: an https:// URL; defaults to Let's Encrypt")
            .value_parser(acme_directory),
        Arg::new("acme-email")
            .long("acme-email")
            .value_name("ADDRESS")
            .requires("acme-terms-agreed")
            .help("a contact address, sent to the CA only")
            .value_parser(acme_email),
        Arg::new("acme-ca-file")
            .long("acme-ca-file")
            .value_name("PEM")
            .requires("acme-terms-agreed")
            .help("a root certificate to trust besides the system's: absolute, without . or ..")
            .value_parser(|text: &str| {
                SocketDir::new(Path::new(text)).map(|path| path.as_path().to_path_buf())
            }),
    ]
}

/// Reads the settings from command-line arguments (without the program
/// name). `credentials` is `$CREDENTIALS_DIRECTORY`, the key directory
/// when `--key-dir` is not given.
///
/// # Errors
///
/// clap's error for unknown or malformed arguments, for no key directory,
/// and for `--help` and `--version`, which clap reports as errors that
/// print and exit successfully.
fn parse_args<I>(args: I, credentials: Option<OsString>) -> Result<Config, clap::Error>
where
    I: IntoIterator<Item = OsString>,
{
    let matches =
        command().try_get_matches_from(std::iter::once(OsString::from("rakitrad")).chain(args))?;
    let key_dir = match (matches.get_one::<KeyDir>("key-dir"), credentials) {
        // An agent has no master key: its secrets are its own files.
        (None, None) if is_agent(&matches) => KeyDir::given(Path::new(DEFAULT_AGENT_STATE_DIR))
            .map_err(|problem| command().error(ErrorKind::ValueValidation, problem))?,
        (Some(dir), _) => dir.clone(),
        (None, Some(dir)) => KeyDir::systemd(Path::new(&dir)).map_err(|problem| {
            command().error(
                ErrorKind::ValueValidation,
                format!(
                    "$CREDENTIALS_DIRECTORY ({}) {problem}",
                    Path::new(&dir).display()
                ),
            )
        })?,
        (None, None) => {
            return Err(command().error(
                ErrorKind::MissingRequiredArgument,
                "no key directory: give --key-dir <DIR>, or start rakitrad from systemd \
                 with LoadCredentialEncrypted=, which sets $CREDENTIALS_DIRECTORY",
            ));
        }
    };
    Ok(config_from(&matches, key_dir))
}

/// `--panel-dir`.
fn panel_dir_arg() -> Arg {
    Arg::new("panel-dir")
        .long("panel-dir")
        .value_name("DIR")
        .help(
            "directory for panel.sock, which only rakitra-proxy may use \
             (needs --proxy-uid): absolute, without . or ..",
        )
        .default_value(DEFAULT_PANEL_DIR)
        .value_parser(|text: &str| SocketDir::new(Path::new(text)))
}

/// `--agent-dir`.
fn agent_dir_arg() -> Arg {
    Arg::new("agent-dir")
        .long("agent-dir")
        .value_name("DIR")
        .help(
            "directory for agent.sock, which only rakitra-proxy may use \
             (needs --proxy-uid): absolute, without . or ..",
        )
        .default_value(DEFAULT_AGENT_DIR)
        .value_parser(|text: &str| SocketDir::new(Path::new(text)))
}

fn is_agent(matches: &ArgMatches) -> bool {
    matches.get_one::<String>("role").map(String::as_str) == Some("agent")
}

fn config_from(matches: &ArgMatches, key_dir: KeyDir) -> Config {
    // clap guarantees all three: each has a default.
    let data_dir = matches.get_one::<PathBuf>("data-dir").cloned();
    let socket_dir = matches.get_one::<SocketDir>("socket-dir").cloned();
    let panel_dir = matches.get_one::<SocketDir>("panel-dir").cloned();
    let agent_dir = matches.get_one::<SocketDir>("agent-dir").cloned();
    let agent_state_dir = matches.get_one::<SocketDir>("agent-state-dir").cloned();
    let audit_retention = matches
        .get_one::<AuditRetention>("audit-retention-days")
        .copied();
    let data_dir = data_dir.unwrap_or_default();
    let proxy = matches
        .get_one::<u32>("proxy-uid")
        .map(|&uid| proxy_routes::ProxyLink {
            socket: matches
                .get_one::<PathBuf>("proxy-socket")
                .cloned()
                .unwrap_or_default(),
            uid,
        });
    let acme = matches.get_flag("acme-terms-agreed").then(|| AcmeSettings {
        directory: matches
            .get_one::<String>("acme-directory")
            .cloned()
            .unwrap_or_default(),
        email: matches.get_one::<String>("acme-email").cloned(),
        ca_file: matches.get_one::<PathBuf>("acme-ca-file").cloned(),
    });
    Config {
        layout: deploy::Layout::installed(&data_dir),
        data_dir,
        socket_dir: socket_dir.unwrap_or_default(),
        panel_dir: panel_dir
            .unwrap_or_else(|| SocketDir::new(Path::new(DEFAULT_PANEL_DIR)).unwrap_or_default()),
        agent_dir: agent_dir
            .unwrap_or_else(|| SocketDir::new(Path::new(DEFAULT_AGENT_DIR)).unwrap_or_default()),
        role: if is_agent(matches) {
            Role::Agent
        } else {
            Role::Main
        },
        agent_state_dir: agent_state_dir.unwrap_or_else(|| {
            SocketDir::new(Path::new(DEFAULT_AGENT_STATE_DIR)).unwrap_or_default()
        }),
        audit_retention: audit_retention.unwrap_or_default(),
        key_dir,
        proxy,
        acme,
    }
}

/// Refuses to run as root.
fn refuse_root(uid: u32) -> Result<()> {
    if uid == ROOT_UID {
        bail!(
            "rakitrad must not run as root; run it as its own user (the installer creates `rakitrad`)"
        );
    }
    Ok(())
}

/// Runs rakitrad until SIGTERM or SIGINT.
///
/// # Errors
///
/// When the signal handlers cannot be installed, or the errors of
/// [`run_until`].
async fn run(config: &Config) -> Result<()> {
    let shutdown = shutdown_signal()?;
    if config.role == Role::Agent {
        let uid = socket::own_uid()?;
        refuse_root(uid)?;
        return agent::run(
            config.agent_state_dir.as_path(),
            uid,
            config.proxy.clone(),
            Box::new(|| {}),
            shutdown,
        )
        .await;
    }
    run_until(config, socket::own_uid()?, Box::new(|| {}), shutdown).await
}

/// A future that completes on SIGTERM or SIGINT.
fn shutdown_signal() -> Result<Shutdown> {
    let injected = || std::io::Error::other("injected failure");
    let mut terminate = failpoint::inject(
        "rakitrad.sigterm",
        signal(SignalKind::terminate()),
        injected,
    )
    .context("installing the SIGTERM handler")?;
    let mut interrupt =
        failpoint::inject("rakitrad.sigint", signal(SignalKind::interrupt()), injected)
            .context("installing the SIGINT handler")?;
    Ok(Box::pin(async move {
        tokio::select! {
            _ = terminate.recv() => info!("SIGTERM received"),
            _ = interrupt.recv() => info!("SIGINT received"),
        }
    }))
}

/// The current time in Unix milliseconds; 0 if the clock is before 1970.
pub(crate) fn now_unix_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// Loads the keys, opens the database, keeps the audit log within its
/// retention and serves the API until `shutdown` completes, then removes
/// the socket and closes the database. `ready` runs once the socket accepts
/// connections.
///
/// # Errors
///
/// When rakitrad runs as root; when the keys cannot be loaded, or the
/// secrets stored need a key that is missing or wrong (see
/// `keys::check_in_use`); or when the database, the socket directory or the
/// socket cannot be set up or taken down.
async fn run_until(config: &Config, uid: u32, ready: Ready, shutdown: Shutdown) -> Result<()> {
    refuse_root(uid)?;
    let key_dir = config.key_dir.clone();
    let keyring = tokio::task::spawn_blocking(move || keys::load(&key_dir, uid))
        .await
        .context("loading the encryption keys")??;
    let ids: Vec<String> = keyring.ids().map(|id| id.to_string()).collect();
    info!(
        keys = ids.join(", "),
        active = %keyring.active(),
        "encryption keys loaded"
    );
    let data_dir = config.data_dir.clone();
    let database = tokio::task::spawn_blocking(move || Database::open(&data_dir))
        .await
        .context("opening the database")?
        .with_context(|| format!("opening the database in {}", config.data_dir.display()))?;
    retention::report_backup_problems(database.backup_problems());
    let served = match keys::check_in_use(&database, &keyring, config.key_dir.path()).await {
        Ok(stale) => {
            let keys = Keys {
                keyring: Arc::new(keyring),
                stale,
            };
            serve(config, uid, database.clone(), keys, ready, shutdown).await
        }
        Err(error) => Err(error),
    };
    let closed = database.close().await.context("closing the database");
    // The first failure is the one to report; a failed close after a
    // failed serve is logged so it is not lost.
    match (served, closed) {
        (Err(error), Err(close)) => {
            warn!(
                error = format!("{close:#}"),
                "closing the database also failed"
            );
            Err(error)
        }
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => {
            info!("rakitrad stopped");
            Ok(())
        }
    }
}

/// The keys, and whether some secrets are still sealed with an older one.
struct Keys {
    keyring: Arc<Keyring>,
    stale: bool,
}

/// Serves the workers' socket when there is one, until told to halt.
fn link_workers(
    agent: Option<(socket::Bound, u32)>,
    database: &Database,
    keyring: &Arc<Keyring>,
    fleet: &Arc<fleet::Fleet>,
) -> (
    tokio::sync::watch::Sender<bool>,
    Option<tokio::task::JoinHandle<()>>,
) {
    let (halt, stopped) = tokio::sync::watch::channel(false);
    let linking = agent.map(|(bound, proxy_uid)| {
        let endpoint = Arc::new(agent_endpoint::Endpoint::new(
            database.clone(),
            Arc::clone(keyring),
            now_unix_ms,
            Arc::clone(fleet),
        ));
        tokio::spawn(agent_endpoint::serve(endpoint, bound, proxy_uid, stopped))
    });
    (halt, linking)
}

/// Registers this server as the main server on the first start, sets up
/// the socket and, once it is bound, purges what is past its
/// retention before saying it is ready, keeps purging every period,
/// re-seals env vars, TOTP secrets and Git tokens still on an older key
/// (only when `keys` says there are some), recovers deployments cut short
/// by the last stop and then works through deployment queues (ADR 0011),
/// and serves the API on it until
/// `shutdown` completes. A start that fails before that never purges nor
/// re-seals.
async fn serve(
    config: &Config,
    uid: u32,
    database: Database,
    keys: Keys,
    ready: Ready,
    shutdown: Shutdown,
) -> Result<()> {
    workloads::register_main(&database)
        .await
        .context("registering the main server")?;
    let routes = proxy_routes::RoutesChanged::default();
    let control = acme_control(config, &database).await?;
    let fleet = fleet::Fleet::new();
    let deployer = Arc::new(
        deploy::Deployer::new(
            database.clone(),
            Arc::clone(&keys.keyring),
            deploy::Driver::Native(NativeDriver::default()),
            config.layout.clone(),
        )?
        .with_routes(config.proxy.as_ref().map(|_| routes.clone()))
        .with_fleet(Some(Arc::clone(&fleet)))
        .with_worker_grace(deploy::WORKER_GRACE),
    );
    // Before the API opens: no upload of this run is under way yet.
    deployer
        .fail_unreceived()
        .await
        .context("failing the uploads a stop cut short")?;
    let deploys = deployer.handle();
    let (bound, panel, agent) = open_sockets(config, uid)?;
    retention::purge(&database, config.audit_retention).await;
    ready();
    let deploying = tokio::spawn(Arc::clone(&deployer).work());
    let routing = route_proxy(config.proxy.as_ref(), &database, &keys.keyring, &routes);
    let routing_workers = tokio::spawn(proxy_routes::keep_workers_in_step(
        database.clone(),
        Arc::clone(&keys.keyring),
        Arc::clone(&fleet),
        routes.clone(),
        proxy_routes::PACE,
        proxy_routes::WORKER_WATCH,
    ));
    let ordering = order_certificates(
        config,
        &control,
        &database,
        &keys.keyring,
        &routes,
        Some(&fleet),
    );
    let retaining = tokio::spawn(retention::keep(
        database.clone(),
        config.audit_retention,
        retention::after_a_period,
    ));
    // A switch of the panel's mode that nobody confirmed is undone, also
    // after a restart: its deadline is in the database.
    let reverting = tokio::spawn(panel::keep_to_the_deadline(
        database.clone(),
        routes.clone(),
        now_unix_ms,
        panel::REVERT_CHECK_EVERY,
    ));
    let resealing = keys
        .stale
        .then(|| tokio::spawn(reseal(database.clone(), Arc::clone(&keys.keyring))));
    let (link_halt, linking) = link_workers(agent, &database, &keys.keyring, &fleet);
    let spool = backups::Spool::installed(&config.data_dir)?;
    let app = api::App::new(database, keys.keyring, Arc::new(now_unix_ms))
        .with_deploys(deploys)
        .with_databases(databases::DatabaseHost::installed(&config.data_dir))
        .with_routes(routes)
        .with_acme(control)
        .with_backups(spool);
    let backing_up = tokio::spawn(app.backups().keep(Arc::new(now_unix_ms)));
    let restoring = tokio::spawn(api::keep_containers(app.clone()));
    serve_sockets(app, &bound, panel.as_ref(), shutdown).await;
    // A purge or a rotation batch already handed to the writer still
    // finishes; closing the database waits for it. A batch is one
    // transaction, so a rotation cut short leaves no row half done, and the
    // next start goes on with the rest.
    retaining.abort();
    reverting.abort();
    restoring.abort();
    // A backup cut short here is failed by the next start.
    backing_up.abort();
    // A deployment cut short here is failed and cleaned up by the next
    // start's recovery.
    deploying.abort();
    // The route table goes again at the next start; the proxy keeps the
    // last one it stored meanwhile.
    stop(routing).await;
    routing_workers.abort();
    // The workers' channels end and the socket is removed.
    let _ = link_halt.send(true);
    if let Some(linking) = linking {
        let _ = linking.await;
    }
    // Challenges still held by the proxy are dropped by it after 10
    // minutes, so stopping mid-order needs no empty list.
    stop(ordering).await;
    // Retention and the deploy engine only end when cancelled. A panic in
    // either task aborts the whole process in a release build
    // (panic = "abort").
    let _ = retaining.await;
    let _ = reverting.await;
    let _ = deploying.await;
    stop_resealing(resealing).await;
    // Both are closed even when the first fails to be.
    let panel = panel.map_or(Ok(()), |(panel, _)| panel.close());
    let api = bound.close();
    panel.and(api)
}

/// Makes the socket directory ready, then binds the sockets in it.
fn open_sockets(config: &Config, uid: u32) -> Result<Bound3> {
    socket::prepare_dir(&config.socket_dir, uid, || {
        socket::group_id(socket::SOCKET_GROUP, Path::new(GROUP_FILE))
    })?;
    bind_sockets(config, uid)
}

/// The API socket, and with a proxy to reach them the panel's and the
/// workers'. When one fails to bind, the ones already bound are closed.
fn bind_sockets(config: &Config, uid: u32) -> Result<Bound3> {
    let bound = socket::bind(&config.socket_dir)?;
    info!(socket = %bound.path().display(), "rakitrad listening");
    // Only with a proxy to reach it: nothing else is given this socket.
    let panel = match bind_panel(config, uid) {
        Ok(panel) => panel,
        Err(error) => {
            // The socket just bound is not left behind.
            let _ = bound.close();
            return Err(error);
        }
    };
    let agent = match bind_agent(config, uid) {
        Ok(agent) => agent,
        Err(error) => {
            let _ = bound.close();
            if let Some((panel, _)) = panel {
                let _ = panel.close();
            }
            return Err(error);
        }
    };
    Ok((bound, panel, agent))
}

/// The API socket, then the panel's and the workers', each with the uid of
/// the proxy it is given to.
type Bound3 = (
    socket::Bound,
    Option<(socket::Bound, u32)>,
    Option<(socket::Bound, u32)>,
);

/// Re-seals every secret still on an older key, one kind after the other.
async fn reseal(database: Database, keyring: Arc<Keyring>) {
    let env = database.rekey_env(&keyring).await;
    keys::report_rekey(&env, keyring.active(), keys::ENV_VARS);
    let totp = database.rekey_totp(&keyring).await;
    keys::report_rekey(&totp, keyring.active(), keys::TOTP_SECRETS);
    let git = database.rekey_git_tokens(&keyring).await;
    keys::report_rekey(&git, keyring.active(), keys::GIT_TOKENS);
    let hooks = database.rekey_git_webhooks(&keyring).await;
    keys::report_rekey(&hooks, keyring.active(), keys::WEBHOOK_SECRETS);
    let certificates = database.rekey_certificates(&keyring).await;
    keys::report_rekey(&certificates, keyring.active(), keys::CERTIFICATE_KEYS);
    let dns = database.rekey_dns_providers(&keyring).await;
    keys::report_rekey(&dns, keyring.active(), keys::DNS_PROVIDERS);
    let items = database.rekey_server_items(&keyring).await;
    keys::report_rekey(&items, keyring.active(), keys::SERVER_ITEMS);
    let databases = database.rekey_databases(&keyring).await;
    keys::report_rekey(&databases, keyring.active(), keys::DATABASE_PASSWORDS);
    let storage = database.rekey_backup_target(&keyring).await;
    keys::report_rekey(&storage, keyring.active(), keys::BACKUP_STORAGE);
    // Only when all went through; otherwise their warnings stand.
    if keys::rotated_fully(&[
        &env,
        &totp,
        &git,
        &hooks,
        &certificates,
        &dns,
        &items,
        &databases,
        &storage,
    ]) {
        info!(key = %keyring.active(), "rotation at start is done");
    }
}

/// Binds `panel.sock` when there is a proxy to reach it, with the proxy's
/// uid, the only one served.
fn bind_panel(config: &Config, uid: u32) -> Result<Option<(socket::Bound, u32)>> {
    let Some(proxy) = config.proxy.as_ref() else {
        return Ok(None);
    };
    socket::prepare_dir_for(&config.panel_dir, uid, socket::PANEL_GROUP, || {
        socket::group_id(socket::PANEL_GROUP, Path::new(GROUP_FILE))
    })?;
    let panel = socket::bind_as(&config.panel_dir, socket::PANEL_SOCKET_NAME)?;
    info!(socket = %panel.path().display(), "rakitrad listening for the panel");
    Ok(Some((panel, proxy.uid)))
}

/// Binds `agent.sock` when there is a proxy to hand workers over, with the
/// proxy's uid, the only one served (ADR 0027).
fn bind_agent(config: &Config, uid: u32) -> Result<Option<(socket::Bound, u32)>> {
    let Some(proxy) = config.proxy.as_ref() else {
        return Ok(None);
    };
    socket::prepare_dir_for(&config.agent_dir, uid, socket::PANEL_GROUP, || {
        socket::group_id(socket::PANEL_GROUP, Path::new(GROUP_FILE))
    })?;
    let agent = socket::bind_as(&config.agent_dir, agent_endpoint::SOCKET_NAME)?;
    info!(socket = %agent.path().display(), "rakitrad listening for workers");
    Ok(Some((agent, proxy.uid)))
}

/// Serves the API on `bound`, and the panel's on its socket if there is
/// one, until `shutdown` completes. The panel's slots are its own, so the
/// internet cannot use up the local and emergency path.
async fn serve_sockets(
    app: api::App,
    bound: &socket::Bound,
    panel: Option<&(socket::Bound, u32)>,
    shutdown: Shutdown,
) {
    let settings = server::Settings {
        only_uid: None,
        max_connections: MAX_CONNECTIONS,
        header_timeout: HEADER_TIMEOUT,
        connection_timeout: CONNECTION_TIMEOUT,
        drain_timeout: DRAIN_TIMEOUT,
    };
    // Both sockets stop together.
    let (halt, stopped) = tokio::sync::watch::channel(false);
    let public = panel.map(|(bound, proxy_uid)| {
        let mut stopped = stopped.clone();
        server::serve(
            bound.listener(),
            api::panel_router(app.clone(), REQUEST_TIMEOUT),
            server::Settings {
                only_uid: Some(*proxy_uid),
                ..settings.clone()
            },
            Box::pin(async move {
                let _ = stopped.wait_for(|stop| *stop).await;
            }),
        )
    });
    let local = server::serve(
        bound.listener(),
        api::router(app, REQUEST_TIMEOUT),
        settings,
        Box::pin(async move {
            shutdown.await;
            let _ = halt.send(true);
        }),
    );
    if let Some(public) = public {
        tokio::join!(local, public);
    } else {
        local.await;
    }
}

/// Cancels `task`, if there is one, and waits until it is gone.
async fn stop(task: Option<tokio::task::JoinHandle<()>>) {
    let Some(task) = task else {
        return;
    };
    task.abort();
    let _ = task.await;
}

/// Whether certificates are ordered at start: by the flags, or by the
/// agreement the database holds.
async fn acme_control(config: &Config, database: &Database) -> Result<acme_control::AcmeControl> {
    let consent = database
        .acme_consent()
        .await
        .context("reading the agreement to the CA's terms")?;
    Ok(acme_control::AcmeControl::new(
        config.acme.clone(),
        consent.as_ref(),
        config.proxy.is_some(),
    ))
}

/// Starts ordering and renewing certificates as `control` says, now or as
/// soon as someone agrees to the CA's terms; `None` without a proxy. One
/// task holds the relay that hands the challenges to the proxy and the
/// scheduler that orders; cancelling it stops both.
fn order_certificates(
    config: &Config,
    control: &acme_control::AcmeControl,
    database: &Database,
    keyring: &Arc<rakitra_crypto::Keyring>,
    routes: &proxy_routes::RoutesChanged,
    fleet: Option<&Arc<fleet::Fleet>>,
) -> Option<tokio::task::JoinHandle<()>> {
    let Some(proxy) = config.proxy.clone() else {
        if config.acme.is_some() {
            warn!(
                "--acme-terms-agreed without --proxy-uid: no certificate is ordered, since rakitra-proxy answers the CA"
            );
        }
        return None;
    };
    let mut wanted = control.subscribe();
    if wanted.borrow().is_none() {
        info!("no certificate is ordered until the CA's terms are agreed to: rakitra acme enable");
    }
    let database = database.clone();
    let keyring = Arc::clone(keyring);
    let routes = routes.clone();
    let fleet = fleet.cloned();
    Some(tokio::spawn(async move {
        loop {
            let current = wanted.borrow_and_update().clone();
            let changed = match current {
                None => wanted.changed().await,
                // A change of the agreement drops the running order; its
                // challenges leave the proxy by themselves.
                Some(acme) => tokio::select! {
                    () = order_from(&acme, &proxy, &database, &keyring, &routes, fleet.as_ref()) => return,
                    changed = wanted.changed() => changed,
                },
            };
            if changed.is_err() {
                return;
            }
        }
    }))
}

/// Orders and renews from the CA of `acme` for as long as it is polled.
async fn order_from(
    acme: &AcmeSettings,
    proxy: &proxy_routes::ProxyLink,
    database: &Database,
    keyring: &Arc<rakitra_crypto::Keyring>,
    routes: &proxy_routes::RoutesChanged,
    fleet: Option<&Arc<fleet::Fleet>>,
) {
    info!(
        directory = %acme.directory,
        contact = acme.email.is_some(),
        extra_root = acme.ca_file.is_some(),
        "ordering and renewing certificates"
    );
    let (relay, keeper) =
        challenge_relay::ChallengeRelay::with_fleet(proxy.clone(), fleet.cloned());
    let mut orderer = acme::orderer::CaOrderer::new(
        database.clone(),
        Arc::clone(keyring),
        acme.directory.clone(),
        acme.email.clone(),
        relay,
        acme::orderer::builder_for(acme.ca_file.clone()),
    );
    orderer.live_dns = true;
    let scheduler = acme_scheduler::Scheduler {
        database: database.clone(),
        keyring: Arc::clone(keyring),
        orderer,
        routes: routes.clone(),
        clock: acme_scheduler::now_unix_ms,
    };
    let changed = routes.subscribe();
    tokio::join!(keeper, scheduler.run(changed, acme_scheduler::PERIOD));
}

/// Starts keeping `proxy`'s route table and certificates in step, or says why it is not.
fn route_proxy(
    proxy: Option<&proxy_routes::ProxyLink>,
    database: &Database,
    keyring: &Arc<rakitra_crypto::Keyring>,
    routes: &proxy_routes::RoutesChanged,
) -> Option<tokio::task::JoinHandle<()>> {
    let Some(proxy) = proxy else {
        info!(
            "no --proxy-uid: no route table is sent, so no app is reachable through rakitra-proxy"
        );
        return None;
    };
    info!(socket = %proxy.socket.display(), uid = proxy.uid, "sending the route table and the certificates to rakitra-proxy");
    Some(tokio::spawn(proxy_routes::keep_in_step(
        database.clone(),
        Arc::clone(keyring),
        proxy.clone(),
        routes.clone(),
        proxy_routes::PACE,
    )))
}

/// Stops the rotation started at start, if any. One cancelled before it
/// finished logs nothing itself, and secrets are left on an old key: say
/// so, or the old keys could look free to throw away.
async fn stop_resealing(resealing: Option<tokio::task::JoinHandle<()>>) {
    let Some(resealing) = resealing else {
        return;
    };
    resealing.abort();
    if let Err(error) = resealing.await
        && error.is_cancelled()
    {
        warn!(
            "re-sealing secrets stopped at shutdown; the next start goes on, so keep the old keys"
        );
    }
}

/// The whole program: parse arguments, set up logging, run.
pub fn main_with_args<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    if args.first().is_some_and(|first| first == "open-backup") {
        return open_backup(args);
    }
    let config = match parse_args(args, std::env::var_os("CREDENTIALS_DIRECTORY")) {
        Ok(config) => config,
        Err(error) => return usage(&error),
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
        .max_blocking_threads(BLOCKING_THREADS)
        .build()
        .context("starting the async runtime")
        .and_then(|runtime| runtime.block_on(run(&config)));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(error = format!("{error:#}"), "rakitrad failed");
            ExitCode::FAILURE
        }
    }
}

/// Prints usage errors to stderr and --help/--version to stdout. If even
/// that write fails there is nowhere left to report it; the exit code still
/// tells.
fn usage(error: &clap::Error) -> ExitCode {
    let _ = error.print();
    if error.use_stderr() {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

/// `rakitrad open-backup`, with `args` starting at that word.
fn open_backup(args: Vec<OsString>) -> ExitCode {
    let matches = match backups::open_command().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(error) => return usage(&error),
    };
    match backups::open_backup(&matches) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Nothing is left to report it to if stderr cannot be written.
            let _ = writeln!(std::io::stderr(), "error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use tokio::sync::oneshot;

    use super::*;
    use crate::keys::tests::{given, key_dir};
    use crate::server::tests::{PATIENCE, get, own_uid};

    fn nothing() -> Ready {
        Box::new(|| {})
    }

    fn now() -> Shutdown {
        Box::pin(std::future::ready(()))
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    /// What systemd sets `$CREDENTIALS_DIRECTORY` to for rakitrad.
    const CREDENTIALS: &str = "/run/credentials/rakitrad.service";

    /// [`parse_args`] as under systemd.
    fn parse(args: Vec<OsString>) -> Result<Config, clap::Error> {
        parse_args(args, Some(OsString::from(CREDENTIALS)))
    }

    /// A private parent with `data` and `rakitrad` directories to be.
    fn fixture() -> (tempfile::TempDir, Config) {
        rakitra_testkit::log::init();
        let parent = tempfile::tempdir().unwrap();
        fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = Config {
            data_dir: parent.path().join("data"),
            socket_dir: SocketDir::new(&parent.path().join("rakitrad")).unwrap(),
            panel_dir: SocketDir::new(&parent.path().join("panel")).unwrap(),
            agent_dir: SocketDir::new(&parent.path().join("agent")).unwrap(),
            role: Role::Main,
            agent_state_dir: SocketDir::new(&parent.path().join("agent-state")).unwrap(),
            audit_retention: AuditRetention::default(),
            key_dir: given(&key_dir(parent.path(), &[1])),
            layout: deploy::Layout {
                apps: parent.path().join("apps"),
                units: parent.path().join("units"),
                env_staging: parent.path().join("staging"),
                toolchains: parent.path().join("toolchains"),
                build_cache: parent.path().join("cache"),
            },
            proxy: None,
            acme: None,
        };
        (parent, config)
    }

    #[test]
    fn defaults_are_the_installed_paths() {
        let config = parse(args(&[])).unwrap();

        assert_eq!(
            config,
            Config {
                data_dir: PathBuf::from("/var/lib/rakitra"),
                socket_dir: SocketDir::new(Path::new("/run/rakitra/rakitrad")).unwrap(),
                panel_dir: SocketDir::new(Path::new("/run/rakitra/panel")).unwrap(),
                agent_dir: SocketDir::new(Path::new("/run/rakitra/agent")).unwrap(),
                role: Role::Main,
                agent_state_dir: SocketDir::new(Path::new("/var/lib/rakitra-agent")).unwrap(),
                audit_retention: AuditRetention::default(),
                key_dir: KeyDir::systemd(Path::new(CREDENTIALS)).unwrap(),
                layout: deploy::Layout::installed(Path::new("/var/lib/rakitra")),
                proxy: None,
                acme: None,
            }
        );
        assert_eq!(config.audit_retention.days(), 365);
    }

    #[test]
    fn audit_retention_can_be_changed_within_its_range() {
        for (value, days) in [("90", 90), ("400", 400), ("3650", 3650)] {
            let config = parse(args(&["--audit-retention-days", value])).unwrap();
            assert_eq!(config.audit_retention.days(), days, "{value}");
        }
    }

    #[test]
    fn audit_retention_outside_its_range_is_refused() {
        for value in ["89", "3651", "0", "", "+90", "90d", "-1", "١٠٠"] {
            let error = parse(args(&[&format!("--audit-retention-days={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
            assert!(
                error
                    .to_string()
                    .contains("audit retention must be a whole number of days from 90 to 3650"),
                "{error}"
            );
        }
    }

    #[test]
    fn directories_can_be_changed() {
        let config = parse(args(&[
            "--data-dir",
            "/srv/data",
            "--socket-dir",
            "/srv/run/",
        ]))
        .unwrap();

        assert_eq!(config.data_dir, Path::new("/srv/data"));
        assert_eq!(config.socket_dir.as_path(), Path::new("/srv/run"));
    }

    #[test]
    fn socket_dir_must_be_absolute_and_clean() {
        for value in ["relative", "/run/../etc", "/", ""] {
            let error = parse(args(&[&format!("--socket-dir={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_panel_dir_is_absolute_and_clean() {
        let moved = parse(args(&["--panel-dir=/srv/panel"])).unwrap();

        assert_eq!(moved.panel_dir.as_path(), Path::new("/srv/panel"));
        for value in ["relative", "/run/../etc", "/", ""] {
            let error = parse(args(&[&format!("--panel-dir={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_role_is_main_unless_agent_is_asked_for() {
        assert_eq!(parse(args(&[])).unwrap().role, Role::Main);
        assert!(parse(args(&["--role=boss"])).is_err());
    }

    #[test]
    fn an_agent_needs_no_master_key() {
        let agent = parse_args(
            args(&["--role=agent", "--agent-state-dir=/srv/agent"]),
            None,
        )
        .unwrap();

        assert_eq!(agent.role, Role::Agent);
        assert_eq!(agent.agent_state_dir.as_path(), Path::new("/srv/agent"));
        // Main still insists on one.
        assert!(parse_args(args(&[]), None).is_err());
    }

    #[test]
    fn the_agent_state_dir_is_absolute_and_clean() {
        for value in ["relative", "/run/../etc", "/", ""] {
            let error = parse(args(&[&format!("--agent-state-dir={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_agent_without_credentials_does_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = parse(args(&[])).unwrap();
        config.role = Role::Agent;
        config.agent_state_dir = SocketDir::new(dir.path()).unwrap();

        let error = agent::run(
            config.agent_state_dir.as_path(),
            own_uid(),
            None,
            nothing(),
            now(),
        )
        .await
        .unwrap_err();

        assert!(format!("{error:#}").contains("main"), "{error:#}");
    }

    #[tokio::test]
    async fn the_agent_socket_is_bound_only_with_a_proxy_and_serves_its_uid() {
        let (parent, mut config) = fixture();
        assert!(bind_agent(&config, own_uid()).unwrap().is_none());

        let socket = parent.path().join("proxy.sock");
        config.proxy = Some(proxy_routes::ProxyLink {
            socket,
            uid: own_uid().wrapping_add(1),
        });
        let (agent, only) = bind_agent(&config, own_uid()).unwrap().unwrap();

        assert_eq!(only, own_uid().wrapping_add(1));
        assert!(agent.path().exists());
        assert!(agent.path().starts_with(config.agent_dir.as_path()));
    }

    #[tokio::test]
    async fn the_other_sockets_are_closed_when_the_agents_cannot_be_bound() {
        let (parent, mut config) = fixture();
        config.proxy = Some(proxy_routes::ProxyLink {
            socket: parent.path().join("proxy.sock"),
            uid: own_uid(),
        });
        let file = parent.path().join("file");
        std::fs::write(&file, "").unwrap();
        config.agent_dir = SocketDir::new(&file.join("agent")).unwrap();
        std::fs::create_dir_all(config.socket_dir.as_path()).unwrap();

        let bound = bind_sockets(&config, own_uid());

        assert!(bound.is_err());
        let panel = config.panel_dir.as_path().join(socket::PANEL_SOCKET_NAME);
        assert!(!panel.exists());
    }

    #[tokio::test]
    async fn the_panel_socket_exists_only_with_a_proxy_and_only_it_is_served() {
        let (parent, mut config) = fixture();
        let socket = parent.path().join("proxy.sock");
        let _proxy = tokio::net::UnixListener::bind(&socket).unwrap();
        config.proxy = Some(proxy_routes::ProxyLink {
            socket,
            uid: own_uid(),
        });
        let panel = config.panel_dir.as_path().join("panel.sock");
        let (ready, listening) = oneshot::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(
                    &config,
                    own_uid(),
                    Box::new(move || ready.send(()).unwrap()),
                    Box::pin(async {
                        let _ = stopped.await;
                    }),
                )
                .await
            }
        });
        tokio::time::timeout(PATIENCE, listening)
            .await
            .unwrap()
            .unwrap();

        let mode = fs::metadata(&panel).unwrap().permissions().mode() & 0o777;
        // The mode starts private: the socket answers, with a refusal.
        let answer = get(&panel, "/v1/health").await;
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();

        assert_eq!(mode, 0o660);
        assert_eq!(answer.status, 403, "{answer:?}");
        assert!(!panel.exists());
    }

    #[tokio::test]
    async fn a_panel_dir_that_cannot_be_used_stops_the_start_and_leaves_no_socket() {
        let (parent, mut config) = fixture();
        let socket = parent.path().join("proxy.sock");
        let _proxy = tokio::net::UnixListener::bind(&socket).unwrap();
        config.proxy = Some(proxy_routes::ProxyLink {
            socket,
            uid: own_uid(),
        });
        // Others may use it: refused.
        fs::create_dir(config.panel_dir.as_path()).unwrap();
        fs::set_permissions(
            config.panel_dir.as_path(),
            fs::Permissions::from_mode(0o777),
        )
        .unwrap();

        let run = run_until(
            &config,
            own_uid(),
            nothing(),
            Box::pin(std::future::pending()),
        );
        let error = tokio::time::timeout(PATIENCE, run).await.unwrap();

        assert!(error.is_err());
        assert!(!config.socket_dir.as_path().join("api.sock").exists());
    }

    #[tokio::test]
    async fn the_panel_socket_serves_the_proxys_uid_and_no_other() {
        let (_parent, config) = fixture();
        let others = tempfile::tempdir().unwrap();
        let database = Database::open(&others.path().join("data")).unwrap();
        let app = api::App::with_test_key(database.clone()).unwrap();
        socket::prepare_dir(&config.socket_dir, own_uid(), || Ok(None)).unwrap();
        socket::prepare_dir_for(&config.panel_dir, own_uid(), "x", || Ok(None)).unwrap();
        let api_socket = socket::bind(&config.socket_dir).unwrap();
        let panel = socket::bind_as(&config.panel_dir, socket::PANEL_SOCKET_NAME).unwrap();
        let path = panel.path().to_path_buf();
        let (stop, stopped) = oneshot::channel::<()>();
        let panel = (panel, own_uid() + 1);
        let serving = serve_sockets(
            app,
            &api_socket,
            Some(&panel),
            Box::pin(async {
                let _ = stopped.await;
            }),
        );
        let asking = async {
            let answer =
                server::tests::exchange(&path, b"GET /v1/health HTTP/1.1\r\nHost: rakitra\r\n\r\n")
                    .await;
            stop.send(()).unwrap();
            answer
        };

        let ((), answer) = tokio::time::timeout(PATIENCE, async { tokio::join!(serving, asking) })
            .await
            .unwrap();

        assert!(answer.is_none(), "{answer:?}");
        database.close().await.unwrap();
    }

    #[tokio::test]
    async fn there_is_no_panel_socket_without_a_proxy() {
        let (_parent, config) = fixture();
        let (ready, listening) = oneshot::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(
                    &config,
                    own_uid(),
                    Box::new(move || ready.send(()).unwrap()),
                    Box::pin(async {
                        let _ = stopped.await;
                    }),
                )
                .await
            }
        });
        tokio::time::timeout(PATIENCE, listening)
            .await
            .unwrap()
            .unwrap();

        stop.send(()).unwrap();
        task.await.unwrap().unwrap();

        assert!(!config.panel_dir.as_path().exists());
    }

    #[test]
    fn a_proxy_uid_turns_the_route_table_on_at_the_installed_socket() {
        let installed = parse(args(&["--proxy-uid", "997"])).unwrap();
        let moved = parse(args(&[
            "--proxy-uid=1",
            "--proxy-socket",
            "/srv/proxy//proxy.sock",
        ]))
        .unwrap();
        let highest = parse(args(&["--proxy-uid=4294967294"])).unwrap();

        assert_eq!(
            installed.proxy,
            Some(proxy_routes::ProxyLink {
                socket: PathBuf::from("/run/rakitra/proxy/proxy.sock"),
                uid: 997,
            })
        );
        assert_eq!(
            moved.proxy,
            Some(proxy_routes::ProxyLink {
                socket: PathBuf::from("/srv/proxy/proxy.sock"),
                uid: 1,
            })
        );
        assert_eq!(highest.proxy.map(|link| link.uid), Some(4_294_967_294));
    }

    #[test]
    fn acme_is_off_without_the_terms() {
        assert_eq!(parse(args(&[])).unwrap().acme, None);
        for flag in [
            ["--acme-directory", "https://ca.test/dir"],
            ["--acme-email", "me@example.com"],
            ["--acme-ca-file", "/etc/ca.pem"],
        ] {
            let error = parse(args(&flag)).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument
            );
        }
    }

    #[test]
    fn acme_defaults_to_lets_encrypt() {
        let acme = parse(args(&["--acme-terms-agreed"])).unwrap().acme.unwrap();
        assert_eq!(
            acme,
            AcmeSettings {
                directory: DEFAULT_ACME_DIRECTORY.to_owned(),
                email: None,
                ca_file: None,
            }
        );
    }

    #[test]
    fn acme_takes_a_directory_an_email_and_a_root() {
        let acme = parse(args(&[
            "--acme-terms-agreed",
            "--acme-directory=https://localhost:14000/dir",
            "--acme-email=ops@example.com",
            "--acme-ca-file=/etc/pebble/ca.pem",
        ]))
        .unwrap()
        .acme
        .unwrap();
        assert_eq!(acme.directory, "https://localhost:14000/dir");
        assert_eq!(acme.email.as_deref(), Some("ops@example.com"));
        assert_eq!(acme.ca_file, Some(PathBuf::from("/etc/pebble/ca.pem")));
    }

    #[test]
    fn acme_refuses_what_is_not_a_directory_an_email_or_an_absolute_path() {
        let long = format!("https://{}", "a".repeat(MAX_ACME_TEXT));
        let long_email = format!("{}@example.com", "a".repeat(MAX_ACME_TEXT));
        let bad = [
            ("--acme-directory", "http://ca.test/dir"),
            ("--acme-directory", "https://"),
            ("--acme-directory", "https://ca test/dir"),
            ("--acme-directory", "https:///dir"),
            ("--acme-directory", "https://:443/dir"),
            ("--acme-directory", "https://user:secret@ca.test/dir"),
            ("--acme-directory", "https://ca.test/dir?x=1"),
            ("--acme-directory", "https://ca.test/dir#top"),
            ("--acme-directory", "https://ca.test/\ndir"),
            ("--acme-directory", long.as_str()),
            ("--acme-email", "nobody"),
            ("--acme-email", long_email.as_str()),
            ("--acme-email", "@example.com"),
            ("--acme-email", "me@"),
            ("--acme-email", "a@b@c"),
            ("--acme-email", "me @example.com"),
            ("--acme-email", "me@localhost"),
            ("--acme-email", "ops@example.com,evil@x.com"),
            ("--acme-email", "a@b.com?cc=x@y.z"),
            ("--acme-email", "me@.example.com"),
            ("--acme-email", "me@example.com-"),
            ("--acme-email", "m<e>@example.com"),
            ("--acme-ca-file", "ca.pem"),
            ("--acme-ca-file", "/etc/../ca.pem"),
        ];
        for (flag, value) in bad {
            let error = parse(args(&["--acme-terms-agreed", flag, value])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{flag} {value:?}"
            );
        }
    }

    fn ordering_config(acme: bool, proxy: bool) -> Config {
        let (_parent, mut config) = fixture();
        config.acme = acme.then(|| AcmeSettings {
            directory: DEFAULT_ACME_DIRECTORY.to_owned(),
            email: Some("ops@example.com".to_owned()),
            ca_file: None,
        });
        config.proxy = proxy.then(|| proxy_routes::ProxyLink {
            socket: PathBuf::from("/nonexistent/proxy.sock"),
            uid: 997,
        });
        config
    }

    struct OrderingFixture {
        _dir: tempfile::TempDir,
        database: Database,
        keyring: Arc<rakitra_crypto::Keyring>,
        routes: proxy_routes::RoutesChanged,
    }

    fn ordering_fixture() -> OrderingFixture {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let id = rakitra_crypto::KeyId::new(1).unwrap();
        let key = rakitra_crypto::MasterKey::from_bytes(id, &[1; 32]).unwrap();
        let keyring = Arc::new(rakitra_crypto::Keyring::new([key]).unwrap());
        OrderingFixture {
            _dir: dir,
            database,
            keyring,
            routes: proxy_routes::RoutesChanged::default(),
        }
    }

    impl OrderingFixture {
        fn start(&self, config: &Config) -> Option<tokio::task::JoinHandle<()>> {
            let control =
                acme_control::AcmeControl::new(config.acme.clone(), None, config.proxy.is_some());
            self.start_with(config, &control)
        }

        fn start_with(
            &self,
            config: &Config,
            control: &acme_control::AcmeControl,
        ) -> Option<tokio::task::JoinHandle<()>> {
            order_certificates(
                config,
                control,
                &self.database,
                &self.keyring,
                &self.routes,
                None,
            )
        }
    }

    #[tokio::test]
    async fn the_stored_agreement_orders_certificates_from_the_start() {
        let f = ordering_fixture();
        let config = ordering_config(false, true);
        let before = acme_control(&config, &f.database).await.unwrap();
        assert!(!before.ordering());

        f.database
            .set_acme_consent(
                &rakitra_db::Actor::new("ana", "socket").unwrap(),
                &rakitra_db::AcmeConsent {
                    ca: rakitra_db::AcmeCa::Staging,
                    email: None,
                },
            )
            .await
            .unwrap();
        let after = acme_control(&config, &f.database).await.unwrap();

        assert!(after.ordering());
        assert!(!after.by_flag());
    }

    #[tokio::test]
    async fn stop_cancels_a_task_and_accepts_none() {
        stop(None).await;
        let alive = Arc::new(());
        let held = Arc::clone(&alive);
        let task = tokio::spawn(async move {
            std::future::pending::<()>().await;
            drop(held);
        });
        stop(Some(task)).await;
        assert_eq!(Arc::strong_count(&alive), 1, "the task is gone");
    }

    #[tokio::test]
    async fn without_a_proxy_no_task_orders() {
        for acme in [true, false] {
            let f = ordering_fixture();
            assert!(f.start(&ordering_config(acme, false)).is_none());
        }
    }

    #[tokio::test]
    async fn certificates_are_ordered_with_the_terms_and_a_proxy() {
        let f = ordering_fixture();
        let ordering = f.start(&ordering_config(true, true)).unwrap();
        assert!(!ordering.is_finished());
        stop(Some(ordering)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_agreement_given_later_starts_the_orders_without_a_restart() {
        let f = ordering_fixture();
        let config = ordering_config(false, true);
        let control = acme_control::AcmeControl::new(None, None, true);
        let ordering = f.start_with(&config, &control).unwrap();
        tokio::task::yield_now().await;
        assert!(!control.ordering());

        control.agree(&rakitra_db::AcmeConsent {
            ca: rakitra_db::AcmeCa::Staging,
            email: None,
        });
        tokio::task::yield_now().await;

        assert!(control.ordering());
        assert!(!ordering.is_finished());
        stop(Some(ordering)).await;
    }

    #[test]
    fn a_proxy_socket_alone_sends_no_table() {
        let config = parse(args(&["--proxy-socket", "/srv/proxy.sock"])).unwrap();

        assert_eq!(config.proxy, None);
    }

    #[test]
    fn a_proxy_uid_of_root_or_out_of_range_is_refused() {
        for value in ["0", "-1", "4294967295", "", "rakitra-proxy", "1.5", "+997 "] {
            let error = parse(args(&[&format!("--proxy-uid={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_proxy_socket_must_be_absolute_and_clean() {
        for value in ["proxy.sock", "/run/../proxy.sock", "./proxy.sock", "/", ""] {
            let error = parse(args(&[
                "--proxy-uid=997",
                &format!("--proxy-socket={value}"),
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
    fn the_key_dir_is_given_or_comes_from_systemd() {
        let given = parse(args(&["--key-dir", "/srv/keys"])).unwrap();
        let alone = parse_args(args(&["--key-dir=/srv/keys"]), None).unwrap();

        assert_eq!(
            given.key_dir,
            KeyDir::given(Path::new("/srv/keys")).unwrap()
        );
        assert_eq!(alone.key_dir, given.key_dir);
        for value in ["keys", "", "./keys", "/srv/../keys", "/"] {
            let error = parse(args(&[&format!("--key-dir={value}")])).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[test]
    fn no_key_dir_at_all_is_a_usage_error() {
        let error = parse_args(args(&[]), None).unwrap_err();

        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(error.use_stderr());
        assert!(
            error
                .to_string()
                .contains("no key directory: give --key-dir <DIR>"),
            "{error}"
        );
    }

    #[test]
    fn a_bad_credentials_directory_is_reported_as_such() {
        for (credentials, problem) in [
            ("relative", "(relative) must be an absolute path"),
            ("", "() must be an absolute path"),
            (
                "/run/../credentials",
                "(/run/../credentials) must not contain `.` or `..`",
            ),
        ] {
            let error = parse_args(args(&[]), Some(OsString::from(credentials))).unwrap_err();

            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{credentials:?}"
            );
            assert!(
                error
                    .to_string()
                    .contains(&format!("$CREDENTIALS_DIRECTORY {problem}")),
                "{error}"
            );
        }
        // --key-dir wins over it.
        let given = parse_args(
            args(&["--key-dir=/srv/keys"]),
            Some(OsString::from("relative")),
        )
        .unwrap();
        assert_eq!(given.key_dir.path(), Path::new("/srv/keys"));
    }

    #[tokio::test]
    async fn a_rotation_cut_short_by_shutdown_is_logged() {
        let log = rakitra_testkit::log::capture();
        let running = tokio::spawn(std::future::pending::<()>());
        let done = tokio::spawn(async {});
        while !done.is_finished() {
            tokio::task::yield_now().await;
        }

        stop_resealing(None).await;
        stop_resealing(Some(done)).await;
        // A rotation that panicked was not cut short by anyone.
        let panicked = tokio::spawn(async { panic!("the rotation failed") });
        while !panicked.is_finished() {
            tokio::task::yield_now().await;
        }
        stop_resealing(Some(panicked)).await;
        assert!(!log.text().contains("re-sealing"), "{}", log.text());
        stop_resealing(Some(running)).await;

        assert!(
            log.text().contains(
                "re-sealing secrets stopped at shutdown; the next start goes on, so keep the old keys"
            ),
            "{}",
            log.text()
        );
    }

    #[test]
    fn unknown_arguments_are_refused() {
        for list in [&["--listen", "0.0.0.0:80"][..], &["serve"][..]] {
            let error = parse(args(list)).unwrap_err();
            assert!(
                matches!(
                    error.kind(),
                    clap::error::ErrorKind::UnknownArgument
                        | clap::error::ErrorKind::InvalidSubcommand
                ),
                "{list:?}: {:?}",
                error.kind()
            );
        }
    }

    #[test]
    fn help_and_version_are_not_usage_errors() {
        for flag in ["--help", "--version"] {
            let error = parse(args(&[flag])).unwrap_err();
            assert!(!error.use_stderr(), "{flag}");
        }
    }

    #[test]
    fn root_is_refused() {
        assert_eq!(
            refuse_root(0).unwrap_err().to_string(),
            "rakitrad must not run as root; run it as its own user (the installer creates `rakitrad`)"
        );
        refuse_root(1).unwrap();
        refuse_root(own_uid()).unwrap();
    }

    #[tokio::test]
    async fn run_until_serves_then_removes_the_socket_and_closes_the_database() {
        let (_parent, config) = fixture();
        let socket = config.socket_dir.as_path().join("api.sock");
        let (ready, listening) = oneshot::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(
                    &config,
                    own_uid(),
                    Box::new(move || ready.send(()).unwrap()),
                    Box::pin(async {
                        // A dropped sender also means stop.
                        let _ = stopped.await;
                    }),
                )
                .await
            }
        });
        tokio::time::timeout(PATIENCE, listening)
            .await
            .unwrap()
            .unwrap();

        let answer = get(&socket, "/v1/health").await;
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();

        assert_eq!(answer.status, 200);
        assert!(!socket.exists());
        // The data directory's lock is free again.
        Database::open(&config.data_dir)
            .unwrap()
            .close()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn run_until_sends_the_route_table_to_the_proxy_it_is_given() {
        use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse, proxy_limits};
        use rakitra_ipc::{Envelope, receive, send};

        let (parent, mut config) = fixture();
        let socket = parent.path().join("proxy.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        config.proxy = Some(proxy_routes::ProxyLink {
            socket,
            uid: own_uid(),
        });
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(
                    &config,
                    own_uid(),
                    nothing(),
                    Box::pin(async {
                        let _ = stopped.await;
                    }),
                )
                .await
            }
        });

        let (mut stream, _) = tokio::time::timeout(PATIENCE, listener.accept())
            .await
            .unwrap()
            .unwrap();
        let request: Envelope<ProxyRequest> = receive(&mut stream, proxy_limits()).await.unwrap();
        let ProxyRequest::ApplyRoutes(table) = request.body().clone() else {
            panic!("rakitrad sends tables");
        };
        let applied = ProxyResponse::Applied {
            revision: table.revision(),
            changed: true,
        };
        send(
            &mut stream,
            &Envelope::new(request.id(), applied),
            proxy_limits(),
        )
        .await
        .unwrap();
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();

        assert_eq!(table.revision(), 1);
        assert_eq!(table.routes(), []);
    }

    #[tokio::test]
    async fn run_until_purges_the_audit_log_when_it_starts() {
        let (_parent, config) = fixture();
        let database = Database::open(&config.data_dir).unwrap();
        let event =
            rakitra_db::NewAuditEvent::new("owner", "settings.update", None, "socket").unwrap();
        database.append_audit_at(event, 0).await.unwrap();
        database.close().await.unwrap();
        let (ready, listening) = oneshot::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let config = config.clone();
            async move {
                run_until(
                    &config,
                    own_uid(),
                    Box::new(move || ready.send(()).unwrap()),
                    Box::pin(async {
                        let _ = stopped.await;
                    }),
                )
                .await
            }
        });
        tokio::time::timeout(PATIENCE, listening)
            .await
            .unwrap()
            .unwrap();
        let answer = get(&config.socket_dir.as_path().join("api.sock"), "/v1/health").await;

        stop.send(()).unwrap();
        task.await.unwrap().unwrap();

        assert_eq!(answer.status, 200);
        let database = Database::open(&config.data_dir).unwrap();
        let events = database.audit_events(0, 10).await.unwrap();
        database.close().await.unwrap();
        let actions: Vec<&str> = events.iter().map(|event| event.action.as_str()).collect();
        assert_eq!(actions, ["server.add", "audit.purge"]);
        assert_eq!(events[0].actor, "rakitrad");
        assert_eq!(events[0].source, "start");
    }

    #[tokio::test]
    async fn run_until_registers_the_main_server_only_once() {
        let (_parent, config) = fixture();

        run_until(&config, own_uid(), nothing(), now())
            .await
            .unwrap();
        run_until(&config, own_uid(), nothing(), now())
            .await
            .unwrap();

        let database = Database::open(&config.data_dir).unwrap();
        let servers = database.servers().await.unwrap();
        database.close().await.unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].role, rakitra_db::ServerRole::Main);
        assert_eq!(servers[0].name.as_str(), workloads::MAIN_SERVER);
    }

    #[tokio::test]
    async fn run_until_refuses_a_worker_named_main_before_the_socket() {
        let (_parent, config) = fixture();
        let database = Database::open(&config.data_dir).unwrap();
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        database
            .add_server(
                &actor,
                &"main".parse().unwrap(),
                rakitra_db::ServerRole::Worker,
            )
            .await
            .unwrap();
        database.close().await.unwrap();

        let error = run_until(&config, own_uid(), nothing(), now())
            .await
            .unwrap_err();

        assert!(
            format!("{error:#}").starts_with("registering the main server: a worker is named main"),
            "{error:#}"
        );
        assert!(!config.socket_dir.as_path().join("api.sock").exists());
    }

    #[tokio::test]
    async fn run_until_refuses_root_before_touching_anything() {
        let (_parent, config) = fixture();

        let error = run_until(&config, ROOT_UID, nothing(), now())
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .starts_with("rakitrad must not run as root")
        );
        assert!(!config.data_dir.exists());
        assert!(!config.socket_dir.as_path().exists());
    }

    #[tokio::test]
    async fn run_until_refuses_to_start_without_a_key_before_touching_anything() {
        let (parent, mut config) = fixture();
        let empty = parent.path().join("no-keys");
        fs::create_dir(&empty).unwrap();
        fs::set_permissions(&empty, fs::Permissions::from_mode(0o700)).unwrap();
        config.key_dir = given(&empty);

        let error = run_until(&config, own_uid(), nothing(), now())
            .await
            .unwrap_err();

        assert!(
            format!("{error:#}").starts_with("no encryption key in "),
            "{error:#}"
        );
        assert!(!config.data_dir.exists());
        assert!(!config.socket_dir.as_path().exists());
    }

    #[tokio::test]
    async fn run_until_refuses_an_env_var_sealed_with_a_key_it_lacks() {
        let (parent, config) = fixture();
        crate::keys::tests::database_with_env_var(parent.path(), 2)
            .await
            .close()
            .await
            .unwrap();

        let error = run_until(&config, own_uid(), nothing(), now())
            .await
            .unwrap_err();

        assert!(
            format!("{error:#}").starts_with("secrets are sealed with key 2 (1 env vars), not in "),
            "{error:#}"
        );
        assert!(!config.socket_dir.as_path().exists());
        // The database was closed: its lock is free again.
        Database::open(&config.data_dir)
            .unwrap()
            .close()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn run_until_reports_a_database_that_cannot_open() {
        let (_parent, mut config) = fixture();
        config.data_dir = PathBuf::from("relative/data");

        let error = run_until(&config, own_uid(), nothing(), now())
            .await
            .unwrap_err();

        assert!(
            format!("{error:#}").starts_with("opening the database in relative/data: "),
            "{error:#}"
        );
        assert!(!config.socket_dir.as_path().exists());
    }

    #[tokio::test]
    async fn run_until_closes_the_database_when_the_socket_fails() {
        let (_parent, config) = fixture();
        let database = Database::open(&config.data_dir).unwrap();
        let event =
            rakitra_db::NewAuditEvent::new("owner", "settings.update", None, "socket").unwrap();
        database.append_audit_at(event, 0).await.unwrap();
        database.close().await.unwrap();
        fs::create_dir(config.socket_dir.as_path()).unwrap();
        fs::set_permissions(
            config.socket_dir.as_path(),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let error = run_until(&config, own_uid(), Box::new(|| panic!("not ready")), now())
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .ends_with("others may not use it and its group may not change it (2750, or 0700)"),
            "{error}"
        );
        let database = Database::open(&config.data_dir).unwrap();
        let events = database.audit_events(0, 10).await.unwrap();
        database.close().await.unwrap();
        // A start that failed never purged; the main server it registered
        // before the socket stays registered for the next start.
        let actions: Vec<&str> = events.iter().map(|event| event.action.as_str()).collect();
        assert_eq!(actions, ["settings.update", "server.add"]);
    }

    #[test]
    fn bad_arguments_exit_with_status_2() {
        assert_eq!(main_with_args(args(&["--bogus"])), ExitCode::from(2));
    }

    #[test]
    fn version_flag_exits_successfully() {
        assert_eq!(main_with_args(args(&["--version"])), ExitCode::SUCCESS);
    }

    #[test]
    fn open_backup_exits_by_what_was_wrong() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let keys = key_dir(dir.path(), &[1]);
        let keyring = crate::keys::load(&given(&keys), own_uid()).unwrap();
        let (plain, sealed) = (dir.path().join("plain"), dir.path().join("sealed"));
        fs::write(&plain, b"rows").unwrap();
        crate::backups::file::seal(&keyring, &plain, &sealed).unwrap();
        let run = |rest: &[&std::ffi::OsStr]| {
            let mut list = args(&["open-backup"]);
            list.extend(rest.iter().map(OsString::from));
            main_with_args(list)
        };
        let opened = dir.path().join("opened");
        let with_keys = [
            "--key-dir".as_ref(),
            keys.as_os_str(),
            sealed.as_os_str(),
            opened.as_os_str(),
        ];

        assert_eq!(run(&with_keys), ExitCode::SUCCESS);
        assert_eq!(fs::read(&opened).unwrap(), b"rows");
        // The output is there now, and is never overwritten.
        assert_eq!(run(&with_keys), ExitCode::FAILURE);
        assert_eq!(run(&[]), ExitCode::from(2));
        assert_eq!(run(&["--help".as_ref()]), ExitCode::SUCCESS);
    }

    #[test]
    fn a_failed_start_exits_with_status_1() {
        // Before main installs its own global subscriber (see capture).
        let log = rakitra_testkit::log::capture();
        let (_parent, config) = fixture();
        // A relative data directory fails before anything could serve.
        let socket = format!("--socket-dir={}", config.socket_dir.as_path().display());
        let keys = format!("--key-dir={}", config.key_dir.path().display());

        assert_eq!(
            main_with_args(args(&["--data-dir=relative", &socket, &keys])),
            ExitCode::FAILURE
        );
        assert!(
            log.text()
                .contains("rakitrad failed error=\"opening the database in relative: "),
            "{}",
            log.text()
        );
    }
}
