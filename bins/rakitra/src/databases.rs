//! `rakitra db`: managed databases ([ADR 0062]).
//!
//! [ADR 0062]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0062-managed-databases.md

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{
    AttachDatabaseRequest, DATABASE_APP_PATH, DATABASE_APPS_PATH, DATABASE_PATH, DATABASES_PATH,
    DatabaseInfo, Databases, ENVIRONMENT_DATABASES_PATH, NewDatabaseRequest,
};
use rakitra_client::{Client, Error};
use rakitra_core::{AppName, DatabaseName, EnvVarName, EnvironmentName, ProjectName};

use crate::call::{self, parse, path};
use crate::table::Table;
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, sanitize};

/// What MongoDB costs a small server.
const MONGODB_WARNING: &str = "MongoDB needs more memory than a 512 MB server has to spare next \
                               to anything else.\n";

/// The subcommand `db`.
pub(crate) fn command() -> Command {
    let name = || Arg::new("database").value_name("DATABASE").required(true);
    let app = || Arg::new("app").value_name("APP").required(true);
    Command::new("db")
        .about("Managed databases, and the apps attached to them")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List the databases"))
        .subcommand(
            Command::new("create")
                .about("Create a database in an environment")
                .long_about(
                    "Create a database in an environment. It starts in the background: \
                     `rakitra db list` shows when it is ready. MongoDB does not fit a \
                     512 MB server with anything else.",
                )
                .arg(name())
                .arg(
                    Arg::new("engine")
                        .long("engine")
                        .required(true)
                        .value_parser(["postgres", "mariadb", "valkey", "mongodb"]),
                )
                .arg(
                    Arg::new("project")
                        .long("project")
                        .short('p')
                        .required(true),
                )
                .arg(
                    Arg::new("environment")
                        .long("environment")
                        .short('e')
                        .required(true),
                )
                .arg(
                    Arg::new("memory")
                        .long("memory")
                        .value_name("SIZE")
                        .help("The memory limit, such as 256M"),
                )
                .arg(
                    Arg::new("native")
                        .long("native")
                        .action(ArgAction::SetTrue)
                        .help("PostgreSQL from the distribution's package, without a container"),
                ),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a database and its data")
                .arg(name())
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .action(ArgAction::SetTrue)
                        .help("Do not ask"),
                ),
        )
        .subcommand(
            Command::new("attach")
                .about("Give an app the database's URL, from its next deployment on")
                .arg(name())
                .arg(app())
                .arg(
                    Arg::new("env")
                        .long("env")
                        .value_name("NAME")
                        .help("The env var to write [default: DATABASE_URL]"),
                ),
        )
        .subcommand(
            Command::new("detach")
                .about("Take the database's URL and connection from an app")
                .arg(name())
                .arg(app()),
        )
}

/// `rakitra db ...`.
pub(crate) fn db(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let mut run = Run::new(context, options, io)?;
    match action {
        "create" => create(&mut run, sub),
        "delete" => {
            let name: DatabaseName = parse(text(sub, "database"), "DATABASE")?;
            call::confirm(
                &mut run.input(),
                sub.get_flag("yes"),
                &format!("Delete database {name} and all its data?"),
            )?;
            run.call(&async |client| {
                let found = database(client, &name).await?;
                client.delete(&path(DATABASE_PATH, &found.id)?).await
            })?;
            Ok(done(options, format!("Deleted database {name}.\n")))
        }
        "attach" => {
            let name: DatabaseName = parse(text(sub, "database"), "DATABASE")?;
            let app: AppName = parse(text(sub, "app"), "APP")?;
            let env = sub
                .get_one::<String>("env")
                .map(|env| parse::<EnvVarName>(env, "--env"))
                .transpose()?;
            let raw = run.call(&async |client| {
                let found = database(client, &name).await?;
                let body = AttachDatabaseRequest {
                    app_id: call::app(client, &app).await?.id,
                    env_name: env.as_ref().map(|env| env.as_str().to_owned()),
                };
                client
                    .post_raw(&path(DATABASE_APPS_PATH, &found.id)?, &body)
                    .await
            })?;
            if options.json {
                return Ok(crate::json_line(&raw));
            }
            Ok(
                format!("Attached {app} to {name}. Deploy {app} for it to see the URL.\n")
                    .into_bytes(),
            )
        }
        "detach" => {
            let name: DatabaseName = parse(text(sub, "database"), "DATABASE")?;
            let app: AppName = parse(text(sub, "app"), "APP")?;
            run.call(&async |client| {
                let found = database(client, &name).await?;
                let app = call::app(client, &app).await?;
                // The app's id goes in first: it is checked as an id too.
                let template = path(&DATABASE_APP_PATH.replace("{app_id}", "{app}"), &found.id)?;
                let gone = path(&template.replace("{app}", "{id}"), &app.id)?;
                client.delete(&gone).await
            })?;
            Ok(done(options, format!("Detached {app} from {name}.\n")))
        }
        _ => {
            let raw = run.call(&async |client| client.get_raw(DATABASES_PATH).await)?;
            run.list(&raw, |found: Databases| {
                let mut table = Table::new(&["NAME", "ENGINE", "RUNTIME", "STATUS", "APPS"]);
                for database in found.databases {
                    let status = match (database.ready, database.busy) {
                        (true, _) => "ready",
                        (false, true) => "starting",
                        (false, false) => "failed",
                    };
                    table.row([
                        sanitize(&database.name),
                        sanitize(&database.engine),
                        sanitize(&database.runtime),
                        status.to_owned(),
                        database.apps.len().to_string(),
                    ]);
                }
                table
            })
        }
    }
}

fn create(run: &mut Run<'_, '_, '_>, sub: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let name: DatabaseName = parse(text(sub, "database"), "DATABASE")?;
    let project: ProjectName = parse(text(sub, "project"), "--project")?;
    let environment: EnvironmentName = parse(text(sub, "environment"), "--environment")?;
    let body = NewDatabaseRequest {
        name: name.to_string(),
        engine: text(sub, "engine").to_owned(),
        native: sub.get_flag("native"),
        memory: sub.get_one::<String>("memory").cloned(),
    };
    let raw = run.call(&async |client| {
        let found = call::project(client, &project).await?;
        let place = call::environment(client, &found, &environment).await?;
        client
            .post_raw(&path(ENVIRONMENT_DATABASES_PATH, &place.id)?, &body)
            .await
    })?;
    if run.options.json {
        return Ok(crate::json_line(&raw));
    }
    let made: DatabaseInfo = decode(&raw)?;
    let mut said = format!(
        "Creating database {}. `rakitra db list` shows when it is ready.\n",
        sanitize(&made.name)
    );
    if made.engine == "mongodb" {
        said.push_str(MONGODB_WARNING);
    }
    Ok(said.into_bytes())
}

/// The database called `name`.
pub(crate) async fn database(
    client: &mut Client,
    name: &DatabaseName,
) -> Result<DatabaseInfo, Error> {
    let found: Databases = client.get(DATABASES_PATH).await?;
    found
        .databases
        .into_iter()
        .find(|database| database.name == name.as_str())
        .ok_or_else(|| {
            call::missing(format!(
                "there is no database `{name}`; see them with: rakitra db list"
            ))
        })
}

/// What a change that answers nothing prints.
fn done(options: &Options, said: String) -> Vec<u8> {
    if options.json {
        Vec::new()
    } else {
        said.into_bytes()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
