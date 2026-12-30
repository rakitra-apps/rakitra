//! `rakitra member`: who may do what in a project or one of its
//! environments ([ADR 0058]). Each takes the admin role there, or an owner;
//! giving and taking a role also needs sudo mode.
//!
//! [ADR 0058]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0058-rbac.md

use clap::{Arg, ArgMatches, Command};
use rakitra_api::{
    ENVIRONMENT_GRANT_PATH, ENVIRONMENT_GRANTS_PATH, Environments, GrantInfo, GrantRole, Grants,
    PROJECT_ENVIRONMENTS_PATH, PROJECT_GRANT_PATH, PROJECT_GRANTS_PATH, SetGrantRequest,
};
use rakitra_client::{Client, Error};
use rakitra_core::{EnvironmentName, ProjectName, Username};

use crate::call::{self, parse, path};
use crate::table::Table;
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, sanitize};

/// The subcommand `member`.
pub(crate) fn command() -> Command {
    let project = || Arg::new("project").value_name("PROJECT").required(true);
    let username = || Arg::new("username").value_name("USERNAME").required(true);
    let environment = || {
        Arg::new("environment")
            .long("environment")
            .short('e')
            .value_name("NAME")
            .help("Only that environment, not the whole project")
    };
    Command::new("member")
        .about("Who may do what in a project or an environment")
        .subcommand_required(true)
        .subcommand(
            Command::new("list")
                .about("List the members of a project or an environment")
                .arg(project())
                .arg(environment()),
        )
        .subcommand(
            Command::new("add")
                .about("Give a member a role (asks for the password again)")
                .long_about(
                    "Give a member a role, in place of the one they hold on the same \
                     project or environment. It asks for the password again.\n\n\
                     viewer reads; developer also creates, changes and deploys; admin \
                     also deletes, reads secrets and manages the members there.",
                )
                .arg(project())
                .arg(username())
                .arg(Arg::new("role").long("role").required(true).value_parser([
                    "viewer",
                    "developer",
                    "admin",
                ]))
                .arg(environment()),
        )
        .subcommand(
            Command::new("remove")
                .about("Take a member's role back (asks for the password again)")
                .arg(project())
                .arg(username())
                .arg(environment()),
        )
}

/// `rakitra member ...`.
pub(crate) fn member(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let project: ProjectName = parse(text(sub, "project"), "PROJECT")?;
    let environment = sub
        .get_one::<String>("environment")
        .map(|name| parse::<EnvironmentName>(name, "--environment"))
        .transpose()?;
    let place = environment.as_ref().map_or_else(
        || format!("project {project}"),
        |name| format!("environment {name} of project {project}"),
    );
    let mut run = Run::new(context, options, io)?;
    match action {
        "add" => {
            let username: Username = parse(text(sub, "username"), "USERNAME")?;
            let body = SetGrantRequest {
                username: username.to_string(),
                role: match text(sub, "role") {
                    "admin" => GrantRole::Admin,
                    "developer" => GrantRole::Developer,
                    _ => GrantRole::Viewer,
                },
            };
            let raw = run.call(&async |client| {
                let grants = grants_path(client, &project, environment.as_ref()).await?;
                client.put_raw(&grants, &body).await
            })?;
            if options.json {
                return Ok(crate::json_line(&raw));
            }
            let made: GrantInfo = decode(&raw)?;
            Ok(format!(
                "{} is now {} of {place}.\n",
                sanitize(&made.username),
                role(made.role)
            )
            .into_bytes())
        }
        "remove" => {
            let username: Username = parse(text(sub, "username"), "USERNAME")?;
            run.call(&async |client| {
                let grant = grant_path(client, &project, environment.as_ref(), &username).await?;
                client.delete(&grant).await
            })?;
            Ok(if options.json {
                Vec::new()
            } else {
                format!("Removed the role of {username} on {place}.\n").into_bytes()
            })
        }
        _ => {
            let raw = run.call(&async |client| {
                let grants = grants_path(client, &project, environment.as_ref()).await?;
                client.get_raw(&grants).await
            })?;
            // A project's list holds its environments' grants too, which
            // are told apart by name.
            let names = if environment.is_none() && !options.json {
                Some(run.call(&async |client| {
                    let found = call::project(client, &project).await?;
                    client
                        .get::<Environments>(&path(PROJECT_ENVIRONMENTS_PATH, &found.id)?)
                        .await
                })?)
            } else {
                None
            };
            run.list(&raw, |grants: Grants| {
                let mut table = Table::new(&["USERNAME", "ROLE", "ENVIRONMENT"]);
                for grant in grants.grants {
                    let on = match (&grant.environment_id, &environment) {
                        (None, _) => "all".to_owned(),
                        (Some(_), Some(name)) => name.to_string(),
                        (Some(id), None) => names
                            .iter()
                            .flat_map(|names| &names.environments)
                            .find(|found| found.id == *id)
                            .map_or_else(|| id.clone(), |found| found.name.clone()),
                    };
                    table.row([grant.username, role(grant.role).to_owned(), on]);
                }
                table
            })
        }
    }
}

/// The id of the project, or of its environment, and whether it is the
/// latter.
async fn scope(
    client: &mut Client,
    project: &ProjectName,
    environment: Option<&EnvironmentName>,
) -> Result<(String, bool), Error> {
    let found = call::project(client, project).await?;
    Ok(match environment {
        Some(name) => (call::environment(client, &found, name).await?.id, true),
        None => (found.id, false),
    })
}

/// The path of the scope's grants.
async fn grants_path(
    client: &mut Client,
    project: &ProjectName,
    environment: Option<&EnvironmentName>,
) -> Result<String, Error> {
    let (id, narrow) = scope(client, project, environment).await?;
    let template = if narrow {
        ENVIRONMENT_GRANTS_PATH
    } else {
        PROJECT_GRANTS_PATH
    };
    path(template, &id)
}

/// The path of one member's grant on the scope. A [`Username`] holds only
/// letters, digits and hyphens, so it cannot steer the path.
async fn grant_path(
    client: &mut Client,
    project: &ProjectName,
    environment: Option<&EnvironmentName>,
    username: &Username,
) -> Result<String, Error> {
    let (id, narrow) = scope(client, project, environment).await?;
    let template = if narrow {
        ENVIRONMENT_GRANT_PATH
    } else {
        PROJECT_GRANT_PATH
    };
    Ok(path(template, &id)?.replacen("{username}", username.as_str(), 1))
}

/// A role as written for people; one this build does not know is
/// `unknown`.
const fn role(role: GrantRole) -> &'static str {
    match role {
        GrantRole::Viewer => "viewer",
        GrantRole::Developer => "developer",
        GrantRole::Admin => "admin",
        _ => "unknown",
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
