//! What a server runs ([ADR 0050]): `rakitra container`, `pod`, `image`,
//! `volume`, `network`, `registry`, `stack`, `service`, `secret` and
//! `config`. Each names the server first.
//!
//! - rakitrad decides what the level of the server allows; nothing is
//!   decided here.
//! - A secret is never an argument: the value of a secret or config, a
//!   registry password and the env of a new container come from the
//!   terminal without echo, stdin or a file.
//! - Whatever goes into a path is checked first, so that a name cannot
//!   steer it.
//! - Removing and pruning asks first, unless `--yes`.
//!
//! [ADR 0050]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0050-typed-helper-requests.md

use std::path::PathBuf;
use std::time::Duration;

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_api::{
    ContainerActionName, ContainerActionRequest, ContainerInfo, ContainerLogs, ContainerUsageInfo,
    CreatedResource, CreatedStack, InventoryEntry, InventoryList, ManagementInfo,
    ManagementLevelName, ManagementRequest, NewContainerEnv, NewContainerPort, NewContainerVolume,
    NewServerContainer, NewServerPod, NewServerStack, RegistryLoginRequest, SERVER_CONFIG_PATH,
    SERVER_CONFIGS_PATH, SERVER_CONTAINER_ACTIONS_PATH, SERVER_CONTAINER_LOGS_PATH,
    SERVER_CONTAINER_PATH, SERVER_CONTAINER_USAGE_PATH, SERVER_CONTAINERS_PATH,
    SERVER_IMAGE_BUILD_PATH, SERVER_IMAGE_PRUNE_PATH, SERVER_IMAGE_PULL_PATH,
    SERVER_IMAGE_PUSH_PATH, SERVER_IMAGE_REMOVE_PATH, SERVER_IMAGE_TAG_PATH, SERVER_INVENTORY_PATH,
    SERVER_MANAGEMENT_PATH, SERVER_NETWORK_CREATE_PATH, SERVER_NETWORK_PRUNE_PATH,
    SERVER_NETWORK_REMOVE_PATH, SERVER_POD_ACTIONS_PATH, SERVER_POD_PATH, SERVER_PODS_PATH,
    SERVER_REGISTRIES_PATH, SERVER_REGISTRY_PATH, SERVER_SECRET_PATH, SERVER_SECRETS_PATH,
    SERVER_SERVICE_ACTIONS_PATH, SERVER_SERVICE_LOGS_PATH, SERVER_SERVICES_PATH,
    SERVER_STACKS_PATH, SERVER_VOLUME_CREATE_PATH, SERVER_VOLUME_PRUNE_PATH,
    SERVER_VOLUME_REMOVE_PATH, Secret, ServerConfigValue, ServerImageBuildRequest,
    ServerImageRequest, ServerImageTagRequest, ServerItemList, ServerItemValueRequest,
    ServerNetworkRemoveRequest, ServerNetworkRequest, ServerRegistries, ServerVolumeRequest,
    ServiceActionName, ServiceActionRequest, ServiceList,
};
use rakitra_client::{Bytes, Client, Error};
use rakitra_core::{ServerItemName, ServerName};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;

use crate::app_config::read_file;
use crate::call::{parse, path};
use crate::server::lookup;
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line, sanitize, usage};

/// How long an operation that pulls, builds or waits for services is
/// waited for: longer than rakitrad waits for each step of it.
pub(crate) const SLOW_ANSWER: Duration = Duration::from_mins(90);

/// The most bytes of the value of a secret or config.
const MAX_VALUE: usize = 32 * 1024;

/// The most bytes of a Compose file or an env file.
const MAX_FILE: usize = 64 * 1024;

/// The longest name that goes into a path.
const MAX_SEGMENT: usize = 256;

/// The argument of the server, which every command takes first.
fn server_arg() -> Arg {
    Arg::new("server").value_name("SERVER").required(true)
}

fn positional(id: &'static str, value_name: &'static str) -> Arg {
    Arg::new(id).value_name(value_name).required(true)
}

fn engine_arg() -> Arg {
    positional("engine", "ENGINE").value_parser(["docker", "podman"])
}

fn yes_arg() -> Arg {
    Arg::new("yes")
        .long("yes")
        .short('y')
        .action(ArgAction::SetTrue)
        .help("Do it without asking")
}

fn lines_arg() -> Arg {
    Arg::new("lines")
        .long("lines")
        .value_name("COUNT")
        .value_parser(value_parser!(u32).range(1..))
        .help("How many of the last lines [default: 100]")
}

fn publish_arg() -> Arg {
    Arg::new("publish")
        .long("publish")
        .short('p')
        .value_name("[ADDRESS:]HOST:CONTAINER[/PROTOCOL]")
        .action(ArgAction::Append)
        .help("Publish a port; without an address, on every address")
}

/// A subcommand of a server.
fn of_server(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about).arg(server_arg())
}

/// A group of subcommands.
fn group(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about).subcommand_required(true)
}

fn container_command() -> Command {
    let named = |name, about| {
        of_server(name, about)
            .arg(engine_arg())
            .arg(positional("name", "NAME"))
    };
    let repeated = |id: &'static str, value: &'static str, help: &'static str| {
        Arg::new(id)
            .long(id)
            .value_name(value)
            .action(ArgAction::Append)
            .help(help)
    };
    let single = |id: &'static str, value: &'static str, help: &'static str| {
        Arg::new(id).long(id).value_name(value).help(help)
    };
    let flag = |id: &'static str, help: &'static str| {
        Arg::new(id).long(id).action(ArgAction::SetTrue).help(help)
    };
    group("container", "The containers of a server")
        .subcommand(
            of_server("list", "List the containers").arg(
                positional("engine", "ENGINE").help("docker, podman or app:NAME, an app's own"),
            ),
        )
        .subcommand(named("show", "Show a container"))
        .subcommand(named("usage", "Show what a container uses now"))
        .subcommand(named("logs", "Show the last lines a container printed").arg(lines_arg()))
        .subcommand(named("start", "Start a container"))
        .subcommand(named("stop", "Stop a container"))
        .subcommand(named("restart", "Restart a container"))
        .subcommand(named("remove", "Remove a container").arg(yes_arg()))
        .subcommand(
            named("create", "Create a container")
                .arg(positional("image", "IMAGE"))
                .arg(publish_arg())
                .arg(
                    repeated(
                        "volume",
                        "SOURCE:TARGET[:ro]",
                        "Mount a volume or a directory",
                    )
                    .short('v'),
                )
                .arg(
                    Arg::new("env-file")
                        .long("env-file")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf))
                        .help("Environment variables, a NAME=VALUE per line"),
                )
                .arg(repeated("secret", "NAME", "Give it a secret of the server"))
                .arg(repeated("config", "NAME", "Give it a config of the server"))
                .arg(single("network", "NAME", "The network it joins"))
                .arg(single("pod", "NAME", "The pod it joins (Podman)"))
                .arg(single(
                    "restart",
                    "POLICY",
                    "When the engine starts it again",
                ))
                .arg(
                    single("memory", "MIB", "The most memory it may use")
                        .value_parser(value_parser!(u32)),
                )
                .arg(flag(
                    "privileged",
                    "Give it every right of the host (level full)",
                ))
                .arg(repeated(
                    "cap-add",
                    "CAPABILITY",
                    "Add a capability (level full)",
                ))
                .arg(flag(
                    "host-network",
                    "Use the network of the host (level full)",
                ))
                .arg(
                    Arg::new("args")
                        .value_name("ARGS")
                        .last(true)
                        .num_args(1..)
                        .help("The arguments of its command, after --"),
                ),
        )
}

fn pod_command() -> Command {
    let named = |name, about| of_server(name, about).arg(positional("name", "NAME"));
    group("pod", "The pods of a server (Podman)")
        .subcommand(of_server("list", "List the pods"))
        .subcommand(
            named("create", "Create a pod")
                .arg(publish_arg())
                .arg(Arg::new("network").long("network").value_name("NAME")),
        )
        .subcommand(named("start", "Start a pod"))
        .subcommand(named("stop", "Stop a pod"))
        .subcommand(named("restart", "Restart a pod"))
        .subcommand(named("remove", "Remove a pod").arg(yes_arg()))
}

fn image_command() -> Command {
    let of_engine = |name, about| of_server(name, about).arg(engine_arg());
    let image = |name, about| of_engine(name, about).arg(positional("image", "IMAGE"));
    group("image", "The images of a server")
        .subcommand(
            of_server("list", "List the images")
                .arg(positional("engine", "ENGINE").help("docker, podman or app:NAME")),
        )
        .subcommand(of_engine("disk-use", "Show the disk the engine uses"))
        .subcommand(image("pull", "Pull an image from its registry"))
        .subcommand(image("push", "Push an image to its registry"))
        .subcommand(
            of_engine("tag", "Give an image another name")
                .arg(positional("source", "SOURCE"))
                .arg(positional("target", "TARGET")),
        )
        .subcommand(image("remove", "Remove an image").arg(yes_arg()))
        .subcommand(of_engine("prune", "Remove the images nothing uses").arg(yes_arg()))
        .subcommand(
            of_engine("build", "Build an image from a Git repository")
                .arg(positional("url", "URL"))
                .arg(positional("tag", "TAG"))
                .arg(Arg::new("branch").long("branch").value_name("BRANCH")),
        )
}

/// `volume` and `network`, which differ only in what a create takes.
fn resource_command(name: &'static str, about: &'static str) -> Command {
    let of_engine = |name, about| of_server(name, about).arg(engine_arg());
    let create = of_engine("create", "Create one").arg(positional("name", "NAME"));
    let create = if name == "network" {
        create.arg(
            Arg::new("internal")
                .long("internal")
                .action(ArgAction::SetTrue)
                .help("Without a way out of the server"),
        )
    } else {
        create
    };
    group(name, about)
        .subcommand(
            of_server("list", "List them")
                .arg(positional("engine", "ENGINE").help("docker, podman or app:NAME")),
        )
        .subcommand(create)
        .subcommand(
            of_engine("remove", "Remove one")
                .arg(positional("name", "NAME"))
                .arg(yes_arg()),
        )
        .subcommand(of_engine("prune", "Remove those nothing uses").arg(yes_arg()))
}

fn registry_command() -> Command {
    let host = |name, about| of_server(name, about).arg(positional("host", "HOST"));
    group("registry", "The registries a server is logged in to")
        .subcommand(of_server("list", "List them"))
        .subcommand(
            host("login", "Keep the login of a registry")
                .long_about(
                    "Keep the login of a registry.\n\n\
                     The password is asked without echo on a terminal; otherwise \
                     it is read from stdin, one line.",
                )
                .arg(positional("username", "USERNAME")),
        )
        .subcommand(host("logout", "Forget the login of a registry"))
}

fn stack_command() -> Command {
    group("stack", "The services of a Compose file on a server").subcommand(
        of_server("create", "Create them")
            .arg(engine_arg())
            .arg(positional("name", "NAME"))
            .arg(positional("file", "FILE").value_parser(value_parser!(PathBuf))),
    )
}

fn service_command() -> Command {
    let named = |name, about| of_server(name, about).arg(positional("name", "NAME"));
    group(
        "service",
        "The services of the server's own system (level full)",
    )
    .subcommand(of_server("list", "List them"))
    .subcommand(named("start", "Start a service"))
    .subcommand(named("stop", "Stop a service"))
    .subcommand(named("restart", "Restart a service"))
    .subcommand(named("enable", "Start a service at boot"))
    .subcommand(named("disable", "Do not start a service at boot"))
    .subcommand(named("logs", "Show the last lines of a service").arg(lines_arg()))
}

/// `secret` and `config`: only a config can be read back.
fn item_command(name: &'static str, about: &'static str) -> Command {
    let named = |name, about| of_server(name, about).arg(positional("name", "NAME"));
    let command = group(name, about)
        .subcommand(of_server("list", "List their names"))
        .subcommand(
            named("set", "Set one")
                .long_about(
                    "Set one.\n\n\
                     The value is asked without echo on a terminal; otherwise it is \
                     the whole of stdin less one final newline, or the file of \
                     --from-file exactly as it is. It is never an argument.",
                )
                .arg(
                    Arg::new("from-file")
                        .long("from-file")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf)),
                ),
        )
        .subcommand(named("remove", "Remove one").arg(yes_arg()));
    if name == "config" {
        command.subcommand(named("get", "Print the value of one"))
    } else {
        command
    }
}

/// The subcommands of this module.
pub(crate) fn commands() -> Vec<Command> {
    vec![
        container_command(),
        pod_command(),
        image_command(),
        resource_command("volume", "The volumes of a server"),
        resource_command("network", "The networks of a server"),
        registry_command(),
        stack_command(),
        service_command(),
        item_command("secret", "The secrets Rakitra keeps for a server"),
        item_command("config", "The configs Rakitra keeps for a server"),
    ]
}

/// `text` as it may stand in a path: a name of a container, a service or a
/// registry.
pub(crate) fn segment<'t>(text: &'t str, what: &str) -> Result<&'t str, Failure> {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-@:".contains(&byte);
    let starts_well = text
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    if starts_well && text.len() <= MAX_SEGMENT && text.bytes().all(allowed) {
        Ok(text)
    } else {
        Err(usage(format!(
            "{what}: letters, digits, `_`, `.`, `-`, `@` and `:`, starting with a letter or digit"
        )))
    }
}

/// The server of a command and how to speak of it.
struct Target<'r, 'a, 'io> {
    run: Run<'r, 'a, 'io>,
    server: ServerName,
}

/// The path `template` of `server`, with each of `parts` in place of its
/// placeholder.
async fn address(
    client: &mut Client,
    server: &ServerName,
    template: &str,
    parts: &[(&str, &str)],
) -> Result<String, Error> {
    let id = lookup(client, server).await?.id;
    // Whatever asks a server, or its worker, may take this long.
    client.set_answer_timeout(SLOW_ANSWER);
    let mut address = path(template, &id)?;
    for (placeholder, value) in parts {
        address = address.replacen(placeholder, value, 1);
    }
    Ok(address)
}

impl Target<'_, '_, '_> {
    fn get(
        &mut self,
        template: &str,
        parts: &[(&str, &str)],
        query: &str,
    ) -> Result<Bytes, Failure> {
        let server = &self.server;
        self.run.call(&async |client: &mut Client| {
            let address = address(client, server, template, parts).await?;
            client.get_raw(&format!("{address}{query}")).await
        })
    }

    /// Posts `body`, for an answer that says something.
    fn post<B: Serialize>(
        &mut self,
        template: &str,
        parts: &[(&str, &str)],
        body: &B,
    ) -> Result<Bytes, Failure> {
        let server = &self.server;
        self.run.call(&async |client: &mut Client| {
            let address = address(client, server, template, parts).await?;
            client.post_raw(&address, body).await
        })
    }

    /// Posts `body`, for no answer, and says `done`.
    fn act<B: Serialize>(
        &mut self,
        template: &str,
        parts: &[(&str, &str)],
        body: &B,
        done: &str,
    ) -> Result<Vec<u8>, Failure> {
        let server = &self.server;
        self.run.call(&async |client: &mut Client| {
            let address = address(client, server, template, parts).await?;
            client.post_done(&address, body).await
        })?;
        Ok(self.said(done))
    }

    /// As [`Target::act`], without a body.
    fn act_empty(
        &mut self,
        template: &str,
        parts: &[(&str, &str)],
        done: &str,
    ) -> Result<Vec<u8>, Failure> {
        let server = &self.server;
        self.run.call(&async |client: &mut Client| {
            let address = address(client, server, template, parts).await?;
            client.post_empty_done(&address).await
        })?;
        Ok(self.said(done))
    }

    fn put<B: Serialize>(
        &mut self,
        template: &str,
        parts: &[(&str, &str)],
        body: &B,
        done: &str,
    ) -> Result<Vec<u8>, Failure> {
        let server = &self.server;
        self.run.call(&async |client: &mut Client| {
            let address = address(client, server, template, parts).await?;
            client.put(&address, body).await
        })?;
        Ok(self.said(done))
    }

    fn delete(
        &mut self,
        template: &str,
        parts: &[(&str, &str)],
        done: &str,
    ) -> Result<Vec<u8>, Failure> {
        let server = &self.server;
        self.run.call(&async |client: &mut Client| {
            let address = address(client, server, template, parts).await?;
            client.delete(&address).await
        })?;
        Ok(self.said(done))
    }

    /// What a change that answers nothing prints: nothing with `--json`.
    fn said(&self, done: &str) -> Vec<u8> {
        if self.run.options.json {
            Vec::new()
        } else {
            format!("{done}\n").into_bytes()
        }
    }

    /// Every entry of `kind` that the engine `source` holds.
    fn inventory(&mut self, source: &str, kind: &str) -> Result<Vec<u8>, Failure> {
        let source = match source {
            "docker" | "podman" => format!("source={source}"),
            other => match other.strip_prefix("app:") {
                Some(app) => {
                    let app: rakitra_core::AppName = parse(app, "ENGINE")?;
                    format!("source=app&app={app}")
                }
                None => {
                    return Err(usage("ENGINE: docker, podman or app:NAME".to_owned()));
                }
            },
        };
        let mut offset = 0;
        let mut items = Vec::new();
        loop {
            let query = format!("?{source}&kind={kind}&offset={offset}");
            let raw = self.get(SERVER_INVENTORY_PATH, &[], &query)?;
            let page: InventoryList = decode(&raw)?;
            items.extend(page.items);
            match page.next {
                // A page that does not move on would be asked for ever.
                Some(next) if next > offset => offset = next,
                _ => break,
            }
        }
        if self.run.options.json {
            let all = InventoryList { items, next: None };
            return serde_json::to_vec(&all)
                .map(|raw| json_line(&raw))
                .map_err(|error| Failure::from(&Error::Encode(error)));
        }
        Ok(entries(kind, items).render().into_bytes())
    }
}

/// The table of the entries of `kind`.
fn entries(kind: &str, items: Vec<InventoryEntry>) -> Table {
    let header: &[&str] = match kind {
        "containers" => &["NAME", "IMAGE", "STATE", "STATUS", "PORTS", "BY RAKITRA"],
        "pods" => &["NAME", "STATUS", "CONTAINERS"],
        "images" => &["NAME", "SIZE", "ID"],
        "disk_use" => &["KIND", "TOTAL", "ACTIVE", "SIZE", "RECLAIMABLE"],
        _ => &["NAME", "DRIVER", "BY RAKITRA"],
    };
    let mut table = Table::new(header);
    let mark = |rakitra: bool| if rakitra { "yes" } else { "" }.to_owned();
    for item in items {
        match item {
            InventoryEntry::Container {
                name,
                image,
                state,
                status,
                ports,
                rakitra,
                ..
            } => table.row([name, image, state, status, ports, mark(rakitra)]),
            InventoryEntry::Pod {
                name,
                status,
                containers,
                ..
            } => table.row([name, status, containers.to_string()]),
            InventoryEntry::Image { id, name, size } => table.row([name, size, id]),
            InventoryEntry::Volume {
                name,
                driver,
                rakitra,
            }
            | InventoryEntry::Network {
                name,
                driver,
                rakitra,
                ..
            } => table.row([name, driver, mark(rakitra)]),
            InventoryEntry::DiskUse {
                kind,
                total,
                active,
                size,
                reclaimable,
            } => table.row([
                kind,
                total.to_string(),
                active.to_string(),
                size,
                reclaimable,
            ]),
        }
    }
    table
}

/// Runs one of the commands of this module.
pub(crate) fn engines(
    context: &Context,
    options: &Options,
    group: &str,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let server: ServerName = parse(text(sub, "server"), "SERVER")?;
    let run = Run::new(context, options, io)?;
    let mut target = Target { run, server };
    match group {
        "container" => container(&mut target, action, sub),
        "pod" => pod(&mut target, action, sub),
        "image" => image(&mut target, action, sub),
        "volume" | "network" => resource(&mut target, group, action, sub),
        "registry" => registry(&mut target, action, sub),
        "stack" => stack(&mut target, sub),
        "service" => service(&mut target, action, sub),
        _ => item(&mut target, group, action, sub),
    }
}

/// `rakitra server level`: what the level of a server is, or a lower one.
pub(crate) fn level(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let server: ServerName = parse(text(matches, "name"), "NAME")?;
    let level = matches
        .get_one::<String>("level")
        .map(|level| match level.as_str() {
            "view" => ManagementLevelName::View,
            "manage" => ManagementLevelName::Manage,
            _ => ManagementLevelName::Off,
        });
    let raw = run.call(&async |client: &mut Client| {
        let address = address(client, &server, SERVER_MANAGEMENT_PATH, &[]).await?;
        match level {
            Some(level) => client.put_raw(&address, &ManagementRequest { level }).await,
            None => client.get_raw(&address).await,
        }
    })?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    let info: ManagementInfo = decode(&raw)?;
    let name = match info.level {
        ManagementLevelName::Off => "off",
        ManagementLevelName::View => "view",
        ManagementLevelName::Manage => "manage",
        ManagementLevelName::Full => "full",
    };
    Ok(match info.full_until_unix_ms {
        Some(until) => format!("{name} (until {} UTC)\n", utc(until)),
        None => format!("{name}\n"),
    }
    .into_bytes())
}

/// A published port from `[ADDRESS:]HOST:CONTAINER[/PROTOCOL]`; an IPv6
/// address is in brackets.
fn port(text: &str) -> Result<NewContainerPort, Failure> {
    let wrong = || usage("--publish takes [ADDRESS:]HOST:CONTAINER[/PROTOCOL]".to_owned());
    let (ports, protocol) = match text.split_once('/') {
        Some((ports, protocol)) => (ports, Some(protocol.to_owned())),
        None => (text, None),
    };
    let (rest, container) = ports.rsplit_once(':').ok_or_else(wrong)?;
    let (address, host) = match rest.rsplit_once(':') {
        Some((address, host)) => {
            let address = address
                .strip_prefix('[')
                .and_then(|inner| inner.strip_suffix(']'))
                .unwrap_or(address);
            (Some(address.to_owned()), host)
        }
        None => (None, rest),
    };
    Ok(NewContainerPort {
        address,
        host: host.parse().map_err(|_| wrong())?,
        container: container.parse().map_err(|_| wrong())?,
        protocol,
    })
}

fn ports(matches: &ArgMatches) -> Result<Vec<NewContainerPort>, Failure> {
    many(matches, "publish")
        .iter()
        .map(|text| port(text))
        .collect()
}

/// A mount from `SOURCE:TARGET[:ro|:rw]`.
fn volume(text: &str) -> Result<NewContainerVolume, Failure> {
    let wrong = || usage("--volume takes SOURCE:TARGET[:ro]".to_owned());
    let mut parts = text.split(':');
    let source = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or_else(wrong)?;
    let target = parts
        .next()
        .filter(|part| !part.is_empty())
        .ok_or_else(wrong)?;
    let read_only = match parts.next() {
        None | Some("rw") => false,
        Some("ro") => true,
        Some(_) => return Err(wrong()),
    };
    if parts.next().is_some() {
        return Err(wrong());
    }
    Ok(NewContainerVolume {
        source: source.to_owned(),
        target: target.to_owned(),
        read_only,
    })
}

/// The variables of an env file: a `NAME=VALUE` per line; empty lines and
/// lines starting with `#` are left out. An error names the line, never
/// what is in it.
fn variables(file: &SecretString) -> Result<Vec<NewContainerEnv>, Failure> {
    let mut variables = Vec::new();
    for (number, line) in file.expose_secret().lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .filter(|(name, _)| !name.is_empty())
            .ok_or_else(|| {
                usage(format!(
                    "--env-file: line {} is not NAME=VALUE",
                    number.saturating_add(1)
                ))
            })?;
        variables.push(NewContainerEnv {
            name: name.to_owned(),
            value: Secret::new(value.to_owned()),
        });
    }
    Ok(variables)
}

/// Every value of the repeated argument `id`.
fn many(matches: &ArgMatches, id: &str) -> Vec<String> {
    matches
        .get_many::<String>(id)
        .map(|values| values.cloned().collect())
        .unwrap_or_default()
}

fn container(
    target: &mut Target<'_, '_, '_>,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    if action == "list" {
        return target.inventory(text(sub, "engine"), "containers");
    }
    let engine = text(sub, "engine");
    let name = segment(text(sub, "name"), "NAME")?;
    let parts = [("{engine}", engine), ("{name}", name)];
    match action {
        "show" => {
            let raw = target.get(SERVER_CONTAINER_PATH, &parts, "")?;
            if target.run.options.json {
                return Ok(json_line(&raw));
            }
            Ok(shown(&decode(&raw)?).into_bytes())
        }
        "usage" => {
            let raw = target.get(SERVER_CONTAINER_USAGE_PATH, &parts, "")?;
            target.run.list(&raw, |usage: ContainerUsageInfo| {
                let mut table =
                    Table::new(&["CPU", "MEMORY", "MEMORY %", "NETWORK", "DISK", "PROCESSES"]);
                table.row([
                    usage.cpu,
                    usage.memory,
                    usage.memory_percent,
                    usage.network,
                    usage.disk,
                    usage.processes,
                ]);
                table
            })
        }
        "logs" => logs(target, SERVER_CONTAINER_LOGS_PATH, &parts, sub),
        "remove" => {
            target
                .run
                .confirm(sub, &format!("Remove container {name}?"))?;
            target.delete(
                SERVER_CONTAINER_PATH,
                &parts,
                &format!("Removed container {name}."),
            )
        }
        "create" => {
            let spec = new_container(sub, engine, name)?;
            let raw = target.post(SERVER_CONTAINERS_PATH, &[], &spec)?;
            if target.run.options.json {
                return Ok(json_line(&raw));
            }
            let made: CreatedResource = decode(&raw)?;
            Ok(format!("Created container {name} ({}).\n", sanitize(&made.id)).into_bytes())
        }
        other => {
            let (action, done) = match other {
                "start" => (ContainerActionName::Start, "Started"),
                "stop" => (ContainerActionName::Stop, "Stopped"),
                _ => (ContainerActionName::Restart, "Restarted"),
            };
            target.act(
                SERVER_CONTAINER_ACTIONS_PATH,
                &parts,
                &ContainerActionRequest { action },
                &format!("{done} container {name}."),
            )
        }
    }
}

/// What `container create` asks for.
fn new_container(
    sub: &ArgMatches,
    engine: &str,
    name: &str,
) -> Result<NewServerContainer, Failure> {
    let env = match sub.get_one::<PathBuf>("env-file") {
        Some(file) => variables(&read_file(file, MAX_FILE, false)?)?,
        None => Vec::new(),
    };
    Ok(NewServerContainer {
        engine: engine.to_owned(),
        name: name.to_owned(),
        image: text(sub, "image").to_owned(),
        args: many(sub, "args"),
        env,
        ports: ports(sub)?,
        volumes: many(sub, "volume")
            .iter()
            .map(|text| volume(text))
            .collect::<Result<_, _>>()?,
        secrets: many(sub, "secret"),
        configs: many(sub, "config"),
        network: sub.get_one::<String>("network").cloned(),
        pod: sub.get_one::<String>("pod").cloned(),
        restart: sub.get_one::<String>("restart").cloned(),
        memory_mib: sub.get_one::<u32>("memory").copied(),
        privileged: sub.get_flag("privileged"),
        capabilities: many(sub, "cap-add"),
        host_network: sub.get_flag("host-network"),
    })
}

/// A container for people: a line per field.
fn shown(container: &ContainerInfo) -> String {
    let mut table = Table::new(&["FIELD", "VALUE"]);
    let list = |values: &[String]| values.join(", ");
    for (field, value) in [
        ("name", container.name.clone()),
        ("id", container.id.clone()),
        ("image", container.image.clone()),
        ("state", container.state.clone()),
        ("created", container.created.clone()),
        ("restart", container.restart_policy.clone()),
        ("ports", list(&container.ports)),
        ("mounts", list(&container.mounts)),
        ("networks", list(&container.networks)),
        ("variables", list(&container.env_names)),
        ("host access", list(&container.host_access)),
        (
            "by Rakitra",
            if container.rakitra { "yes" } else { "no" }.to_owned(),
        ),
    ] {
        table.row([field.to_owned(), value]);
    }
    table.render()
}

/// The last lines of a container or a service.
fn logs(
    target: &mut Target<'_, '_, '_>,
    template: &str,
    parts: &[(&str, &str)],
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let query = sub
        .get_one::<u32>("lines")
        .map_or_else(String::new, |lines| format!("?lines={lines}"));
    let raw = target.get(template, parts, &query)?;
    if target.run.options.json {
        return Ok(json_line(&raw));
    }
    let logs: ContainerLogs = decode(&raw)?;
    let mut out = String::new();
    for entry in logs.entries {
        let time = i64::try_from(entry.time_unix_us / 1000).unwrap_or(i64::MAX);
        out.push_str(&utc(time));
        out.push(' ');
        out.push_str(&sanitize(&entry.message));
        out.push('\n');
    }
    Ok(out.into_bytes())
}

fn pod(
    target: &mut Target<'_, '_, '_>,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    if action == "list" {
        return target.inventory("podman", "pods");
    }
    let name = segment(text(sub, "name"), "NAME")?;
    let parts = [("{name}", name)];
    match action {
        "create" => {
            let body = NewServerPod {
                name: name.to_owned(),
                ports: ports(sub)?,
                network: sub.get_one::<String>("network").cloned(),
            };
            let raw = target.post(SERVER_PODS_PATH, &[], &body)?;
            let made: CreatedResource = decode(&raw)?;
            Ok(target.run.done(&raw, || {
                format!("Created pod {name} ({}).\n", sanitize(&made.id))
            }))
        }
        "remove" => {
            target.run.confirm(sub, &format!("Remove pod {name}?"))?;
            target.delete(SERVER_POD_PATH, &parts, &format!("Removed pod {name}."))
        }
        other => {
            let (action, done) = match other {
                "start" => (ContainerActionName::Start, "Started"),
                "stop" => (ContainerActionName::Stop, "Stopped"),
                _ => (ContainerActionName::Restart, "Restarted"),
            };
            target.act(
                SERVER_POD_ACTIONS_PATH,
                &parts,
                &ContainerActionRequest { action },
                &format!("{done} pod {name}."),
            )
        }
    }
}

fn image(
    target: &mut Target<'_, '_, '_>,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let engine = text(sub, "engine");
    let parts = [("{engine}", engine)];
    let request = || ServerImageRequest {
        image: text(sub, "image").to_owned(),
    };
    match action {
        "list" => target.inventory(engine, "images"),
        "disk-use" => target.inventory(engine, "disk_use"),
        "pull" => {
            let done = format!("Pulled {}.", sanitize(text(sub, "image")));
            target.act(SERVER_IMAGE_PULL_PATH, &parts, &request(), &done)
        }
        "push" => {
            let done = format!("Pushed {}.", sanitize(text(sub, "image")));
            target.act(SERVER_IMAGE_PUSH_PATH, &parts, &request(), &done)
        }
        "tag" => {
            let body = ServerImageTagRequest {
                source: text(sub, "source").to_owned(),
                target: text(sub, "target").to_owned(),
            };
            let done = format!("Tagged {}.", sanitize(&body.target));
            target.act(SERVER_IMAGE_TAG_PATH, &parts, &body, &done)
        }
        "remove" => {
            let name = sanitize(text(sub, "image"));
            target.run.confirm(sub, &format!("Remove image {name}?"))?;
            let done = format!("Removed image {name}.");
            target.act(SERVER_IMAGE_REMOVE_PATH, &parts, &request(), &done)
        }
        "prune" => {
            target
                .run
                .confirm(sub, "Remove every image nothing uses?")?;
            target.act_empty(
                SERVER_IMAGE_PRUNE_PATH,
                &parts,
                "Removed the images nothing uses.",
            )
        }
        _ => {
            let body = ServerImageBuildRequest {
                url: text(sub, "url").to_owned(),
                branch: sub.get_one::<String>("branch").cloned(),
                tag: text(sub, "tag").to_owned(),
            };
            let done = format!("Built {}.", sanitize(&body.tag));
            target.act(SERVER_IMAGE_BUILD_PATH, &parts, &body, &done)
        }
    }
}

fn resource(
    target: &mut Target<'_, '_, '_>,
    kind: &str,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let engine = text(sub, "engine");
    let parts = [("{engine}", engine)];
    let network = kind == "network";
    let paths = if network {
        [
            SERVER_NETWORK_CREATE_PATH,
            SERVER_NETWORK_REMOVE_PATH,
            SERVER_NETWORK_PRUNE_PATH,
        ]
    } else {
        [
            SERVER_VOLUME_CREATE_PATH,
            SERVER_VOLUME_REMOVE_PATH,
            SERVER_VOLUME_PRUNE_PATH,
        ]
    };
    let [create, remove, prune] = paths;
    match action {
        "list" => target.inventory(engine, if network { "networks" } else { "volumes" }),
        "create" => {
            let name = text(sub, "name").to_owned();
            let done = format!("Created {kind} {}.", sanitize(&name));
            if network {
                let body = ServerNetworkRequest {
                    name,
                    internal: sub.get_flag("internal"),
                };
                target.act(create, &parts, &body, &done)
            } else {
                target.act(create, &parts, &ServerVolumeRequest { name }, &done)
            }
        }
        "remove" => {
            let name = text(sub, "name").to_owned();
            let shown = sanitize(&name);
            target
                .run
                .confirm(sub, &format!("Remove {kind} {shown}?"))?;
            let done = format!("Removed {kind} {shown}.");
            if network {
                target.act(remove, &parts, &ServerNetworkRemoveRequest { name }, &done)
            } else {
                target.act(remove, &parts, &ServerVolumeRequest { name }, &done)
            }
        }
        _ => {
            target
                .run
                .confirm(sub, &format!("Remove every {kind} nothing uses?"))?;
            let done = format!("Removed the {kind}s nothing uses.");
            target.act_empty(prune, &parts, &done)
        }
    }
}

fn registry(
    target: &mut Target<'_, '_, '_>,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    if action == "list" {
        let raw = target.get(SERVER_REGISTRIES_PATH, &[], "")?;
        return target.run.list(&raw, |answer: ServerRegistries| {
            let mut table = Table::new(&["REGISTRY"]);
            for host in answer.registries {
                table.row([host]);
            }
            table
        });
    }
    let host = segment(text(sub, "host"), "HOST")?;
    let parts = [("{host}", host)];
    if action == "login" {
        let password = target.run.input().secret("Password: ", "the password")?;
        let body = RegistryLoginRequest {
            username: text(sub, "username").to_owned(),
            password: Secret::new(password.expose_secret().to_owned()),
        };
        return target.put(
            SERVER_REGISTRY_PATH,
            &parts,
            &body,
            &format!("Kept the login of {host}."),
        );
    }
    target.delete(
        SERVER_REGISTRY_PATH,
        &parts,
        &format!("Forgot the login of {host}."),
    )
}

fn stack(target: &mut Target<'_, '_, '_>, sub: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let file = sub
        .get_one::<PathBuf>("file")
        .ok_or_else(|| usage("FILE is required".to_owned()))?;
    let compose = read_file(file, MAX_FILE, false)?;
    let body = NewServerStack {
        engine: text(sub, "engine").to_owned(),
        name: text(sub, "name").to_owned(),
        compose: Secret::new(compose.expose_secret().to_owned()),
    };
    let raw = target.post(SERVER_STACKS_PATH, &[], &body)?;
    if target.run.options.json {
        return Ok(json_line(&raw));
    }
    let made: CreatedStack = decode(&raw)?;
    let mut out = format!("Created network {}.\n", sanitize(&made.network));
    for container in made.containers {
        out.push_str(&format!("Created container {}.\n", sanitize(&container)));
    }
    Ok(out.into_bytes())
}

fn service(
    target: &mut Target<'_, '_, '_>,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    if action == "list" {
        let mut offset = 0;
        let mut services = Vec::new();
        loop {
            let raw = target.get(SERVER_SERVICES_PATH, &[], &format!("?offset={offset}"))?;
            let page: ServiceList = decode(&raw)?;
            services.extend(page.services);
            match page.next {
                Some(next) if next > offset => offset = next,
                _ => break,
            }
        }
        if target.run.options.json {
            let all = ServiceList {
                services,
                next: None,
            };
            return serde_json::to_vec(&all)
                .map(|raw| json_line(&raw))
                .map_err(|error| Failure::from(&Error::Encode(error)));
        }
        let mut table = Table::new(&["NAME", "STATE", "AT BOOT", "PROTECTED"]);
        for service in services {
            let protected = if service.protected { "yes" } else { "" };
            table.row([
                service.name,
                service.state,
                service.boot,
                protected.to_owned(),
            ]);
        }
        return Ok(table.render().into_bytes());
    }
    let name = segment(text(sub, "name"), "NAME")?;
    let parts = [("{name}", name)];
    let (action, done) = match action {
        "logs" => return logs(target, SERVER_SERVICE_LOGS_PATH, &parts, sub),
        "start" => (ServiceActionName::Start, "Started"),
        "stop" => (ServiceActionName::Stop, "Stopped"),
        "restart" => (ServiceActionName::Restart, "Restarted"),
        "enable" => (ServiceActionName::Enable, "Enabled"),
        _ => (ServiceActionName::Disable, "Disabled"),
    };
    target.act(
        SERVER_SERVICE_ACTIONS_PATH,
        &parts,
        &ServiceActionRequest { action },
        &format!("{done} {name}."),
    )
}

fn item(
    target: &mut Target<'_, '_, '_>,
    kind: &str,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let (list, one) = if kind == "config" {
        (SERVER_CONFIGS_PATH, SERVER_CONFIG_PATH)
    } else {
        (SERVER_SECRETS_PATH, SERVER_SECRET_PATH)
    };
    if action == "list" {
        let raw = target.get(list, &[], "")?;
        return target.run.list(&raw, |answer: ServerItemList| {
            let mut table = Table::new(&["NAME", "UPDATED (UTC)"]);
            for item in answer.items {
                table.row([item.name, utc(item.updated_at_unix_ms)]);
            }
            table
        });
    }
    let name: ServerItemName = parse(text(sub, "name"), "NAME")?;
    let parts = [("{name}", name.as_str())];
    match action {
        "set" => {
            let value = match sub.get_one::<PathBuf>("from-file") {
                Some(file) => read_file(file, MAX_VALUE, false)?,
                None => target
                    .run
                    .input()
                    .secret_text("Value: ", "the value", MAX_VALUE)?,
            };
            let body = ServerItemValueRequest {
                value: Secret::new(value.expose_secret().to_owned()),
            };
            target.put(one, &parts, &body, &format!("Set {kind} {name}."))
        }
        "get" => {
            let raw = target.get(one, &parts, "")?;
            if target.run.options.json {
                return Ok(json_line(&raw));
            }
            let config: ServerConfigValue = decode(&raw)?;
            // The value as it is: it is asked for to be used.
            if target.run.io.stdout_terminal {
                Ok(format!("{}\n", sanitize(&config.value)).into_bytes())
            } else {
                Ok(config.value.into_bytes())
            }
        }
        _ => {
            target.run.confirm(sub, &format!("Remove {kind} {name}?"))?;
            target.delete(one, &parts, &format!("Removed {kind} {name}."))
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
