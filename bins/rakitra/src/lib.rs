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
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Arg, ArgAction, Command};
use rakitra_api::{ErrorCode, VersionInfo};
use rakitra_client::{Bytes, Client, SOCKET_PATH};
use serde::Serialize;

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

/// Where a run reaches rakitrad. Tests point it at their own socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// rakitrad's API socket.
    pub socket: PathBuf,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            socket: PathBuf::from(SOCKET_PATH),
        }
    }
}

/// Runs `rakitra` with `args` (without the program name) against the real
/// socket, stdout and stderr.
pub fn main_with_args<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let code = run(
        args,
        &Context::default(),
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    );
    ExitCode::from(code)
}

/// Runs `rakitra` with `args` (without the program name), writes its output
/// to `stdout` and `stderr`, and returns the exit code.
pub fn run<I, O, E>(args: I, context: &Context, stdout: &mut O, stderr: &mut E) -> u8
where
    I: IntoIterator<Item = OsString>,
    O: Write,
    E: Write,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let json = wants_json(&args);
    let matches = match command()
        .try_get_matches_from(std::iter::once(OsString::from("rakitra")).chain(args))
    {
        Ok(matches) => matches,
        Err(error) => return usage_error(&error, json, stdout, stderr),
    };
    // `version` is the only subcommand clap accepts for now.
    debug_assert_eq!(matches.subcommand_name(), Some("version"));
    let outcome = version(context, json);
    match outcome {
        Ok(text) => match stdout.write_all(&text).and_then(|()| stdout.flush()) {
            Ok(()) => EXIT_OK,
            // The reader is gone (a closed pipe): nothing more to say.
            Err(_) => EXIT_FAILURE,
        },
        Err(failure) => {
            report(&failure, json, stderr);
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
        .subcommand(Command::new("version").about("Show the version of rakitrad"))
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
fn usage_error<O: Write, E: Write>(
    error: &clap::Error,
    json: bool,
    stdout: &mut O,
    stderr: &mut E,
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
fn version(context: &Context, json: bool) -> Result<Vec<u8>, Failure> {
    let raw = request(context, async |client| client.get_raw("/v1/version").await)?;
    if json {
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

/// Connects to rakitrad and runs `call` on a runtime of its own.
fn request<T>(
    context: &Context,
    call: impl AsyncFnOnce(&mut Client) -> Result<T, rakitra_client::Error>,
) -> Result<T, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Failure {
            exit: EXIT_FAILURE,
            code: "transport_failed".to_owned(),
            message: format!("cannot start the async runtime: {error}"),
        })?;
    runtime
        .block_on(async {
            let mut client = Client::connect(&context.socket).await?;
            call(&mut client).await
        })
        .map_err(|error| Failure::from(&error))
}

/// `raw` and a newline: one JSON document per line.
fn json_line(raw: &Bytes) -> Vec<u8> {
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
fn report<E: Write>(failure: &Failure, json: bool, stderr: &mut E) {
    let text = if json {
        let body = JsonError {
            error: JsonDetail {
                code: &failure.code,
                message: &failure.message,
            },
        };
        // Two strings always serialize.
        let mut text = serde_json::to_string(&body).unwrap_or_default();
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
