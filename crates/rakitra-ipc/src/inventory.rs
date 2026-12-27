//! What the helper lists of the engines of a server (ADR 0050).
//!
//! Every text of an entry comes from an engine, so the helper removes
//! control characters and cuts it before it sends it.

use rakitra_core::AppName;
use serde::{Deserialize, Serialize};

/// The most entries of one page.
pub const MAX_INVENTORY_ITEMS: usize = 100;

/// The most bytes of the entries of one page, as JSON. A frame of the
/// helper holds 64 KiB.
pub const MAX_INVENTORY_BYTES: usize = 48 * 1024;

/// Whose resources are listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InventorySource {
    /// The Docker daemon of the server.
    Docker,
    /// The Podman of root.
    Podman,
    /// The rootless Podman of one app, read only.
    App {
        /// The app.
        app: AppName,
    },
}

/// What is listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// Containers, running or not.
    Containers,
    /// Podman's pods; Docker has none.
    Pods,
    /// Images.
    Images,
    /// Volumes.
    Volumes,
    /// Networks.
    Networks,
    /// The disk the engine uses, by kind of resource.
    DiskUse,
}

/// One entry of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InventoryItem {
    /// A container.
    Container {
        /// Its ID.
        id: String,
        /// Its name.
        name: String,
        /// The image it runs.
        image: String,
        /// Its state, such as `running`.
        state: String,
        /// The engine's words about it, such as `Up 2 hours`.
        status: String,
        /// Its published ports, such as `127.0.0.1:8080->80/tcp`.
        ports: String,
        /// Whether Rakitra made it for an app, which makes it read only.
        rakitra: bool,
    },
    /// A pod.
    Pod {
        /// Its ID.
        id: String,
        /// Its name.
        name: String,
        /// Its state.
        status: String,
        /// How many containers it has.
        containers: u32,
    },
    /// An image, once for each of its names.
    Image {
        /// Its ID.
        id: String,
        /// Its name with tag, or `<none>`.
        name: String,
        /// Its size, as text, such as `4.69 MB`.
        size: String,
    },
    /// A volume.
    Volume {
        /// Its name.
        name: String,
        /// Its driver.
        driver: String,
        /// Whether Rakitra made it for an app.
        rakitra: bool,
    },
    /// A network.
    Network {
        /// Its ID, when the engine gives one.
        id: String,
        /// Its name.
        name: String,
        /// Its driver.
        driver: String,
        /// Whether Rakitra made it for an app.
        rakitra: bool,
    },
    /// The disk one kind of resource uses.
    DiskUse {
        /// The kind, such as `Images`.
        kind: String,
        /// How many there are.
        total: u64,
        /// How many are in use.
        active: u64,
        /// Their size, as text.
        size: String,
        /// What pruning would free, as text.
        reclaimable: String,
    },
}
