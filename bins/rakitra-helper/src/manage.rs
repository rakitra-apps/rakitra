//! Containers and pods of the server: inspect, usage, logs and actions
//! (ADR 0048, ADR 0050).
//!
//! Every operation inspects first and acts on the ID the engine answered
//! with, so what was checked is what runs. What cannot be read counts as
//! refused.

mod create;
mod images;
mod items;
mod resources;
mod services;
mod terminal;

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::ops::ControlFlow;
use std::time::Duration;

use rakitra_core::ManagementLevel;
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{
    ActionTarget, ContainerAction, ContainerDetail, ContainerLogLine, ContainerUsage, Engine,
    MAX_CONTAINER_LOG_LINES, MAX_INVENTORY_BYTES, ResourceName,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::docker;
use crate::inventory::{clean, read, require, state};
use crate::manager::Init;
use crate::runner::{Line, OutputLimits, PODMAN, Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System};

/// How long one command of an engine may take.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// How much log output is read, and how much of one line.
const LOG_OUTPUT: OutputLimits = OutputLimits {
    total: 4 * 1024 * 1024,
    line: 4 * 1024,
};

/// The most bytes of one log message.
const MAX_MESSAGE: usize = 2 * 1024;

/// The most containers of a pod that is acted on.
const MAX_POD_CONTAINERS: usize = 32;

/// The most entries of each list of a container's detail, which keeps it
/// within one answer.
const MAX_PORTS: usize = 32;
const MAX_MOUNTS: usize = 32;
const MAX_NETWORKS: usize = 16;
const MAX_ENV_NAMES: usize = 64;
const MAX_ENV_NAME: usize = 128;
const MAX_REASONS: usize = 16;

/// The labels of what Rakitra makes, and the start of its names.
const OWN_LABELS: [&str; 2] = ["io.rakitra.app", "io.rakitra.release"];
const NAME_PREFIX: &str = "rakitra-";

/// Where the system keeps the programs run as root.
const ROOT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The server's own Podman. It sets up networks itself, with programs such as
/// `iptables` or `nsenter` that `netavark` and CNI find in `PATH`; without one,
/// Podman 3 does not even list. No variable of a container may be named `PATH`.
pub(crate) fn podman(args: &[&str]) -> SystemCommand {
    SystemCommand::new(PODMAN, args.iter().copied()).with_env("PATH", ROOT_PATH)
}

/// `command` as it must run to start, stop or remove containers.
///
/// Root's Podman does that work in its own process, so it would inherit the
/// sandbox of the helper's unit: no container can set its host name in it, and
/// a stop never returns. On systemd it runs in a unit of its own instead. Only
/// Podman is moved, and never a command that carries a variable of a
/// container, which the unit would not get.
pub(crate) fn unsandboxed<R>(system: &System<R>, command: SystemCommand) -> SystemCommand {
    if command.program != PODMAN || system.init != Init::Systemd {
        return command;
    }
    let mut args = vec![
        "--quiet".into(),
        "--wait".into(),
        "--pipe".into(),
        "--collect".into(),
        // The client alone is killed when it takes too long.
        // The monitor of a started container stays in this unit and has to
        // outlive `podman` itself.
        "--property=KillMode=process".into(),
        format!("--property=RuntimeMaxSec={}", TIME_LIMIT.as_secs()).into(),
        format!("--setenv=PATH={ROOT_PATH}").into(),
        "--".into(),
        OsString::from(PODMAN),
    ];
    args.extend(command.args);
    SystemCommand::new(SYSTEMD_RUN, args).with_timeout(TIME_LIMIT)
}

fn command(engine: Engine, args: &[&str]) -> SystemCommand {
    match engine {
        Engine::Docker => docker::docker(args),
        Engine::Podman => podman(args),
    }
    .with_timeout(TIME_LIMIT)
}

/// The level, at least `wanted`, and `engine` installed.
async fn allow<R: Runner>(
    system: &System<R>,
    engine: Engine,
    wanted: ManagementLevel,
) -> Result<ManagementLevel, Failure> {
    let level = state(system).await.level;
    if level < wanted {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "the server management level does not allow it",
        ));
    }
    match engine {
        Engine::Docker => require(&system.paths.docker, "Docker")?,
        Engine::Podman => require(&system.paths.podman, "Podman")?,
    }
    Ok(level)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Inspect {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Image")]
    image: String,
    #[serde(rename = "Created")]
    created: String,
    #[serde(rename = "State")]
    state: InspectState,
    #[serde(rename = "Config")]
    config: InspectConfig,
    #[serde(rename = "HostConfig")]
    host: HostConfig,
    #[serde(rename = "Mounts")]
    mounts: Option<Vec<Mount>>,
    #[serde(rename = "NetworkSettings")]
    network: NetworkSettings,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InspectState {
    #[serde(rename = "Status")]
    status: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InspectConfig {
    #[serde(rename = "Image")]
    image: String,
    #[serde(rename = "Env")]
    env: Option<Vec<String>>,
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HostConfig {
    #[serde(rename = "Privileged")]
    privileged: bool,
    #[serde(rename = "CapAdd")]
    cap_add: Option<Vec<String>>,
    #[serde(rename = "Devices")]
    devices: Option<Vec<Value>>,
    #[serde(rename = "DeviceCgroupRules")]
    device_rules: Option<Vec<Value>>,
    #[serde(rename = "DeviceRequests")]
    device_requests: Option<Vec<Value>>,
    #[serde(rename = "NetworkMode")]
    network_mode: String,
    #[serde(rename = "PidMode")]
    pid_mode: String,
    #[serde(rename = "IpcMode")]
    ipc_mode: String,
    #[serde(rename = "UTSMode")]
    uts_mode: String,
    #[serde(rename = "UsernsMode")]
    userns_mode: String,
    #[serde(rename = "CgroupnsMode")]
    cgroupns_mode: String,
    #[serde(rename = "CgroupMode")]
    cgroup_mode: String,
    #[serde(rename = "SecurityOpt")]
    security_opt: Option<Vec<String>>,
    #[serde(rename = "VolumesFrom")]
    volumes_from: Option<Vec<String>>,
    #[serde(rename = "PublishAllPorts")]
    publish_all: bool,
    #[serde(rename = "PortBindings")]
    ports: Option<BTreeMap<String, Option<Vec<Binding>>>>,
    #[serde(rename = "RestartPolicy")]
    restart: RestartPolicy,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Binding {
    #[serde(rename = "HostIp")]
    host_ip: String,
    #[serde(rename = "HostPort")]
    host_port: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RestartPolicy {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Mount {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Destination")]
    destination: String,
    #[serde(rename = "RW")]
    writable: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NetworkSettings {
    #[serde(rename = "Networks")]
    networks: Option<BTreeMap<String, Value>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Volume {
    #[serde(rename = "Driver")]
    driver: String,
    #[serde(rename = "Options")]
    options: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct Pod {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Containers", default)]
    containers: Option<Vec<PodMember>>,
}

#[derive(Deserialize)]
struct PodMember {
    #[serde(rename = "Id")]
    id: String,
}

/// The one object `args` answers with, printed alone or in an array.
async fn one<T: DeserializeOwned, R: Runner>(
    system: &System<R>,
    engine: Engine,
    args: &[&str],
) -> Result<T, Failure> {
    let output = read(system, &command(engine, args))
        .await
        .map_err(|failure| match failure.reason {
            HelperFailure::CommandFailed => Failure::new(HelperFailure::NotFound, failure.detail),
            _ => failure,
        })?;
    let unreadable = || {
        Failure::new(
            HelperFailure::CommandFailed,
            "what the engine says cannot be read",
        )
    };
    let value: Value = serde_json::from_slice(&output).map_err(|_| unreadable())?;
    let value = match value {
        Value::Array(mut all) if all.len() == 1 => all.pop().ok_or_else(unreadable)?,
        value => value,
    };
    serde_json::from_value(value).map_err(|_| unreadable())
}

async fn container<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &str,
) -> Result<Inspect, Failure> {
    let inspect: Inspect = one(system, engine, &["container", "inspect", name]).await?;
    // The ID goes back to the engine as an argument.
    inspect
        .id
        .parse::<ResourceName>()
        .map_err(|_| Failure::new(HelperFailure::CommandFailed, "the engine gave no usable ID"))?;
    Ok(inspect)
}

fn made_by_rakitra(inspect: &Inspect) -> bool {
    inspect
        .name
        .trim_start_matches('/')
        .starts_with(NAME_PREFIX)
        || inspect
            .config
            .labels
            .as_ref()
            .is_some_and(|labels| OWN_LABELS.iter().any(|label| labels.contains_key(*label)))
}

/// Whether a namespace mode is the container's own.
fn own_namespace(mode: &str) -> bool {
    matches!(
        mode,
        "" | "private" | "shareable" | "none" | "bridge" | "slirp4netns" | "pasta" | "default"
    )
}

type Namespace = (&'static str, fn(&HostConfig) -> &str);

const NAMESPACES: [Namespace; 6] = [
    ("network", |host| &host.network_mode),
    ("PID", |host| &host.pid_mode),
    ("IPC", |host| &host.ipc_mode),
    ("UTS", |host| &host.uts_mode),
    ("user", |host| &host.userns_mode),
    ("cgroup", |host| {
        if host.cgroupns_mode.is_empty() {
            &host.cgroup_mode
        } else {
            &host.cgroupns_mode
        }
    }),
];

/// How `inspect` reaches the host, one reason for each way.
async fn host_access<R: Runner>(
    system: &System<R>,
    engine: Engine,
    inspect: &Inspect,
) -> Result<Vec<String>, Failure> {
    let host = &inspect.host;
    let mut reasons = Vec::new();
    let mut add = |reason: String| reasons.push(clean(&reason));
    let any = |list: &Option<Vec<Value>>| list.as_ref().is_some_and(|list| !list.is_empty());
    if host.privileged {
        add("privileged".to_owned());
    }
    for capability in host.cap_add.iter().flatten() {
        add(format!("capability {capability}"));
    }
    if any(&host.devices) || any(&host.device_rules) || any(&host.device_requests) {
        add("host devices".to_owned());
    }
    for option in host.security_opt.iter().flatten() {
        if !option.starts_with("no-new-privileges") {
            add(format!("security option {option}"));
        }
    }
    if host
        .volumes_from
        .as_ref()
        .is_some_and(|all| !all.is_empty())
    {
        add("volumes of another container".to_owned());
    }
    for (what, mode) in NAMESPACES {
        let mode = mode(host);
        if let Some(other) = mode.strip_prefix("container:") {
            // A pod's containers share the namespaces of one of them.
            let target = match other.parse::<ResourceName>() {
                Ok(other) => container(system, engine, other.as_str()).await.ok(),
                Err(_) => None,
            };
            let mode_of = NAMESPACES.iter().find(|(kind, _)| *kind == what);
            let own = target
                .zip(mode_of)
                .is_some_and(|(target, (_, mode))| own_namespace(mode(&target.host)));
            if !own {
                add(format!("{what} namespace of another container"));
            }
        } else if !own_namespace(mode) && !is_user_network(what, mode) {
            add(format!("{what} namespace {mode}"));
        }
    }
    if host.publish_all {
        add("every port published".to_owned());
    }
    for binding in host
        .ports
        .iter()
        .flat_map(BTreeMap::values)
        .flatten()
        .flatten()
    {
        if binding.host_ip != "127.0.0.1" {
            add(format!(
                "port {} published beyond 127.0.0.1",
                binding.host_port
            ));
        }
    }
    for mount in inspect.mounts.iter().flatten() {
        match mount.kind.as_str() {
            "tmpfs" => {}
            "volume" => {
                if !plain_volume(system, engine, &mount.name).await {
                    add(format!("volume {} with a driver or options", mount.name));
                }
            }
            // Its own secrets and configs are no host access (ADR 0052).
            "bind"
                if items::is_own_mount(
                    system,
                    &inspect.name,
                    &mount.source,
                    &mount.destination,
                    mount.writable,
                ) => {}
            "bind" => add(format!("host path {}", mount.source)),
            other => add(format!("mount of type {other}")),
        }
    }
    reasons.truncate(MAX_REASONS);
    Ok(reasons)
}

/// Whether `mode` names a network of the engine, which is no namespace of
/// the host: `host` and `ns:` paths are.
fn is_user_network(what: &str, mode: &str) -> bool {
    what == "network" && mode != "host" && mode.parse::<ResourceName>().is_ok()
}

/// Whether the volume is one of the local driver with no options, which
/// cannot point at a host path.
async fn plain_volume<R: Runner>(system: &System<R>, engine: Engine, name: &str) -> bool {
    let Ok(name) = name.parse::<ResourceName>() else {
        return false;
    };
    one::<Volume, R>(system, engine, &["volume", "inspect", name.as_str()])
        .await
        .is_ok_and(|volume| {
            volume.driver == "local" && volume.options.is_none_or(|options| options.is_empty())
        })
}

fn limited(items: impl Iterator<Item = String>, most: usize) -> Vec<String> {
    items.take(most).map(|item| clean(&item)).collect()
}

/// Answers with the chosen fields of a container.
pub(crate) async fn inspect<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::View).await?;
    let found = container(system, engine, name.as_str()).await?;
    let host_access = host_access(system, engine, &found).await?;
    let ports = found
        .host
        .ports
        .iter()
        .flatten()
        .flat_map(|(port, bindings)| {
            bindings
                .iter()
                .flatten()
                .map(move |binding| format!("{}:{}->{port}", binding.host_ip, binding.host_port))
        });
    let mounts = found.mounts.iter().flatten().map(|mount| {
        let from = if mount.kind == "volume" {
            &mount.name
        } else {
            &mount.source
        };
        format!("{} {from}:{}", mount.kind, mount.destination)
    });
    let env_names = found.config.env.iter().flatten().map(|entry| {
        let name = entry
            .split_once('=')
            .map_or(entry.as_str(), |(name, _)| name);
        name.chars().take(MAX_ENV_NAME).collect()
    });
    let image = if found.config.image.is_empty() {
        &found.image
    } else {
        &found.config.image
    };
    Ok(HelperResponse::Inspected {
        container: Box::new(ContainerDetail {
            rakitra: made_by_rakitra(&found),
            id: clean(&found.id),
            name: clean(found.name.trim_start_matches('/')),
            image: clean(image),
            state: clean(&found.state.status),
            created: clean(&found.created),
            restart_policy: clean(&found.host.restart.name),
            ports: limited(ports, MAX_PORTS),
            mounts: limited(mounts, MAX_MOUNTS),
            networks: limited(
                found
                    .network
                    .networks
                    .iter()
                    .flat_map(BTreeMap::keys)
                    .cloned(),
                MAX_NETWORKS,
            ),
            env_names: limited(env_names, MAX_ENV_NAMES),
            host_access,
        }),
    })
}

/// The containers `target` named `name` stands for, and the ID to act on.
async fn members<R: Runner>(
    system: &System<R>,
    engine: Engine,
    target: ActionTarget,
    name: &ResourceName,
) -> Result<(String, Vec<Inspect>), Failure> {
    match target {
        ActionTarget::Container => {
            let found = container(system, engine, name.as_str()).await?;
            Ok((found.id.clone(), vec![found]))
        }
        ActionTarget::Pod => {
            if engine != Engine::Podman {
                return Err(Failure::new(HelperFailure::NotFound, "Docker has no pods"));
            }
            let pod: Pod = one(system, engine, &["pod", "inspect", name.as_str()]).await?;
            if pod.name.starts_with(NAME_PREFIX) {
                return Err(protected());
            }
            let ids = pod.containers.unwrap_or_default();
            if ids.len() > MAX_POD_CONTAINERS {
                return Err(Failure::new(
                    HelperFailure::TooLarge,
                    "the pod has too many containers",
                ));
            }
            let mut found = Vec::with_capacity(ids.len());
            for member in ids {
                let id: ResourceName = member.id.parse().map_err(|_| {
                    Failure::new(HelperFailure::CommandFailed, "the engine gave no usable ID")
                })?;
                found.push(container(system, engine, id.as_str()).await?);
            }
            let id: ResourceName = pod.id.parse().map_err(|_| {
                Failure::new(HelperFailure::CommandFailed, "the engine gave no usable ID")
            })?;
            Ok((id.to_string(), found))
        }
    }
}

fn protected() -> Failure {
    Failure::new(HelperFailure::Protected, "Rakitra made it for an app")
}

/// Starts, stops, restarts or removes a container or a pod.
pub(crate) async fn act<R: Runner>(
    system: &System<R>,
    engine: Engine,
    target: ActionTarget,
    name: &ResourceName,
    action: ContainerAction,
    ceiling: ManagementLevel,
) -> Result<(), Failure> {
    let level = allow(system, engine, ManagementLevel::Manage)
        .await?
        .min(ceiling);
    if level < ManagementLevel::Manage {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "the way in does not allow it",
        ));
    }
    let (id, found) = members(system, engine, target, name).await?;
    if found.iter().any(made_by_rakitra) {
        return Err(protected());
    }
    let verb = match action {
        ContainerAction::Start => "start",
        ContainerAction::Restart => "restart",
        ContainerAction::Stop => "stop",
        ContainerAction::Remove => "rm",
    };
    if matches!(action, ContainerAction::Start | ContainerAction::Restart)
        && level < ManagementLevel::Full
    {
        for member in &found {
            let reasons = host_access(system, engine, member).await?;
            if !reasons.is_empty() {
                return Err(Failure::new(
                    HelperFailure::ReachesHost,
                    format!("it reaches the host: {}", reasons.join(", ")),
                ));
            }
        }
    }
    if action == ContainerAction::Remove
        && found.iter().any(|member| {
            matches!(
                member.state.status.as_str(),
                "running" | "paused" | "restarting"
            )
        })
    {
        return Err(Failure::new(HelperFailure::InUse, "stop it first"));
    }
    let kind = match target {
        ActionTarget::Container => "container",
        ActionTarget::Pod => "pod",
    };
    // Podman 3 binds a published port again while the old process still holds
    // it, so its own `restart` can leave the container stopped.
    let verbs: &[&str] = match (engine, action) {
        (Engine::Podman, ContainerAction::Restart) => &["stop", "start"],
        _ => &[verb],
    };
    for verb in verbs {
        system
            .runner
            .run(&unsandboxed(system, command(engine, &[kind, verb, &id])))
            .await
            .map_err(|error| Failure::run("acting on a container", &error))?;
    }
    if action == ContainerAction::Remove {
        // The values do not stay behind their container.
        for member in &found {
            items::remove(system, &member.name)?;
        }
    }
    Ok(())
}

/// What `stats --no-stream` prints of one container, in either engine's
/// JSON.
#[derive(Deserialize)]
struct Stats {
    #[serde(alias = "CPUPerc", default)]
    cpu_percent: String,
    #[serde(alias = "MemUsage", default)]
    mem_usage: String,
    #[serde(alias = "MemPerc", default)]
    mem_percent: String,
    #[serde(alias = "NetIO", default)]
    net_io: String,
    #[serde(alias = "BlockIO", default)]
    block_io: String,
    #[serde(alias = "PIDs", default)]
    pids: Value,
}

pub(crate) use create::{create_container, create_pod};
pub(crate) use images::{
    build as build_image, login as registry_login, logout as registry_logout,
    prune as prune_images, pull as pull_image, push as push_image, registries,
    remove as remove_image, tag as tag_image,
};
pub(crate) use items::{items_present, write_item};
pub(crate) use resources::{
    create_network, create_volume, prune_networks, prune_volumes, remove_network, remove_volume,
};
pub(crate) use services::{control_service, list_services, service_logs};
pub(crate) use terminal::{Terminals, close as close_terminal, close_all as close_terminals};
pub(crate) use terminal::{open as open_terminal, read as read_terminal, write as write_terminal};

/// Answers with what a container uses now.
pub(crate) async fn usage<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::View).await?;
    let id = container(system, engine, name.as_str()).await?.id;
    let format = match engine {
        Engine::Docker => "--format={{json .}}",
        Engine::Podman => "--format=json",
    };
    let stats: Stats = one(system, engine, &["stats", "--no-stream", format, &id]).await?;
    let processes = match &stats.pids {
        Value::String(text) => clean(text),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    Ok(HelperResponse::Usage {
        usage: ContainerUsage {
            cpu: clean(&stats.cpu_percent),
            memory: clean(&stats.mem_usage),
            memory_percent: clean(&stats.mem_percent),
            network: clean(&stats.net_io),
            disk: clean(&stats.block_io),
            processes,
        },
    })
}

/// Answers with the newest log lines of a container that fit one answer.
pub(crate) async fn logs<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
    lines: u32,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    let id = container(system, engine, name.as_str()).await?.id;
    let tail = format!("--tail={}", lines.clamp(1, MAX_CONTAINER_LOG_LINES));
    let command = command(engine, &["logs", "--timestamps", &tail, &id]).with_stderr();
    let mut kept: VecDeque<(usize, ContainerLogLine)> = VecDeque::new();
    let mut size = 0_usize;
    let mut long = Vec::new();
    let mut keep = |bytes: &[u8]| {
        let Some(line) = log_line(bytes) else { return };
        let length = serde_json::to_vec(&line)
            .map_or(MAX_INVENTORY_BYTES, |json| json.len().saturating_add(1));
        size = size.saturating_add(length);
        kept.push_back((length, line));
        while size > MAX_INVENTORY_BYTES {
            let Some((length, _)) = kept.pop_front() else {
                break;
            };
            size = size.saturating_sub(length);
        }
    };
    system
        .runner
        .read_lines(&command, LOG_OUTPUT, |line| {
            match line {
                Line::Whole(bytes) => keep(bytes),
                // The start of a long line stands for it.
                Line::Long(piece) if long.is_empty() => long.extend_from_slice(piece),
                Line::Long(_) => {}
                Line::LongEnd => {
                    keep(&long);
                    long.clear();
                }
            }
            ControlFlow::Continue(())
        })
        .await
        .map_err(|error| Failure::run("reading a container's logs", &error))?;
    Ok(HelperResponse::ContainerLog {
        lines: kept.into_iter().map(|(_, line)| line).collect(),
    })
}

/// A line of `logs --timestamps`: an RFC 3339 time, a space, the message.
fn log_line(bytes: &[u8]) -> Option<ContainerLogLine> {
    let text = String::from_utf8_lossy(bytes);
    let (time, message) = text.split_once(' ').unwrap_or((&text, ""));
    let mut clean = String::new();
    for character in message.chars().filter(|c| *c == '\t' || !c.is_control()) {
        if clean.len().saturating_add(character.len_utf8()) > MAX_MESSAGE {
            break;
        }
        clean.push(character);
    }
    Some(ContainerLogLine {
        time: microseconds(time)?,
        message: clean,
    })
}

/// The microseconds since the Unix epoch of an RFC 3339 time of 1970 or
/// later.
fn microseconds(text: &str) -> Option<u64> {
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let separator =
        |at: usize, wanted: u8| (text.as_bytes().get(at) == Some(&wanted)).then_some(());
    separator(4, b'-')?;
    separator(7, b'-')?;
    separator(10, b'T')?;
    separator(13, b':')?;
    separator(16, b':')?;
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut rest = text.get(19..)?;
    let mut micros = 0_i64;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        let mut scale = 100_000;
        for byte in fraction.bytes().take(digits.min(6)) {
            micros = i64::from(byte.saturating_sub(b'0'))
                .saturating_mul(scale)
                .saturating_add(micros);
            scale /= 10;
        }
        rest = fraction.get(digits..)?;
    }
    let offset = if rest == "Z" {
        0
    } else {
        let sign = match rest.get(..1)? {
            "+" => 1,
            "-" => -1,
            _ => return None,
        };
        let part = |from: usize| rest.get(from..from.saturating_add(2))?.parse::<i64>().ok();
        (rest.len() == 6).then_some(())?;
        let hours = part(1)?.saturating_mul(3600);
        hours
            .saturating_add(part(4)?.saturating_mul(60))
            .saturating_mul(sign)
    };
    // Days since the epoch, counting years from March so that the leap day
    // is the last of its year.
    let (year, month) = if month > 2 {
        (year, month.saturating_sub(3))
    } else {
        (year.saturating_sub(1), month.saturating_add(9))
    };
    // The year and the month are within a few digits of their ranges.
    let of_year = month
        .saturating_mul(153)
        .saturating_add(2)
        .checked_div(5)?
        .saturating_add(day)
        .saturating_sub(1);
    let days = year
        .saturating_mul(365)
        .saturating_add((year / 4).saturating_sub(year / 100))
        .saturating_add(year / 400)
        .saturating_add(of_year)
        .saturating_sub(719_468);
    let seconds = days
        .saturating_mul(86_400)
        .saturating_add(hour.saturating_mul(3600))
        .saturating_add(minute.saturating_mul(60))
        .saturating_add(second)
        .saturating_sub(offset);
    u64::try_from(seconds.saturating_mul(1_000_000).saturating_add(micros)).ok()
}

#[cfg(test)]
#[path = "manage/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "manage/owner_tests.rs"]
mod owner_tests;
