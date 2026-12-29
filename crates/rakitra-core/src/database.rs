//! The kinds of managed database and where one listens (ADR 0062).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::text::decimal;

/// Why a value is not a database engine, runtime or port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseDatabaseError {
    /// Not an engine Rakitra manages.
    #[error("the engine must be postgres, mariadb, valkey or mongodb")]
    Engine,
    /// Not a runtime.
    #[error("the runtime must be container or native")]
    Runtime,
    /// Not a port from 31000 to 31999.
    #[error("the port must be between 31000 and 31999")]
    Port,
}

/// The database server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatabaseEngine {
    /// `PostgreSQL`.
    Postgres,
    /// `MariaDB`.
    Mariadb,
    /// Valkey, which speaks the Redis protocol.
    Valkey,
    /// `MongoDB`.
    Mongodb,
}

impl DatabaseEngine {
    /// Every engine.
    pub const ALL: [Self; 4] = [Self::Postgres, Self::Mariadb, Self::Valkey, Self::Mongodb];

    /// The name stored and shown.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mariadb => "mariadb",
            Self::Valkey => "valkey",
            Self::Mongodb => "mongodb",
        }
    }

    /// The memory limit of a new database, in MiB.
    #[must_use]
    pub const fn default_memory_mib(self) -> u32 {
        match self {
            Self::Postgres | Self::Mariadb => 192,
            Self::Valkey => 96,
            Self::Mongodb => 512,
        }
    }
}

impl DatabaseEngine {
    /// The image a new container database is pulled from. A database keeps
    /// the digest it was created with until it is deleted.
    #[must_use]
    pub const fn image(self) -> &'static str {
        match self {
            Self::Postgres => "docker.io/library/postgres:17-alpine",
            Self::Mariadb => "docker.io/library/mariadb:11",
            Self::Valkey => "docker.io/valkey/valkey:8-alpine",
            Self::Mongodb => "docker.io/library/mongo:7",
        }
    }

    /// The variables of a container database's env file that hold its
    /// password. The image reads them by these names.
    #[must_use]
    pub const fn password_variables(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &["POSTGRES_PASSWORD"],
            Self::Mariadb => &["MARIADB_ROOT_PASSWORD", "MARIADB_PASSWORD"],
            Self::Valkey => &[PASSWORD_VARIABLE],
            Self::Mongodb => &["MONGO_INITDB_ROOT_PASSWORD"],
        }
    }
}

/// The variable of the env file of a database that has no image to name it:
/// Valkey, and a native `PostgreSQL` database.
pub const PASSWORD_VARIABLE: &str = "RAKITRA_DB_PASSWORD";

impl fmt::Display for DatabaseEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DatabaseEngine {
    type Err = ParseDatabaseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|engine| engine.as_str() == text)
            .ok_or(ParseDatabaseError::Engine)
    }
}

/// How the database server runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatabaseRuntime {
    /// A rootless Podman container of its own.
    Container,
    /// The distribution's package, shared by the server.
    Native,
}

impl DatabaseRuntime {
    /// The name stored and shown.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Native => "native",
        }
    }
}

impl FromStr for DatabaseRuntime {
    type Err = ParseDatabaseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "container" => Ok(Self::Container),
            "native" => Ok(Self::Native),
            _ => Err(ParseDatabaseError::Runtime),
        }
    }
}

/// The loopback port of a container database. The range is apart from those
/// of apps and connections, so a connection may name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct DatabasePort(u16);

impl DatabasePort {
    /// The lowest port a database gets.
    pub const MIN: Self = Self(31_000);
    /// The highest port a database gets.
    pub const MAX: Self = Self(31_999);

    /// The port number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for DatabasePort {
    type Error = ParseDatabaseError;

    fn try_from(port: u16) -> Result<Self, Self::Error> {
        if (Self::MIN.0..=Self::MAX.0).contains(&port) {
            Ok(Self(port))
        } else {
            Err(ParseDatabaseError::Port)
        }
    }
}

impl From<DatabasePort> for u16 {
    fn from(port: DatabasePort) -> Self {
        port.0
    }
}

impl fmt::Display for DatabasePort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for DatabasePort {
    type Err = ParseDatabaseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        decimal(text)
            .ok()
            .and_then(|number| u16::try_from(number).ok())
            .ok_or(ParseDatabaseError::Port)
            .and_then(Self::try_from)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::DatabaseName;

    #[test]
    fn engines_and_runtimes_read_back_what_they_print() {
        for engine in DatabaseEngine::ALL {
            assert_eq!(engine.as_str().parse(), Ok(engine));
        }
        for runtime in [DatabaseRuntime::Container, DatabaseRuntime::Native] {
            assert_eq!(runtime.as_str().parse(), Ok(runtime));
        }
        for text in ["", "Postgres", "redis", "mysql "] {
            assert!(text.parse::<DatabaseEngine>().is_err(), "{text}");
            assert!(text.parse::<DatabaseRuntime>().is_err(), "{text}");
        }
    }

    #[test]
    fn a_database_port_stays_in_its_range() {
        for port in [31_000, 31_999] {
            assert!(DatabasePort::try_from(port).is_ok(), "{port}");
        }
        for port in [0, 30_999, 32_000, 20_000] {
            assert!(DatabasePort::try_from(port).is_err(), "{port}");
        }
        assert!("31000x".parse::<DatabasePort>().is_err());
    }

    #[test]
    fn the_longest_name_still_has_an_identity() {
        let longest: DatabaseName = "a".repeat(DatabaseName::MAX_LEN).parse().unwrap();

        assert_eq!(longest.identity().unwrap().as_str().len(), 29);
        assert!("a".repeat(27).parse::<DatabaseName>().is_err());
    }
}
