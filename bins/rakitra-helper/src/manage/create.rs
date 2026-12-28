//! Making containers and pods from a typed spec (ADR 0048, ADR 0050).
//!
//! What the spec asks for is checked first. What the engine then made is
//! inspected with the same rules that decide whether it may start, so what a
//! name stands for, such as a volume that binds a host path, is caught too.

use rakitra_core::ManagementLevel;
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{
    ActionTarget, BadSpec, ContainerSpec, Engine, PodSpec, PortMapping, PortProtocol, ResourceName,
    RestartChoice,
};

use super::{
    NAME_PREFIX, allow, command, container, host_access, items, members, protected, unsandboxed,
};
use crate::manager::Init;
use crate::runner::{Runner, SystemCommand};
use crate::system::{Failure, System};

/// The label of what the owner made here. It is not one of Rakitra's own,
/// which would make the container read only.
const MANAGED_LABEL: &str = "--label=io.rakitra.managed=true";

fn bad(spec: BadSpec) -> Failure {
    Failure::new(HelperFailure::CommandFailed, spec.to_string())
}

fn reaches_host(why: impl Into<String>) -> Failure {
    Failure::new(HelperFailure::ReachesHost, why)
}

/// The level the request may use, which is at least `manage`.
async fn may_create<R: Runner>(
    system: &System<R>,
    engine: Engine,
    ceiling: ManagementLevel,
) -> Result<ManagementLevel, Failure> {
    let level = allow(system, engine, ManagementLevel::Manage)
        .await?
        .min(ceiling);
    if level < ManagementLevel::Manage {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "the way in does not allow it",
        ));
    }
    Ok(level)
}

/// Refuses the names Rakitra keeps for what it makes for apps, so nothing
/// takes one or joins an app's network or volume.
fn not_reserved<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<(), Failure> {
    if names.into_iter().any(|name| name.starts_with(NAME_PREFIX)) {
        Err(protected())
    } else {
        Ok(())
    }
}

async fn run<R: Runner>(system: &System<R>, command: SystemCommand) -> Result<(), Failure> {
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("creating a container", &error))
}

fn publish(port: &PortMapping) -> String {
    let address = match port.address() {
        std::net::IpAddr::V4(address) => address.to_string(),
        std::net::IpAddr::V6(address) => format!("[{address}]"),
    };
    let protocol = match port.protocol {
        PortProtocol::Tcp => "tcp",
        PortProtocol::Udp => "udp",
    };
    format!(
        "--publish={address}:{}:{}/{protocol}",
        port.host, port.container
    )
}

/// The `create` arguments of `spec`. No value of a variable is in them.
fn container_args(spec: &ContainerSpec, journal: bool, mounts: Vec<String>) -> Vec<String> {
    let restart = match spec.restart {
        RestartChoice::No => "no",
        RestartChoice::OnFailure => "on-failure",
        RestartChoice::UnlessStopped => "unless-stopped",
        RestartChoice::Always => "always",
    };
    let mut args = vec![
        "create".to_owned(),
        format!("--name={}", spec.name),
        MANAGED_LABEL.to_owned(),
        "--pull=never".to_owned(),
        format!("--restart={restart}"),
    ];
    // Logs are Rakitra's, not a file of the engine (ADR 0051).
    if journal {
        args.push("--log-driver=journald".to_owned());
    }
    if spec.privileged {
        args.push("--privileged".to_owned());
    } else {
        args.push("--security-opt=no-new-privileges".to_owned());
    }
    args.extend(
        spec.capabilities
            .iter()
            .map(|name| format!("--cap-add={name}")),
    );
    if let Some(pod) = &spec.pod {
        args.push(format!("--pod={pod}"));
    }
    if let Some(network) = &spec.network {
        args.push(format!("--network={network}"));
    }
    if let Some(alias) = &spec.alias {
        args.push(format!("--network-alias={alias}"));
    }
    if spec.host_network {
        args.push("--network=host".to_owned());
    }
    args.extend(spec.ports.iter().map(publish));
    for volume in &spec.volumes {
        let mode = if volume.read_only { ":ro" } else { "" };
        args.push(format!(
            "--volume={}:{}{mode}",
            volume.source, volume.target
        ));
    }
    args.extend(mounts);
    if let Some(memory) = spec.memory_mib {
        args.push(format!("--memory={memory}m"));
    }
    // A name alone: the engine takes the value from its own environment.
    args.extend(spec.env.iter().map(|pair| format!("--env={}", pair.name)));
    // What follows the image is for the container, not for the engine.
    args.push(spec.image.to_string());
    args.extend(spec.args.iter().cloned());
    args
}

/// Creates a container and starts it.
pub(crate) async fn create_container<R: Runner>(
    system: &System<R>,
    engine: Engine,
    spec: &ContainerSpec,
    ceiling: ManagementLevel,
) -> Result<HelperResponse, Failure> {
    let level = may_create(system, engine, ceiling).await?;
    spec.check().map_err(bad)?;
    not_reserved(
        [&spec.name]
            .into_iter()
            .chain(&spec.network)
            .chain(&spec.pod)
            .map(ResourceName::as_str)
            .chain(spec.volumes.iter().map(|volume| volume.source.as_str())),
    )?;
    let full = level == ManagementLevel::Full;
    if !full && spec.reaches_host() {
        return Err(reaches_host("it asks for something of the host"));
    }
    if let Some(pod) = &spec.pod {
        // A container of a pod shares what the pod reaches.
        let (_, found) = members(system, engine, ActionTarget::Pod, pod).await?;
        if !full {
            for member in &found {
                if !host_access(system, engine, member).await?.is_empty() {
                    return Err(reaches_host("the pod reaches the host"));
                }
            }
        }
    }
    if container(system, engine, spec.name.as_str()).await.is_ok() {
        return Err(Failure::new(
            HelperFailure::InUse,
            "a container has the name",
        ));
    }
    // Pulled on its own, so no variable of the container reaches the pull.
    let image = spec.image.as_str();
    if system
        .runner
        .run(&command(engine, &["image", "inspect", image]))
        .await
        .is_err()
    {
        super::images::fetch(system, engine, image).await?;
    }
    let journal = system.init == Init::Systemd;
    let mounts = spec
        .items
        .iter()
        .map(|item| items::mount_arg(system, &spec.name, item))
        .collect();
    let args = container_args(spec, journal, mounts);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut create = command(engine, &args);
    for pair in &spec.env {
        create = create.with_env(pair.name.as_str(), pair.value.expose());
    }
    if let Err(failure) = run(system, create).await {
        // The values written for it have no container to read them.
        items::remove(system, spec.name.as_str())?;
        return Err(failure);
    }
    let found = container(system, engine, spec.name.as_str()).await?;
    let id = found.id.clone();
    let started = async {
        if !full {
            let reasons = host_access(system, engine, &found).await?;
            if !reasons.is_empty() {
                return Err(reaches_host(format!(
                    "it reaches the host: {}",
                    reasons.join(", ")
                )));
            }
        }
        run(
            system,
            unsandboxed(system, command(engine, &["start", &id])),
        )
        .await
    }
    .await;
    if let Err(failure) = started {
        // Nothing is left behind; the first failure is the answer.
        let remove = command(engine, &["rm", "--force", &id]);
        let _ = run(system, unsandboxed(system, remove)).await;
        let _ = items::remove(system, spec.name.as_str());
        return Err(failure);
    }
    Ok(HelperResponse::Created { id })
}

/// Creates a pod of Podman. It starts with its first container.
pub(crate) async fn create_pod<R: Runner>(
    system: &System<R>,
    spec: &PodSpec,
    ceiling: ManagementLevel,
) -> Result<HelperResponse, Failure> {
    let engine = Engine::Podman;
    let level = may_create(system, engine, ceiling).await?;
    spec.check().map_err(bad)?;
    not_reserved(
        [&spec.name]
            .into_iter()
            .chain(&spec.network)
            .map(ResourceName::as_str),
    )?;
    let full = level == ManagementLevel::Full;
    if !full && spec.reaches_host() {
        return Err(reaches_host("it publishes beyond 127.0.0.1"));
    }
    let name = format!("--name={}", spec.name);
    let mut args = vec![
        "pod".to_owned(),
        "create".to_owned(),
        name,
        MANAGED_LABEL.to_owned(),
    ];
    if let Some(network) = &spec.network {
        args.push(format!("--network={network}"));
    }
    args.extend(spec.ports.iter().map(publish));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run(system, command(engine, &args)).await?;
    let (id, found) = members(system, engine, ActionTarget::Pod, &spec.name).await?;
    if !full {
        for member in &found {
            if !host_access(system, engine, member).await?.is_empty() {
                let remove = command(engine, &["pod", "rm", "--force", &id]);
                let _ = run(system, unsandboxed(system, remove)).await;
                return Err(reaches_host("the pod reaches the host"));
            }
        }
    }
    Ok(HelperResponse::Created { id })
}
