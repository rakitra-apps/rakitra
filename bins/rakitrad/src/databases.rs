//! Managed databases (ADR 0062): what is done on the server to make one
//! and to remove it. What is stored about them is in `rakitra-db`; the API
//! asks for the permit before it calls anything here.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context as _;
use rakitra_core::{
    AppName, ContainerEngine, DatabaseEngine, DatabaseId, DatabaseRuntime, EnvVarName, ImageRef,
    MemorySize, PASSWORD_VARIABLE,
};
use rakitra_crypto::Keyring;
use rakitra_db::{Actor, Database, ManagedDatabase};
use rakitra_ipc::helper::{DatabaseUnitSpec, HelperFailure, HelperRequest, ServiceAction};
use rakitra_runtime::{HelperClient, RuntimeError};
use secrecy::SecretString;
use tracing::{info, warn};

use crate::deploy::env_file;
use crate::deploy::layout::Layout;

/// The server side of the databases.
#[derive(Debug, Clone, Default)]
pub(crate) struct DatabaseHost {
    /// Where env files are staged; `None` when there is none, and then no
    /// database can be made.
    layout: Option<Arc<Layout>>,
    /// The databases the server is working on: one at a time each.
    busy: Arc<Mutex<HashSet<DatabaseId>>>,
}

/// Holds a database busy until dropped.
pub(crate) struct Busy {
    busy: Arc<Mutex<HashSet<DatabaseId>>>,
    id: DatabaseId,
}

impl Drop for Busy {
    fn drop(&mut self) {
        // A set holds no half-done state, so a poisoned lock is still good.
        self.busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

impl DatabaseHost {
    /// Databases whose env files are staged under `data_dir`.
    pub(crate) fn installed(data_dir: PathBuf) -> Self {
        Self {
            layout: Some(Arc::new(Layout::installed(&data_dir))),
            busy: Arc::default(),
        }
    }

    /// Whether databases can be made here.
    pub(crate) const fn can_provision(&self) -> bool {
        self.layout.is_some()
    }

    /// Holds `id` busy, or `None` when it is busy already.
    pub(crate) fn hold(&self, id: DatabaseId) -> Option<Busy> {
        self.busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id)
            .then(|| Busy {
                busy: Arc::clone(&self.busy),
                id,
            })
    }

    /// Whether the server is working on `id`.
    pub(crate) fn is_busy(&self, id: DatabaseId) -> bool {
        self.busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id)
    }

    /// Stages and installs the env file holding `password` under each name
    /// of `variables`.
    async fn install_password(
        &self,
        helper: &HelperClient,
        identity: &AppName,
        variables: &[&str],
        password: &SecretString,
    ) -> anyhow::Result<()> {
        let layout = Arc::clone(
            self.layout
                .as_ref()
                .context("no place to stage env files")?,
        );
        let vars = variables
            .iter()
            .map(|name| Ok((name.parse::<EnvVarName>()?, password.clone())))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let text = env_file::render(&vars)?;
        let staged = identity.clone();
        tokio::task::spawn_blocking(move || layout.stage_env(&staged, &text))
            .await
            .context("staging the database's env file")??;
        helper
            .carry_out(HelperRequest::InstallEnvFile {
                app: identity.clone(),
            })
            .await?;
        Ok(())
    }
}

/// Makes `record` on the server and marks it ready. A failure is logged and
/// leaves it not ready: delete it and create it again.
pub(crate) async fn provision(
    host: DatabaseHost,
    helper: HelperClient,
    database: Database,
    keyring: Arc<Keyring>,
    record: ManagedDatabase,
    held: Busy,
) {
    match start(&host, &helper, &database, &keyring, &record).await {
        Ok(()) => info!(database = %record.name, "database started"),
        Err(error) => warn!(
            database = %record.name,
            error = format!("{error:#}"),
            "starting a database failed; delete it and create it again"
        ),
    }
    drop(held);
}

async fn start(
    host: &DatabaseHost,
    helper: &HelperClient,
    database: &Database,
    keyring: &Keyring,
    record: &ManagedDatabase,
) -> anyhow::Result<()> {
    let identity = record.name.identity()?;
    let password = database.database_password(keyring, record.id).await?;
    let image = match record.runtime {
        DatabaseRuntime::Native => {
            host.install_password(helper, &identity, &[PASSWORD_VARIABLE], &password)
                .await?;
            helper
                .carry_out(HelperRequest::CreateNativeDatabase {
                    name: record.name.clone(),
                })
                .await?;
            None
        }
        DatabaseRuntime::Container => {
            Some(start_container(host, helper, record, &identity, &password).await?)
        }
    };
    let actor = Actor::new("rakitrad", "database")?;
    database
        .set_database_ready(&actor, record.id, image.as_ref())
        .await?;
    Ok(())
}

async fn start_container(
    host: &DatabaseHost,
    helper: &HelperClient,
    record: &ManagedDatabase,
    identity: &AppName,
    password: &SecretString,
) -> anyhow::Result<ImageRef> {
    for request in [
        HelperRequest::CreateAppUser {
            app: identity.clone(),
        },
        HelperRequest::AllocateSubIds {
            app: identity.clone(),
        },
    ] {
        helper.carry_out(request).await?;
    }
    let tag: ImageRef = record.engine.image().parse()?;
    let digest = helper
        .image(HelperRequest::PullImage {
            app: identity.clone(),
            engine: ContainerEngine::Podman,
            image: tag.clone(),
            memory: MemorySize::IMAGE_PULL,
        })
        .await?;
    let image = tag.pinned(&digest);
    host.install_password(
        helper,
        identity,
        record.engine.password_variables(),
        password,
    )
    .await?;
    let port = record.port.context("a container database has a port")?;
    let spec = DatabaseUnitSpec {
        name: record.name.clone(),
        engine: record.engine,
        port,
        image: image.clone(),
        memory: record.memory,
    };
    for request in [
        HelperRequest::WriteDatabaseUnit { spec },
        HelperRequest::DatabaseService {
            name: record.name.clone(),
            action: ServiceAction::Start,
        },
    ] {
        helper.carry_out(request).await?;
    }
    Ok(image.to_string().parse()?)
}

/// Removes `record` and its data from the server.
///
/// # Errors
///
/// The helper's refusal or failure to be reached. For a database that never
/// started, a server without what it takes to run one is not a failure:
/// there is nothing to remove.
pub(crate) async fn remove(helper: &HelperClient, record: &ManagedDatabase) -> anyhow::Result<()> {
    let identity = record.name.identity()?;
    let removed = remove_parts(helper, record, identity).await;
    match removed {
        Err(RuntimeError::Refused(HelperFailure::NotInstalled)) if !record.ready => Ok(()),
        removed => Ok(removed?),
    }
}

async fn remove_parts(
    helper: &HelperClient,
    record: &ManagedDatabase,
    identity: AppName,
) -> Result<(), RuntimeError> {
    let name = record.name.clone();
    let data = HelperRequest::RemoveAppData {
        app: identity.clone(),
    };
    match record.runtime {
        DatabaseRuntime::Native => {
            helper
                .carry_out(HelperRequest::DropNativeDatabase { name })
                .await?;
            helper.carry_out(data).await
        }
        DatabaseRuntime::Container => {
            helper
                .carry_out(HelperRequest::RemoveDatabaseUnit { name })
                .await?;
            // Data first: the user must outlive its files.
            helper.carry_out(data).await?;
            helper
                .carry_out(HelperRequest::DeleteAppUser { app: identity })
                .await
        }
    }
}

/// The memory limit of a database of `engine` when the request names none.
pub(crate) const fn default_memory(engine: DatabaseEngine) -> &'static str {
    match engine {
        DatabaseEngine::Valkey => "128M",
        DatabaseEngine::Mongodb => "512M",
        DatabaseEngine::Postgres | DatabaseEngine::Mariadb => "256M",
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_database_is_held_by_one_at_a_time() {
        rakitra_testkit::log::init();
        let host = DatabaseHost::default();
        let id = DatabaseId::generate();

        let held = host.hold(id);

        assert!(held.is_some());
        assert!(host.hold(id).is_none());
        assert!(host.is_busy(id));
        assert!(host.hold(DatabaseId::generate()).is_some());
        drop(held);
        assert!(!host.is_busy(id));
    }

    #[test]
    fn every_engine_has_a_default_memory_limit_in_bounds() {
        rakitra_testkit::log::init();
        for engine in [
            DatabaseEngine::Postgres,
            DatabaseEngine::Mariadb,
            DatabaseEngine::Valkey,
            DatabaseEngine::Mongodb,
        ] {
            assert!(default_memory(engine).parse::<MemorySize>().is_ok());
        }
    }
}
