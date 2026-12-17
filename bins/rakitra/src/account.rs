//! `rakitra session` and `rakitra audit` ([ADR 0016]): the caller's own
//! sessions, and the audit log.
//!
//! - `session show` is the session kept for the remote, `session list`
//!   every session of the caller's, and `session revoke <id>` ends one of
//!   them. Revoking the session kept here signs the caller out, and its
//!   token is forgotten.
//! - `audit list` reads the log a page at a time, oldest first, from
//!   after `--after`. A full page says how to read the next.
//! - Sessions belong to a signed-in user: root on the emergency path
//!   ([ADR 0009]) has none and gets rakitrad's `401`. The audit log is
//!   rakitrad's to show to whom it pleases.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md
//! [ADR 0009]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0009-api-authentication.md

use clap::{Arg, ArgMatches, Command, value_parser};
use rakitra_api::{
    ACCOUNT_SESSION_PATH, ACCOUNT_SESSIONS_PATH, AUDIT_PATH, AuditEvents, CurrentSession,
    DEFAULT_AUDIT_LIMIT, MAX_AUDIT_LIMIT, SESSION_PATH, SessionInfo, Sessions,
};
use rakitra_core::SessionId;

use crate::call::{parse, path};
use crate::table::{Table, utc, utc_seconds};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line};

/// The subcommand `session`.
pub(crate) fn session_command() -> Command {
    Command::new("session")
        .about("Show, list and revoke your sessions")
        .subcommand_required(true)
        .subcommand(Command::new("show").about("Show the session kept for the remote"))
        .subcommand(Command::new("list").about("List your sessions, the one used last first"))
        .subcommand(
            Command::new("revoke")
                .about("End one of your sessions")
                .long_about(
                    "End one of your sessions, by the id session list shows.\n\n\
                     Revoking the session kept here signs you out.",
                )
                .arg(Arg::new("id").value_name("ID").required(true)),
        )
}

/// The subcommand `audit`.
pub(crate) fn audit_command() -> Command {
    Command::new("audit")
        .about("Read the audit log")
        .subcommand_required(true)
        .subcommand(
            Command::new("list")
                .about("List audit events, oldest first, a page at a time")
                .arg(
                    Arg::new("after")
                        .long("after")
                        .value_name("SEQ")
                        .value_parser(value_parser!(u64).range(0..=i64::MAX.cast_unsigned()))
                        .help("Start after the event with this SEQ [default: 0, the start]"),
                )
                .arg(
                    Arg::new("limit")
                        .long("limit")
                        .value_name("N")
                        .value_parser(value_parser!(u16).range(1..=i64::from(MAX_AUDIT_LIMIT)))
                        .help("The most events to show, 1 to 1000 [default: 100]"),
                ),
        )
}

/// `rakitra session ...`.
pub(crate) fn session(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("show", matches));
    match action {
        "list" => {
            let mut run = Run::new(context, options, io)?;
            let raw = run.call(&async |client| client.get_raw(ACCOUNT_SESSIONS_PATH).await)?;
            run.list(&raw, |sessions: Sessions| {
                let mut table = Table::new(&[
                    "ID",
                    "CURRENT",
                    "SOURCE",
                    "LAST SEEN (UTC)",
                    "EXPIRES (UTC)",
                ]);
                for session in sessions.sessions {
                    let current = if session.id == sessions.current {
                        "yes"
                    } else {
                        "no"
                    };
                    table.row([
                        session.id,
                        current.to_owned(),
                        session.source,
                        utc(session.last_seen_at_unix_ms),
                        utc(session.expires_at_unix_ms),
                    ]);
                }
                table
            })
        }
        "revoke" => {
            let id: SessionId = parse(text(sub, "id"), "ID")?;
            let id = id.to_string();
            let mut run = Run::new(context, options, io)?;
            let own = run.call(&async |client| {
                let current: CurrentSession = client.get(SESSION_PATH).await?;
                client.delete(&path(ACCOUNT_SESSION_PATH, &id)?).await?;
                Ok(current.session.id == id)
            })?;
            let text = if run.options.json {
                Vec::new()
            } else {
                format!("Revoked session {id}.\n").into_bytes()
            };
            Ok(if own {
                run.signed_out("That was this session", text)
            } else {
                text
            })
        }
        _ => {
            let mut run = Run::new(context, options, io)?;
            let raw = run.call(&async |client| client.get_raw(SESSION_PATH).await)?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let current: CurrentSession = decode(&raw)?;
            Ok(shown(&current.session).render().into_bytes())
        }
    }
}

/// `session` as `session show` prints it.
fn shown(session: &SessionInfo) -> Table {
    let mut table = Table::new(&["id", &session.id]);
    table.row(["user", &session.user.username]);
    table.row(["source", &session.source]);
    table.row([
        "user agent",
        session.user_agent.as_deref().unwrap_or("none"),
    ]);
    table.row(["created (UTC)".to_owned(), utc(session.created_at_unix_ms)]);
    table.row([
        "last seen (UTC)".to_owned(),
        utc(session.last_seen_at_unix_ms),
    ]);
    table.row(["expires (UTC)".to_owned(), utc(session.expires_at_unix_ms)]);
    table.row([
        "sudo until (UTC)".to_owned(),
        session
            .sudo_until_unix_ms
            .map_or_else(|| "never".to_owned(), utc),
    ]);
    table
}

/// `rakitra audit list`.
pub(crate) fn audit(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand, and `list` is the only one.
    let sub = matches.subcommand().map_or(matches, |(_, sub)| sub);
    let asked = sub.get_one::<u16>("limit").copied();
    let limit = asked.map_or(DEFAULT_AUDIT_LIMIT, u32::from);
    let mut query = vec![format!("limit={limit}")];
    if let Some(after) = sub.get_one::<u64>("after") {
        query.push(format!("after={after}"));
    }
    let query = format!("{AUDIT_PATH}?{}", query.join("&"));
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| client.get_raw(&query).await)?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    let page: AuditEvents = decode(&raw)?;
    let next = (u32::try_from(page.events.len()) == Ok(limit))
        .then(|| page.events.last().map(|event| event.seq))
        .flatten();
    let mut table = Table::new(&["SEQ", "TIME (UTC)", "ACTOR", "ACTION", "TARGET", "SOURCE"]);
    for event in page.events {
        table.row([
            event.seq.to_string(),
            utc_seconds(event.at_unix_ms),
            event.actor,
            event.action,
            event.target.unwrap_or_else(|| "-".to_owned()),
            event.source,
        ]);
    }
    if let Some(seq) = next {
        // stderr is for people: stdout stays the table. A failed write
        // loses only the hint.
        // The next page is of the same remote, in pages of the same size.
        let remote = run.remote_name().to_owned();
        let size = asked.map_or_else(String::new, |limit| format!(" --limit {limit}"));
        let _ = writeln!(
            run.io.stderr,
            "There may be more: rakitra audit list --remote {remote} --after {seq}{size}",
        );
    }
    Ok(table.render().into_bytes())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
