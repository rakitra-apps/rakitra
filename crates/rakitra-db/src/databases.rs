//! Managed databases and the apps attached to them (migration 0035,
//! ADR 0062).

use std::sync::Arc;

use rakitra_core::{
    AppId, AppRuntime, ConnectionName, ContainerEngine, DatabaseEngine, DatabaseId, DatabaseName,
    DatabasePort, DatabaseRuntime, EnvVarName, EnvironmentId, ImageRef, MemorySize, ServerId,
};
use rakitra_crypto::{KeyId, Keyring, generate_database_password, sealed_key_id};
use rusqlite::{Connection, params};
use secrecy::{ExposeSecret, SecretString};

use crate::app_connections::{self, NewTarget};
use crate::database::now_unix_ms;
use crate::env::{self, Rekeyed};
use crate::model::Actor;
use crate::repository::{change, find, one, refuse_if, rows};
use crate::sealed::{MAX_REKEY_BATCHES, PerOwner, REKEY_BATCH, stored_key_id};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, sql};

/// The user and the database a container database has; a native one names
/// both after itself.
const CONTAINER_NAME: &str = "rakitra";

/// The address a database listens on.
const LOOPBACK: &str = "127.0.0.1";

/// The port of the PostgreSQL cluster of the distribution.
const NATIVE_POSTGRES_PORT: u16 = 5432;

/// How a rootless Podman container names its server's loopback (ADR 0049).
const SLIRP_HOST: &str = "10.0.2.2";

/// Database passwords, for key rotation.
static PASSWORDS: PerOwner<DatabaseId> = PerOwner {
    key_id: "database key id",
    key_counts: sql::DATABASE_KEY_COUNTS,
    key_samples: sql::DATABASE_KEY_SAMPLES,
    stale: sql::DATABASE_STALE,
    rekey: sql::REKEY_DATABASE,
    action: "database.rekey",
    plural: "database passwords",
    opens: |keyring, id, sealed| keyring.open_database_password(id, sealed).is_ok(),
    reseal: |keyring, id, sealed| {
        let password = keyring.open_database_password(id, sealed).ok()?;
        Some(keyring.seal_database_password(id, &password))
    },
};

/// A database to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDatabase {
    /// The environment it belongs to.
    pub environment_id: EnvironmentId,
    /// The server it runs on.
    pub server_id: ServerId,
    /// Its name, unique in the installation.
    pub name: DatabaseName,
    /// What it speaks.
    pub engine: DatabaseEngine,
    /// How it runs.
    pub runtime: DatabaseRuntime,
    /// Its memory limit.
    pub memory: MemorySize,
}

/// A managed database, without its password.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ManagedDatabase {
    /// Its id.
    pub id: DatabaseId,
    /// The environment it belongs to.
    pub environment_id: EnvironmentId,
    /// The server it runs on.
    pub server_id: ServerId,
    /// Its name.
    pub name: DatabaseName,
    /// What it speaks.
    pub engine: DatabaseEngine,
    /// How it runs.
    pub runtime: DatabaseRuntime,
    /// The loopback port of a container database.
    pub port: Option<DatabasePort>,
    /// The image of a container database, once pulled.
    pub image: Option<ImageRef>,
    /// Its memory limit.
    pub memory: MemorySize,
    /// Whether it has started and may be attached.
    pub ready: bool,
    /// When it was made, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

impl ManagedDatabase {
    /// The loopback port it listens on.
    #[must_use]
    pub fn loopback_port(&self) -> u16 {
        self.port.map_or(NATIVE_POSTGRES_PORT, DatabasePort::get)
    }

    /// The name of its user and of the database inside it.
    #[must_use]
    pub fn inner_name(&self) -> String {
        match self.runtime {
            DatabaseRuntime::Container => CONTAINER_NAME.to_owned(),
            DatabaseRuntime::Native => format!("rakitra_{}", self.name),
        }
    }

    /// The URL an app reaches it with, at `host` and `port`.
    fn url(&self, password: &SecretString, host: &str, port: u16) -> SecretString {
        let user = self.inner_name();
        let password = password.expose_secret();
        SecretString::from(match self.engine {
            DatabaseEngine::Postgres => {
                format!("postgresql://{user}:{password}@{host}:{port}/{user}")
            }
            DatabaseEngine::Mariadb => format!("mysql://{user}:{password}@{host}:{port}/{user}"),
            DatabaseEngine::Valkey => format!("redis://:{password}@{host}:{port}/0"),
            DatabaseEngine::Mongodb => {
                format!("mongodb://{user}:{password}@{host}:{port}/?authSource=admin")
            }
        })
    }
}

/// An app attached to a database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseApp {
    /// The app.
    pub app_id: AppId,
    /// The env var it reads the URL from.
    pub env_name: EnvVarName,
}

/// The columns of a database, in the order of the queries.
type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<u16>,
    Option<String>,
    i64,
    bool,
    i64,
);

/// Decodes a stored database.
fn decode(
    (id, environment, server, name, engine, runtime, port, image, memory, ready, created): Row,
) -> Result<ManagedDatabase, DbError> {
    let corrupt = || DbError::Corrupt { what: "database" };
    Ok(ManagedDatabase {
        id: parse(&id, "database id")?,
        environment_id: parse(&environment, "database environment id")?,
        server_id: parse(&server, "database server id")?,
        name: parse(&name, "database name")?,
        engine: parse(&engine, "database engine")?,
        runtime: parse(&runtime, "database runtime")?,
        port: port
            .map(|port| DatabasePort::try_from(port).map_err(|_| corrupt()))
            .transpose()?,
        image: image
            .map(|image| parse(&image, "database image"))
            .transpose()?,
        memory: u64::try_from(memory)
            .ok()
            .and_then(|bytes| MemorySize::try_from(bytes).ok())
            .ok_or_else(corrupt)?,
        ready,
        created_at_unix_ms: created,
    })
}

/// The database `id`.
fn database(conn: &Connection, id: DatabaseId) -> Result<ManagedDatabase, DbError> {
    find(conn, sql::DATABASE, [id.to_string()], decode, "database")
}

/// The sealed password of `id`, checked against its key id.
fn sealed_password(conn: &Connection, id: DatabaseId) -> Result<(KeyId, Vec<u8>), DbError> {
    let (key_id, sealed): (i64, Vec<u8>) = find(
        conn,
        sql::DATABASE_SEALED,
        [id.to_string()],
        |row: (i64, Vec<u8>)| Ok(row),
        "database",
    )?;
    let key_id = stored_key_id(key_id, "database key id")?;
    if sealed_key_id(&sealed).ok() != Some(key_id) {
        return Err(DbError::Corrupt {
            what: "database password",
        });
    }
    Ok((key_id, sealed))
}

impl Database {
    /// Creates a database with a new password and, for a container, the
    /// lowest free port (audit `database.create`). It is not ready yet.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown environment or server,
    /// [`DbError::Invalid`] for a native database of another engine than
    /// PostgreSQL, [`DbError::Duplicate`] when the name or the identity
    /// `db-<name>` is taken, [`DbError::Full`] when no port is free, and the
    /// errors of sealing and writing.
    pub async fn create_database(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        new: &NewDatabase,
    ) -> Result<ManagedDatabase, DbError> {
        let id = DatabaseId::generate();
        self.create_database_as(id, actor, keyring, new).await
    }

    /// As [`Database::create_database`], with an id the caller chose, so
    /// that it can mark the database as being worked on before anything
    /// can read it.
    ///
    /// # Errors
    ///
    /// Those of [`Database::create_database`].
    pub async fn create_database_as(
        &self,
        id: DatabaseId,
        actor: &Actor,
        keyring: &Keyring,
        new: &NewDatabase,
    ) -> Result<ManagedDatabase, DbError> {
        if new.runtime == DatabaseRuntime::Native && new.engine != DatabaseEngine::Postgres {
            return Err(DbError::Invalid {
                what: "database runtime",
                rule: "only PostgreSQL runs natively",
            });
        }
        let password = generate_database_password()?;
        let sealed = keyring.seal_database_password(id, &password)?;
        let key_id = keyring.active().get();
        let identity = new.name.identity().map_err(|_| DbError::Invalid {
            what: "database name",
            rule: "short enough to name a user",
        })?;
        let (actor, new, now) = (actor.clone(), new.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.create", now, |tx| {
                let environment = new.environment_id.to_string();
                let decode_environment = workload::environment;
                find(
                    tx,
                    sql::ENVIRONMENT,
                    [&environment],
                    decode_environment,
                    "environment",
                )?;
                let server = new.server_id.to_string();
                find(tx, sql::SERVER, [&server], workload::server, "server")?;
                let name = new.name.as_str();
                let taken = DbError::Duplicate {
                    what: "database name",
                };
                refuse_if(tx, sql::DATABASE_NAME_TAKEN, [name], taken)?;
                // Also a deleted app that is still being cleaned up.
                for query in [sql::APP_NAME_TAKEN, sql::APP_NAME_CLEANING] {
                    let taken = DbError::Duplicate {
                        what: "app name of the database",
                    };
                    refuse_if(tx, query, [identity.as_str()], taken)?;
                }
                let port = match new.runtime {
                    DatabaseRuntime::Native => None,
                    DatabaseRuntime::Container => Some(
                        one(tx, sql::FREE_DATABASE_PORT, [&server], |(port,): (u16,)| {
                            Ok(port)
                        })?
                        .ok_or(DbError::Full {
                            what: "server",
                            of: "databases",
                            max: usize::from(
                                DatabasePort::MAX
                                    .get()
                                    .saturating_sub(DatabasePort::MIN.get()),
                            )
                            .saturating_add(1),
                        })?,
                    ),
                };
                let memory = i64::try_from(new.memory.bytes()).unwrap_or(i64::MAX);
                let key = id.to_string();
                tx.execute(
                    sql::INSERT_DATABASE,
                    params![
                        key,
                        environment,
                        server,
                        name,
                        new.engine.as_str(),
                        new.runtime.as_str(),
                        port,
                        memory,
                        sealed,
                        key_id,
                        now
                    ],
                )?;
                Ok((database(tx, id)?, target(name, &id)))
            })
        })
        .await
    }

    /// The database `id`, or `None`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn managed_database(
        &self,
        id: DatabaseId,
    ) -> Result<Option<ManagedDatabase>, DbError> {
        let key = id.to_string();
        self.read(move |conn| one(conn, sql::DATABASE, [key], decode))
            .await
    }

    /// Every database, by name.
    ///
    /// # Errors
    ///
    /// As [`Database::managed_database`].
    pub async fn managed_databases(&self) -> Result<Vec<ManagedDatabase>, DbError> {
        self.read(|conn| rows(conn, sql::DATABASES, [], decode))
            .await
    }

    /// The password of the database `id`, opened.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown database, [`DbError::Corrupt`]
    /// for a row that does not decode, [`DbError::Crypto`] for a password
    /// that does not open, and the errors of reading.
    pub async fn database_password(
        &self,
        keyring: &Keyring,
        id: DatabaseId,
    ) -> Result<SecretString, DbError> {
        let (_, sealed) = self.read(move |conn| sealed_password(conn, id)).await?;
        Ok(keyring.open_database_password(id, &sealed)?)
    }

    /// Records that the database `id` has started, with the image of a
    /// container (audit `database.ready`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown database, and the errors of
    /// writing.
    pub async fn set_database_ready(
        &self,
        actor: &Actor,
        id: DatabaseId,
        image: Option<&ImageRef>,
    ) -> Result<(), DbError> {
        let image = image.map(|image| image.as_str().to_owned());
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.ready", now, |tx| {
                let found = database(tx, id)?;
                tx.execute(sql::SET_DATABASE_READY, params![id.to_string(), image])?;
                Ok(((), target(found.name.as_str(), &id)))
            })
        })
        .await
    }

    /// Removes the database `id` (audit `database.delete`). What runs on the
    /// server has to be gone first.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown database, [`DbError::InUse`]
    /// while an app is attached, and the errors of writing.
    pub async fn delete_database(&self, actor: &Actor, id: DatabaseId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.delete", now, |tx| {
                let found = database(tx, id)?;
                let key = id.to_string();
                let used = DbError::InUse {
                    what: "database",
                    by: "attached apps",
                };
                refuse_if(tx, sql::DATABASE_HAS_APPS, [&key], used)?;
                tx.execute(sql::DELETE_BACKUP_SCHEDULE, [&key])?;
                tx.execute(sql::DELETE_RESTORE, [&key])?;
                tx.execute(sql::DELETE_DATABASE, [&key])?;
                Ok(((), target(found.name.as_str(), &id)))
            })
        })
        .await
    }

    /// The apps attached to the database `id`, by app id.
    ///
    /// # Errors
    ///
    /// As [`Database::managed_database`].
    pub async fn database_apps(&self, id: DatabaseId) -> Result<Vec<DatabaseApp>, DbError> {
        let key = id.to_string();
        self.read(move |conn| {
            rows(
                conn,
                sql::DATABASE_APPS,
                [key],
                |(app, env_name): (String, String)| {
                    Ok(DatabaseApp {
                        app_id: parse(&app, "database app id")?,
                        env_name: parse(&env_name, "database env var name")?,
                    })
                },
            )
        })
        .await
    }

    /// Attaches the app `app_id` to the database `id` (audit
    /// `database.attach`): in one transaction, a connection to the database,
    /// the env var `env_name` with its URL, sealed, and the attachment. The
    /// app sees both at its next deployment.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown database or app,
    /// [`DbError::Invalid`] for a database that is not ready, an app of
    /// another environment or server, or a Docker or Compose app,
    /// [`DbError::Duplicate`] when the app is attached already or has the
    /// env var or a connection of the database's name, the limits of env
    /// vars and connections, and the errors of sealing and writing.
    pub async fn attach_database(
        &self,
        actor: &Actor,
        keyring: Arc<Keyring>,
        id: DatabaseId,
        app_id: AppId,
        env_name: &EnvVarName,
    ) -> Result<(), DbError> {
        let (actor, env_name, now) = (actor.clone(), env_name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.attach", now, |tx| {
                let found = database(tx, id)?;
                let app_key = app_id.to_string();
                let app = find(tx, sql::APP, [&app_key], workload::app, "app")?;
                let invalid = |rule| DbError::Invalid {
                    what: "database attachment",
                    rule,
                };
                if !found.ready {
                    return Err(invalid("a database that has started"));
                }
                if app.environment_id != found.environment_id || app.server_id != found.server_id {
                    return Err(invalid("an app of the database's environment and server"));
                }
                let host = match &app.runtime {
                    AppRuntime::Native => LOOPBACK,
                    AppRuntime::Container(container)
                        if container.engine == ContainerEngine::Podman && !container.compose =>
                    {
                        SLIRP_HOST
                    }
                    AppRuntime::Container(_) => {
                        return Err(invalid("a native or rootless Podman app"));
                    }
                };
                let taken = DbError::Duplicate {
                    what: "database attachment",
                };
                let key = id.to_string();
                refuse_if(tx, sql::DATABASE_APP_ATTACHED, [&key, &app_key], taken)?;
                let address = format!("{LOOPBACK}:{}", found.loopback_port());
                let address = address
                    .parse()
                    .map_err(|_| invalid("a port a connection may reach"))?;
                let connection = connection_name(&found.name)?;
                let made = app_connections::insert(
                    tx,
                    &app,
                    &connection,
                    NewTarget::Address(address),
                    now,
                )?;
                let (_, sealed) = sealed_password(tx, id)?;
                let password = keyring.open_database_password(id, &sealed)?;
                let url = found.url(&password, host, made.port.get());
                env::insert(tx, &keyring, app_id, &env_name, &url, now)?;
                tx.execute(
                    sql::INSERT_DATABASE_APP,
                    params![key, app_key, env_name.as_str()],
                )?;
                let text = format!(
                    "{} -> {} {}",
                    target(found.name.as_str(), &id),
                    target(app.name.as_str(), &app_id),
                    env_name.as_str(),
                );
                Ok(((), text))
            })
        })
        .await
    }

    /// Detaches the app `app_id` from the database `id` (audit
    /// `database.detach`), removing the app's env var of the name that
    /// attaching used and its connection to the database. Both go by name:
    /// a value set over them since is removed too.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when the app is not attached, and the errors of
    /// writing.
    pub async fn detach_database(
        &self,
        actor: &Actor,
        id: DatabaseId,
        app_id: AppId,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.detach", now, |tx| {
                let found = database(tx, id)?;
                let (key, app_key) = (id.to_string(), app_id.to_string());
                let env_name = one(
                    tx,
                    sql::DATABASE_APP_ENV_NAME,
                    [&key, &app_key],
                    |(name,): (String,)| Ok(name),
                )?
                .ok_or(DbError::NotFound {
                    what: "database attachment",
                })?;
                tx.execute(sql::DELETE_ENV_VAR, [&app_key, &env_name])?;
                let connection = connection_name(&found.name)?;
                tx.execute(sql::DELETE_CONNECTION, [&app_key, connection.as_str()])?;
                tx.execute(sql::DELETE_DATABASE_APP, [&key, &app_key])?;
                let text = format!(
                    "{} -> {app_key} {env_name}",
                    target(found.name.as_str(), &id)
                );
                Ok(((), text))
            })
        })
        .await
    }

    /// How many database passwords each key seals, lowest key id first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn database_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.per_owner_key_counts(&PASSWORDS).await
    }

    /// The keys, lowest id first, that open none of up to three database
    /// passwords sealed with them.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading.
    pub async fn database_keys_that_fail(&self, keyring: &Keyring) -> Result<Vec<KeyId>, DbError> {
        self.per_owner_keys_that_fail(&PASSWORDS, keyring).await
    }

    /// Re-seals with the keyring's active key every database password sealed
    /// with another key, as [`Database::rekey_dns_providers`] does.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a password cannot be sealed again, and the
    /// errors of reading and writing; batches already done stay done.
    pub async fn rekey_databases(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_per_owner(&PASSWORDS, keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }
}

/// The name of the connection attaching makes: the database's identity.
fn connection_name(name: &DatabaseName) -> Result<ConnectionName, DbError> {
    format!("db-{name}").parse().map_err(|_| DbError::Corrupt {
        what: "database name",
    })
}
