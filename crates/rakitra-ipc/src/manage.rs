//! Acting on the containers and pods of a server (ADR 0048, ADR 0050).
//!
//! Every operation is its own typed request: there is no free command and
//! no socket of an engine behind it.

use serde::{Deserialize, Serialize};

/// The longest name or ID of a resource.
pub const MAX_RESOURCE_NAME: usize = 128;

/// The most log lines of one answer.
pub const MAX_CONTAINER_LOG_LINES: u32 = 500;

/// The engine a resource belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// The Docker daemon of the server.
    Docker,
    /// The Podman of root.
    Podman,
}

/// What an action acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionTarget {
    /// One container.
    Container,
    /// A pod of Podman, with every container in it.
    Pod,
}

/// An action on a container or a pod.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerAction {
    /// Start it.
    Start,
    /// Stop it.
    Stop,
    /// Stop and start it.
    Restart,
    /// Remove it. It has to be stopped; its volumes stay.
    Remove,
}

/// The name or ID of a container or pod: letters, digits, `_`, `.` and `-`,
/// starting with a letter or digit, so it is never read as an option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ResourceName(String);

/// A text that is not the name of a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a name is 1 to {MAX_RESOURCE_NAME} letters, digits, `_`, `.` or `-`, \
     and starts with a letter or digit"
)]
pub struct BadResourceName;

impl ResourceName {
    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ResourceName {
    type Error = BadResourceName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let fits = name.len() <= MAX_RESOURCE_NAME
            && name.starts_with(|first: char| first.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if fits {
            Ok(Self(name))
        } else {
            Err(BadResourceName)
        }
    }
}

impl std::str::FromStr for ResourceName {
    type Err = BadResourceName;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::try_from(name.to_owned())
    }
}

impl From<ResourceName> for String {
    fn from(name: ResourceName) -> Self {
        name.0
    }
}

impl std::fmt::Display for ResourceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The chosen fields of a container. It never holds the value of an
/// environment variable, a command line or a label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerDetail {
    /// Its ID.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The image it runs.
    pub image: String,
    /// Its state, such as `running`.
    pub state: String,
    /// When it was made, as the engine writes it.
    pub created: String,
    /// Its restart policy.
    pub restart_policy: String,
    /// Its published ports, such as `127.0.0.1:8080->80/tcp`.
    pub ports: Vec<String>,
    /// What it mounts, such as `volume data:/var/lib/data`.
    pub mounts: Vec<String>,
    /// The networks it is in.
    pub networks: Vec<String>,
    /// The names of its environment variables.
    pub env_names: Vec<String>,
    /// How it reaches the host. Such a container is started only at the
    /// `full` level.
    pub host_access: Vec<String>,
    /// Whether Rakitra made it for an app, which makes it read only.
    pub rakitra: bool,
}

/// What a container uses now, as the engine writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerUsage {
    /// Processor time, such as `0.50%`.
    pub cpu: String,
    /// Memory used and allowed, such as `10MiB / 1GiB`.
    pub memory: String,
    /// Memory used of what is allowed, such as `0.98%`.
    pub memory_percent: String,
    /// Bytes received and sent.
    pub network: String,
    /// Bytes read and written.
    pub disk: String,
    /// How many processes it has.
    pub processes: String,
}

/// One line a container printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerLogLine {
    /// When, in microseconds since the Unix epoch.
    pub time: u64,
    /// The line.
    pub message: String,
}
