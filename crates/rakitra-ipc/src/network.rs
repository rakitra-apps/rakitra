//! The connections and strict rules of one server's apps, as `rakitrad`
//! sends them to the helper (ADR 0049).
//!
//! It is the whole state every time: sending it again changes nothing, and
//! an app it leaves out has no rules.

use std::collections::BTreeSet;

use rakitra_core::{
    AppName, AppPort, ConnectionAddress, ConnectionName, ConnectionPort, ContainerEngine,
    MAX_CONNECTIONS_PER_APP,
};
use serde::{Deserialize, Serialize};

/// The most apps one request names.
pub const MAX_NETWORK_APPS: usize = 4096;

/// The most instances one app has at once.
pub const MAX_NETWORK_PORTS: usize = 16;

/// Where a connection leads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum NetworkTarget {
    /// Another app of the server.
    App {
        /// The app.
        app: AppName,
        /// The port of its live instance, when it has one.
        #[serde(deserialize_with = "Option::deserialize")]
        port: Option<AppPort>,
    },
    /// A loopback or private address.
    Address {
        /// The address.
        address: ConnectionAddress,
    },
}

/// One connection of an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConnection {
    /// Its name, unique in the app.
    pub name: ConnectionName,
    /// Its fixed port.
    pub port: ConnectionPort,
    /// Where it leads.
    pub target: NetworkTarget,
}

/// An app that is strict, declares a connection or is reached by one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkApp {
    /// The app.
    pub app: AppName,
    /// What runs its containers, or `None` for a native app.
    #[serde(deserialize_with = "Option::deserialize")]
    pub engine: Option<ContainerEngine>,
    /// Whether it is strict.
    pub strict: bool,
    /// The ports of its instances, the one about to start included.
    pub ports: Vec<AppPort>,
    /// What it declares.
    pub connections: Vec<NetworkConnection>,
}

/// Why a list of apps is not a network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidNetwork {
    /// More than [`MAX_NETWORK_APPS`] apps.
    #[error("too many apps")]
    TooManyApps,
    /// An app with more instances or connections than one may have.
    #[error("an app has too many instances or connections")]
    TooManyEntries,
    /// An app, a connection name of an app or a connection port twice.
    #[error("an app, connection name or connection port appears twice")]
    Duplicate,
}

/// The apps of one server that have rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Network(Vec<NetworkApp>);

impl Network {
    /// The apps.
    #[must_use]
    pub fn apps(&self) -> &[NetworkApp] {
        &self.0
    }

    /// The app called `name`, if it has rules.
    #[must_use]
    pub fn app(&self, name: &AppName) -> Option<&NetworkApp> {
        self.0.iter().find(|app| app.app == *name)
    }
}

impl TryFrom<Vec<NetworkApp>> for Network {
    type Error = InvalidNetwork;

    fn try_from(apps: Vec<NetworkApp>) -> Result<Self, Self::Error> {
        if apps.len() > MAX_NETWORK_APPS {
            return Err(InvalidNetwork::TooManyApps);
        }
        let mut names = BTreeSet::new();
        let mut ports = BTreeSet::new();
        for app in &apps {
            if app.ports.len() > MAX_NETWORK_PORTS
                || app.connections.len() > MAX_CONNECTIONS_PER_APP
            {
                return Err(InvalidNetwork::TooManyEntries);
            }
            let mut own = BTreeSet::new();
            let unique = app.connections.iter().all(|connection| {
                own.insert(connection.name.clone()) && ports.insert(connection.port)
            });
            if !unique || !names.insert(app.app.clone()) {
                return Err(InvalidNetwork::Duplicate);
            }
        }
        Ok(Self(apps))
    }
}

impl<'de> Deserialize<'de> for Network {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let apps = Vec::<NetworkApp>::deserialize(deserializer)?;
        Self::try_from(apps).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn app(name: &str, connections: &[(&str, u16)]) -> NetworkApp {
        NetworkApp {
            app: name.parse().unwrap(),
            engine: None,
            strict: false,
            ports: vec![AppPort::try_from(20000).unwrap()],
            connections: connections
                .iter()
                .map(|(name, port)| NetworkConnection {
                    name: name.parse().unwrap(),
                    port: ConnectionPort::try_from(*port).unwrap(),
                    target: NetworkTarget::Address {
                        address: "127.0.0.1:5432".parse().unwrap(),
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn a_network_round_trips_and_is_found_by_name() {
        let network =
            Network::try_from(vec![app("web", &[("db", 30000)]), app("api", &[])]).unwrap();
        let json = serde_json::to_string(&network).unwrap();

        assert_eq!(serde_json::from_str::<Network>(&json).unwrap(), network);
        assert!(network.app(&"api".parse().unwrap()).is_some());
        assert!(network.app(&"other".parse().unwrap()).is_none());
    }

    #[test]
    fn duplicates_are_refused() {
        for apps in [
            vec![app("web", &[]), app("web", &[])],
            vec![app("web", &[("db", 30000), ("db", 30001)])],
            vec![app("web", &[("db", 30000)]), app("api", &[("db", 30000)])],
        ] {
            assert_eq!(Network::try_from(apps), Err(InvalidNetwork::Duplicate));
        }
    }

    #[test]
    fn the_limits_hold_at_their_edges() {
        let many: Vec<_> = (0..=MAX_NETWORK_APPS)
            .map(|index| app(&format!("a{index}"), &[]))
            .collect();
        assert_eq!(Network::try_from(many), Err(InvalidNetwork::TooManyApps));

        let mut full = app("web", &[]);
        full.ports = vec![AppPort::try_from(20000).unwrap(); MAX_NETWORK_PORTS];
        assert!(Network::try_from(vec![full.clone()]).is_ok());
        full.ports.push(AppPort::try_from(20001).unwrap());
        assert_eq!(
            Network::try_from(vec![full]),
            Err(InvalidNetwork::TooManyEntries)
        );
    }

    #[test]
    fn unknown_fields_and_missing_ones_are_refused() {
        for json in [
            r#"[{"app":"web","engine":null,"strict":true,"ports":[],"connections":[],"x":1}]"#,
            r#"[{"app":"web","strict":true,"ports":[],"connections":[]}]"#,
            r#"[{"app":"web","engine":null,"strict":true,"ports":[],"connections":[{"name":"db","port":29999,"target":{"kind":"address","address":"127.0.0.1:1"}}]}]"#,
            r#"[{"app":"web","engine":null,"strict":true,"ports":[],"connections":[{"name":"db","port":30000,"target":{"kind":"address","address":"8.8.8.8:1"}}]}]"#,
        ] {
            assert!(serde_json::from_str::<Network>(json).is_err(), "{json}");
        }
    }
}
