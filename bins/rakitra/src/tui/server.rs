//! The pages of a server: what its Docker and Podman hold, its services,
//! secrets and configs, and the changes their keys ask for.

use rakitra_api::{
    ContainerActionName, ContainerActionRequest, ContainerLogs, InventoryEntry,
    ManagementLevelName, SERVER_CONFIG_PATH, SERVER_CONTAINER_ACTIONS_PATH,
    SERVER_CONTAINER_LOGS_PATH, SERVER_CONTAINER_PATH, SERVER_IMAGE_PRUNE_PATH,
    SERVER_IMAGE_PULL_PATH, SERVER_IMAGE_REMOVE_PATH, SERVER_NETWORK_CREATE_PATH,
    SERVER_NETWORK_PRUNE_PATH, SERVER_NETWORK_REMOVE_PATH, SERVER_POD_ACTIONS_PATH,
    SERVER_POD_PATH, SERVER_SECRET_PATH, SERVER_SERVICE_ACTIONS_PATH, SERVER_SERVICE_LOGS_PATH,
    SERVER_VOLUME_CREATE_PATH, SERVER_VOLUME_PRUNE_PATH, SERVER_VOLUME_REMOVE_PATH,
    ServerImageRequest, ServerInfo, ServerItemSummary, ServerNetworkRemoveRequest,
    ServerNetworkRequest, ServerRole, ServerVolumeRequest, ServiceActionName, ServiceActionRequest,
    ServiceEntry,
};
use rakitra_core::ServerItemName;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;

use super::act::{Action, Verb};
use super::screen::{Content, Item, Row, Tone};
use crate::call::{parse, path};
use crate::engines::segment;
use crate::table::{utc, utc_seconds};

/// The server a page is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServerRef {
    pub(super) id: String,
    pub(super) name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Engine {
    Podman,
    Docker,
}

impl Engine {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }

    pub(super) const fn other(self) -> Self {
        match self {
            Self::Podman => Self::Docker,
            Self::Docker => Self::Podman,
        }
    }
}

/// What is shown of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Containers,
    Pods,
    Images,
    Volumes,
    Networks,
    Services,
    Secrets,
    Configs,
}

impl Kind {
    pub(super) const ALL: [Self; 8] = [
        Self::Containers,
        Self::Pods,
        Self::Images,
        Self::Volumes,
        Self::Networks,
        Self::Services,
        Self::Secrets,
        Self::Configs,
    ];

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Containers => "Containers",
            Self::Pods => "Pods",
            Self::Images => "Images",
            Self::Volumes => "Volumes",
            Self::Networks => "Networks",
            Self::Services => "Services",
            Self::Secrets => "Secrets",
            Self::Configs => "Configs",
        }
    }

    pub(super) fn step(self, steps: usize) -> Self {
        let at = Self::ALL.iter().position(|kind| *kind == self).unwrap_or(0);
        let next = at.saturating_add(steps).checked_rem(Self::ALL.len());
        next.and_then(|next| Self::ALL.get(next).copied())
            .unwrap_or(self)
    }

    /// The engine whose resources this kind shows; pods are Podman's, and
    /// the last three belong to the server.
    pub(super) const fn engine(self, chosen: Engine) -> Option<Engine> {
        match self {
            Self::Containers | Self::Images | Self::Volumes | Self::Networks => Some(chosen),
            Self::Pods => Some(Engine::Podman),
            Self::Services | Self::Secrets | Self::Configs => None,
        }
    }

    /// The name the inventory takes.
    pub(super) const fn inventory(self) -> Option<&'static str> {
        match self {
            Self::Containers => Some("containers"),
            Self::Pods => Some("pods"),
            Self::Images => Some("images"),
            Self::Volumes => Some("volumes"),
            Self::Networks => Some("networks"),
            Self::Services | Self::Secrets | Self::Configs => None,
        }
    }

    const fn header(self) -> &'static [&'static str] {
        match self {
            Self::Containers => &["NAME", "STATE", "IMAGE", "PORTS", "BY"],
            Self::Pods => &["NAME", "STATUS", "CONTAINERS"],
            Self::Images => &["NAME", "SIZE", "ID"],
            Self::Volumes | Self::Networks => &["NAME", "DRIVER", "BY"],
            Self::Services => &["NAME", "STATE", "AT BOOT", "BY"],
            Self::Secrets | Self::Configs => &["NAME", "UPDATED"],
        }
    }

    /// The keys of its page.
    pub(super) const fn keys(self) -> &'static str {
        match self {
            Self::Containers => "s start  t stop  e restart  x remove  enter logs  g engine",
            Self::Pods => "s start  t stop  e restart  x remove",
            Self::Images => "a pull  x remove  P prune  g engine",
            Self::Volumes | Self::Networks => "a create  x remove  P prune  g engine",
            Self::Services => "s start  t stop  e restart  o enable  f disable  enter logs",
            Self::Secrets => "a add  e set  x remove",
            Self::Configs => "a add  e set  enter show  x remove",
        }
    }
}

pub(super) const fn level_word(level: ManagementLevelName) -> &'static str {
    match level {
        ManagementLevelName::Off => "off (as root there: rakitra server-management view)",
        ManagementLevelName::View => "view",
        ManagementLevelName::Manage => "manage",
        ManagementLevelName::Full => "full",
    }
}

pub(super) fn servers(servers: &[ServerInfo]) -> Content {
    let rows = servers
        .iter()
        .map(|server| {
            let role = match server.role {
                ServerRole::Main => "main",
                ServerRole::Worker => "worker",
                _ => "unknown",
            };
            Row {
                cells: vec![
                    (server.name.clone(), Tone::Plain),
                    (role.to_owned(), Tone::Muted),
                ],
                item: Item::Server(ServerRef {
                    id: server.id.clone(),
                    name: server.name.clone(),
                }),
            }
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &["NAME", "ROLE"],
        rows,
    }
}

fn state_tone(state: &str) -> Tone {
    match state {
        "running" | "active" | "Running" => Tone::Good,
        "failed" | "dead" | "Degraded" => Tone::Bad,
        "exited" | "stopped" | "inactive" | "Exited" => Tone::Warn,
        _ => Tone::Plain,
    }
}

fn by(rakitra: bool) -> (String, Tone) {
    let word = if rakitra { "Rakitra" } else { "" };
    (word.to_owned(), Tone::Info)
}

/// The row of an entry of an inventory, unless it is one this page does
/// not show.
fn entry(item: &InventoryEntry) -> Option<Row> {
    let plain = |text: &str| (text.to_owned(), Tone::Plain);
    let muted = |text: &str| (text.to_owned(), Tone::Muted);
    let (name, key, cells) = match item {
        InventoryEntry::Container {
            id,
            name,
            image,
            state,
            ports,
            rakitra,
            ..
        } => (
            name,
            id,
            vec![
                (state.clone(), state_tone(state)),
                muted(image),
                muted(ports),
                by(*rakitra),
            ],
        ),
        InventoryEntry::Pod {
            id,
            name,
            status,
            containers,
        } => (
            name,
            id,
            vec![
                (status.clone(), state_tone(status)),
                muted(&containers.to_string()),
            ],
        ),
        InventoryEntry::Image { id, name, size } => (name, id, vec![plain(size), muted(id)]),
        InventoryEntry::Volume {
            name,
            driver,
            rakitra,
        } => (name, name, vec![muted(driver), by(*rakitra)]),
        InventoryEntry::Network {
            id,
            name,
            driver,
            rakitra,
        } => (name, id, vec![muted(driver), by(*rakitra)]),
        InventoryEntry::DiskUse { .. } => return None,
    };
    let mut row = vec![plain(name)];
    row.extend(cells);
    Some(Row {
        cells: row,
        item: Item::Resource {
            name: name.clone(),
            id: key.clone(),
        },
    })
}

pub(super) fn inventory(kind: Kind, items: &[InventoryEntry]) -> Content {
    Content {
        lines: Vec::new(),
        header: kind.header(),
        rows: items.iter().filter_map(entry).collect(),
    }
}

pub(super) fn services(services: &[ServiceEntry]) -> Content {
    let rows = services
        .iter()
        .map(|service| Row {
            cells: vec![
                (service.name.clone(), Tone::Plain),
                (service.state.clone(), state_tone(&service.state)),
                (service.boot.clone(), Tone::Muted),
                by(service.protected),
            ],
            item: Item::Resource {
                name: service.name.clone(),
                id: service.name.clone(),
            },
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: Kind::Services.header(),
        rows,
    }
}

pub(super) fn items(kind: Kind, items: &[ServerItemSummary]) -> Content {
    let rows = items
        .iter()
        .map(|item| Row {
            cells: vec![
                (item.name.clone(), Tone::Plain),
                (utc(item.updated_at_unix_ms), Tone::Muted),
            ],
            item: Item::Resource {
                name: item.name.clone(),
                id: item.name.clone(),
            },
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: kind.header(),
        rows,
    }
}

pub(super) fn logs(logs: &ContainerLogs) -> Content {
    if logs.entries.is_empty() {
        return Content::message("No log lines.");
    }
    let lines = logs
        .entries
        .iter()
        .map(|entry| {
            let millis = i64::try_from(entry.time_unix_us / 1000).unwrap_or(i64::MAX);
            (
                format!("{} {}", utc_seconds(millis), entry.message),
                Tone::Plain,
            )
        })
        .collect();
    Content {
        lines,
        ..Content::default()
    }
}

/// `template` of the server, with `parts` filled in. Each part was checked
/// by its caller.
fn address(template: &str, server: &ServerRef, parts: &[(&str, &str)]) -> Result<String, String> {
    let mut address = path(template, &server.id).map_err(|error| error.to_string())?;
    for (placeholder, value) in parts {
        address = address.replacen(placeholder, value, 1);
    }
    Ok(address)
}

/// A name of a container, pod or service that may go into a path.
fn checked(name: &str) -> Result<&str, String> {
    segment(name, "name").map_err(|failure| failure.message)
}

fn post(path: String, body: &impl Serialize, done: String) -> Result<Action, String> {
    Action::post(path, body, done).map_err(|error| error.to_string())
}

/// Where the log of a container or service is.
pub(super) fn log_path(
    server: &ServerRef,
    engine: Option<Engine>,
    name: &str,
) -> Result<String, String> {
    let name = checked(name)?;
    match engine {
        Some(engine) => address(
            SERVER_CONTAINER_LOGS_PATH,
            server,
            &[("{engine}", engine.name()), ("{name}", name)],
        ),
        None => address(SERVER_SERVICE_LOGS_PATH, server, &[("{name}", name)]),
    }
}

/// `start`, `stop` or `restart` of a container or a pod. All but the start
/// ask first.
pub(super) fn power(
    server: &ServerRef,
    engine: Engine,
    pod: bool,
    name: &str,
    action: ContainerActionName,
) -> Result<(Option<String>, Action), String> {
    let checked = checked(name)?;
    let (word, done, ask) = match action {
        ContainerActionName::Start => ("Start", "Started", false),
        ContainerActionName::Stop => ("Stop", "Stopped", true),
        ContainerActionName::Restart => ("Restart", "Restarted", true),
    };
    let path = if pod {
        address(SERVER_POD_ACTIONS_PATH, server, &[("{name}", checked)])?
    } else {
        address(
            SERVER_CONTAINER_ACTIONS_PATH,
            server,
            &[("{engine}", engine.name()), ("{name}", checked)],
        )?
    };
    let action = post(
        path,
        &ContainerActionRequest { action },
        format!("{done} {name}."),
    )?;
    Ok((ask.then(|| format!("{word} {name}?")), action))
}

/// `start`, `stop`, `restart`, `enable` or `disable` of a service. All but
/// the start and enable ask first.
pub(super) fn service(
    server: &ServerRef,
    name: &str,
    action: ServiceActionName,
) -> Result<(Option<String>, Action), String> {
    let path = address(
        SERVER_SERVICE_ACTIONS_PATH,
        server,
        &[("{name}", checked(name)?)],
    )?;
    let (word, done, ask) = match action {
        ServiceActionName::Start => ("Start", "Started", false),
        ServiceActionName::Stop => ("Stop", "Stopped", true),
        ServiceActionName::Restart => ("Restart", "Restarted", true),
        ServiceActionName::Enable => ("Enable", "Enabled", false),
        ServiceActionName::Disable => ("Disable", "Disabled", true),
    };
    let action = post(
        path,
        &ServiceActionRequest { action },
        format!("{done} {name}."),
    )?;
    Ok((ask.then(|| format!("{word} {name}?")), action))
}

/// The question and change that removes the resource `name` of `kind`.
pub(super) fn remove(
    server: &ServerRef,
    engine: Engine,
    kind: Kind,
    name: &str,
    id: &str,
) -> Result<(String, Action), String> {
    let done = format!("Removed {name}.");
    let engine_part = [("{engine}", engine.name())];
    let delete = |path| Action::new(Verb::Delete, path, done.clone());
    let action = match kind {
        Kind::Containers => delete(address(
            SERVER_CONTAINER_PATH,
            server,
            &[("{engine}", engine.name()), ("{name}", checked(name)?)],
        )?),
        Kind::Pods => delete(address(
            SERVER_POD_PATH,
            server,
            &[("{name}", checked(name)?)],
        )?),
        Kind::Images => {
            // An image without a name is removed by its id.
            let image = if name.contains('<') { id } else { name };
            post(
                address(SERVER_IMAGE_REMOVE_PATH, server, &engine_part)?,
                &ServerImageRequest {
                    image: image.to_owned(),
                },
                done,
            )?
        }
        Kind::Volumes => post(
            address(SERVER_VOLUME_REMOVE_PATH, server, &engine_part)?,
            &ServerVolumeRequest {
                name: name.to_owned(),
            },
            done,
        )?,
        Kind::Networks => post(
            address(SERVER_NETWORK_REMOVE_PATH, server, &engine_part)?,
            &ServerNetworkRemoveRequest {
                name: name.to_owned(),
            },
            done,
        )?,
        Kind::Secrets | Kind::Configs => {
            let parsed = item_name(name)?;
            let template = item_path(kind);
            delete(address(template, server, &[("{name}", parsed.as_str())])?)
        }
        Kind::Services => return Err("a service is not removed here".to_owned()),
    };
    Ok((format!("Remove {name}?"), action))
}

pub(super) fn prune(
    server: &ServerRef,
    engine: Engine,
    kind: Kind,
) -> Result<(String, Action), String> {
    let (template, question) = match kind {
        Kind::Images => (SERVER_IMAGE_PRUNE_PATH, "Remove every image nothing uses?"),
        Kind::Volumes => (
            SERVER_VOLUME_PRUNE_PATH,
            "Remove every unnamed volume nothing uses?",
        ),
        Kind::Networks => (
            SERVER_NETWORK_PRUNE_PATH,
            "Remove every network nothing uses?",
        ),
        _ => return Err("there is nothing to prune here".to_owned()),
    };
    let path = address(template, server, &[("{engine}", engine.name())])?;
    let action = Action::new(Verb::PostEmpty, path, "Pruned.".to_owned());
    Ok((question.to_owned(), action))
}

pub(super) fn pull(server: &ServerRef, engine: Engine, image: &str) -> Result<Action, String> {
    let image = image.trim();
    if image.is_empty() {
        return Err("give an image".to_owned());
    }
    post(
        address(
            SERVER_IMAGE_PULL_PATH,
            server,
            &[("{engine}", engine.name())],
        )?,
        &ServerImageRequest {
            image: image.to_owned(),
        },
        format!("Pulled {image}."),
    )
}

/// A new volume or network. `internal` is `y` for a network that does not
/// reach outside.
pub(super) fn create(
    server: &ServerRef,
    engine: Engine,
    kind: Kind,
    name: &str,
    internal: &str,
) -> Result<Action, String> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err("give a name".to_owned());
    }
    let parts = [("{engine}", engine.name())];
    let done = format!("Created {name}.");
    if kind == Kind::Networks {
        let internal = match internal.trim() {
            "" | "n" | "no" => false,
            "y" | "yes" => true,
            _ => return Err("internal: y or n".to_owned()),
        };
        post(
            address(SERVER_NETWORK_CREATE_PATH, server, &parts)?,
            &ServerNetworkRequest { name, internal },
            done,
        )
    } else {
        post(
            address(SERVER_VOLUME_CREATE_PATH, server, &parts)?,
            &ServerVolumeRequest { name },
            done,
        )
    }
}

fn item_name(name: &str) -> Result<ServerItemName, String> {
    parse(name.trim(), "name").map_err(|failure| failure.message)
}

pub(super) const fn item_path(kind: Kind) -> &'static str {
    match kind {
        Kind::Configs => SERVER_CONFIG_PATH,
        _ => SERVER_SECRET_PATH,
    }
}

/// Sets the value of a secret or config.
pub(super) fn set_item(
    server: &ServerRef,
    kind: Kind,
    name: &str,
    value: &SecretString,
) -> Result<Action, String> {
    let name = item_name(name)?;
    if value.expose_secret().is_empty() {
        return Err("give a value".to_owned());
    }
    let path = address(item_path(kind), server, &[("{name}", name.as_str())])?;
    Ok(Action::new(
        Verb::PutItem(value.clone()),
        path,
        format!("Set {name}."),
    ))
}

pub(super) fn reveal_config(server: &ServerRef, name: &str) -> Result<Action, String> {
    let name = item_name(name)?;
    let path = address(SERVER_CONFIG_PATH, server, &[("{name}", name.as_str())])?;
    Ok(Action::new(
        Verb::RevealConfig(name.to_string()),
        path,
        String::new(),
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn server() -> ServerRef {
        ServerRef {
            id: "0190b0e0-0000-7000-8000-000000000001".to_owned(),
            name: "main".to_owned(),
        }
    }

    fn body(action: &Action) -> &serde_json::Value {
        match &action.verb {
            Verb::Post(body) => body,
            other => panic!("no body: {other:?}"),
        }
    }

    #[test]
    fn only_a_start_is_sent_without_asking() {
        for (action, asks) in [
            (ContainerActionName::Start, false),
            (ContainerActionName::Stop, true),
            (ContainerActionName::Restart, true),
        ] {
            let (question, _) = power(&server(), Engine::Docker, false, "web", action).unwrap();
            assert_eq!(question.is_some(), asks);
        }
        let (question, _) = service(&server(), "nginx", ServiceActionName::Disable).unwrap();
        assert_eq!(question.as_deref(), Some("Disable nginx?"));
    }

    #[test]
    fn a_name_that_would_leave_its_path_is_refused() {
        for name in ["../x", "a/b", "a?b", "a#b", "", "-x", "a b", "a%2f"] {
            assert!(
                remove(&server(), Engine::Podman, Kind::Containers, name, "id").is_err(),
                "{name}"
            );
            assert!(log_path(&server(), None, name).is_err(), "{name}");
            assert!(set_item(&server(), Kind::Secrets, name, &"v".into()).is_err());
        }
    }

    #[test]
    fn an_image_without_a_name_is_removed_by_id() {
        let (_, action) = remove(
            &server(),
            Engine::Podman,
            Kind::Images,
            "<none>:<none>",
            "abc",
        )
        .unwrap();
        assert_eq!(body(&action)["image"], "abc");
        let (_, action) =
            remove(&server(), Engine::Podman, Kind::Images, "nginx:1", "abc").unwrap();
        assert_eq!(body(&action)["image"], "nginx:1");
    }

    #[test]
    fn a_network_is_internal_only_when_said() {
        let network = |internal| create(&server(), Engine::Podman, Kind::Networks, "n", internal);
        assert_eq!(body(&network("").unwrap())["internal"], false);
        assert_eq!(body(&network("y").unwrap())["internal"], true);
        assert!(network("maybe").is_err());
        assert!(create(&server(), Engine::Podman, Kind::Volumes, " ", "").is_err());
    }

    #[test]
    fn a_secret_value_is_not_in_the_debug_output() {
        let action = set_item(&server(), Kind::Secrets, "key", &"s3cret".into()).unwrap();
        assert!(!format!("{action:?}").contains("s3cret"));
        assert!(action.path.ends_with("/secrets/key"), "{}", action.path);
    }

    #[test]
    fn the_engine_is_chosen_only_where_it_matters() {
        assert_eq!(Kind::Pods.engine(Engine::Docker), Some(Engine::Podman));
        assert_eq!(Kind::Images.engine(Engine::Docker), Some(Engine::Docker));
        assert_eq!(Kind::Secrets.engine(Engine::Docker), None);
        assert_eq!(Kind::Configs.step(1), Kind::Containers);
    }
}
