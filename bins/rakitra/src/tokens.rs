//! `rakitra token`: your own API tokens ([ADR 0059]). A token is shown
//! once, when it is made; a script sends it through `RAKITRA_TOKEN`.
//! Making one takes sudo mode, and a token cannot run these itself.
//!
//! [ADR 0059]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0059-api-tokens.md

use clap::{Arg, ArgMatches, Command, value_parser};
use rakitra_api::{
    ACCOUNT_TOKEN_PATH, ACCOUNT_TOKENS_PATH, ApiTokens, CreatedApiToken, NewApiTokenRequest,
    PROJECTS_PATH, Projects, TokenAccess,
};
use rakitra_core::{ProjectName, TokenName};

use crate::call::{self, parse, path};
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, sanitize};

/// The subcommand `token`.
pub(crate) fn command() -> Command {
    let name = || Arg::new("name").value_name("NAME").required(true);
    Command::new("token")
        .about("Your API tokens, for scripts and CI")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List your API tokens"))
        .subcommand(
            Command::new("create")
                .about("Make a token for one project (asks for the password again)")
                .long_about(
                    "Make a token that may act in one project, never beyond what you may \
                     there. It is printed once: keep it as a secret, and give it to \
                     rakitra in RAKITRA_TOKEN. It asks for the password again.",
                )
                .arg(name())
                .arg(
                    Arg::new("project")
                        .long("project")
                        .short('p')
                        .value_name("PROJECT")
                        .required(true)
                        .help("The one project it may act in"),
                )
                .arg(
                    Arg::new("access")
                        .long("access")
                        .value_parser(["read", "write"])
                        .default_value("read")
                        .help("read only reads; write also creates, changes and deploys"),
                )
                .arg(
                    Arg::new("expires")
                        .long("expires")
                        .value_name("DAYS")
                        .value_parser(value_parser!(u16).range(1..=365))
                        .help("Days until it stops working, 1 to 365 [default: 90]"),
                ),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a token: it stops working at once")
                .arg(name()),
        )
}

/// `rakitra token ...`.
pub(crate) fn token(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let mut run = Run::new(context, options, io)?;
    match action {
        "create" => {
            let name: TokenName = parse(text(sub, "name"), "NAME")?;
            let project: ProjectName = parse(text(sub, "project"), "--project")?;
            let access = if text(sub, "access") == "write" {
                TokenAccess::Write
            } else {
                TokenAccess::Read
            };
            let expires_in_days = sub.get_one::<u16>("expires").copied();
            let raw = run.call(&async |client| {
                let body = NewApiTokenRequest {
                    name: name.to_string(),
                    project_id: call::project(client, &project).await?.id,
                    access,
                    expires_in_days,
                };
                client.post_raw(ACCOUNT_TOKENS_PATH, &body).await
            })?;
            if options.json {
                return Ok(crate::json_line(&raw));
            }
            let made: CreatedApiToken = decode(&raw)?;
            Ok(format!(
                "Made token {name} for project {project}, until {} UTC.\n\
                 It is shown only now:\n{}\n",
                utc(made.info.expires_at_unix_ms),
                sanitize(&made.token.expose())
            )
            .into_bytes())
        }
        "delete" => {
            let name: TokenName = parse(text(sub, "name"), "NAME")?;
            run.call(&async |client| {
                let listed: ApiTokens = client.get(ACCOUNT_TOKENS_PATH).await?;
                let found = listed
                    .tokens
                    .into_iter()
                    .find(|token| token.name == name.as_str())
                    .ok_or_else(|| {
                        call::missing(format!(
                            "there is no token `{name}`; see them with: rakitra token list"
                        ))
                    })?;
                client.delete(&path(ACCOUNT_TOKEN_PATH, &found.id)?).await
            })?;
            Ok(run.deleted(&format!("token {name}")))
        }
        _ => {
            let raw = run.call(&async |client| client.get_raw(ACCOUNT_TOKENS_PATH).await)?;
            // A token names its project by id.
            let projects = if options.json {
                None
            } else {
                Some(run.call(&async |client| client.get::<Projects>(PROJECTS_PATH).await)?)
            };
            run.list(&raw, |listed: ApiTokens| {
                let mut table = Table::new(&[
                    "NAME",
                    "PROJECT",
                    "ACCESS",
                    "EXPIRES (UTC)",
                    "LAST USED (UTC)",
                ]);
                for token in listed.tokens {
                    // A project the user no longer has a role in has no name.
                    let project = projects
                        .iter()
                        .flat_map(|projects| &projects.projects)
                        .find(|found| found.id == token.project_id)
                        .map_or_else(|| token.project_id.clone(), |found| found.name.clone());
                    table.row([
                        token.name,
                        project,
                        access(token.access).to_owned(),
                        utc(token.expires_at_unix_ms),
                        token
                            .last_used_at_unix_ms
                            .map_or_else(|| "never".to_owned(), utc),
                    ]);
                }
                table
            })
        }
    }
}

/// An access as written for people; one this build does not know is
/// `unknown`.
const fn access(access: TokenAccess) -> &'static str {
    match access {
        TokenAccess::Read => "read",
        TokenAccess::Write => "write",
        _ => "unknown",
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
