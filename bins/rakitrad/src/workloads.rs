//! Projects, environments, apps and servers (step 2.5d): what the API
//! reads, creates and deletes of them.
//!
//! Every operation takes the permit for itself, so its audit actor comes
//! from it. Deleting a project needs sudo mode, which the database checks
//! again when it writes ([`rakitra_db::Actor::in_sudo`]). Input arrives as
//! text and is parsed here, once, into the `rakitra_core` types.

use rakitra_core::{
    AppId, AppName, AppRuntime, Capability, ConnectionAddress, ConnectionName, Container,
    ContainerEngine, ContainerOptions, ContainerPort, CpuQuota, EnvironmentId, EnvironmentName,
    ImageRef, MemorySize, ProjectId, ProjectName, ServerId, ServerName,
};
use rakitra_db::{
    Actor, App, AppConnection, AppListing, AppNetwork, Database, DbError, Environment, NewApp,
    NewTarget, Project, Server, ServerRole,
};

use tracing::info;

use crate::access::{Authorized, ops};

/// The name rakitrad gives the main server it registers.
pub const MAIN_SERVER: &str = "main";

/// Why an operation on projects, environments, apps or servers did not go
/// through.
#[derive(Debug)]
#[non_exhaustive]
pub enum WorkloadError {
    /// The name breaks the rules for its kind of name.
    NameInvalid,
    /// The memory limit is not a size rakitrad takes.
    MemoryInvalid,
    /// The CPU limit is not a quota rakitrad takes.
    CpuInvalid,
    /// The image is not a reference that names its registry.
    ImageInvalid,
    /// The container port is not a port.
    PortInvalid,
    /// The engine is not one, or cannot do what was asked.
    EngineUnsupported,
    /// A container app was to be created on a worker.
    /// A capability is not one a container app may get.
    CapabilityInvalid,
    /// The app does not run in a container.
    NotContainerApp,
    /// A connection does not name one other app on the server or one
    /// address an app may reach.
    ConnectionInvalid,
    /// There are as many connections as there may be.
    ConnectionLimit,
    /// What the request names does not exist.
    NotFound,
    /// Another one of its kind has the name.
    NameTaken,
    /// Something still belongs to it.
    InUse,
    /// Sudo mode ended before the change was written.
    SudoEnded,
    /// The database failed.
    Internal(anyhow::Error),
}

impl std::fmt::Display for WorkloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NameInvalid => "the name breaks the rules",
            Self::MemoryInvalid => "the memory limit is not a size rakitrad takes",
            Self::CpuInvalid => "the CPU limit is not a quota rakitrad takes",
            Self::ImageInvalid => "the image does not name its registry, or is not a reference",
            Self::PortInvalid => "the container port is not a port",
            Self::EngineUnsupported => "the container engine cannot do that",
            Self::CapabilityInvalid => "a capability is not one a container app may get",
            Self::NotContainerApp => "the app does not run in a container",
            Self::ConnectionInvalid => "a connection cannot reach that",
            Self::ConnectionLimit => "there are as many connections as there may be",
            Self::NotFound => "there is no such thing",
            Self::NameTaken => "the name is taken",
            Self::InUse => "something still belongs to it",
            Self::SudoEnded => "sudo mode ended before the change was written",
            Self::Internal(_) => "the database failed",
        })
    }
}

impl std::error::Error for WorkloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<DbError> for WorkloadError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::NotFound { .. } => Self::NotFound,
            DbError::Duplicate { .. } => Self::NameTaken,
            DbError::NotContainerApp => Self::NotContainerApp,
            DbError::Invalid {
                what: "connection target",
                ..
            } => Self::ConnectionInvalid,
            DbError::Full {
                of: "connections", ..
            } => Self::ConnectionLimit,
            DbError::InUse { .. } => Self::InUse,
            DbError::SudoEnded => Self::SudoEnded,
            other => Self::Internal(other.into()),
        }
    }
}

/// `text` as a name of type `N`.
fn name<N: std::str::FromStr>(text: &str) -> Result<N, WorkloadError> {
    text.parse().map_err(|_| WorkloadError::NameInvalid)
}

/// `found`, or [`WorkloadError::NotFound`] when there is none.
fn found<T>(found: Option<T>) -> Result<T, WorkloadError> {
    found.ok_or(WorkloadError::NotFound)
}

/// Every project, by name.
///
/// # Errors
///
/// [`WorkloadError::Internal`] when the database fails.
pub async fn projects(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
) -> Result<Vec<Project>, WorkloadError> {
    Ok(database.projects().await?)
}

/// The project `id`.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] when there is none, and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn project(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    id: ProjectId,
) -> Result<Project, WorkloadError> {
    found(database.project(id).await?)
}

/// Creates the project `typed`.
///
/// # Errors
///
/// [`WorkloadError::NameInvalid`], [`WorkloadError::NameTaken`], and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn create_project(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    typed: &str,
) -> Result<Project, WorkloadError> {
    let name: ProjectName = name(typed)?;
    Ok(database.create_project(permit.actor(), &name).await?)
}

/// Deletes the project `id`, which must have no environment left.
///
/// # Errors
///
/// [`WorkloadError::NotFound`], [`WorkloadError::InUse`],
/// [`WorkloadError::SudoEnded`], and [`WorkloadError::Internal`] when the
/// database fails.
pub async fn delete_project(
    database: &Database,
    permit: Authorized<'_, ops::DeleteProject>,
    id: ProjectId,
) -> Result<(), WorkloadError> {
    Ok(database.delete_project(permit.actor(), id).await?)
}

/// Every environment of the project `id`, by name.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] for an unknown project, and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn environments(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    project: ProjectId,
) -> Result<Vec<Environment>, WorkloadError> {
    Ok(database.environments(project).await?)
}

/// The environment `id`.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] when there is none, and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn environment(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    id: EnvironmentId,
) -> Result<Environment, WorkloadError> {
    found(database.environment(id).await?)
}

/// Creates the environment `typed` in the project `project`.
///
/// # Errors
///
/// [`WorkloadError::NameInvalid`], [`WorkloadError::NotFound`] for an
/// unknown project, [`WorkloadError::NameTaken`], and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn create_environment(
    database: &Database,
    permit: Authorized<'_, ops::Administer>,
    project: ProjectId,
    typed: &str,
) -> Result<Environment, WorkloadError> {
    let name: EnvironmentName = name(typed)?;
    Ok(database
        .create_environment(permit.actor(), project, &name)
        .await?)
}

/// Deletes the environment `id`, which must have no app left.
///
/// # Errors
///
/// [`WorkloadError::NotFound`], [`WorkloadError::InUse`], and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn delete_environment(
    database: &Database,
    permit: Authorized<'_, ops::Administer>,
    id: EnvironmentId,
) -> Result<(), WorkloadError> {
    Ok(database.delete_environment(permit.actor(), id).await?)
}

/// Every app of the environment `environment`, by name.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] for an unknown environment, and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn apps(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    environment: EnvironmentId,
) -> Result<Vec<App>, WorkloadError> {
    Ok(database.apps(environment).await?)
}

/// Every app with the project and environment it lives in, by name; only
/// the app `name` when one is given, and none when there is no such app.
///
/// # Errors
///
/// [`WorkloadError::Internal`] when the database fails.
pub async fn app_listings(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    name: Option<&AppName>,
) -> Result<Vec<AppListing>, WorkloadError> {
    Ok(database.app_listings(name).await?)
}

/// The app `id`.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] when there is none, and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn app(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    id: AppId,
) -> Result<App, WorkloadError> {
    found(database.app(id).await?)
}

/// The container of a new app, as typed.
#[derive(Debug, Clone, Copy)]
pub struct TypedContainer<'a> {
    /// Its image; without one, it is built from the app's source.
    pub image: Option<&'a str>,
    /// Whether it runs the Compose file of its source; then without an image.
    pub compose: bool,
    /// The port it listens on inside the container.
    pub port: u16,
    /// What runs it; Podman when `None`.
    pub engine: Option<&'a str>,
}

/// An app to create, as typed: its name, and optionally the server to run
/// it on and its memory and CPU limits.
#[derive(Debug, Clone, Copy)]
pub struct TypedApp<'a> {
    /// Its name.
    pub name: &'a str,
    /// The id of its server; the main server when `None`.
    pub server: Option<&'a str>,
    /// Its memory limit, such as `512M`.
    pub memory: Option<&'a str>,
    /// Its CPU limit, such as `50%`.
    pub cpu: Option<&'a str>,
    /// The container of a Podman app; a native app when `None`.
    pub container: Option<TypedContainer<'a>>,
}

/// Creates the app `typed` in the environment `environment`.
///
/// # Errors
///
/// [`WorkloadError::NameInvalid`], [`WorkloadError::MemoryInvalid`],
/// [`WorkloadError::CpuInvalid`], [`WorkloadError::ImageInvalid`],
/// [`WorkloadError::PortInvalid`], [`WorkloadError::EngineUnsupported`],
/// [`WorkloadError::NotFound`] for an unknown environment or server, [`WorkloadError::NameTaken`], and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn create_app(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    environment: EnvironmentId,
    typed: TypedApp<'_>,
) -> Result<App, WorkloadError> {
    let name: AppName = name(typed.name)?;
    let memory = typed
        .memory
        .map(str::parse::<MemorySize>)
        .transpose()
        .map_err(|_| WorkloadError::MemoryInvalid)?;
    let cpu = typed
        .cpu
        .map(str::parse::<CpuQuota>)
        .transpose()
        .map_err(|_| WorkloadError::CpuInvalid)?;
    let runtime = match typed.container {
        None => AppRuntime::Native,
        // A Compose file names its own images.
        Some(container) if container.compose && container.image.is_some() => {
            return Err(WorkloadError::ImageInvalid);
        }
        Some(container) => AppRuntime::Container(Container {
            engine: engine(container)?,
            image: container
                .image
                .map(str::parse::<ImageRef>)
                .transpose()
                .map_err(|_| WorkloadError::ImageInvalid)?,
            compose: container.compose,
            port: ContainerPort::try_from(container.port)
                .map_err(|_| WorkloadError::PortInvalid)?,
            options: ContainerOptions::default(),
        }),
    };
    let server_id = match typed.server {
        // An id that does not parse names no server.
        Some(text) => text
            .parse::<ServerId>()
            .map_err(|_| WorkloadError::NotFound)?,
        None => main_server(database).await?.id,
    };
    let new = NewApp {
        environment_id: environment,
        server_id,
        name,
        memory,
        cpu,
        runtime,
    };
    Ok(database.create_app(permit.actor(), &new).await?)
}

/// The engine of a new container app. Docker runs one image: Compose files
/// are for Podman only.
fn engine(typed: TypedContainer<'_>) -> Result<ContainerEngine, WorkloadError> {
    let engine = typed
        .engine
        .map(str::parse::<ContainerEngine>)
        .transpose()
        .map_err(|_| WorkloadError::EngineUnsupported)?
        .unwrap_or(ContainerEngine::Podman);
    if engine == ContainerEngine::Docker && typed.compose {
        return Err(WorkloadError::EngineUnsupported);
    }
    Ok(engine)
}

/// Replaces what relaxes the defaults of the container app `id`: a writable
/// root filesystem and the capabilities named. It takes effect at the next
/// deployment.
///
/// # Errors
///
/// [`WorkloadError::CapabilityInvalid`], [`WorkloadError::NotFound`],
/// [`WorkloadError::NotContainerApp`], [`WorkloadError::EngineUnsupported`]
/// for a Docker app, [`WorkloadError::SudoEnded`], and
/// [`WorkloadError::Internal`] when the database fails.
pub async fn set_container_options(
    database: &Database,
    permit: Authorized<'_, ops::RelaxContainer>,
    id: AppId,
    writable_root: bool,
    capabilities: &[String],
) -> Result<App, WorkloadError> {
    let capabilities = capabilities
        .iter()
        .map(|name| name.parse::<Capability>())
        .collect::<Result<_, _>>()
        .map_err(|_| WorkloadError::CapabilityInvalid)?;
    let options = ContainerOptions {
        writable_root,
        capabilities,
    };
    // The defaults themselves are accepted: they relax nothing.
    if options != ContainerOptions::default() {
        let app = found(database.app(id).await?)?;
        let docker = app
            .runtime
            .container()
            .is_some_and(|container| container.engine == ContainerEngine::Docker);
        if docker {
            return Err(WorkloadError::EngineUnsupported);
        }
    }
    Ok(database
        .set_container_options(permit.actor(), id, &options)
        .await?)
}

/// The name and target of a new connection: exactly one of `app_id` and
/// `address`.
///
/// # Errors
///
/// [`WorkloadError::NameInvalid`] and [`WorkloadError::ConnectionInvalid`].
pub fn connection_request(
    text: &str,
    app_id: Option<&str>,
    address: Option<&str>,
) -> Result<(ConnectionName, NewTarget), WorkloadError> {
    let target = match (app_id, address) {
        (Some(id), None) => id.parse().map(NewTarget::App).ok(),
        (None, Some(address)) => address.parse().map(NewTarget::Address).ok(),
        _ => None,
    };
    let target = target.ok_or(WorkloadError::ConnectionInvalid)?;
    Ok((name(text)?, target))
}

/// The strict flag and connections of the app `id`.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] and [`WorkloadError::Internal`].
pub async fn app_network(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    id: AppId,
) -> Result<AppNetwork, WorkloadError> {
    Ok(database.app_network(id).await?)
}

/// Connects the app `id` to the app `target`.
///
/// # Errors
///
/// [`WorkloadError::NotFound`], [`WorkloadError::NameTaken`],
/// [`WorkloadError::ConnectionInvalid`], [`WorkloadError::ConnectionLimit`]
/// and [`WorkloadError::Internal`].
pub async fn connect_app(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    id: AppId,
    name: &ConnectionName,
    target: AppId,
) -> Result<AppConnection, WorkloadError> {
    let target = NewTarget::App(target);
    Ok(database
        .add_connection(permit.actor(), id, name, target)
        .await?)
}

/// Connects the app `id` to an address. It takes sudo mode: the address is
/// outside what Rakitra guards.
///
/// # Errors
///
/// [`WorkloadError::NotFound`], [`WorkloadError::NameTaken`],
/// [`WorkloadError::ConnectionLimit`], [`WorkloadError::SudoEnded`] and
/// [`WorkloadError::Internal`].
pub async fn connect_address(
    database: &Database,
    permit: Authorized<'_, ops::RelaxNetwork>,
    id: AppId,
    name: &ConnectionName,
    address: ConnectionAddress,
) -> Result<AppConnection, WorkloadError> {
    let target = NewTarget::Address(address);
    Ok(database
        .add_connection(permit.actor(), id, name, target)
        .await?)
}

/// Removes the connection `name` of the app `id`.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] and [`WorkloadError::Internal`].
pub async fn disconnect(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    id: AppId,
    name: &ConnectionName,
) -> Result<(), WorkloadError> {
    Ok(database.remove_connection(permit.actor(), id, name).await?)
}

/// Turns strict mode of the app `id` on.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] and [`WorkloadError::Internal`].
pub async fn restrict(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    id: AppId,
) -> Result<AppNetwork, WorkloadError> {
    Ok(database.set_strict(permit.actor(), id, true).await?)
}

/// Turns strict mode of the app `id` off, which takes sudo mode.
///
/// # Errors
///
/// [`WorkloadError::NotFound`], [`WorkloadError::SudoEnded`] and
/// [`WorkloadError::Internal`].
pub async fn unrestrict(
    database: &Database,
    permit: Authorized<'_, ops::RelaxNetwork>,
    id: AppId,
) -> Result<AppNetwork, WorkloadError> {
    Ok(database.set_strict(permit.actor(), id, false).await?)
}

/// Deletes an app that has no domain, env var or deployment under way
/// left; the deploy engine then removes what ran of it on the server.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] for an unknown app, [`WorkloadError::InUse`]
/// while something still belongs to it, and [`WorkloadError::Internal`]
/// when the database fails.
pub async fn delete_app(
    database: &Database,
    permit: Authorized<'_, ops::Administer>,
    id: AppId,
) -> Result<(), WorkloadError> {
    Ok(database.delete_app(permit.actor(), id).await?)
}

/// Every server, by name.
///
/// # Errors
///
/// [`WorkloadError::Internal`] when the database fails.
pub async fn servers(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
) -> Result<Vec<Server>, WorkloadError> {
    Ok(database.servers().await?)
}

/// The main server.
///
/// # Errors
///
/// [`WorkloadError::NotFound`] when there is none, and
/// [`WorkloadError::Internal`] when the database fails.
async fn main_server(database: &Database) -> Result<Server, WorkloadError> {
    let servers = database.servers().await?;
    found(
        servers
            .into_iter()
            .find(|server| server.role == ServerRole::Main),
    )
}

/// Registers this server as the main server, named [`MAIN_SERVER`], when
/// there is none yet: on the first start, so an app always has a server to
/// run on. Audited as `rakitrad` from `start`, and logged. Returns
/// whether it did.
///
/// Only one rakitrad runs on a data directory, so nothing else adds a
/// main server between the look and the write.
///
/// # Errors
///
/// When the database fails, or a worker already has the name.
pub async fn register_main(database: &Database) -> anyhow::Result<bool> {
    let servers = database.servers().await?;
    if servers.iter().any(|server| server.role == ServerRole::Main) {
        return Ok(false);
    }
    if servers
        .iter()
        .any(|server| server.name.as_str() == MAIN_SERVER)
    {
        anyhow::bail!(
            "a worker is named {MAIN_SERVER}, the name rakitrad registers this server \
             under; remove that worker first"
        );
    }
    let actor = Actor::new("rakitrad", "start")?;
    let name: ServerName = MAIN_SERVER.parse()?;
    database.add_server(&actor, &name, ServerRole::Main).await?;
    info!(
        name = MAIN_SERVER,
        "registered this server as the main server"
    );
    Ok(true)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_worker_named_main_stops_the_registration() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        database
            .add_server(&actor, &MAIN_SERVER.parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();

        let error = register_main(&database).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "a worker is named main, the name rakitrad registers this server under; \
             remove that worker first"
        );
        assert_eq!(database.servers().await.unwrap().len(), 1);
        database.close().await.unwrap();
    }

    #[test]
    fn every_error_says_what_went_wrong() {
        rakitra_testkit::log::init();
        let all = [
            (WorkloadError::NameInvalid, "the name breaks the rules"),
            (
                WorkloadError::MemoryInvalid,
                "the memory limit is not a size rakitrad takes",
            ),
            (
                WorkloadError::CpuInvalid,
                "the CPU limit is not a quota rakitrad takes",
            ),
            (
                WorkloadError::ImageInvalid,
                "the image does not name its registry, or is not a reference",
            ),
            (
                WorkloadError::PortInvalid,
                "the container port is not a port",
            ),
            (
                WorkloadError::EngineUnsupported,
                "the container engine cannot do that",
            ),
            (
                WorkloadError::CapabilityInvalid,
                "a capability is not one a container app may get",
            ),
            (
                WorkloadError::NotContainerApp,
                "the app does not run in a container",
            ),
            (
                WorkloadError::ConnectionInvalid,
                "a connection cannot reach that",
            ),
            (
                WorkloadError::ConnectionLimit,
                "there are as many connections as there may be",
            ),
            (WorkloadError::NotFound, "there is no such thing"),
            (WorkloadError::NameTaken, "the name is taken"),
            (WorkloadError::InUse, "something still belongs to it"),
            (
                WorkloadError::SudoEnded,
                "sudo mode ended before the change was written",
            ),
            (
                WorkloadError::Internal(anyhow::anyhow!("disk on fire")),
                "the database failed",
            ),
        ];

        for (error, text) in all {
            assert_eq!(error.to_string(), text);
            let has_source = std::error::Error::source(&error).is_some();
            assert_eq!(has_source, matches!(error, WorkloadError::Internal(_)));
        }
    }

    #[test]
    fn database_errors_become_what_the_caller_can_act_on() {
        rakitra_testkit::log::init();
        let mapped = [
            DbError::NotFound { what: "project" },
            DbError::Duplicate {
                what: "project name",
            },
            DbError::InUse {
                what: "project",
                by: "environments",
            },
            DbError::SudoEnded,
            DbError::Invalid {
                what: "audit actor",
                rule: "must be 1 to 256 bytes long",
            },
        ]
        .map(WorkloadError::from);

        assert!(matches!(
            mapped,
            [
                WorkloadError::NotFound,
                WorkloadError::NameTaken,
                WorkloadError::InUse,
                WorkloadError::SudoEnded,
                WorkloadError::Internal(_),
            ]
        ));
    }
}
