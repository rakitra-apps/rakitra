//! The server management level (ADR 0048) and what is listed of the engines
//! of a server (ADR 0050).
//!
//! The level is read from its file on every request. Docker is listed with
//! `--format` templates, Podman as JSON: its templates differ between the
//! versions 3.4 to 6.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read as _};
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rakitra_core::{AppName, ManagementLevel, ManagementState};
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{
    InventoryItem, InventorySource, MAX_INVENTORY_BYTES, MAX_INVENTORY_ITEMS, ResourceKind,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::containers::{self, Places, keeper_unit_name};
use crate::manager::Init;
use crate::runner::{Line, OutputLimits, PODMAN, Runner, SYSTEMCTL, SystemCommand};
use crate::system::{Failure, System, blocking, user_name, write_atomic};
use crate::{docker, users};

/// How much output of one listing is read.
const OUTPUT: OutputLimits = OutputLimits {
    total: 512 * 1024,
    line: 64 * 1024,
};

/// How long one listing may take.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// The memory of the listing of an app's Podman.
const APP_MEMORY: u64 = 256 << 20;

/// The most bytes kept of one text an engine prints.
const MAX_TEXT: usize = 256;

/// The longest level file read.
const MAX_LEVEL_FILE: u64 = 64;

/// The label of the containers and networks Rakitra makes.
const APP_LABEL: &str = "io.rakitra.app";

/// The label of the containers of a release.
const RELEASE_LABEL: &str = "io.rakitra.release";

/// The name Rakitra's containers, volumes and networks start with.
const NAME_PREFIX: &str = "rakitra-";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |age| age.as_secs())
}

/// The level of the server. A file that is missing, unreadable, malformed,
/// or not the helper's own and closed to other writers means `off`.
pub(crate) async fn state<R: Runner>(system: &System<R>) -> ManagementState {
    let path = system.paths.level.clone();
    let owner = system.helper_uid;
    let text = blocking(move || {
        let read = || -> std::io::Result<String> {
            let file = std::fs::File::open(&path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.uid() != owner || metadata.mode() & 0o022 != 0 {
                return Err(std::io::Error::from(ErrorKind::PermissionDenied));
            }
            let mut text = String::new();
            file.take(MAX_LEVEL_FILE).read_to_string(&mut text)?;
            Ok(text)
        };
        read().map_err(|error| Failure::io("reading", &path, &error))
    })
    .await
    .unwrap_or_default();
    ManagementState::from_text(&text).at(now())
}

fn answer_of(state: ManagementState) -> HelperResponse {
    HelperResponse::ServerManagement {
        level: state.level,
        full_until: state.full_until,
    }
}

/// Answers with the level.
pub(crate) async fn level<R: Runner>(system: &System<R>) -> HelperResponse {
    answer_of(state(system).await)
}

/// Lowers the level to `wanted`. A level above the current one is refused.
pub(crate) async fn lower<R: Runner>(
    system: &System<R>,
    wanted: ManagementLevel,
) -> Result<HelperResponse, Failure> {
    let current = state(system).await;
    if wanted > current.level {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "raising the level takes root on the server",
        ));
    }
    if wanted == current.level {
        return Ok(answer_of(current));
    }
    let lowered = ManagementState::of(wanted);
    let path = system.paths.level.clone();
    blocking(move || match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => write_atomic(
            dir,
            &name.to_string_lossy(),
            lowered.to_line().as_bytes(),
            0o644,
        ),
        _ => Err(Failure::new(
            HelperFailure::Io,
            "the level file has no path",
        )),
    })
    .await?;
    Ok(answer_of(lowered))
}

/// Answers with one page of `kind` of `source`, from the `view` level up.
pub(crate) async fn list<R: Runner>(
    system: &System<R>,
    source: &InventorySource,
    kind: ResourceKind,
    offset: u32,
) -> Result<HelperResponse, Failure> {
    if state(system).await.level < ManagementLevel::View {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "listing resources takes the view level",
        ));
    }
    let mut items = match source {
        InventorySource::Docker => docker_list(system, kind).await?,
        InventorySource::Podman => {
            require(&system.paths.podman, "Podman")?;
            let command = SystemCommand::new(PODMAN, podman_args(kind)).with_timeout(TIME_LIMIT);
            podman_items(kind, &read(system, &command).await?, false)?
        }
        InventorySource::App { app } => app_list(system, app, kind).await?,
    };
    items.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));
    Ok(page(items, offset))
}

pub(crate) fn require(program: &std::path::Path, engine: &str) -> Result<(), Failure> {
    if program.is_file() {
        Ok(())
    } else {
        Err(Failure::new(
            HelperFailure::NotInstalled,
            format!("{engine} is not installed"),
        ))
    }
}

/// What `command` prints, whole or not at all.
pub(crate) async fn read<R: Runner>(
    system: &System<R>,
    command: &SystemCommand,
) -> Result<Vec<u8>, Failure> {
    let mut output = Vec::new();
    let mut whole = true;
    system
        .runner
        .read_lines(command, OUTPUT, |line| match line {
            Line::Whole(bytes) if output.len().saturating_add(bytes.len()) < OUTPUT.total / 2 => {
                output.extend_from_slice(bytes);
                output.push(b'\n');
                ControlFlow::Continue(())
            }
            _ => {
                whole = false;
                ControlFlow::Break(())
            }
        })
        .await
        .map_err(|error| Failure::run("listing resources", &error))?;
    if whole {
        Ok(output)
    } else {
        Err(Failure::new(
            HelperFailure::TooLarge,
            "the list is too large to read",
        ))
    }
}

/// The containers, images and so on of the rootless Podman of `app`.
async fn app_list<R: Runner>(
    system: &System<R>,
    app: &AppName,
    kind: ResourceKind,
) -> Result<Vec<InventoryItem>, Failure> {
    users::require_ours(system, app).await?;
    require(&system.paths.podman, "Podman")?;
    if system.init != Init::Systemd {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            "listing an app's containers needs systemd",
        ));
    }
    // Without the keeper the app runs nothing, and a `podman` started now
    // would leave a pause process that dies with this run.
    let active = SystemCommand::new(SYSTEMCTL, ["is-active", "--quiet", &keeper_unit_name(app)]);
    let places = Places::of(system, app);
    if system.runner.run(&active).await.is_err() {
        return Ok(Vec::new());
    }
    let version = containers::systemd_version(system).await?;
    let command = containers::transient(
        &user_name(app),
        &places,
        version,
        &format!("rakitra-inventory-{app}.service"),
        &podman_args(kind),
        APP_MEMORY,
        TIME_LIMIT,
    );
    podman_items(kind, &read(system, &command).await?, true)
}

fn podman_args(kind: ResourceKind) -> Vec<&'static str> {
    let json = "--format=json";
    match kind {
        ResourceKind::Containers => vec!["ps", "--all", "--no-trunc", json],
        ResourceKind::Pods => vec!["pod", "ps", "--no-trunc", json],
        ResourceKind::Images => vec!["images", "--no-trunc", json],
        ResourceKind::Volumes => vec!["volume", "ls", json],
        ResourceKind::Networks => vec!["network", "ls", json],
        // Before Podman 6, `system df` has no JSON.
        ResourceKind::DiskUse => vec![
            "system",
            "df",
            "--format={{.Type}}|{{.Total}}|{{.Active}}|{{.Size}}|{{.Reclaimable}}",
        ],
    }
}

fn docker_args(kind: ResourceKind) -> Option<Vec<&'static str>> {
    Some(match kind {
        ResourceKind::Containers => vec![
            "ps",
            "--all",
            "--no-trunc",
            "--format={{.ID}}\t{{.Names}}\t{{.Image}}\t{{.State}}\t{{.Status}}\t{{.Ports}}\t{{.Label \"io.rakitra.app\"}}{{.Label \"io.rakitra.release\"}}",
        ],
        ResourceKind::Pods => return None,
        ResourceKind::Images => vec![
            "images",
            "--no-trunc",
            "--format={{.ID}}\t{{.Repository}}\t{{.Tag}}\t{{.Size}}",
        ],
        ResourceKind::Volumes => vec![
            "volume",
            "ls",
            "--format={{.Name}}\t{{.Driver}}\t{{.Label \"io.rakitra.app\"}}",
        ],
        ResourceKind::Networks => vec![
            "network",
            "ls",
            "--no-trunc",
            "--format={{.ID}}\t{{.Name}}\t{{.Driver}}\t{{.Label \"io.rakitra.app\"}}",
        ],
        ResourceKind::DiskUse => vec![
            "system",
            "df",
            "--format={{.Type}}\t{{.TotalCount}}\t{{.Active}}\t{{.Size}}\t{{.Reclaimable}}",
        ],
    })
}

async fn docker_list<R: Runner>(
    system: &System<R>,
    kind: ResourceKind,
) -> Result<Vec<InventoryItem>, Failure> {
    require(&system.paths.docker, "Docker")?;
    let Some(args) = docker_args(kind) else {
        return Ok(Vec::new());
    };
    let command = docker::docker(&args).with_timeout(TIME_LIMIT);
    let output = read(system, &command).await?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| docker_item(kind, line))
        .collect())
}

/// The entry of one line Docker prints; a line of another shape is none.
fn docker_item(kind: ResourceKind, line: &str) -> Option<InventoryItem> {
    let mut fields = line.split('\t');
    let mut next = || fields.next().map(clean);
    Some(match kind {
        ResourceKind::Containers => {
            let (id, name, image) = (next()?, next()?, next()?);
            let (state, status, ports, label) = (next()?, next()?, next()?, next()?);
            InventoryItem::Container {
                rakitra: !label.is_empty(),
                id,
                name,
                image,
                state,
                status,
                ports,
            }
        }
        ResourceKind::Pods => return None,
        ResourceKind::Images => {
            let (id, repository, tag, size) = (next()?, next()?, next()?, next()?);
            let name = if repository == "<none>" {
                repository
            } else {
                format!("{repository}:{tag}")
            };
            InventoryItem::Image { id, name, size }
        }
        ResourceKind::Volumes => {
            let (name, driver, label) = (next()?, next()?, next()?);
            InventoryItem::Volume {
                rakitra: !label.is_empty() || name.starts_with(NAME_PREFIX),
                name,
                driver,
            }
        }
        ResourceKind::Networks => {
            let (id, name, driver, label) = (next()?, next()?, next()?, next()?);
            InventoryItem::Network {
                rakitra: !label.is_empty() || name.starts_with(NAME_PREFIX),
                id,
                name,
                driver,
            }
        }
        ResourceKind::DiskUse => disk_use(next)?,
    })
}

fn disk_use(mut next: impl FnMut() -> Option<String>) -> Option<InventoryItem> {
    let kind = next()?;
    let total = next()?.parse().ok()?;
    let active = next()?.parse().ok()?;
    Some(InventoryItem::DiskUse {
        kind,
        total,
        active,
        size: next()?,
        reclaimable: next()?,
    })
}

type Labels = Option<BTreeMap<String, String>>;

#[derive(Deserialize)]
struct PodmanContainer {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Names", default)]
    names: Option<Vec<String>>,
    #[serde(rename = "Image", default)]
    image: String,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "Ports", default)]
    ports: Option<Vec<PodmanPort>>,
    #[serde(rename = "Labels", default)]
    labels: Labels,
    #[serde(rename = "IsInfra", default)]
    infra: bool,
}

/// A published port: Podman 4 renamed the fields of 3.4.
#[derive(Deserialize)]
struct PodmanPort {
    #[serde(alias = "hostIP", default)]
    host_ip: String,
    #[serde(alias = "hostPort", default)]
    host_port: u16,
    #[serde(alias = "containerPort", default)]
    container_port: u16,
    #[serde(default)]
    protocol: String,
}

#[derive(Deserialize)]
struct PodmanPod {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "InfraId", default)]
    infra: String,
    #[serde(rename = "Containers", default)]
    containers: Option<Vec<PodmanMember>>,
}

#[derive(Deserialize)]
struct PodmanMember {
    #[serde(rename = "Id", default)]
    id: String,
}

#[derive(Deserialize)]
struct PodmanImage {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Names", default)]
    names: Option<Vec<String>>,
    #[serde(rename = "Size", default)]
    size: u64,
}

#[derive(Deserialize)]
struct PodmanVolume {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Driver", default)]
    driver: String,
    #[serde(rename = "Labels", default)]
    labels: Labels,
}

/// A network: Podman 3.4 prints its CNI configuration instead.
#[derive(Deserialize)]
struct PodmanNetwork {
    #[serde(alias = "Name")]
    name: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    driver: String,
    #[serde(alias = "Labels", default)]
    labels: Labels,
    #[serde(rename = "Plugins", default)]
    plugins: Option<Vec<CniPlugin>>,
}

#[derive(Deserialize)]
struct CniPlugin {
    #[serde(rename = "type", default)]
    kind: String,
}

fn parse<T: DeserializeOwned>(output: &[u8]) -> Result<Vec<T>, Failure> {
    // An empty list is `[]`, or `null` in some versions.
    serde_json::from_slice::<Option<Vec<T>>>(output)
        .map(Option::unwrap_or_default)
        .map_err(|error| {
            Failure::new(
                HelperFailure::CommandFailed,
                format!("Podman's list cannot be read: line {}", error.line()),
            )
        })
}

fn made_by_rakitra(labels: Option<&BTreeMap<String, String>>) -> bool {
    labels
        .is_some_and(|labels| labels.contains_key(APP_LABEL) || labels.contains_key(RELEASE_LABEL))
}

/// The entries of what Podman prints for `kind`. Everything of an app's own
/// Podman (`own`) was made by Rakitra.
fn podman_items(
    kind: ResourceKind,
    output: &[u8],
    own: bool,
) -> Result<Vec<InventoryItem>, Failure> {
    let items = match kind {
        ResourceKind::Containers => parse::<PodmanContainer>(output)?
            .into_iter()
            // A pod's infra container is the pod's business.
            .filter(|container| !container.infra)
            .map(|container| InventoryItem::Container {
                rakitra: own || made_by_rakitra(container.labels.as_ref()),
                id: clean(&container.id),
                name: clean(
                    container
                        .names
                        .iter()
                        .flatten()
                        .next()
                        .map_or("", |name| name),
                ),
                image: clean(&container.image),
                state: clean(&container.state),
                status: clean(&container.status),
                ports: ports(container.ports.as_deref().unwrap_or_default()),
            })
            .collect(),
        ResourceKind::Pods => parse::<PodmanPod>(output)?
            .into_iter()
            .map(|pod| {
                let services = pod
                    .containers
                    .iter()
                    .flatten()
                    .filter(|member| member.id != pod.infra)
                    .count();
                InventoryItem::Pod {
                    id: clean(&pod.id),
                    name: clean(&pod.name),
                    status: clean(&pod.status),
                    containers: u32::try_from(services).unwrap_or(u32::MAX),
                }
            })
            .collect(),
        ResourceKind::Images => parse::<PodmanImage>(output)?
            .into_iter()
            .flat_map(|image| {
                let (id, size) = (clean(&image.id), bytes(image.size));
                let mut names = image.names.unwrap_or_default();
                if names.is_empty() {
                    names.push("<none>".to_owned());
                }
                names.into_iter().map(move |name| InventoryItem::Image {
                    id: id.clone(),
                    name: clean(&name),
                    size: size.clone(),
                })
            })
            .collect(),
        ResourceKind::Volumes => parse::<PodmanVolume>(output)?
            .into_iter()
            .map(|volume| InventoryItem::Volume {
                rakitra: own
                    || made_by_rakitra(volume.labels.as_ref())
                    || volume.name.starts_with(NAME_PREFIX),
                name: clean(&volume.name),
                driver: clean(&volume.driver),
            })
            .collect(),
        ResourceKind::Networks => parse::<PodmanNetwork>(output)?
            .into_iter()
            .map(|network| {
                let driver = if network.driver.is_empty() {
                    network
                        .plugins
                        .iter()
                        .flatten()
                        .next()
                        .map_or("", |plugin| &plugin.kind)
                } else {
                    &network.driver
                };
                InventoryItem::Network {
                    rakitra: own
                        || made_by_rakitra(network.labels.as_ref())
                        || network.name.starts_with(NAME_PREFIX),
                    driver: clean(driver),
                    id: clean(&network.id),
                    name: clean(&network.name),
                }
            })
            .collect(),
        ResourceKind::DiskUse => String::from_utf8_lossy(output)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('|').map(clean);
                disk_use(|| fields.next())
            })
            .collect(),
    };
    Ok(items)
}

/// `127.0.0.1:8080->80/tcp`, joined with commas.
fn ports(ports: &[PodmanPort]) -> String {
    let words: Vec<String> = ports
        .iter()
        .map(|port| {
            format!(
                "{}:{}->{}/{}",
                port.host_ip, port.host_port, port.container_port, port.protocol
            )
        })
        .collect();
    clean(&words.join(", "))
}

/// A size as the engines write it, in decimal units with two places.
fn bytes(size: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")];
    UNITS.iter().find(|(unit, _)| size >= *unit).map_or_else(
        || format!("{size} B"),
        |(unit, name)| {
            let whole = size.checked_div(*unit).unwrap_or_default();
            let hundredths = size
                .checked_rem(*unit)
                .and_then(|rest| rest.checked_div(unit / 100))
                .unwrap_or_default();
            format!("{whole}.{hundredths:02} {name}")
        },
    )
}

/// `text` without control characters, at most [`MAX_TEXT`] bytes of it.
pub(crate) fn clean(text: &str) -> String {
    let mut clean = String::new();
    for character in text.trim().chars().filter(|c| !c.is_control()) {
        if clean.len().saturating_add(character.len_utf8()) > MAX_TEXT {
            break;
        }
        clean.push(character);
    }
    clean
}

fn sort_key(item: &InventoryItem) -> (&str, &str) {
    match item {
        InventoryItem::Container { name, id, .. }
        | InventoryItem::Pod { name, id, .. }
        | InventoryItem::Image { name, id, .. }
        | InventoryItem::Network { name, id, .. } => (name, id),
        InventoryItem::Volume { name, .. } => (name, ""),
        InventoryItem::DiskUse { kind, .. } => (kind, ""),
    }
}

/// The entries from `offset` on that fit one answer.
fn page(items: Vec<InventoryItem>, offset: u32) -> HelperResponse {
    let total = items.len();
    let start = usize::try_from(offset).map_or(total, |offset| offset.min(total));
    let mut size = 0_usize;
    let page: Vec<InventoryItem> = items
        .into_iter()
        .skip(start)
        .take(MAX_INVENTORY_ITEMS)
        .take_while(|item| {
            let item = serde_json::to_vec(item).map_or(MAX_INVENTORY_BYTES, |json| json.len());
            size = size.saturating_add(item).saturating_add(1);
            size <= MAX_INVENTORY_BYTES
        })
        .collect();
    let end = start.saturating_add(page.len());
    let next = (end < total && !page.is_empty())
        .then(|| u32::try_from(end).ok())
        .flatten();
    HelperResponse::Inventory { items: page, next }
}

#[cfg(test)]
#[path = "inventory/tests.rs"]
mod tests;
