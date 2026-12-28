//! What a container or pod is made from (ADR 0050). It is a typed spec:
//! there are no free options of an engine in it.

use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU16;

use rakitra_core::{ImageRef, ServiceVarName};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::items::{ContainerItem, MAX_CONTAINER_ITEMS};
use crate::manage::ResourceName;

/// The most arguments, environment variables, ports, volumes and
/// capabilities of one spec.
const MAX_ARGS: usize = 64;
const MAX_ENV: usize = 64;
const MAX_PORTS: usize = 32;
const MAX_VOLUMES: usize = 32;
const MAX_CAPABILITIES: usize = 16;

/// The most bytes of one argument, value or path.
const MAX_TEXT: usize = 4 * 1024;

/// The most bytes of all of them together, which keeps a spec within one
/// frame.
const MAX_SPEC_TEXT: usize = 32 * 1024;

/// The value of an environment variable. It may be a secret: it is never
/// printed, and its memory is cleared when it is dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvValue(Zeroizing<String>);

impl EnvValue {
    /// The value. Keep it out of logs, messages and command lines.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for EnvValue {
    fn from(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
}

impl std::fmt::Debug for EnvValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnvValue(redacted)")
    }
}

impl Serialize for EnvValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EnvValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

/// One environment variable of a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvPair {
    /// Its name. A container of the server is no app, so `PORT` is its own.
    pub name: ServiceVarName,
    /// Its value.
    pub value: EnvValue,
}

/// The protocol of a published port.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortProtocol {
    /// TCP.
    #[default]
    Tcp,
    /// UDP.
    Udp,
}

/// A port of the server that leads into the container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortMapping {
    /// The address of the server it listens on; `127.0.0.1` when not given.
    /// Any other takes the `full` level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
    /// The port of the server.
    pub host: NonZeroU16,
    /// The port in the container.
    pub container: NonZeroU16,
    /// Its protocol.
    #[serde(default)]
    pub protocol: PortProtocol,
}

impl PortMapping {
    /// The address it listens on.
    #[must_use]
    pub fn address(&self) -> IpAddr {
        self.address.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
    }
}

/// Something mounted into the container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeMount {
    /// The name of a volume, or an absolute path of the server, which takes
    /// the `full` level.
    pub source: String,
    /// Where it appears in the container: an absolute path.
    pub target: String,
    /// Whether the container may only read it.
    #[serde(default)]
    pub read_only: bool,
}

impl VolumeMount {
    /// Whether the source is a path of the server.
    #[must_use]
    pub fn is_host_path(&self) -> bool {
        self.source.starts_with('/')
    }
}

/// When the engine starts the container again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartChoice {
    /// Never.
    #[default]
    No,
    /// After it fails.
    OnFailure,
    /// Unless it was stopped.
    UnlessStopped,
    /// Always.
    Always,
}

/// What a container is made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    /// Its name.
    pub name: ResourceName,
    /// The image it runs, pulled when the server does not have it.
    pub image: ImageRef,
    /// The arguments after the image. They are visible in the list of
    /// processes, so a secret goes in `env`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Its environment variables.
    #[serde(default)]
    pub env: Vec<EnvPair>,
    /// Its published ports.
    #[serde(default)]
    pub ports: Vec<PortMapping>,
    /// What it mounts.
    #[serde(default)]
    pub volumes: Vec<VolumeMount>,
    /// Rakitra's secrets and configs it reads, as files under `/run/secrets`
    /// and `/run/configs`. Their values are written first, with
    /// [`crate::helper::HelperRequest::WriteContainerItem`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ContainerItem>,
    /// The network it joins, other than the engine's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<ResourceName>,
    /// Another name the others on [`Self::network`] reach it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<ResourceName>,
    /// The pod of Podman it is part of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<ResourceName>,
    /// When the engine starts it again.
    #[serde(default)]
    pub restart: RestartChoice,
    /// The most memory it may use, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
    /// Every right of the host. Takes the `full` level.
    #[serde(default)]
    pub privileged: bool,
    /// Capabilities added to it, such as `NET_ADMIN`. Takes the `full`
    /// level.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The network of the server itself. Takes the `full` level.
    #[serde(default)]
    pub host_network: bool,
}

/// What a pod of Podman is made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodSpec {
    /// Its name.
    pub name: ResourceName,
    /// The published ports of its containers.
    #[serde(default)]
    pub ports: Vec<PortMapping>,
    /// The network it joins, other than the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<ResourceName>,
}

/// Why a spec cannot be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadSpec {
    /// Another name without a network of its own to be known on.
    #[error("another name needs a network")]
    Alias,
    /// A list is too long, or a text too large.
    #[error("the spec is too large")]
    TooLarge,
    /// A NUL byte, which no command line or environment holds.
    #[error("a text holds a NUL byte")]
    Nul,
    /// A volume source that is neither a name nor a plain path.
    #[error("a volume source is a volume name or an absolute path without `:` or `,`")]
    VolumeSource,
    /// A target that is not a plain absolute path.
    #[error("a volume target is an absolute path without `:` or `,`, other than `/`")]
    VolumeTarget,
    /// A capability is uppercase letters and `_`.
    #[error("a capability is written like NET_ADMIN")]
    Capability,
    /// A variable that would change what the engine does.
    #[error("an environment variable has a name the container engine reads itself")]
    EnvName,
    /// One secret or config listed twice.
    #[error("a secret or config is given twice")]
    ItemTwice,
    /// Two variables of one name.
    #[error("an environment variable is given twice")]
    EnvTwice,
    /// A network that is not one of the engine.
    #[error("`host` and `ns` are no names of networks")]
    Network,
    /// What a pod decides for its containers was given for one of them.
    #[error("a container of a pod has no ports or network of its own")]
    OwnNetworkInPod,
    /// Ports and networks together with the network of the server.
    #[error("the network of the server has no ports or networks")]
    OwnNetworkOnHost,
}

fn plain_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains([':', ','])
}

fn checked_network(network: Option<&ResourceName>) -> Result<(), BadSpec> {
    match network.map(ResourceName::as_str) {
        Some("host" | "ns") => Err(BadSpec::Network),
        _ => Ok(()),
    }
}

impl ContainerSpec {
    /// Checks what the types do not say.
    ///
    /// # Errors
    ///
    /// The first thing wrong with it.
    pub fn check(&self) -> Result<(), BadSpec> {
        if self.items.len() > MAX_CONTAINER_ITEMS {
            return Err(BadSpec::TooLarge);
        }
        if self.items.iter().enumerate().any(|(index, item)| {
            self.items
                .iter()
                .skip(index.saturating_add(1))
                .any(|other| other == item)
        }) {
            return Err(BadSpec::ItemTwice);
        }
        let joins = self.network.is_some() && self.pod.is_none() && !self.host_network;
        if self.alias.is_some() && !joins {
            return Err(BadSpec::Alias);
        }
        if self.args.len() > MAX_ARGS
            || self.env.len() > MAX_ENV
            || self.ports.len() > MAX_PORTS
            || self.volumes.len() > MAX_VOLUMES
            || self.capabilities.len() > MAX_CAPABILITIES
        {
            return Err(BadSpec::TooLarge);
        }
        let texts = self
            .args
            .iter()
            .map(String::as_str)
            .chain(self.env.iter().map(|pair| pair.value.expose()))
            .chain(
                self.volumes
                    .iter()
                    .flat_map(|volume| [volume.source.as_str(), volume.target.as_str()]),
            );
        let mut total = 0_usize;
        for text in texts {
            if text.len() > MAX_TEXT {
                return Err(BadSpec::TooLarge);
            }
            if text.contains('\0') {
                return Err(BadSpec::Nul);
            }
            total = total.saturating_add(text.len());
        }
        if total > MAX_SPEC_TEXT {
            return Err(BadSpec::TooLarge);
        }
        for volume in &self.volumes {
            let named = volume.source.parse::<ResourceName>().is_ok();
            if !named && !plain_path(&volume.source) {
                return Err(BadSpec::VolumeSource);
            }
            if !plain_path(&volume.target) || volume.target == "/" {
                return Err(BadSpec::VolumeTarget);
            }
        }
        let capability = |name: &String| {
            !name.is_empty()
                && name.len() <= 32
                && name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        };
        if !self.capabilities.iter().all(capability) {
            return Err(BadSpec::Capability);
        }
        for (at, pair) in self.env.iter().enumerate() {
            if pair.name.steers_container_engine() {
                return Err(BadSpec::EnvName);
            }
            if self
                .env
                .iter()
                .skip(at.saturating_add(1))
                .any(|other| other.name == pair.name)
            {
                return Err(BadSpec::EnvTwice);
            }
        }
        checked_network(self.network.as_ref())?;
        let own = !self.ports.is_empty() || self.network.is_some();
        if self.pod.is_some() && (own || self.host_network) {
            return Err(BadSpec::OwnNetworkInPod);
        }
        if self.host_network && own {
            return Err(BadSpec::OwnNetworkOnHost);
        }
        Ok(())
    }

    /// Whether it asks for something that reaches the host, which takes the
    /// `full` level.
    #[must_use]
    pub fn reaches_host(&self) -> bool {
        self.privileged
            || self.host_network
            || !self.capabilities.is_empty()
            || self.volumes.iter().any(VolumeMount::is_host_path)
            || beyond_loopback(&self.ports)
    }
}

impl PodSpec {
    /// Checks what the types do not say.
    ///
    /// # Errors
    ///
    /// The first thing wrong with it.
    pub fn check(&self) -> Result<(), BadSpec> {
        if self.ports.len() > MAX_PORTS {
            return Err(BadSpec::TooLarge);
        }
        checked_network(self.network.as_ref())
    }

    /// Whether it asks for something that reaches the host.
    #[must_use]
    pub fn reaches_host(&self) -> bool {
        beyond_loopback(&self.ports)
    }
}

fn beyond_loopback(ports: &[PortMapping]) -> bool {
    ports
        .iter()
        .any(|port| port.address() != IpAddr::V4(Ipv4Addr::LOCALHOST))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn spec(extra: Value) -> ContainerSpec {
        let mut all = json!({"name": "web", "image": "docker.io/library/nginx:1.27"});
        let Value::Object(extra) = extra else {
            panic!("not an object");
        };
        for (key, value) in extra {
            all[key] = value;
        }
        serde_json::from_value(all).unwrap()
    }

    #[test]
    fn port_is_a_variable_like_another_and_rakitras_names_are_not() {
        let with = |name: &str| {
            json!({"name": "web", "image": "docker.io/library/nginx:1.27",
                   "env": [{"name": name, "value": "8000"}]})
        };

        let spec: ContainerSpec = serde_json::from_value(with("PORT")).unwrap();
        assert_eq!(spec.check(), Ok(()));
        assert!(serde_json::from_value::<ContainerSpec>(with("RAKITRA_X")).is_err());
    }

    #[test]
    fn what_no_command_line_takes_is_refused() {
        let many = vec!["x"; MAX_ARGS + 1];
        let long = "x".repeat(MAX_TEXT + 1);
        let env = |name: &str| json!({"name": name, "value": "v"});
        let volume =
            |source: &str, target: &str| json!({"volumes": [{"source": source, "target": target}]});
        for (extra, why) in [
            (json!({"args": many}), BadSpec::TooLarge),
            (json!({"args": [long]}), BadSpec::TooLarge),
            (json!({"args": ["a\u{0}b"]}), BadSpec::Nul),
            (volume("./data", "/data"), BadSpec::VolumeSource),
            (volume("/a:b", "/data"), BadSpec::VolumeSource),
            (volume("data", "data"), BadSpec::VolumeTarget),
            (volume("data", "/"), BadSpec::VolumeTarget),
            (volume("data", "/d,x"), BadSpec::VolumeTarget),
            (json!({"capabilities": ["net_admin"]}), BadSpec::Capability),
            (json!({"env": [env("DOCKER_HOST")]}), BadSpec::EnvName),
            (json!({"env": [env("A"), env("A")]}), BadSpec::EnvTwice),
            (json!({"network": "host"}), BadSpec::Network),
            (
                json!({"pod": "p", "network": "n"}),
                BadSpec::OwnNetworkInPod,
            ),
            (
                json!({"host_network": true, "network": "n"}),
                BadSpec::OwnNetworkOnHost,
            ),
        ] {
            assert_eq!(spec(extra.clone()).check(), Err(why), "{extra}");
        }
    }

    #[test]
    fn another_name_needs_a_network() {
        assert_eq!(
            spec(json!({"network": "shop", "alias": "db"})).check(),
            Ok(())
        );
        for extra in [
            json!({"alias": "db"}),
            json!({"alias": "db", "pod": "p"}),
            json!({"alias": "db", "host_network": true}),
        ] {
            assert_eq!(spec(extra.clone()).check(), Err(BadSpec::Alias), "{extra}");
        }
    }

    #[test]
    fn only_loopback_and_named_volumes_stay_in_the_container() {
        let plain = spec(json!({
            "ports": [{"host": 80, "container": 80}],
            "volumes": [{"source": "data", "target": "/data"}],
        }));
        assert_eq!(plain.check(), Ok(()));
        assert!(!plain.reaches_host());
        let public = spec(json!({
            "ports": [{"address": "::", "host": 80, "container": 80}],
        }));
        assert!(public.reaches_host());
    }

    #[test]
    fn lists_and_texts_have_a_limit() {
        let item = |n: usize| json!({"kind": "secret", "name": format!("s{n}")});
        let items: Vec<_> = (0..=MAX_CONTAINER_ITEMS).map(item).collect();
        let env: Vec<_> = (0..=MAX_ENV)
            .map(|n| json!({"name": format!("A{n}"), "value": "v"}))
            .collect();
        let port = json!({"host": 80, "container": 80});
        let volume = json!({"source": "data", "target": "/data"});
        let text = "x".repeat(MAX_TEXT);
        for (extra, why) in [
            (json!({"items": items}), BadSpec::TooLarge),
            (
                json!({"items": [item(1), item(2), item(1)]}),
                BadSpec::ItemTwice,
            ),
            (json!({"env": env}), BadSpec::TooLarge),
            (
                json!({"ports": vec![port.clone(); MAX_PORTS + 1]}),
                BadSpec::TooLarge,
            ),
            (
                json!({"volumes": vec![volume; MAX_VOLUMES + 1]}),
                BadSpec::TooLarge,
            ),
            (
                json!({"capabilities": vec!["NET_ADMIN"; MAX_CAPABILITIES + 1]}),
                BadSpec::TooLarge,
            ),
            (
                json!({"args": vec![text; MAX_SPEC_TEXT / MAX_TEXT + 1]}),
                BadSpec::TooLarge,
            ),
            (json!({"capabilities": [""]}), BadSpec::Capability),
            (
                json!({"capabilities": ["A".repeat(33)]}),
                BadSpec::Capability,
            ),
            (json!({"network": "ns"}), BadSpec::Network),
            (
                json!({"pod": "p", "ports": [port.clone()]}),
                BadSpec::OwnNetworkInPod,
            ),
            (
                json!({"pod": "p", "host_network": true}),
                BadSpec::OwnNetworkInPod,
            ),
            (
                json!({"host_network": true, "ports": [port]}),
                BadSpec::OwnNetworkOnHost,
            ),
        ] {
            assert_eq!(spec(extra.clone()).check(), Err(why), "{extra}");
        }
        assert_eq!(
            spec(json!({"items": [item(1), item(2)], "pod": "p"})).check(),
            Ok(())
        );
        assert_eq!(spec(json!({"host_network": true})).check(), Ok(()));
    }

    #[test]
    fn what_reaches_the_host_takes_the_full_level() {
        for extra in [
            json!({"privileged": true}),
            json!({"host_network": true}),
            json!({"capabilities": ["NET_ADMIN"]}),
            json!({"volumes": [{"source": "/srv/data", "target": "/data"}]}),
            json!({"ports": [{"address": "0.0.0.0", "host": 80, "container": 80}]}),
        ] {
            assert!(spec(extra.clone()).reaches_host(), "{extra}");
        }
        assert!(!spec(json!({})).reaches_host());
    }

    #[test]
    fn a_pod_is_checked_too() {
        let pod = |extra: Value| -> PodSpec {
            let mut all = json!({"name": "shop"});
            let Value::Object(extra) = extra else {
                panic!("not an object");
            };
            for (key, value) in extra {
                all[key] = value;
            }
            serde_json::from_value(all).unwrap()
        };
        let port = json!({"host": 80, "container": 80});
        assert_eq!(pod(json!({"network": "shop"})).check(), Ok(()));
        assert_eq!(
            pod(json!({"ports": vec![port; MAX_PORTS + 1]})).check(),
            Err(BadSpec::TooLarge)
        );
        assert_eq!(
            pod(json!({"network": "host"})).check(),
            Err(BadSpec::Network)
        );
        assert!(!pod(json!({})).reaches_host());
        assert!(
            pod(json!({"ports": [{"address": "::", "host": 80, "container": 80}]})).reaches_host()
        );
    }

    #[test]
    fn a_value_is_never_printed() {
        let spec = spec(json!({"env": [{"name": "TOKEN", "value": "hunter2"}]}));
        assert!(!format!("{spec:?}").contains("hunter2"));
    }
}
