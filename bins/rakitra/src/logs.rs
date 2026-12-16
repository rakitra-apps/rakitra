//! `rakitra logs` ([ADR 0016]): an app's log, its last lines or as it is
//! written.
//!
//! - Without `-f`, the last `--lines` entries (1 to 200, default 100),
//!   oldest first.
//! - With `-f`, the log stream ([ADR 0015]): the last 100 entries, then
//!   each as the app writes it, until `Ctrl-C`. The stream has no deadline
//!   of its own; [`STREAM_IDLE`] without a byte means the connection broke.
//!   A stream that rakitrad ends (after an hour) is opened again a second
//!   later ([`LOG_REOPEN`](crate::LOG_REOPEN)), from the last cursor
//!   and for the same app id, so a new app that takes the name of a
//!   deleted one is never followed. A stream that breaks ends the
//!   command.
//! - A line for people is the UTC time to the second, the port of the
//!   instance that wrote it, and the message with controls replaced.
//!   `--json` prints the API answer as is; with `-f`, one entry per line
//!   (JSON Lines), each as rakitrad sent it.
//!
//! [`STREAM_IDLE`]: rakitra_client::STREAM_IDLE
//! [ADR 0015]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0015-env-file-and-app-logs.md
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

use std::io::Write;
use std::time::Duration;

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_api::{APP_LOG_STREAM_PATH, APP_LOGS_PATH, LogEntryInfo, Logs, MAX_LOG_LINES};
use rakitra_client::{Client, Error};
use rakitra_core::AppName;

use crate::call::{self, parse, path};
use crate::table::utc_seconds;
use crate::workloads::{Run, decode, text};
use crate::{
    Context, EXIT_FAILURE, Failure, Io, Options, STDOUT_CLOSED, json_line, request, sanitize,
};

/// The event a log entry comes in.
const LOG_EVENT: &str = "log";

/// The subcommand `logs`.
pub(crate) fn command() -> Command {
    Command::new("logs")
        .about("Show the log of an app")
        .arg(Arg::new("app").value_name("APP").required(true))
        .arg(
            Arg::new("lines")
                .long("lines")
                .short('n')
                .value_name("N")
                .value_parser(value_parser!(u8).range(1..=i64::from(MAX_LOG_LINES)))
                .help("How many of the last lines to show, 1 to 200 [default: 100]"),
        )
        .arg(
            Arg::new("follow")
                .long("follow")
                .short('f')
                .action(ArgAction::SetTrue)
                .conflicts_with("lines")
                .help("Show the last 100 lines, then each line as the app writes it, until Ctrl-C"),
        )
}

/// `rakitra logs ...`.
pub(crate) fn logs(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "app"), "APP")?;
    if matches.get_flag("follow") {
        return follow(context, options, &app, io);
    }
    let lines = matches.get_one::<u8>("lines").copied();
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let path = path(APP_LOGS_PATH, &found.id)?;
        let path = match lines {
            Some(lines) => format!("{path}?lines={lines}"),
            None => path,
        };
        client.get_raw(&path).await
    })?;
    if options.json {
        return Ok(json_line(&raw));
    }
    let logs: Logs = decode(&raw)?;
    Ok(logs.entries.iter().flat_map(line).collect())
}

/// `rakitra logs -f`: lines are written as they come, so it speaks to
/// rakitrad itself rather than through [`Run`], which answers at the end.
/// The log needs no sudo mode, so there is no password to ask again.
fn follow(
    context: &Context,
    options: &Options,
    app: &AppName,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let target = call::remote(context, options)?;
    let json = options.json;
    let stdout = &mut *io.stdout;
    request(
        context,
        &target.remote.address,
        target.remote.token.clone(),
        async |client| stream(client, app, json, context.log_reopen, stdout).await,
    )
    .map_err(|failure| call::signed_out(failure, &target))?;
    // stdout was closed (`rakitra logs -f web | head`): as when any command
    // cannot write its output, there is nothing more to say.
    Err(Failure {
        exit: EXIT_FAILURE,
        code: STDOUT_CLOSED.to_owned(),
        message: "stdout was closed".to_owned(),
    })
}

/// Follows the log of `app` into `stdout`. It ends well only when stdout
/// is closed; otherwise it goes on until the stream breaks.
async fn stream(
    client: &mut Client,
    app: &AppName,
    json: bool,
    reopen: Duration,
    stdout: &mut dyn Write,
) -> Result<(), Error> {
    let found = call::app(client, app).await?;
    let path = path(APP_LOG_STREAM_PATH, &found.id)?;
    let mut last: Option<String> = None;
    loop {
        let mut events = client.event_stream(&path, last.as_deref()).await?;
        while let Some(event) = events.next().await? {
            // Events of other kinds may come in a later version.
            if event.name != LOG_EVENT {
                continue;
            }
            let text = if json {
                json_entry(&event.data)?
            } else {
                let entry: LogEntryInfo =
                    serde_json::from_str(&event.data).map_err(Error::Decode)?;
                line(&entry)
            };
            if stdout
                .write_all(&text)
                .and_then(|()| stdout.flush())
                .is_err()
            {
                return Ok(());
            }
        }
        // A stream that gave no id went on from the last one.
        if let Some(id) = events.last_id() {
            last = Some(id.to_owned());
        }
        drop(events);
        tokio::time::sleep(reopen).await;
    }
}

/// `data`, an entry as rakitrad sent it, as one line of JSON Lines, after
/// checking that it is one entry on one line.
fn json_entry(data: &str) -> Result<Vec<u8>, Error> {
    if data.contains(['\n', '\r']) {
        return Err(Error::Decode(serde::de::Error::custom(
            "a log entry spans more than one line",
        )));
    }
    serde_json::from_str::<LogEntryInfo>(data).map_err(Error::Decode)?;
    Ok(json_line(data.as_bytes()))
}

/// `entry` as a line for people.
fn line(entry: &LogEntryInfo) -> Vec<u8> {
    // Microseconds since 1970 stay far below i64::MAX milliseconds.
    let unix_ms = i64::try_from(entry.time_unix_us / 1000).unwrap_or(i64::MAX);
    format!(
        "{}  {}  {}\n",
        utc_seconds(unix_ms),
        entry.port,
        sanitize(&entry.message)
    )
    .into_bytes()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
