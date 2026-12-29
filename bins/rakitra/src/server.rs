//! `rakitra server`: add, list and remove the workers of an installation
//! ([ADR 0026]).
//!
//! `add` prints the one-time join token once; it cannot be read again.
//! With `--json`, `add` and `list` print rakitrad's answer as sent.
//!
//! [ADR 0026]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0026-internal-ca-and-join.md

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{
    NewServerRequest, SERVER_PATH, SERVERS_PATH, ServerInfo, ServerRole, Servers, WorkerInvite,
};
use rakitra_client::{Client, Error};
use rakitra_core::ServerName;

use crate::call::{missing, parse, path};
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line, sanitize};

/// The subcommand `server`.
pub(crate) fn command() -> Command {
    let name = || Arg::new("name").value_name("NAME").required(true);
    Command::new("server")
        .about("List, add and remove the servers apps run on")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List the servers"))
        .subcommand(
            Command::new("level")
                .about("Show how far a server may be managed, or lower it")
                .long_about(
                    "Show how far a server may be managed, or lower it.\n\n\
                     Raising it takes root on the server: see rakitra server-management.",
                )
                .arg(name())
                .arg(
                    Arg::new("level")
                        .value_name("LEVEL")
                        .value_parser(["off", "view", "manage"]),
                ),
        )
        .subcommand(
            Command::new("add")
                .about("Add a worker and print the token it joins with (shown once)")
                .arg(name()),
        )
        .subcommand(
            Command::new("remove")
                .about("Remove a worker and revoke its certificate (asks for the password again)")
                .arg(name())
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .short('y')
                        .action(ArgAction::SetTrue)
                        .help("Remove without asking"),
                ),
        )
}

/// `rakitra server ...`.
pub(crate) fn server(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    match matches.subcommand() {
        Some(("level", sub)) => crate::engines::level(&mut run, sub),
        Some(("add", sub)) => {
            let name: ServerName = parse(text(sub, "name"), "NAME")?;
            let raw = run.call(&async |client| {
                client
                    .post_raw(
                        SERVERS_PATH,
                        &NewServerRequest {
                            name: name.to_string(),
                        },
                    )
                    .await
            })?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let invite: WorkerInvite = decode(&raw)?;
            Ok(invitation(&name, &invite).into_bytes())
        }
        Some(("remove", sub)) => {
            let name: ServerName = parse(text(sub, "name"), "NAME")?;
            run.confirm(
                sub,
                &format!("Remove server {name} and revoke its certificate?"),
            )?;
            run.call(&async |client| {
                let found = lookup(client, &name).await?;
                client.delete(&path(SERVER_PATH, &found.id)?).await
            })?;
            Ok(run.deleted(&format!("server {name}")))
        }
        _ => {
            let raw = run.call(&async |client| client.get_raw(SERVERS_PATH).await)?;
            run.list(&raw, |servers: Servers| {
                let mut table = Table::new(&["NAME", "ROLE", "STATUS", "UNTIL (UTC)"]);
                for server in servers.servers {
                    let (status, until) = status(&server);
                    table.row([sanitize(&server.name), role(&server), status, until]);
                }
                table
            })
        }
    }
}

/// The server called `name`.
pub(crate) async fn lookup(client: &mut Client, name: &ServerName) -> Result<ServerInfo, Error> {
    let servers: Servers = client.get(SERVERS_PATH).await?;
    servers
        .servers
        .into_iter()
        .find(|server| server.name == name.as_str())
        .ok_or_else(|| {
            missing(format!(
                "there is no server `{name}`; see them with: rakitra server list"
            ))
        })
}

fn role(server: &ServerInfo) -> String {
    match server.role {
        ServerRole::Main => "main",
        ServerRole::Worker => "worker",
        _ => "unknown",
    }
    .to_owned()
}

/// A server's state and the end of its certificate or token.
fn status(server: &ServerInfo) -> (String, String) {
    if server.role == ServerRole::Main {
        return ("main".to_owned(), String::new());
    }
    match (
        server.certificate_expires_at_unix_ms,
        server.token_expires_at_unix_ms,
    ) {
        (Some(end), _) => ("joined".to_owned(), utc(end)),
        (None, Some(end)) => ("pending".to_owned(), utc(end)),
        (None, None) => ("not joined".to_owned(), String::new()),
    }
}

/// What `add` prints: the token, once, and what to do with it.
fn invitation(name: &ServerName, invite: &WorkerInvite) -> String {
    format!(
        "Added server {name}.\n\n\
         Join token (shown once, valid until {} UTC):\n  {}\n\n\
         On the new server, as the user of the agent, run:\n  rakitra join https://<panel domain> --name {name}\nand paste the token when asked.\nThe panel must be public while it joins: a private panel does not answer.\n",
        utc(invite.token_expires_at_unix_ms),
        sanitize(&invite.token),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
