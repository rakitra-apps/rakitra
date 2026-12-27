//! Which container uses which secrets and configs (migration 0031, ADR 0052).
//! Names only: the values stay in `server_items`.

use rakitra_core::{ServerId, ServerItemKind, ServerItemName};
use rusqlite::params;

use crate::repository::rows;
use crate::{Database, DbError, sql};

/// A container that uses secrets or configs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerItemsRecord {
    /// The server it runs on.
    pub server: ServerId,
    /// The engine that runs it, `docker` or `podman`.
    pub engine: String,
    /// Its name.
    pub container: String,
    /// The id the engine gave it.
    pub container_id: String,
    /// The pod it is in.
    pub pod: Option<String>,
    /// What it uses, by kind and name.
    pub items: Vec<(ServerItemKind, ServerItemName)>,
    /// Whether it starts by itself after a reboot.
    pub restarts: bool,
    /// Whether someone stopped it, so it stays stopped.
    pub stopped: bool,
}

impl ContainerItemsRecord {
    /// Whether `given` names this container: its name, or at least the first
    /// 12 characters of its id, as the engines take it.
    #[must_use]
    pub fn is_named(&self, given: &str) -> bool {
        self.container == given || (given.len() >= 12 && self.container_id.starts_with(given))
    }
}

type Row = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    bool,
    bool,
);

impl Database {
    /// Records what `record`'s container uses, in place of what a container
    /// of that name used before. No items leaves nothing recorded.
    ///
    /// # Errors
    ///
    /// The errors of writing (a server that is gone is one).
    pub async fn record_container_items(
        &self,
        record: ContainerItemsRecord,
    ) -> Result<(), DbError> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let server = record.server.to_string();
            tx.execute(
                sql::DELETE_CONTAINER_ITEMS,
                params![server, record.engine, record.container],
            )?;
            for (kind, name) in &record.items {
                tx.execute(
                    sql::INSERT_CONTAINER_ITEM,
                    params![
                        server,
                        record.engine,
                        record.container,
                        record.container_id,
                        record.pod,
                        kind.as_str(),
                        name.as_str(),
                        record.restarts
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Every container that uses secrets or configs.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn container_items(&self) -> Result<Vec<ContainerItemsRecord>, DbError> {
        let found: Vec<Row> = self
            .read(|conn| rows(conn, sql::CONTAINER_ITEMS, [], |row: Row| Ok(row)))
            .await?;
        let corrupt = || DbError::Corrupt {
            what: "container item",
        };
        let mut records: Vec<ContainerItemsRecord> = Vec::new();
        for (server, engine, container, container_id, pod, kind, name, restarts, stopped) in found {
            let server: ServerId = server.parse().map_err(|_| corrupt())?;
            let kind = match kind.as_str() {
                "secret" => ServerItemKind::Secret,
                "config" => ServerItemKind::Config,
                _ => return Err(corrupt()),
            };
            let item = (kind, name.parse().map_err(|_| corrupt())?);
            match records.last_mut() {
                Some(last)
                    if last.server == server
                        && last.engine == engine
                        && last.container == container =>
                {
                    last.items.push(item);
                }
                _ => records.push(ContainerItemsRecord {
                    server,
                    engine,
                    container,
                    container_id,
                    pod,
                    items: vec![item],
                    restarts,
                    stopped,
                }),
            }
        }
        Ok(records)
    }

    /// Forgets what a removed container used.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn forget_container_items(
        &self,
        server: ServerId,
        engine: &str,
        container: &str,
    ) -> Result<(), DbError> {
        let (engine, container) = (engine.to_owned(), container.to_owned());
        self.write(move |conn| {
            conn.execute(
                sql::DELETE_CONTAINER_ITEMS,
                params![server.to_string(), engine, container],
            )?;
            Ok(())
        })
        .await
    }

    /// Notes that a container was stopped, or started again.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn set_container_stopped(
        &self,
        server: ServerId,
        engine: &str,
        container: &str,
        stopped: bool,
    ) -> Result<(), DbError> {
        let (engine, container) = (engine.to_owned(), container.to_owned());
        self.write(move |conn| {
            conn.execute(
                sql::STOP_CONTAINER_ITEMS,
                params![server.to_string(), engine, container, stopped],
            )?;
            Ok(())
        })
        .await
    }
}
