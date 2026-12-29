//! Volumes and networks of the engines of the server (ADR 0050).
//!
//! What Rakitra made for its apps and what an engine keeps for itself are
//! refused. Nothing is removed by force, so what a container uses stays.

use std::collections::BTreeMap;

use rakitra_core::ManagementLevel;
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{Engine, ResourceName};
use serde::Deserialize;

use super::{NAME_PREFIX, OWN_LABELS, allow, command, one, protected};
use crate::inventory::read;
use crate::runner::Runner;
use crate::system::{Failure, System};

/// The label of what the owner made here.
const MANAGED_LABEL: &str = "--label=io.rakitra.managed=true";

/// The networks the engines make for themselves.
const BUILT_IN_NETWORKS: [&str; 7] = [
    "bridge",
    "host",
    "none",
    "default",
    "podman",
    "ingress",
    "docker_gwbridge",
];

/// The most resources one prune looks at, which bounds its time.
const MAX_PRUNED: usize = 256;

/// The length of the name an engine gives a volume that was not named.
const ANONYMOUS_NAME: usize = 64;

#[derive(Clone, Copy)]
enum Kind {
    Volume,
    Network,
}

impl Kind {
    const fn word(self) -> &'static str {
        match self {
            Self::Volume => "volume",
            Self::Network => "network",
        }
    }
}

/// Docker writes `Labels` for both; Podman writes `labels` for a network.
#[derive(Deserialize, Default)]
struct Found {
    #[serde(rename = "Labels", alias = "labels", default)]
    labels: Option<BTreeMap<String, String>>,
}

/// Whether the name is one Rakitra or the engine keeps.
fn kept(kind: Kind, name: &str) -> bool {
    name.starts_with(NAME_PREFIX)
        || matches!(kind, Kind::Network) && BUILT_IN_NETWORKS.contains(&name)
}

async fn find<R: Runner>(
    system: &System<R>,
    engine: Engine,
    kind: Kind,
    name: &str,
) -> Result<Found, Failure> {
    one(system, engine, &[kind.word(), "inspect", name]).await
}

/// Refuses a name that is kept or taken: Docker answers the volume there is
/// when it is asked to make it again.
async fn free_name<R: Runner>(
    system: &System<R>,
    engine: Engine,
    kind: Kind,
    name: &str,
) -> Result<(), Failure> {
    if kept(kind, name) {
        return Err(protected());
    }
    match find(system, engine, kind, name).await {
        Ok(_) => Err(Failure::new(HelperFailure::InUse, "the name is taken")),
        Err(failure) if failure.reason == HelperFailure::NotFound => Ok(()),
        Err(failure) => Err(failure),
    }
}

async fn create<R: Runner>(
    system: &System<R>,
    engine: Engine,
    kind: Kind,
    args: &[&str],
) -> Result<HelperResponse, Failure> {
    let mut words = vec![kind.word(), "create", MANAGED_LABEL];
    words.extend(args);
    system
        .runner
        .run(&command(engine, &words))
        .await
        .map_err(|error| Failure::run("creating a volume or network", &error))?;
    Ok(HelperResponse::Done)
}

/// Removes one that is neither kept nor in use.
async fn discard<R: Runner>(
    system: &System<R>,
    engine: Engine,
    kind: Kind,
    name: &str,
) -> Result<(), Failure> {
    if kept(kind, name) {
        return Err(protected());
    }
    let found = find(system, engine, kind, name).await?;
    if found
        .labels
        .is_some_and(|labels| OWN_LABELS.iter().any(|label| labels.contains_key(*label)))
    {
        return Err(protected());
    }
    system
        .runner
        .run(&command(engine, &[kind.word(), "rm", name]))
        .await
        .map_err(|_| Failure::new(HelperFailure::InUse, "the engine keeps it"))
}

/// Discards each of the names `list` prints that `wanted` takes. What is
/// kept or in use stays.
async fn prune<R: Runner>(
    system: &System<R>,
    engine: Engine,
    kind: Kind,
    list: &[&str],
    wanted: fn(&str) -> bool,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    let output = read(system, &command(engine, list)).await?;
    let names = String::from_utf8_lossy(&output);
    let names = names
        .lines()
        .filter_map(|line| line.trim().parse::<ResourceName>().ok())
        .filter(|name| wanted(name.as_str()) && !kept(kind, name.as_str()))
        .take(MAX_PRUNED);
    for name in names {
        match discard(system, engine, kind, name.as_str()).await {
            Ok(()) => {}
            Err(failure)
                if matches!(
                    failure.reason,
                    HelperFailure::InUse | HelperFailure::Protected | HelperFailure::NotFound
                ) => {}
            Err(failure) => return Err(failure),
        }
    }
    Ok(HelperResponse::Done)
}

fn anonymous(name: &str) -> bool {
    name.len() == ANONYMOUS_NAME && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) async fn create_volume<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    free_name(system, engine, Kind::Volume, name.as_str()).await?;
    create(system, engine, Kind::Volume, &[name.as_str()]).await
}

pub(crate) async fn remove_volume<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    discard(system, engine, Kind::Volume, name.as_str()).await?;
    Ok(HelperResponse::Done)
}

/// Only volumes without a name: `volume prune` of an older Docker takes
/// named ones too, and with them data that is meant to stay.
pub(crate) async fn prune_volumes<R: Runner>(
    system: &System<R>,
    engine: Engine,
) -> Result<HelperResponse, Failure> {
    let list = ["volume", "ls", "--quiet", "--filter=dangling=true"];
    prune(system, engine, Kind::Volume, &list, anonymous).await
}

pub(crate) async fn create_network<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
    internal: bool,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    free_name(system, engine, Kind::Network, name.as_str()).await?;
    let mut args = Vec::new();
    if internal {
        args.push("--internal");
    }
    args.push(name.as_str());
    create(system, engine, Kind::Network, &args).await
}

pub(crate) async fn remove_network<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    discard(system, engine, Kind::Network, name.as_str()).await?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn prune_networks<R: Runner>(
    system: &System<R>,
    engine: Engine,
) -> Result<HelperResponse, Failure> {
    let list = ["network", "ls", "--format={{.Name}}"];
    prune(system, engine, Kind::Network, &list, |_| true).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn what_rakitra_or_the_engine_keeps_is_known_by_name() {
        assert!(kept(Kind::Volume, "rakitra-web"));
        assert!(kept(Kind::Network, "bridge"));
        assert!(!kept(Kind::Volume, "bridge"));
        assert!(!kept(Kind::Network, "web"));
    }

    #[test]
    fn only_a_name_an_engine_gave_is_anonymous() {
        assert!(anonymous(&"a1".repeat(32)));
        assert!(!anonymous(&"g1".repeat(32)));
        assert!(!anonymous("data"));
        assert!(!anonymous(&"a".repeat(63)));
    }
}
