//! `rakitra project`, `rakitra environment` and `rakitra app` ([ADR 0016]).
//!
//! Each names what it acts on; the ids the API needs are looked up first
//! ([`crate::call`]). With `--json`, a list, `app show`
//! and a create print rakitrad's answer as sent, and a delete prints
//! nothing.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#struktur-perintah

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{
    APP_CONTAINER_PATH, APP_PATH, APPS_PATH, AppContainer, AppInfo, AppListings,
    ContainerOptionsRequest, ENVIRONMENT_APPS_PATH, ENVIRONMENT_PATH, Environments, NewAppRequest,
    NewContainer, NewEnvironmentRequest, NewProjectRequest, PROJECT_ENVIRONMENTS_PATH,
    PROJECT_PATH, PROJECTS_PATH, Projects,
};
use rakitra_client::Bytes;
use rakitra_core::{
    AppName, Capability, ContainerPort, CpuQuota, EnvironmentName, GitUrl, ImageRef, MemorySize,
    ProjectName, ServerName,
};
use serde::de::DeserializeOwned;

use crate::app_config;
use crate::call::{self, call, confirm, parse, path};
use crate::connections;
use crate::session::Input;
use crate::table::{Table, utc};
use crate::{Context, Failure, Io, Options, json_line};

/// The subcommands of `rakitra project`, `environment` and `app`.
pub(crate) fn commands() -> [Command; 3] {
    let yes = || {
        Arg::new("yes")
            .long("yes")
            .short('y')
            .action(ArgAction::SetTrue)
            .help("Delete without asking")
    };
    let project = || Arg::new("project").value_name("PROJECT").required(true);
    let name = |what: &'static str| Arg::new("name").value_name(what).required(true);
    [
        Command::new("project")
            .about("List, create and delete projects")
            .subcommand_required(true)
            .subcommand(Command::new("list").about("List the projects"))
            .subcommand(
                Command::new("create")
                    .about("Create a project")
                    .arg(name("NAME")),
            )
            .subcommand(
                Command::new("delete")
                    .about("Delete an empty project (asks for the password again)")
                    .arg(name("NAME"))
                    .arg(yes()),
            ),
        Command::new("environment")
            .about("List, create and delete the environments of a project")
            .subcommand_required(true)
            .subcommand(
                Command::new("list")
                    .about("List the environments of a project")
                    .arg(project()),
            )
            .subcommand(
                Command::new("create")
                    .about("Create an environment in a project")
                    .arg(project())
                    .arg(name("NAME")),
            )
            .subcommand(
                Command::new("delete")
                    .about("Delete an empty environment")
                    .arg(project())
                    .arg(name("NAME"))
                    .arg(yes()),
            ),
        Command::new("app")
            .about("List, show, create and delete apps")
            .subcommand_required(true)
            .subcommand(Command::new("list").about("List every app"))
            .subcommand(Command::new("show").about("Show an app").arg(name("APP")))
            .subcommand(app_create_command())
            .subcommand(app_container_command())
            .subcommands(connections::commands())
            .subcommand(
                Command::new("delete")
                    .about("Delete an app and stop it")
                    .arg(name("APP"))
                    .arg(yes()),
            ),
    ]
}

/// `rakitra app container` and its flags.
fn app_container_command() -> Command {
    Command::new("container")
        .about("Set what relaxes a container app's defaults; without flags, restore them")
        .arg(Arg::new("name").value_name("APP").required(true))
        .arg(
            Arg::new("writable-root")
                .long("writable-root")
                .action(ArgAction::SetTrue)
                .help("Let the app write to its root filesystem"),
        )
        .arg(
            Arg::new("cap")
                .long("cap")
                .value_name("CAP")
                .action(ArgAction::Append)
                .help("Add CHOWN, NET_BIND_SERVICE, SETGID or SETUID (repeatable)"),
        )
}

/// `rakitra app create` and its flags.
fn app_create_command() -> Command {
    Command::new("create")
                    .about("Create an app in an environment")
                    .arg(Arg::new("name").value_name("NAME").required(true))
                    .arg(
                        Arg::new("project")
                            .long("project")
                            .short('p')
                            .value_name("PROJECT")
                            .help("Its project [default: asked]"),
                    )
                    .arg(
                        Arg::new("environment")
                            .long("environment")
                            .short('e')
                            .value_name("ENVIRONMENT")
                            .help("Its environment in the project [default: asked]"),
                    )
                    .arg(
                        Arg::new("server")
                            .long("server")
                            .value_name("NAME")
                            .help("The server it runs on, see rakitra server list [default: the main server]"),
                    )
                    .arg(
                        Arg::new("memory")
                            .long("memory")
                            .value_name("SIZE")
                            .help("Its memory limit, such as 512M [default: none of its own]"),
                    )
                    .arg(
                        Arg::new("cpu")
                            .long("cpu")
                            .value_name("PERCENT")
                            .help("Its CPU limit in percent of one core, such as 50% [default: none of its own]"),
                    )
                    .arg(
                        Arg::new("git")
                            .long("git")
                            .value_name("URL")
                            .help("The repository its deployments fetch [default: none, set it later with rakitra git set]"),
                    )
                    .arg(app_config::branch().requires("git"))
                    .arg(
                        Arg::new("image")
                            .long("image")
                            .value_name("IMAGE")
                            .requires("port")
                            .conflicts_with("git")
                            .help("Run this image in a rootless Podman container, such as docker.io/library/nginx:1.27 [default: a native app]"),
                    )
                    .arg(
                        Arg::new("container")
                            .long("container")
                            .action(ArgAction::SetTrue)
                            .requires("port")
                            .conflicts_with("image")
                            .help("Run it in a rootless Podman container whose image is built from its source with its Dockerfile"),
                    )
                    .arg(
                        Arg::new("compose")
                            .long("compose")
                            .action(ArgAction::SetTrue)
                            .requires("port")
                            .conflicts_with_all(["image", "container"])
                            .help("Run the services of the Compose file of its source in one rootless Podman pod"),
                    )
                    .arg(
                        Arg::new("port")
                            .long("port")
                            .value_name("PORT")
                            .help("The port the app listens on inside the container"),
                    )
                    .arg(
                        Arg::new("engine")
                            .long("engine")
                            .value_name("ENGINE")
                            .value_parser(["podman", "docker"])
                            .requires("port")
                            .conflicts_with("compose")
                            .help("What runs the container; docker must already be installed on the server [default: podman]"),
                    )
}

/// `rakitra project ...`.
pub(crate) fn project(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    match matches.subcommand() {
        Some(("create", sub)) => {
            let name: ProjectName = parse(text(sub, "name"), "NAME")?;
            let raw = run.call(&async |client| {
                client
                    .post_raw(
                        PROJECTS_PATH,
                        &NewProjectRequest {
                            name: name.to_string(),
                        },
                    )
                    .await
            })?;
            Ok(run.done(&raw, || format!("Created project {name}.\n")))
        }
        Some(("delete", sub)) => {
            let name: ProjectName = parse(text(sub, "name"), "NAME")?;
            run.confirm(sub, &format!("Delete project {name}?"))?;
            run.call(&async |client| {
                let found = call::project(client, &name).await?;
                client.delete(&path(PROJECT_PATH, &found.id)?).await
            })?;
            Ok(run.deleted(&format!("project {name}")))
        }
        _ => {
            let raw = run.call(&async |client| client.get_raw(PROJECTS_PATH).await)?;
            run.list(&raw, |projects: Projects| {
                let mut table = Table::new(&["NAME", "CREATED (UTC)"]);
                for project in projects.projects {
                    table.row([project.name, utc(project.created_at_unix_ms)]);
                }
                table
            })
        }
    }
}

/// `rakitra environment ...`.
pub(crate) fn environment(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let project: ProjectName = parse(text(sub, "project"), "PROJECT")?;
    match action {
        "create" => {
            let name: EnvironmentName = parse(text(sub, "name"), "NAME")?;
            let raw = run.call(&async |client| {
                let found = call::project(client, &project).await?;
                client
                    .post_raw(
                        &path(PROJECT_ENVIRONMENTS_PATH, &found.id)?,
                        &NewEnvironmentRequest {
                            name: name.to_string(),
                        },
                    )
                    .await
            })?;
            Ok(run.done(&raw, || {
                format!("Created environment {name} in project {project}.\n")
            }))
        }
        "delete" => {
            let name: EnvironmentName = parse(text(sub, "name"), "NAME")?;
            run.confirm(
                sub,
                &format!("Delete environment {name} of project {project}?"),
            )?;
            run.call(&async |client| {
                let found = call::project(client, &project).await?;
                let environment = call::environment(client, &found, &name).await?;
                client
                    .delete(&path(ENVIRONMENT_PATH, &environment.id)?)
                    .await
            })?;
            Ok(run.deleted(&format!("environment {name} of project {project}")))
        }
        _ => {
            let raw = run.call(&async |client| {
                let found = call::project(client, &project).await?;
                client
                    .get_raw(&path(PROJECT_ENVIRONMENTS_PATH, &found.id)?)
                    .await
            })?;
            run.list(&raw, |environments: Environments| {
                let mut table = Table::new(&["NAME", "CREATED (UTC)"]);
                for environment in environments.environments {
                    table.row([environment.name, utc(environment.created_at_unix_ms)]);
                }
                table
            })
        }
    }
}

/// `rakitra app ...`.
pub(crate) fn app(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    match matches.subcommand() {
        Some(("show", sub)) => {
            let name: AppName = parse(text(sub, "name"), "APP")?;
            let (listing, raw) = run.call(&async |client| {
                let listing = call::app(client, &name).await?;
                let raw = client.get_raw(&path(APP_PATH, &listing.id)?).await?;
                Ok((listing, raw))
            })?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let app: AppInfo = decode(&raw)?;
            let limit = |value: Option<String>| value.unwrap_or_else(|| "none".to_owned());
            let mut table = Table::new(&["name", &app.name]);
            table.row(["project", &listing.project_name]);
            table.row(["environment", &listing.environment_name]);
            table.row(["runtime", &app.runtime]);
            if let Some(container) = &app.container {
                let built = if container.compose {
                    "named by its Compose file"
                } else {
                    "built from its source"
                };
                table.row(["image", container.image.as_deref().unwrap_or(built)]);
                table.row(["port".to_owned(), container.port.to_string()]);
                let writable = if container.writable_root { "yes" } else { "no" };
                table.row(["writable root", writable]);
                table.row(["capabilities".to_owned(), capabilities(container)]);
            }
            table.row(["memory".to_owned(), limit(app.memory)]);
            table.row(["cpu".to_owned(), limit(app.cpu)]);
            table.row(["created (UTC)".to_owned(), utc(app.created_at_unix_ms)]);
            table.row(["id", &app.id]);
            Ok(table.render().into_bytes())
        }
        Some(("create", sub)) => app_create(&mut run, sub),
        Some(("container", sub)) => app_container(&mut run, sub),
        Some(("connect", sub)) => connections::connect(&mut run, sub),
        Some(("disconnect", sub)) => connections::disconnect(&mut run, sub),
        Some(("connections", sub)) => connections::list(&mut run, sub),
        Some(("strict", sub)) => connections::strict(&mut run, sub),
        Some(("delete", sub)) => {
            let name: AppName = parse(text(sub, "name"), "APP")?;
            run.confirm(
                sub,
                &format!("Delete app {name}, its releases, its data and its volumes?"),
            )?;
            run.call(&async |client| {
                let found = call::app(client, &name).await?;
                client.delete(&path(APP_PATH, &found.id)?).await
            })?;
            Ok(run.deleted(&format!("app {name}")))
        }
        _ => {
            let raw = run.call(&async |client| client.get_raw(APPS_PATH).await)?;
            run.list(&raw, |apps: AppListings| {
                let mut table = Table::new(&["NAME", "PROJECT", "ENVIRONMENT", "RUNTIME"]);
                for app in apps.apps {
                    let row = [
                        app.name,
                        app.project_name,
                        app.environment_name,
                        app.runtime,
                    ];
                    table.row(row);
                }
                table
            })
        }
    }
}

/// The added capabilities of a container app, as `app show` prints them.
fn capabilities(container: &AppContainer) -> String {
    if container.capabilities.is_empty() {
        "none".to_owned()
    } else {
        container.capabilities.join(", ")
    }
}

/// `rakitra app container`.
fn app_container(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let name: AppName = parse(text(matches, "name"), "APP")?;
    let capabilities = matches
        .get_many::<String>("cap")
        .into_iter()
        .flatten()
        .map(|text| parse::<Capability>(text, "--cap").map(|found| found.as_str().to_owned()))
        .collect::<Result<_, _>>()?;
    let body = ContainerOptionsRequest {
        writable_root: matches.get_flag("writable-root"),
        capabilities,
    };
    let raw = run.call(&async |client| {
        let found = call::app(client, &name).await?;
        client
            .put_raw(&path(APP_CONTAINER_PATH, &found.id)?, &body)
            .await
    })?;
    Ok(run.done(&raw, || {
        format!("Set the container options of {name}. They apply from the next deployment.\n")
    }))
}

/// `rakitra app create`.
fn app_create(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let name: AppName = parse(text(matches, "name"), "NAME")?;
    let memory = matches
        .get_one::<String>("memory")
        .map(|text| parse::<MemorySize>(text, "--memory"))
        .transpose()?;
    let cpu = matches
        .get_one::<String>("cpu")
        .map(|text| parse::<CpuQuota>(text, "--cpu"))
        .transpose()?;
    let server = matches
        .get_one::<String>("server")
        .map(|text| parse::<ServerName>(text, "--server"))
        .transpose()?;
    let git = matches
        .get_one::<String>("git")
        .map(|text| {
            let url = parse::<GitUrl>(text, "--git")?;
            Ok::<_, Failure>((url, app_config::branch_of(matches)?))
        })
        .transpose()?;
    // clap takes --image, --container and --compose only with --port, and
    // at most one of them.
    let image = matches.get_one::<String>("image");
    let container = matches
        .get_one::<String>("port")
        .map(|port| {
            let compose = matches.get_flag("compose");
            if image.is_none() && !compose && !matches.get_flag("container") {
                return Err(crate::usage(
                    "--port takes --image, --container or --compose".to_owned(),
                ));
            }
            let image = image
                .map(|image| parse::<ImageRef>(image, "--image"))
                .transpose()?;
            Ok::<_, Failure>(NewContainer {
                image: image.map(|image| image.to_string()),
                compose,
                port: parse::<ContainerPort>(port, "--port")?.get(),
                engine: matches.get_one::<String>("engine").cloned(),
            })
        })
        .transpose()?;
    let project: ProjectName = match matches.get_one::<String>("project") {
        Some(text) => parse(text, "--project")?,
        None => parse(&run.input().visible("Project: ", "--project")?, "project")?,
    };
    let environment: EnvironmentName = match matches.get_one::<String>("environment") {
        Some(text) => parse(text, "--environment")?,
        None => parse(
            &run.input().visible("Environment: ", "--environment")?,
            "environment",
        )?,
    };
    let raw = run.call(&async |client| {
        let found = call::project(client, &project).await?;
        let found = call::environment(client, &found, &environment).await?;
        let server_id = match &server {
            Some(server) => Some(crate::server::lookup(client, server).await?.id),
            None => None,
        };
        client
            .post_raw(
                &path(ENVIRONMENT_APPS_PATH, &found.id)?,
                &NewAppRequest {
                    name: name.to_string(),
                    server_id,
                    memory: memory.map(|memory| memory.to_string()),
                    cpu: cpu.map(|cpu| cpu.to_string()),
                    container: container.clone(),
                },
            )
            .await
    })?;
    let Some((url, branch)) = git else {
        return Ok(run.done(&raw, || {
            format!("Created app {name} in {project}/{environment}.\n")
        }));
    };
    // A second request: the app exists now, whatever becomes of its source.
    let remote = run.remote_name().to_owned();
    decode::<AppInfo>(&raw)
        .and_then(|created| {
            run.call(&async |client| {
                app_config::set_source(client, &created.id, &url, &branch).await
            })
        })
        .map_err(|failure| Failure {
            message: format!(
                "created app {name}, but its Git source was not set: {}; set it with: \
                 rakitra git set {name} {url} --branch {branch} --remote {remote}",
                failure.message
            ),
            ..failure
        })?;
    Ok(run.done(&raw, || {
        format!(
            "Created app {name} in {project}/{environment}, deploying branch {branch} of {url}.\n"
        )
    }))
}

/// One run of a resource command: its remote, options and terminal.
pub(crate) struct Run<'r, 'a, 'io> {
    context: &'r Context,
    pub(crate) options: &'r Options,
    pub(crate) io: &'a mut Io<'io>,
    target: crate::Target,
}

impl<'r, 'a, 'io> Run<'r, 'a, 'io> {
    pub(crate) fn new(
        context: &'r Context,
        options: &'r Options,
        io: &'a mut Io<'io>,
    ) -> Result<Self, Failure> {
        let target = call::remote(context, options)?;
        Ok(Self {
            context,
            options,
            io,
            target,
        })
    }

    pub(crate) fn input(&mut self) -> Input<'_, 'io> {
        Input {
            io: &mut *self.io,
            no_input: self.options.no_input,
        }
    }

    pub(crate) fn call<T>(
        &mut self,
        send: &impl AsyncFn(&mut rakitra_client::Client) -> Result<T, rakitra_client::Error>,
    ) -> Result<T, Failure> {
        let mut input = Input {
            io: &mut *self.io,
            no_input: self.options.no_input,
        };
        call(self.context, &mut self.target, &mut input, send)
    }

    /// Where the remote is.
    pub(crate) const fn address(&self) -> &crate::remote::Address {
        &self.target.remote.address
    }

    /// Whether a session token is kept for the remote.
    pub(crate) const fn signed_in(&self) -> bool {
        self.target.remote.token.is_some()
    }

    /// The name of the remote.
    pub(crate) fn remote_name(&self) -> &str {
        self.target.name.as_str()
    }

    /// `text`, after forgetting the session token of the remote, which a
    /// change rakitrad made just ended; without `--json`, `why` and that
    /// the caller is signed out follow it. The change is made either way:
    /// a token that cannot be forgotten is only a warning.
    pub(crate) fn signed_out(&mut self, why: &str, text: Vec<u8>) -> Vec<u8> {
        let name = self.target.name.as_str();
        if let Err(failure) = crate::session::forget(self.context, &self.target) {
            let warning = Failure {
                message: format!(
                    "warning: the change was made and ended your session, but its token is \
                     still kept here: {}; drop it with: rakitra logout --remote {name}",
                    failure.message
                ),
                ..failure
            };
            crate::report(&warning, self.options.json, self.io.stderr);
            return text;
        }
        self.target.remote.token = None;
        let mut text = text;
        if !self.options.json {
            text.extend_from_slice(format!("{why}: you are signed out of {name}.\n").as_bytes());
        }
        text
    }

    pub(crate) fn confirm(&mut self, matches: &ArgMatches, question: &str) -> Result<(), Failure> {
        let yes = matches.get_flag("yes");
        confirm(&mut self.input(), yes, question)
    }

    /// A list: as sent with `--json`, else the table `show` makes of it.
    pub(crate) fn list<T: DeserializeOwned>(
        &self,
        raw: &Bytes,
        show: impl FnOnce(T) -> Table,
    ) -> Result<Vec<u8>, Failure> {
        if self.options.json {
            return Ok(json_line(raw));
        }
        Ok(show(decode(raw)?).render().into_bytes())
    }

    /// What a create prints: the answer with `--json`, else `text`.
    pub(crate) fn done(&self, raw: &[u8], text: impl FnOnce() -> String) -> Vec<u8> {
        if self.options.json {
            json_line(raw)
        } else {
            text().into_bytes()
        }
    }

    /// What a delete prints: nothing with `--json`.
    pub(crate) fn deleted(&self, what: &str) -> Vec<u8> {
        if self.options.json {
            Vec::new()
        } else {
            format!("Deleted {what}.\n").into_bytes()
        }
    }
}

/// The value of the required argument `id`.
pub(crate) fn text<'m>(matches: &'m ArgMatches, id: &str) -> &'m str {
    matches.get_one::<String>(id).map_or("", String::as_str)
}

/// `raw` as a `T`.
pub(crate) fn decode<T: DeserializeOwned>(raw: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(raw)
        .map_err(|error| Failure::from(&rakitra_client::Error::Decode(error)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
