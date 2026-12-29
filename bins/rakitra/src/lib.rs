//! `rakitra`: Rakitra's command line ([ADR 0016]).
//!
//! It speaks to rakitrad's API through [`rakitra_client`] and turns each
//! answer into output and an exit code:
//!
//! - For people, text with every character from the server that could
//!   steer the terminal (controls, bidi overrides) replaced.
//! - With `--json`, the API's answer as sent, one document on stdout; an
//!   error goes to stderr in the API's `ErrorBody` shape.
//! - The exit code says what kind of failure it was ([`exit_code`]).
//! - Secrets are asked without echo when stdin and stderr are terminals,
//!   else read from stdin; never taken from an argument ([`prompt`]).
//! - Session tokens and remotes are kept in a `0600` file ([`config`]).
//! - A remote is the local socket, an `ssh://` or an `https://` address ([`remote`]),
//!   reached through `ssh <host> rakitra bridge` or over TLS.
//! - `rakitra bridge` joins stdin and stdout to the socket, for `ssh`.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

mod account;
mod acme;
mod app_config;
mod backups;
mod bridge;
mod call;
pub mod config;
mod connections;
mod databases;
mod deploys;
mod dns;
mod domains;
mod engines;
pub mod framing;
mod join;
mod logs;
mod management;
mod members;
mod pack;
mod panel;
mod passkeys;
pub mod prompt;
pub mod remote;
mod server;
mod session;
mod setup;
mod table;
mod terminal;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod testing;
mod tokens;
mod transport;
mod tui;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod unlucky;
mod users;
mod workloads;

use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Arg, ArgAction, Command};
use rakitra_api::{ErrorCode, VersionInfo};
use rakitra_client::SOCKET_PATH;
use secrecy::SecretString;
use serde::Serialize;

use crate::config::{Config, LOCAL, Remote};
use crate::prompt::{Prompt, Terminal};
use crate::remote::RemoteName;
use crate::transport::request;
pub use crate::transport::{Ssh, Tls};

/// Exit code: the command did what it was asked.
pub const EXIT_OK: u8 = 0;
/// Exit code: any failure without a code of its own.
pub const EXIT_FAILURE: u8 = 1;
/// Exit code: the arguments, or the request built from them, are wrong.
pub const EXIT_USAGE: u8 = 2;
/// Exit code: no valid session.
pub const EXIT_UNAUTHENTICATED: u8 = 3;
/// Exit code: the session may not do this.
pub const EXIT_FORBIDDEN: u8 = 4;
/// Exit code: what the command names does not exist.
pub const EXIT_NOT_FOUND: u8 = 5;
/// Exit code: the person pressed `Ctrl-C` at a prompt (128 + `SIGINT`, as a
/// shell reports it).
pub const EXIT_INTERRUPTED: u8 = 130;

/// Where a run reaches rakitrad and keeps its config. Tests point each at
/// their own.
#[derive(Debug, Clone)]
pub struct Context {
    /// rakitrad's API socket.
    pub socket: PathBuf,
    /// The config file; `None` when neither `XDG_CONFIG_HOME` nor `HOME`
    /// says where it goes.
    pub config: Option<PathBuf>,
    /// The `ssh` that reaches an `ssh://` remote.
    pub ssh: Ssh,
    /// How long a run that changes the config waits for another one to
    /// let it go.
    pub config_wait: Duration,
    /// What `rakitra bridge` reads in place of stdin; `None` for stdin.
    pub bridge_input: Option<Vec<u8>>,
    /// How long `logs -f` waits before it opens again a log stream that
    /// rakitrad ended.
    pub log_reopen: Duration,
    /// How often `logs -f` looks whether the reader of stdout went away
    /// while the stream is quiet.
    pub stdout_check: Duration,
    /// What an `https://` remote is trusted with.
    pub tls: Tls,
    /// An API token sent in place of the stored session: `RAKITRA_TOKEN`.
    pub api_token: Option<SecretString>,
}

/// [`Context::stdout_check`] by default.
pub const STDOUT_CHECK: Duration = Duration::from_secs(1);

/// [`Context::log_reopen`] by default: a stream that ends at once is not
/// opened again and again.
pub const LOG_REOPEN: Duration = Duration::from_secs(1);

/// [`Context::config_wait`] by default: long enough for a run that has
/// just finished, short enough not to wait on one asking for a password.
pub const CONFIG_WAIT: Duration = Duration::from_secs(1);

impl Default for Context {
    fn default() -> Self {
        Self {
            socket: PathBuf::from(SOCKET_PATH),
            config: config::default_path(
                std::env::var_os("XDG_CONFIG_HOME"),
                std::env::var_os("HOME"),
            ),
            ssh: Ssh::default(),
            config_wait: CONFIG_WAIT,
            bridge_input: None,
            log_reopen: LOG_REOPEN,
            stdout_check: STDOUT_CHECK,
            tls: Tls::default(),
            // Bytes that are not UTF-8 are no token, and are refused as
            // any other: never a silent fallback to the session.
            api_token: std::env::var_os("RAKITRA_TOKEN")
                .filter(|value| !value.is_empty())
                .map(|value| SecretString::from(value.to_string_lossy().into_owned())),
        }
    }
}

/// What a run reads and writes.
pub struct Io<'a> {
    /// stdin, when it is not a terminal: secrets are read from it a line
    /// each.
    pub stdin: Option<&'a mut dyn BufRead>,
    /// The terminal, when stdin and stderr both are one.
    pub prompt: Option<&'a mut dyn Prompt>,
    /// Where the output goes.
    pub stdout: &'a mut dyn Write,
    /// Whether stdout is a terminal: a value asked for (`env get`) is
    /// written exactly as kept only when it is not.
    pub stdout_terminal: bool,
    /// Where errors go.
    pub stderr: &'a mut dyn Write,
    /// Whether the reader of stdout went away: `logs -f` asks while its
    /// stream is quiet, since only a write would tell otherwise.
    pub stdout_gone: &'a dyn Fn() -> bool,
}

/// Whether the reader of `fd` went away: a pipe whose reading end is
/// closed, or a terminal that hung up. A file, or an error asking, says
/// no.
fn reader_gone(fd: impl AsFd) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec};
    // Asking for no events, only ERR, HUP or NVAL can come back: each
    // means nothing reads `fd` any more.
    let mut fds = [PollFd::new(&fd, PollFlags::empty())];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // An error leaves no events, and so says no.
    let _ = rustix::event::poll(&mut fds, Some(&now));
    !fds[0].revents().is_empty()
}

/// Runs `rakitra` with `args` (without the program name) against the real
/// socket, config, stdin, stdout and stderr.
pub fn main_with_args<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let stdin = io::stdin();
    let ttys = Ttys {
        stdin: rustix::termios::isatty(&stdin),
        stdout: rustix::termios::isatty(io::stdout()),
        stderr: rustix::termios::isatty(io::stderr()),
    };
    let mut terminal = Terminal::new(stdin.lock(), io::stdin(), io::stderr());
    let code = run_attached(
        args,
        &Context::default(),
        ttys,
        &mut terminal,
        &mut io::stdout().lock(),
        &mut io::stderr(),
        &|| reader_gone(io::stdout()),
    );
    ExitCode::from(code)
}

/// Which of the standard streams are a terminal.
#[derive(Clone, Copy, Debug)]
struct Ttys {
    stdin: bool,
    stdout: bool,
    stderr: bool,
}

/// Runs `rakitra` with stdin read from `terminal`: through its prompt when
/// stdin is a terminal (asking only when stderr is one too), else as a pipe.
fn run_attached<A, R, T, O>(
    args: A,
    context: &Context,
    ttys: Ttys,
    terminal: &mut Terminal<R, T, O>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    stdout_gone: &dyn Fn() -> bool,
) -> u8
where
    A: IntoIterator<Item = OsString>,
    R: BufRead,
    T: AsFd,
    O: Write,
{
    let io = if ttys.stdin {
        let prompt: &mut dyn Prompt = terminal;
        Io {
            stdin: None,
            prompt: ttys.stderr.then_some(prompt),
            stdout,
            stdout_terminal: ttys.stdout,
            stderr,
            stdout_gone,
        }
    } else {
        Io {
            stdin: Some(terminal.input()),
            prompt: None,
            stdout,
            stdout_terminal: ttys.stdout,
            stderr,
            stdout_gone,
        }
    };
    run(args, context, io)
}

/// The global options of a run.
#[derive(Debug)]
struct Options {
    json: bool,
    no_input: bool,
    /// `--remote`, as given.
    remote: Option<String>,
}

/// Runs `rakitra` with `args` (without the program name) on `io`, and
/// returns the exit code.
pub fn run<I>(args: I, context: &Context, mut io: Io<'_>) -> u8
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let json = wants_json(&args);
    let matches = match command()
        .try_get_matches_from(std::iter::once(OsString::from("rakitra")).chain(args))
    {
        Ok(matches) => matches,
        Err(error) => return usage_error(&error, json, io.stdout, io.stderr),
    };
    let options = Options {
        json,
        no_input: matches.get_flag("no-input"),
        remote: matches.get_one::<String>("remote").cloned(),
    };
    // With --no-input, ssh does not ask either.
    let batch;
    let context = if options.no_input {
        batch = Context {
            ssh: Ssh {
                batch: true,
                ..context.ssh.clone()
            },
            ..context.clone()
        };
        &batch
    } else {
        context
    };
    let outcome = match matches.subcommand() {
        Some(("login", sub)) => session::login(context, &options, sub, &mut io),
        Some(("logout", _)) => session::logout(context, &options),
        Some(("remote", sub)) => session::remote(context, &options, sub),
        Some(("dns", sub)) => dns::dns(context, &options, sub, &mut io),
        Some(("server", sub)) => server::server(context, &options, sub, &mut io),
        Some(("terminal", sub)) => terminal::terminal(context, &options, sub, &mut io),
        Some(("join", sub)) => join::join(context, &options, sub, &mut io),
        Some(("project", sub)) => workloads::project(context, &options, sub, &mut io),
        Some(("environment", sub)) => workloads::environment(context, &options, sub, &mut io),
        Some(("app", sub)) => workloads::app(context, &options, sub, &mut io),
        Some(("env", sub)) => app_config::env(context, &options, sub, &mut io),
        Some(("git", sub)) => app_config::git(context, &options, sub, &mut io),
        Some(("deploy", sub)) => deploys::deploy(context, &options, sub, &mut io),
        Some(("deployment", sub)) => deploys::deployment(context, &options, sub, &mut io),
        Some(("release", sub)) => deploys::release(context, &options, sub, &mut io),
        Some(("rollback", sub)) => deploys::rollback(context, &options, sub, &mut io),
        Some(("domain", sub)) => domains::domain(context, &options, sub, &mut io),
        Some(("acme", sub)) => acme::acme(context, &options, sub, &mut io),
        Some(("panel", sub)) => panel::panel(context, &options, sub, &mut io),
        Some(("setup", sub)) => setup::setup(context, &options, sub, &mut io),
        Some(("server-management", sub)) => management::server_management(&options, sub),
        Some((
            group @ ("container" | "pod" | "image" | "volume" | "network" | "registry" | "stack"
            | "service" | "secret" | "config"),
            sub,
        )) => engines::engines(context, &options, group, sub, &mut io),
        Some(("logs", sub)) => logs::logs(context, &options, sub, &mut io),
        Some(("tui", _)) => tui::tui(context, &options, &mut io),
        Some(("user", sub)) => users::user(context, &options, sub, &mut io),
        Some(("db", sub)) => databases::db(context, &options, sub, &mut io),
        Some(("backup", sub)) => backups::backup(context, &options, sub, &mut io),
        Some(("member", sub)) => members::member(context, &options, sub, &mut io),
        Some(("token", sub)) => tokens::token(context, &options, sub, &mut io),
        Some(("passkey", sub)) => passkeys::passkey(context, &options, sub, &mut io),
        Some(("session", sub)) => account::session(context, &options, sub, &mut io),
        Some(("audit", sub)) => account::audit(context, &options, sub, &mut io),
        Some(("bridge", _)) => run_bridge(context, io.stdout),
        _ => version(context, &options),
    };
    match outcome {
        Ok(text) => match io.stdout.write_all(&text).and_then(|()| io.stdout.flush()) {
            Ok(()) => EXIT_OK,
            // The reader is gone (a closed pipe): nothing more to say.
            Err(_) => EXIT_FAILURE,
        },
        Err(failure) => {
            report(&failure, json, io.stderr);
            failure.exit
        }
    }
}

/// The command line, as clap parses it.
fn command() -> Command {
    Command::new("rakitra")
        .about("Manage a Rakitra server from the terminal")
        .version(env!("CARGO_PKG_VERSION"))
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            Arg::new("json")
                .long("json")
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Print the API's answer as JSON"),
        )
        .arg(
            Arg::new("no-input")
                .long("no-input")
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Never prompt: take secrets from stdin, fail when an argument is missing"),
        )
        .arg(
            Arg::new("remote")
                .long("remote")
                .global(true)
                .value_name("NAME")
                .help(
                    "The remote to speak to [default: the one of `rakitra remote use`, else local]",
                ),
        )
        .subcommand(login_command())
        .subcommand(Command::new("logout").about("End the session and forget its token"))
        .subcommand(remote_command())
        .subcommands(workloads::commands())
        .subcommands(app_config::commands())
        .subcommands(deploys::commands())
        .subcommand(logs::command())
        .subcommand(tui::command())
        .subcommand(domains::command())
        .subcommand(dns::command())
        .subcommand(acme::command())
        .subcommand(panel::command())
        .subcommand(server::command())
        .subcommand(terminal::command())
        .subcommand(join::command())
        .subcommand(setup::command())
        .subcommand(management::command())
        .subcommands(engines::commands())
        .subcommand(users::command())
        .subcommand(members::command())
        .subcommand(databases::command())
        .subcommand(backups::command())
        .subcommand(tokens::command())
        .subcommand(passkeys::command())
        .subcommand(account::session_command())
        .subcommand(account::audit_command())
        .subcommand(Command::new("version").about("Show the version of rakitrad"))
        .subcommand(
            Command::new("bridge")
                .about(
                    "Join stdin and stdout to rakitrad's socket, for `ssh <host> rakitra bridge`",
                )
                .long_about(
                    "Join stdin and stdout to rakitrad's socket on this machine.\n\n\
                     A remote at ssh://host runs this on the server through ssh; \
                     it copies bytes both ways until rakitrad closes the connection, \
                     with no rights beyond those of the user ssh signed in.",
                ),
        )
}

/// The `login` subcommand.
fn login_command() -> Command {
    Command::new("login")
        .about("Sign in and keep the session for later commands")
        .long_about(
            "Sign in and keep the session for later commands.\n\n\
             The password, and the TOTP or recovery code when the account has \
             one, are asked without echo on a terminal; otherwise they are read \
             from stdin, one line each.\n\n\
             With an ssh:// or https:// address, the server is kept as a new remote, named \
             after its host or --as, once the sign-in succeeds.",
        )
        .arg(Arg::new("address").value_name("ADDRESS").help(
            "A new remote: ssh://[user@]host[:port] or https://host[:port] [default: --remote]",
        ))
        .arg(
            Arg::new("as")
                .long("as")
                .value_name("NAME")
                .requires("address")
                .help("The name of the new remote [default: its host]"),
        )
        .arg(
            Arg::new("username")
                .long("username")
                .value_name("NAME")
                .help("The account to sign in as [default: asked]"),
        )
}

/// The `remote` subcommand and its own subcommands.
fn remote_command() -> Command {
    Command::new("remote")
        .about("List the remotes and choose the default one")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List the remotes"))
        .subcommand(
            Command::new("use")
                .about("Make a remote the one used without --remote")
                .arg(Arg::new("name").value_name("NAME").required(true)),
        )
        .subcommand(
            Command::new("remove")
                .about("End the session of a remote and forget it")
                .arg(Arg::new("name").value_name("NAME").required(true)),
        )
}

/// Whether `--json` is among `args` before `--`. Read before clap, so an
/// argument error is reported in the format the caller asked for.
fn wants_json(args: &[OsString]) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json")
}

/// Writes clap's error, or the help and version it asked for, and returns
/// the exit code.
fn usage_error(
    error: &clap::Error,
    json: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let text = error.render().to_string();
    if !error.use_stderr() {
        // --help and --version.
        return match stdout
            .write_all(text.as_bytes())
            .and_then(|()| stdout.flush())
        {
            Ok(()) => EXIT_OK,
            Err(_) => EXIT_FAILURE,
        };
    }
    let failure = Failure {
        exit: EXIT_USAGE,
        code: "invalid_argument".to_owned(),
        message: text
            .lines()
            .next()
            .unwrap_or_default()
            .trim_start_matches("error: ")
            .to_owned(),
    };
    if json {
        report(&failure, json, stderr);
    } else {
        // clap's text already names the argument and how to get help.
        let _ = stderr.write_all(text.as_bytes());
    }
    EXIT_USAGE
}

/// `rakitra version`: rakitrad's version, API, IPC and schema.
fn version(context: &Context, options: &Options) -> Result<Vec<u8>, Failure> {
    let config = match &context.config {
        // `local` is always there: its config is not needed.
        Some(_) if options.remote.as_deref() == Some(LOCAL) => Config::default(),
        Some(path) => config::load(path).map_err(|error| config_failure(&error))?,
        // No place for a config: only `local` is known.
        None => Config::default(),
    };
    let target = target(&config, options.remote.as_deref())?;
    let raw = request(context, &target.remote.address, None, async |client| {
        client.get_raw("/v1/version").await
    })?;
    if options.json {
        return Ok(json_line(&raw));
    }
    let info: VersionInfo = serde_json::from_slice(&raw)
        .map_err(|error| Failure::from(&rakitra_client::Error::Decode(error)))?;
    Ok(format!(
        "version  {}\napi      v{}\nipc      {}\nschema   {}\n",
        sanitize(&info.version),
        info.api,
        info.ipc,
        info.schema
    )
    .into_bytes())
}

/// `rakitra bridge`: stdin and stdout joined to the socket.
fn run_bridge(context: &Context, stdout: &mut dyn Write) -> Result<Vec<u8>, Failure> {
    let failure = |error: &dyn std::error::Error| Failure {
        exit: EXIT_FAILURE,
        code: "transport_failed".to_owned(),
        message: chain(error),
    };
    if let Some(input) = &context.bridge_input {
        bridge::bridge(&context.socket, io::Cursor::new(input.clone()), stdout)
            .map_err(|error| failure(&error))?;
        return Ok(Vec::new());
    }
    // A copy of fd 0, not `io::stdin()`: the caller may hold stdin's lock
    // (the prompt's reader does), and the reading thread would wait on it
    // for ever.
    let input = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map(std::fs::File::from)
        .map_err(|error| failure(&error))?;
    bridge::bridge(&context.socket, input, stdout).map_err(|error| failure(&error))?;
    Ok(Vec::new())
}

/// The remote a command speaks to, and its name.
#[derive(Debug)]
struct Target {
    name: RemoteName,
    remote: Remote,
}

/// The remote `asked` with `--remote`, else the default one of `config`.
fn target(config: &Config, asked: Option<&str>) -> Result<Target, Failure> {
    let current = config.current();
    find(config, asked.unwrap_or(current.as_str()), "--remote: ")
}

/// The remote called `text` in `config`; a failure starts with `what`.
fn find(config: &Config, text: &str, what: &str) -> Result<Target, Failure> {
    let name = text
        .parse::<RemoteName>()
        .map_err(|error| usage(format!("{what}{error}")))?;
    let remote = config.remote(name.as_str()).ok_or_else(|| {
        usage(format!(
            "{what}there is no remote `{name}`; see them with: rakitra remote list"
        ))
    })?;
    Ok(Target { name, remote })
}

/// The code of a command that stopped because its stdout was closed
/// (`rakitra logs -f web | head`); it is never reported.
pub(crate) const STDOUT_CLOSED: &str = "stdout_closed";

/// A failure of the arguments.
fn usage(message: String) -> Failure {
    Failure {
        exit: EXIT_USAGE,
        code: "invalid_argument".to_owned(),
        message,
    }
}

/// A config that cannot be used.
fn config_failure(error: &config::ConfigError) -> Failure {
    Failure {
        exit: EXIT_FAILURE,
        code: "config_invalid".to_owned(),
        message: error.to_string(),
    }
}

/// `raw` and a newline: one JSON document per line.
fn json_line(raw: &[u8]) -> Vec<u8> {
    let mut line = Vec::with_capacity(raw.len().saturating_add(1));
    line.extend_from_slice(raw);
    line.push(b'\n');
    line
}

/// Why a command failed, as it is reported.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure {
    exit: u8,
    /// An API error code, or one of the CLI's own.
    code: String,
    message: String,
}

impl From<&rakitra_client::Error> for Failure {
    fn from(error: &rakitra_client::Error) -> Self {
        match error {
            rakitra_client::Error::Api { status, detail } => Self {
                exit: exit_code(*status),
                code: code_name(detail.code),
                message: detail.message.clone(),
            },
            other => Self {
                exit: EXIT_FAILURE,
                code: "transport_failed".to_owned(),
                message: chain(other),
            },
        }
    }
}

/// The exit code for an error answer with HTTP `status`.
#[must_use]
pub const fn exit_code(status: u16) -> u8 {
    match status {
        400 | 413 | 422 => EXIT_USAGE,
        401 => EXIT_UNAUTHENTICATED,
        403 => EXIT_FORBIDDEN,
        404 => EXIT_NOT_FOUND,
        _ => EXIT_FAILURE,
    }
}

/// The wire name of `code`; `unknown` for a code this build does not know.
fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// `error` and its sources, joined with `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The API's error body, for `--json`.
#[derive(Serialize)]
struct JsonError<'a> {
    error: JsonDetail<'a>,
}

#[derive(Serialize)]
struct JsonDetail<'a> {
    code: &'a str,
    message: &'a str,
}

/// Writes `failure` to stderr. A failed write is dropped: stderr is the
/// last place left to report anything.
pub(crate) fn report(failure: &Failure, json: bool, stderr: &mut dyn Write) {
    // Once stdout is closed, there is no one to tell.
    if failure.code == STDOUT_CLOSED {
        return;
    }
    let text = if json {
        let body = JsonError {
            error: JsonDetail {
                code: &failure.code,
                message: &failure.message,
            },
        };
        // Two strings always serialize.
        let mut text = escape_steering(&serde_json::to_string(&body).unwrap_or_default());
        text.push('\n');
        text
    } else {
        format!("rakitra: {}\n", sanitize(&failure.message))
    };
    let _ = stderr.write_all(text.as_bytes());
}

/// `text` with every character that could steer a terminal replaced by
/// U+FFFD: controls (escape sequences, carriage returns, newlines) and the
/// bidi controls that can reorder what is shown.
#[must_use]
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || is_bidi_control(c) {
                char::REPLACEMENT_CHARACTER
            } else {
                c
            }
        })
        .collect()
}

/// Serialized JSON with the characters serde leaves raw but a terminal may
/// act on (DEL, C1 controls, bidi controls) written as `\u` escapes. They
/// can only occur inside strings, so the value is unchanged.
fn escape_steering(json: &str) -> String {
    let mut text = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_control() || is_bidi_control(c) {
            // All of these are in the basic multilingual plane.
            // Writing to a string cannot fail.
            let _ = std::fmt::Write::write_fmt(&mut text, format_args!("\\u{:04x}", u32::from(c)));
        } else {
            text.push(c);
        }
    }
    text
}

/// The bidi marks, embeddings, overrides and isolates.
const fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
