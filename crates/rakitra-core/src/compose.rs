//! The services of a Compose app (ADR 0046): the part of a Compose file that
//! Rakitra accepts, as validated types.
//!
//! All services of an app run in one pod, so they reach each other on the
//! pod's loopback, by their names.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{CommandArg, EnvVarName};

/// The most services one app may have.
pub const MAX_SERVICES: usize = 8;

/// The most volumes one service may mount.
pub const MAX_MOUNTS: usize = 8;

/// The most arguments the command of a service may have.
pub const MAX_SERVICE_ARGS: usize = 64;

/// The most environment variables one service may name.
pub const MAX_SERVICE_VARS: usize = 128;

/// The most bytes of a service or volume name.
const MAX_NAME_LEN: usize = 32;

/// The most bytes of a mount path.
const MAX_MOUNT_PATH_LEN: usize = 255;

/// The most bytes of a value written in the Compose file.
const MAX_VALUE_LEN: usize = 4096;

/// Lowercase letters and digits, single `-` or `_` between them: valid as a
/// host name in the pod, a part of an image name, and a part of a file name.
fn is_name(text: &str) -> bool {
    text.len() <= MAX_NAME_LEN
        && text.split(['-', '_']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// A path inside a container that a volume may be mounted at.
fn is_mount_path(text: &str) -> bool {
    let Some(relative) = text.strip_prefix('/') else {
        return false;
    };
    text.len() <= MAX_MOUNT_PATH_LEN
        && !text.chars().any(|c| c.is_control() || c == ':' || c == ',')
        && relative
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
        // The kernel's trees and the tmpfs every container has.
        && !["proc", "sys", "dev", "tmp"].contains(&relative.split('/').next().unwrap_or_default())
}

macro_rules! text_type {
    ($(#[$doc:meta])* $name:ident, $error:ident, $valid:expr, $rule:literal) => {
        #[doc = concat!("Why a string is not ", $rule, ". The message never repeats it.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
        #[error("{}", $rule)]
        pub struct $error;

        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Box<str>);

        impl $name {
            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.0).finish()
            }
        }

        impl FromStr for $name {
            type Err = $error;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                let valid: fn(&str) -> bool = $valid;
                if valid(text) {
                    Ok(Self(text.into()))
                } else {
                    Err($error)
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                crate::text::deserialize(deserializer, $rule)
            }
        }
    };
}

text_type!(
    /// The name of a service, which the other services reach it by.
    ServiceName,
    ParseServiceNameError,
    is_name,
    "a name of at most 32 lowercase letters and digits, joined by - or _"
);

text_type!(
    /// The name of a volume of an app.
    VolumeName,
    ParseVolumeNameError,
    is_name,
    "a volume name of at most 32 lowercase letters and digits, joined by - or _"
);

text_type!(
    /// Where a volume is mounted in a container.
    MountPath,
    ParseMountPathError,
    is_mount_path,
    "an absolute path without ., .., : or , and not under /proc, /sys, /dev or /tmp"
);

text_type!(
    /// The value of a variable written in the Compose file. It is not a
    /// secret: it ends up in the unit file of the app.
    PlainValue,
    ParsePlainValueError,
    |text| text.len() <= MAX_VALUE_LEN && !text.chars().any(char::is_control),
    "a value of at most 4096 bytes without control characters"
);

text_type!(
    /// The name of a variable of a service: an app env var name, or `PORT`
    /// for the port of the app's container.
    ServiceVarName,
    ParseServiceVarNameError,
    |text| text == "PORT" || text.parse::<EnvVarName>().is_ok(),
    "PORT or the name of an env var an app may have"
);

impl ServiceVarName {
    /// Whether it is a name [`EnvVarName::steers_container_engine`] refuses.
    #[must_use]
    pub fn steers_container_engine(&self) -> bool {
        self.as_str()
            .parse::<EnvVarName>()
            .is_ok_and(|name| name.steers_container_engine())
    }
}

/// One variable of a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceVar {
    /// Its name.
    pub name: ServiceVarName,
    /// Its value, or `None` for the value the app has for this name.
    #[serde(deserialize_with = "Option::deserialize")]
    pub value: Option<PlainValue>,
}

/// A volume mounted into a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    /// The volume of the app.
    pub volume: VolumeName,
    /// Where the service sees it.
    pub path: MountPath,
    /// Whether it cannot be written to.
    pub read_only: bool,
}

/// One service; `I` says where its image comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service<I> {
    /// Its name.
    pub name: ServiceName,
    /// Its image.
    pub image: I,
    /// The arguments given to the image, or none for its own.
    pub command: Vec<CommandArg>,
    /// Its variables.
    pub env: Vec<ServiceVar>,
    /// Its volumes.
    pub volumes: Vec<Mount>,
}

/// Why services cannot be those of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ServicesError {
    /// None, or more than [`MAX_SERVICES`].
    #[error("an app has 1 to 8 services")]
    Count,
    /// Two services with one name.
    #[error("two services have the same name")]
    Duplicate,
    /// Too many arguments, variables or volumes.
    #[error("a service has at most 64 arguments, 128 variables and 8 volumes")]
    TooMuch,
    /// A variable or a mount path given twice in one service.
    #[error("a service names a variable or a mount path twice")]
    Repeated,
    /// A name [`EnvVarName::steers_container_engine`] refuses, taken from
    /// the app's variables.
    #[error("a variable taken from the app's would steer the container engine")]
    Reserved,
}

/// The services of an app, in the order they start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Services<I>(Vec<Service<I>>);

impl<I> Services<I> {
    /// The services, in the order they start.
    #[must_use]
    pub fn as_slice(&self) -> &[Service<I>] {
        &self.0
    }

    /// Whether any service keeps data in a volume, so that two instances of
    /// the app must not run at the same time.
    #[must_use]
    pub fn has_volumes(&self) -> bool {
        self.0.iter().any(|service| !service.volumes.is_empty())
    }
}

impl<I> TryFrom<Vec<Service<I>>> for Services<I> {
    type Error = ServicesError;

    fn try_from(services: Vec<Service<I>>) -> Result<Self, Self::Error> {
        if services.is_empty() || services.len() > MAX_SERVICES {
            return Err(ServicesError::Count);
        }
        let mut names = BTreeSet::new();
        for service in &services {
            if !names.insert(&service.name) {
                return Err(ServicesError::Duplicate);
            }
            if service.command.len() > MAX_SERVICE_ARGS
                || service.env.len() > MAX_SERVICE_VARS
                || service.volumes.len() > MAX_MOUNTS
            {
                return Err(ServicesError::TooMuch);
            }
            let vars: BTreeSet<_> = service.env.iter().map(|var| var.name.as_str()).collect();
            let paths: BTreeSet<_> = service.volumes.iter().map(|mount| &mount.path).collect();
            if vars.len() != service.env.len() || paths.len() != service.volumes.len() {
                return Err(ServicesError::Repeated);
            }
            if service
                .env
                .iter()
                .any(|var| var.value.is_none() && var.name.steers_container_engine())
            {
                return Err(ServicesError::Reserved);
            }
        }
        Ok(Self(services))
    }
}

impl<'de, I: Deserialize<'de>> Deserialize<'de> for Services<I> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame or the file limit bounds the list before it is counted.
        let services = Vec::<Service<I>>::deserialize(deserializer)?;
        Self::try_from(services).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn service(name: &str) -> Service<u8> {
        Service {
            name: name.parse().unwrap(),
            image: 1,
            command: Vec::new(),
            env: Vec::new(),
            volumes: Vec::new(),
        }
    }

    fn mount(path: &str) -> Mount {
        Mount {
            volume: "data".parse().unwrap(),
            path: path.parse().unwrap(),
            read_only: false,
        }
    }

    #[test]
    fn names_are_lowercase_words() {
        for text in ["a", "web", "db-1", "redis_cache", &"a".repeat(32)] {
            assert_eq!(text.parse::<ServiceName>().unwrap().as_str(), text);
        }
        for text in [
            "",
            "Web",
            "-a",
            "a-",
            "a--b",
            "a.b",
            "a b",
            "a/b",
            "é",
            &"a".repeat(33),
        ] {
            assert_eq!(
                text.parse::<ServiceName>(),
                Err(ParseServiceNameError),
                "{text:?}"
            );
            assert!(text.parse::<VolumeName>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn mount_paths_stay_out_of_the_kernels_trees() {
        for text in ["/data", "/var/lib/postgresql/data", "/a b", "/device"] {
            assert!(text.parse::<MountPath>().is_ok(), "{text:?}");
        }
        for text in [
            "", "/", "data", "/a//b", "/a/", "/./a", "/a/..", "/a:b", "/a,b", "/a\nb", "/proc",
            "/sys/x", "/dev/shm", "/tmp",
        ] {
            assert!(text.parse::<MountPath>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn plain_values_are_one_line() {
        for text in ["", "a b $HOME \" %", &"v".repeat(4096)] {
            assert!(text.parse::<PlainValue>().is_ok());
        }
        for text in ["a\nb", "\0", &"v".repeat(4097)] {
            assert!(text.parse::<PlainValue>().is_err());
        }
    }

    #[test]
    fn services_are_counted_and_unique() {
        let many = |count: usize| {
            (0..count)
                .map(|i| service(&format!("s{i}")))
                .collect::<Vec<_>>()
        };
        assert!(Services::try_from(many(1)).is_ok());
        assert!(Services::try_from(many(MAX_SERVICES)).is_ok());
        assert_eq!(Services::try_from(many(0)), Err(ServicesError::Count));
        assert_eq!(
            Services::try_from(many(MAX_SERVICES + 1)),
            Err(ServicesError::Count)
        );
        assert_eq!(
            Services::try_from(vec![service("a"), service("a")]),
            Err(ServicesError::Duplicate)
        );
    }

    #[test]
    fn a_service_names_nothing_twice_or_reserved() {
        let mut twice = service("a");
        twice.volumes = vec![mount("/data"), mount("/data")];
        assert_eq!(
            Services::try_from(vec![twice]),
            Err(ServicesError::Repeated)
        );

        let mut steering = service("a");
        steering.env = vec![ServiceVar {
            name: "PATH".parse().unwrap(),
            value: None,
        }];
        assert_eq!(
            Services::try_from(vec![steering.clone()]),
            Err(ServicesError::Reserved)
        );
        // A value of the file goes to the container alone.
        if let Some(var) = steering.env.first_mut() {
            var.value = Some("/usr/bin".parse().unwrap());
        }
        assert!(Services::try_from(vec![steering]).is_ok());

        // PORT alone is the port of the app's container.
        let mut port = service("a");
        port.env = vec![ServiceVar {
            name: "PORT".parse().unwrap(),
            value: None,
        }];
        assert!(Services::try_from(vec![port]).is_ok());
        for name in ["", "RAKITRA_SECRET", "1A", "A=B"] {
            assert_eq!(
                name.parse::<ServiceVarName>(),
                Err(ParseServiceVarNameError),
                "{name}"
            );
        }

        let mut long = service("a");
        long.command = vec!["x".parse().unwrap(); MAX_SERVICE_ARGS + 1];
        assert_eq!(Services::try_from(vec![long]), Err(ServicesError::TooMuch));
    }

    #[test]
    fn volumes_are_seen() {
        let mut stateful = service("a");
        assert!(
            !Services::try_from(vec![stateful.clone()])
                .unwrap()
                .has_volumes()
        );
        stateful.volumes = vec![mount("/data")];
        assert!(Services::try_from(vec![stateful]).unwrap().has_volumes());
    }

    #[test]
    fn serde_checks_the_list_and_refuses_unknown_fields() {
        let services = Services::try_from(vec![service("a")]).unwrap();
        let json = serde_json::to_string(&services).unwrap();
        assert_eq!(
            serde_json::from_str::<Services<u8>>(&json).unwrap(),
            services
        );
        assert!(serde_json::from_str::<Services<u8>>("[]").is_err());
        let more = json.replace("\"image\":1", "\"image\":1,\"privileged\":true");
        assert!(serde_json::from_str::<Services<u8>>(&more).is_err());
    }
}
