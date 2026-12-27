//! Connections from one app to another or to an address, and the strict
//! flag (ADR 0049).

use rakitra_core::{
    AppId, AppName, ConnectionAddress, ConnectionName, ConnectionPort, MAX_CONNECTIONS_PER_APP,
};
use rusqlite::{Connection, params};

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, find, refuse_if, rows};
use crate::workload::{self, App, parse, target};
use crate::{Database, DbError, sql};

/// What a connection points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionTarget {
    /// An app on the source's server.
    App {
        /// Its id.
        id: AppId,
        /// Its name.
        name: AppName,
    },
    /// An address on loopback or a private network.
    Address(ConnectionAddress),
}

/// What a new connection is to point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewTarget {
    /// An app.
    App(AppId),
    /// An address.
    Address(ConnectionAddress),
}

/// A connection of an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConnection {
    /// The app that connects.
    pub source: AppId,
    /// Its name, unique in the source.
    pub name: ConnectionName,
    /// What it reaches.
    pub target: ConnectionTarget,
    /// Its fixed port.
    pub port: ConnectionPort,
    /// When it was made.
    pub created_at_unix_ms: i64,
}

/// The network rules of one app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppNetwork {
    /// Whether everything on the server it did not declare is refused.
    pub strict: bool,
    /// Its connections, by name.
    pub connections: Vec<AppConnection>,
}

/// The columns of `APP_CONNECTIONS`.
type ConnectionRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    i64,
);

fn connection(
    (source, name, target_id, target_name, address, port, created): ConnectionRow,
) -> Result<AppConnection, DbError> {
    let corrupt = || DbError::Corrupt { what: "connection" };
    let target = match (target_id, target_name, address) {
        (Some(id), Some(name), None) => ConnectionTarget::App {
            id: parse(&id, "connection target")?,
            name: parse(&name, "connection target")?,
        },
        (None, None, Some(address)) => {
            ConnectionTarget::Address(parse(&address, "connection address")?)
        }
        _ => return Err(corrupt()),
    };
    let port = u16::try_from(port)
        .ok()
        .and_then(|port| ConnectionPort::try_from(port).ok())
        .ok_or_else(corrupt)?;
    Ok(AppConnection {
        source: parse(&source, "connection source")?,
        name: parse(&name, "connection name")?,
        target,
        port,
        created_at_unix_ms: created,
    })
}

/// The network rules of the app `id`, which the caller has found.
fn network(conn: &Connection, id: &str) -> Result<AppNetwork, DbError> {
    let strict = find(
        conn,
        sql::APP_STRICT,
        [id],
        |(strict,): (bool,)| Ok(strict),
        "app",
    )?;
    let connections = rows(conn, sql::APP_CONNECTIONS, [id], connection)?;
    Ok(AppNetwork {
        strict,
        connections,
    })
}

fn app(conn: &Connection, id: AppId) -> Result<App, DbError> {
    find(conn, sql::APP, [id.to_string()], workload::app, "app")
}

/// Stores the connection `name` of `source` and returns it.
fn insert(
    conn: &Connection,
    source: &App,
    name: &ConnectionName,
    new: NewTarget,
    now: i64,
) -> Result<AppConnection, DbError> {
    let key = source.id.to_string();
    let taken = DbError::Duplicate {
        what: "connection name",
    };
    refuse_if(
        conn,
        sql::CONNECTION_NAME_TAKEN,
        [&key, name.as_str()],
        taken,
    )?;
    let count = find(
        conn,
        sql::CONNECTION_COUNT,
        [&key],
        |(count,): (i64,)| Ok(usize::try_from(count).unwrap_or(usize::MAX)),
        "app",
    )?;
    if count >= MAX_CONNECTIONS_PER_APP {
        return Err(DbError::Full {
            what: "app",
            of: "connections",
            max: MAX_CONNECTIONS_PER_APP,
        });
    }
    let (stored, target) = match new {
        NewTarget::App(id) => {
            let invalid = |rule| DbError::Invalid {
                what: "connection target",
                rule,
            };
            if id == source.id {
                return Err(invalid("another app than the source"));
            }
            let found = app(conn, id)?;
            if found.server_id != source.server_id {
                return Err(invalid("an app on the source's server"));
            }
            let target = ConnectionTarget::App {
                id,
                name: found.name,
            };
            ((Some(id.to_string()), None), target)
        }
        NewTarget::Address(address) => (
            (None, Some(address.to_string())),
            ConnectionTarget::Address(address),
        ),
    };
    let ports = rows(conn, sql::FREE_CONNECTION_PORT, [], |(port,): (u16,)| {
        ConnectionPort::try_from(port).map_err(|_| DbError::Corrupt { what: "connection" })
    })?;
    let port = ports.into_iter().next().ok_or(DbError::Full {
        what: "installation",
        of: "connections",
        max: usize::from(ConnectionPort::MAX.get() - ConnectionPort::MIN.get()) + 1,
    })?;
    let (target_id, address) = stored;
    let row = params![key, name.as_str(), target_id, address, port.get(), now];
    conn.execute(sql::INSERT_CONNECTION, row)?;
    Ok(AppConnection {
        source: source.id,
        name: name.clone(),
        target,
        port,
        created_at_unix_ms: now,
    })
}

impl Database {
    /// The strict flag and the connections of an app.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, and the errors of reading.
    pub async fn app_network(&self, id: AppId) -> Result<AppNetwork, DbError> {
        self.read(move |conn| {
            // One snapshot: an app deleted in between cannot pass for one
            // without connections. Only reads; dropping it ends it.
            let snapshot = conn.unchecked_transaction()?;
            app(&snapshot, id)?;
            network(&snapshot, &id.to_string())
        })
        .await
    }

    /// Gives the app `source` a connection named `name`, on a free port.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown source or target,
    /// [`DbError::Duplicate`] when the source has the name,
    /// [`DbError::Invalid`] for itself or an app on another server,
    /// [`DbError::Full`] at [`MAX_CONNECTIONS_PER_APP`] or when every
    /// connection port is taken, and the errors of writing.
    pub async fn add_connection(
        &self,
        actor: &Actor,
        source: AppId,
        name: &ConnectionName,
        new: NewTarget,
    ) -> Result<AppConnection, DbError> {
        let (actor, name, now) = (actor.clone(), name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "app.connect", now, |tx| {
                let from = app(tx, source)?;
                let made = insert(tx, &from, &name, new, now)?;
                let to = match &made.target {
                    ConnectionTarget::App { id, name } => target(name.as_str(), id),
                    ConnectionTarget::Address(address) => address.to_string(),
                };
                let text = format!(
                    "{} {} -> {to} port={}",
                    target(from.name.as_str(), &from.id),
                    name.as_str(),
                    made.port,
                );
                Ok((made, text))
            })
        })
        .await
    }

    /// Removes the connection `name` of the app `source`.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or connection, and the
    /// errors of writing.
    pub async fn remove_connection(
        &self,
        actor: &Actor,
        source: AppId,
        name: &ConnectionName,
    ) -> Result<(), DbError> {
        let (actor, name, now) = (actor.clone(), name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "app.disconnect", now, |tx| {
                let from = app(tx, source)?;
                let key = source.to_string();
                if tx.execute(sql::DELETE_CONNECTION, [&key, name.as_str()])? == 0 {
                    return Err(DbError::NotFound { what: "connection" });
                }
                let text = format!("{} {}", target(from.name.as_str(), &from.id), name.as_str());
                Ok(((), text))
            })
        })
        .await
    }

    /// Turns strict mode of an app on or off.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, and the errors of writing.
    pub async fn set_strict(
        &self,
        actor: &Actor,
        id: AppId,
        strict: bool,
    ) -> Result<AppNetwork, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "app.strict", now, |tx| {
                let found = app(tx, id)?;
                let key = id.to_string();
                tx.execute(sql::SET_APP_STRICT, params![key, strict])?;
                let text = format!("{} strict={strict}", target(found.name.as_str(), &id));
                Ok((network(tx, &key)?, text))
            })
        })
        .await
    }
}
