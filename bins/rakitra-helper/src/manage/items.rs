//! The files of Rakitra's secrets and configs in containers (ADR 0052).
//!
//! Each value is a file under `/run/rakitra/items/<container>/`, in memory
//! and behind a directory only root enters. The container gets that one
//! file, read only, so a user in the container that is not root reads it too.

use std::fs::{DirBuilder, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use rakitra_core::{ManagementLevel, ServerItemKind};
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{ContainerItem, Engine, ItemData, ResourceName};

use super::{Inspect, allow, command, container, protected};
use crate::inventory::read;
use crate::runner::Runner;
use crate::system::{Failure, System, write_atomic};

/// Readable by anyone who reaches the file, which on the host is only root.
const FILE_MODE: u32 = 0o444;

const DIR_MODE: u32 = 0o700;

/// The directory of one kind, on the host and in the container.
const fn folder(kind: ServerItemKind) -> &'static str {
    match kind {
        ServerItemKind::Secret => "secrets",
        ServerItemKind::Config => "configs",
    }
}

fn target(item: &ContainerItem) -> String {
    format!("/run/{}/{}", folder(item.kind), item.name)
}

fn source<R: Runner>(system: &System<R>, container: &str, item: &ContainerItem) -> PathBuf {
    system
        .paths
        .items
        .join(container)
        .join(folder(item.kind))
        .join(item.name.as_str())
}

/// The mount of one item. A mount of this kind fails when its file is
/// missing, instead of making an empty directory in its place.
pub(super) fn mount_arg<R: Runner>(
    system: &System<R>,
    container: &ResourceName,
    item: &ContainerItem,
) -> String {
    format!(
        "--mount=type=bind,source={},destination={},readonly",
        source(system, container.as_str(), item).display(),
        target(item)
    )
}

/// Whether a mount of the container `name` is one of its own item files,
/// read only and where such a file goes.
pub(super) fn is_own_mount<R: Runner>(
    system: &System<R>,
    name: &str,
    from: &str,
    to: &str,
    writable: bool,
) -> bool {
    let Ok(name) = name.trim_start_matches('/').parse::<ResourceName>() else {
        return false;
    };
    let Ok(rest) = Path::new(from).strip_prefix(system.paths.items.join(name.as_str())) else {
        return false;
    };
    let mut parts = rest.iter().map(|part| part.to_str());
    let (Some(Some(kind)), Some(Some(file)), None) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !writable
        && matches!(kind, "secrets" | "configs")
        && file.parse::<rakitra_core::ServerItemName>().is_ok()
        && to == format!("/run/{kind}/{file}")
}

fn private_dir(path: &Path) -> Result<(), Failure> {
    DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(path)
        .and_then(|()| std::fs::set_permissions(path, Permissions::from_mode(DIR_MODE)))
        .map_err(|error| Failure::io("creating", path, &error))
}

fn mounts_it<R: Runner>(
    system: &System<R>,
    found: &Inspect,
    name: &str,
    item: &ContainerItem,
) -> bool {
    let wanted = source(system, name, item);
    found
        .mounts
        .iter()
        .flatten()
        .any(|mount| mount.kind == "bind" && Path::new(&mount.source) == wanted)
}

/// Writes the file of one item.
pub(crate) async fn write_item<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
    item: &ContainerItem,
    data: &ItemData,
) -> Result<(), Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    let ItemData::Plain(value) = data else {
        // The worker opens a sealed value before it reaches its helper.
        return Err(Failure::new(
            HelperFailure::CommandFailed,
            "the value is sealed",
        ));
    };
    // A container that exists takes only what it mounts already, so nothing
    // is added to one that was not made with it.
    if let Ok(found) = container(system, engine, name.as_str()).await
        && !mounts_it(system, &found, name.as_str(), item)
    {
        return Err(protected());
    }
    let path = source(system, name.as_str(), item);
    let Some(dir) = path.parent() else {
        return Err(protected());
    };
    private_dir(&system.paths.items)?;
    private_dir(&system.paths.items.join(name.as_str()))?;
    private_dir(dir)?;
    write_atomic(dir, item.name.as_str(), value.expose(), FILE_MODE)
}

/// Whether every file of `items` is there. When the container is gone, its
/// files are removed and the answer is that it was not found.
pub(crate) async fn items_present<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
    items: &[ContainerItem],
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    if let Err(failure) = container(system, engine, name.as_str()).await {
        // A daemon that is down fails the same way, so the container counts
        // as gone only when the engine still answers.
        read(system, &command(engine, &["container", "ls", "--quiet"])).await?;
        remove(system, name.as_str())?;
        return Err(failure);
    }
    let all = items
        .iter()
        .all(|item| source(system, name.as_str(), item).is_file());
    Ok(HelperResponse::ItemsPresent { all })
}

/// Removes the files of a container.
pub(super) fn remove<R: Runner>(system: &System<R>, name: &str) -> Result<(), Failure> {
    let Ok(name) = name.trim_start_matches('/').parse::<ResourceName>() else {
        return Ok(());
    };
    let dir = system.paths.items.join(name.as_str());
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::io("removing", &dir, &error)),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::system::tests::Fixture;

    #[test]
    fn only_a_read_only_item_of_the_container_at_its_target_is_its_own() {
        let fixture = Fixture::new();
        let items = &fixture.system.paths.items;
        let from = |rest: &str| items.join(rest).display().to_string();
        let own = |name: &str, from: &str, to: &str, writable| {
            is_own_mount(&fixture.system, name, from, to, writable)
        };
        let token = from("web/secrets/token");

        assert!(own("/web", &token, "/run/secrets/token", false));
        assert!(!own("..", &token, "/run/secrets/token", false));
        assert!(!own("/api", &token, "/run/secrets/token", false));
        assert!(!own("/web", &token, "/run/secrets/token", true));
        assert!(!own("/web", &token, "/etc/token", false));
        assert!(!own("/web", &from("web/secrets"), "/run/secrets", false));
        assert!(!own(
            "/web",
            &from("web/secrets/a/b"),
            "/run/secrets/a",
            false
        ));
        assert!(!own(
            "/web",
            &from("web/other/token"),
            "/run/other/token",
            false
        ));
        assert!(!own(
            "/web",
            &from("web/configs/.."),
            "/run/configs/..",
            false
        ));
    }

    #[test]
    fn removing_the_files_of_a_container_passes_over_what_is_not_there() {
        let fixture = Fixture::new();
        let items = &fixture.system.paths.items;

        assert!(remove(&fixture.system, "..").is_ok());
        assert!(remove(&fixture.system, "web").is_ok());
        std::fs::create_dir_all(items).unwrap();
        std::fs::write(items.join("web"), "").unwrap();
        assert!(remove(&fixture.system, "/web").is_err());
    }
}
