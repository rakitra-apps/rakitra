//! Creating, reading, listing and deleting servers, projects, environments,
//! apps and domains.
//!
//! Every change runs in one transaction on the writer together with the
//! audit event that records it: either both are stored or neither is. The
//! checks that give an error its meaning (a missing parent, a taken name, a
//! row still in use) run inside that transaction, and the writer is the
//! only one writing, so nothing can change between a check and the write.
//! The database's UNIQUE and foreign-key constraints stay as the backstop.

use rakitra_core::{
    AppId, AppName, AppRuntime, AuditEventId, ContainerOptions, DomainHost, DomainId,
    EnvironmentId, EnvironmentName, Hostname, ProjectId, ProjectName, ServerId, ServerName,
};
use rusqlite::{Connection, Params, Row, params};

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::workload::{
    self, App, AppListing, Domain, Environment, NewApp, Project, Server, ServerRole, domain_target,
    target,
};
use crate::{Database, DbError, sql};

/// The most domains a server holds. Every domain is a route sent to
/// `rakitra-proxy` in one frame of at most 1 MiB; 2,000 routes with the
/// longest hosts still fit (ADR 0017, "Amandemen 5.1d-1").
pub const MAX_DOMAINS: usize = 2000;

/// Every row `sql` finds, read as the columns `R` and decoded.
pub(crate) fn rows<R, T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    decode: fn(R) -> Result<T, DbError>,
) -> Result<Vec<T>, DbError>
where
    R: for<'a> TryFrom<&'a Row<'a>, Error = rusqlite::Error>,
{
    let mut statement = conn.prepare(sql)?;
    statement
        .query_and_then(params, |row| decode(R::try_from(row)?))?
        .collect()
}

/// The first row `sql` finds, if any.
pub(crate) fn one<R, T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    decode: fn(R) -> Result<T, DbError>,
) -> Result<Option<T>, DbError>
where
    R: for<'a> TryFrom<&'a Row<'a>, Error = rusqlite::Error>,
{
    rows(conn, sql, params, decode).map(|found| found.into_iter().next())
}

/// The first row `sql` finds, or [`DbError::NotFound`] for `what`.
pub(crate) fn find<R, T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    decode: fn(R) -> Result<T, DbError>,
    what: &'static str,
) -> Result<T, DbError>
where
    R: for<'a> TryFrom<&'a Row<'a>, Error = rusqlite::Error>,
{
    one(conn, sql, params, decode)?.ok_or(DbError::NotFound { what })
}

/// Runs `parent`, which fails when the parent is missing, then `list`,
/// both on one snapshot: a parent deleted in between cannot pass for one
/// without children.
pub(crate) fn children<T>(
    conn: &Connection,
    parent: impl FnOnce(&Connection) -> Result<(), DbError>,
    list: impl FnOnce(&Connection) -> Result<Vec<T>, DbError>,
) -> Result<Vec<T>, DbError> {
    // Only reads; dropping it ends it.
    let snapshot = conn.unchecked_transaction()?;
    parent(&snapshot)?;
    list(&snapshot)
}

/// `error` when the `SELECT EXISTS (…)` in `sql` answers yes.
pub(crate) fn refuse_if(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    error: DbError,
) -> Result<(), DbError> {
    let found = rows(conn, sql, params, |(exists,): (bool,)| Ok(exists))?;
    if found == [true] { Err(error) } else { Ok(()) }
}

/// The id of the domain of `app` another may redirect to as `host`.
fn redirect_target(conn: &Connection, host: &Hostname, app: &str) -> Result<String, DbError> {
    let found = rows(
        conn,
        sql::REDIRECT_TARGET,
        [host.as_str(), app],
        |(id,): (String,)| Ok(id),
    )?;
    found.into_iter().next().ok_or(DbError::Invalid {
        what: "redirect target",
        rule: "a hostname of the same app that does not itself redirect",
    })
}

/// Runs `work` and records its audit event in one transaction. `work`
/// returns its result and the audit target. An actor acting through a
/// session in sudo mode is checked first, in the same transaction.
pub(crate) fn change<T>(
    conn: &mut Connection,
    actor: &Actor,
    action: &str,
    now: i64,
    work: impl FnOnce(&Connection) -> Result<(T, String), DbError>,
) -> Result<T, DbError> {
    let tx = conn.transaction()?;
    if let Some(sudo) = &actor.sudo {
        let session = sudo.session.to_string();
        let now = (sudo.clock)();
        let held = rows(
            &tx,
            sql::IN_SUDO,
            params![session, now],
            |(held,): (bool,)| Ok(held),
        )?;
        if held != [true] {
            return Err(DbError::SudoEnded);
        }
    }
    for &need in &actor.needs {
        crate::grants::require(&tx, need)?;
    }
    let (done, target) = work(&tx)?;
    let id = AuditEventId::generate().to_string();
    tx.execute(
        sql::APPEND_AUDIT,
        params![id, now, actor.name, action, target, actor.source],
    )?;
    tx.commit()?;
    Ok(done)
}

impl Database {
    /// Adds a server. There can be at most one [`ServerRole::Main`].
    ///
    /// # Errors
    ///
    /// [`DbError::Duplicate`] when the name is taken or a main server
    /// exists, and the errors of writing.
    pub async fn add_server(
        &self,
        actor: &Actor,
        name: &ServerName,
        role: ServerRole,
    ) -> Result<Server, DbError> {
        let server = Server {
            id: ServerId::generate(),
            name: name.clone(),
            role,
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = server.created_at_unix_ms;
            change(conn, &actor, "server.add", now, |tx| {
                let name = server.name.as_str();
                let taken = DbError::Duplicate {
                    what: "server name",
                };
                refuse_if(tx, sql::SERVER_NAME_TAKEN, [name], taken)?;
                if role == ServerRole::Main {
                    let taken = DbError::Duplicate {
                        what: "main server",
                    };
                    refuse_if(tx, sql::MAIN_SERVER_EXISTS, [], taken)?;
                }
                let id = server.id.to_string();
                let row = params![id, name, role.as_str(), now];
                tx.execute(sql::INSERT_SERVER, row)?;
                let target = target(name, &server.id);
                Ok((server, target))
            })
        })
        .await
    }

    /// The server with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn server(&self, id: ServerId) -> Result<Option<Server>, DbError> {
        self.read(move |conn| one(conn, sql::SERVER, [id.to_string()], workload::server))
            .await
    }

    /// Every server, by name.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn servers(&self) -> Result<Vec<Server>, DbError> {
        self.read(|conn| rows(conn, sql::SERVERS, [], workload::server))
            .await
    }

    /// Removes a worker server that no app runs on.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown server, [`DbError::Invalid`]
    /// for the main server, [`DbError::InUse`] while apps run on it, and
    /// the errors of writing.
    pub async fn remove_server(&self, actor: &Actor, id: ServerId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "server.remove", now, |tx| {
                let key = id.to_string();
                let server = find(tx, sql::SERVER, [&key], workload::server, "server")?;
                if server.role == ServerRole::Main {
                    return Err(DbError::Invalid {
                        what: "server",
                        rule: "the main server cannot be removed",
                    });
                }
                let used = DbError::InUse {
                    what: "server",
                    by: "apps",
                };
                refuse_if(tx, sql::SERVER_HAS_APPS, [&key], used)?;
                // Removing a worker revokes it: a certificate counts only
                // while its row exists (ADR 0026).
                tx.execute(sql::DELETE_SERVER_JOIN_TOKENS, [&key])?;
                tx.execute(sql::DELETE_SERVER_CERTIFICATES, [&key])?;
                tx.execute(sql::DELETE_SERVER_KEY, [&key])?;
                // Removal is also how a worker is revoked, so what it
                // still had to clean up must not stand in the way.
                tx.execute(sql::DELETE_SERVER_CLEANUP_PORTS, [&key])?;
                tx.execute(sql::DELETE_SERVER_CLEANUPS, [&key])?;
                tx.execute(sql::DELETE_SERVER, [&key])?;
                Ok(((), target(server.name.as_str(), &server.id)))
            })
        })
        .await
    }

    /// Creates a project.
    ///
    /// # Errors
    ///
    /// [`DbError::Duplicate`] when the name is taken, and the errors of
    /// writing.
    pub async fn create_project(
        &self,
        actor: &Actor,
        name: &ProjectName,
    ) -> Result<Project, DbError> {
        let project = Project {
            id: ProjectId::generate(),
            name: name.clone(),
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = project.created_at_unix_ms;
            change(conn, &actor, "project.create", now, |tx| {
                let name = project.name.as_str();
                let taken = DbError::Duplicate {
                    what: "project name",
                };
                refuse_if(tx, sql::PROJECT_NAME_TAKEN, [name], taken)?;
                let id = project.id.to_string();
                tx.execute(sql::INSERT_PROJECT, params![id, name, now])?;
                let target = target(name, &project.id);
                Ok((project, target))
            })
        })
        .await
    }

    /// The project with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn project(&self, id: ProjectId) -> Result<Option<Project>, DbError> {
        self.read(move |conn| one(conn, sql::PROJECT, [id.to_string()], workload::project))
            .await
    }

    /// Every project, by name.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn projects(&self) -> Result<Vec<Project>, DbError> {
        self.read(|conn| rows(conn, sql::PROJECTS, [], workload::project))
            .await
    }

    /// Deletes a project that has no environments left.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown project, [`DbError::InUse`]
    /// while it has environments, and the errors of writing.
    pub async fn delete_project(&self, actor: &Actor, id: ProjectId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "project.delete", now, |tx| {
                let key = id.to_string();
                let project = find(tx, sql::PROJECT, [&key], workload::project, "project")?;
                let used = DbError::InUse {
                    what: "project",
                    by: "environments",
                };
                refuse_if(tx, sql::PROJECT_HAS_ENVIRONMENTS, [&key], used)?;
                tx.execute(sql::DELETE_PROJECT, [&key])?;
                Ok(((), target(project.name.as_str(), &project.id)))
            })
        })
        .await
    }

    /// Creates an environment in a project.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown project, [`DbError::Duplicate`]
    /// when the project already has an environment of that name, and the
    /// errors of writing.
    pub async fn create_environment(
        &self,
        actor: &Actor,
        project_id: ProjectId,
        name: &EnvironmentName,
    ) -> Result<Environment, DbError> {
        let environment = Environment {
            id: EnvironmentId::generate(),
            project_id,
            name: name.clone(),
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = environment.created_at_unix_ms;
            change(conn, &actor, "environment.create", now, |tx| {
                let project = project_id.to_string();
                find(tx, sql::PROJECT, [&project], workload::project, "project")?;
                let name = environment.name.as_str();
                let taken = DbError::Duplicate {
                    what: "environment name",
                };
                refuse_if(
                    tx,
                    sql::ENVIRONMENT_NAME_TAKEN,
                    params![project, name],
                    taken,
                )?;
                let id = environment.id.to_string();
                tx.execute(sql::INSERT_ENVIRONMENT, params![id, project, name, now])?;
                let target = target(name, &environment.id);
                Ok((environment, target))
            })
        })
        .await
    }

    /// The environment with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn environment(&self, id: EnvironmentId) -> Result<Option<Environment>, DbError> {
        let key = id.to_string();
        self.read(move |conn| one(conn, sql::ENVIRONMENT, [key], workload::environment))
            .await
    }

    /// Every environment of a project, by name.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown project, [`DbError::Corrupt`]
    /// for a row that does not decode, and the errors of reading.
    pub async fn environments(&self, project_id: ProjectId) -> Result<Vec<Environment>, DbError> {
        let project = project_id.to_string();
        self.read(move |conn| {
            children(
                conn,
                |c| find(c, sql::PROJECT, [&project], workload::project, "project").map(drop),
                |c| rows(c, sql::ENVIRONMENTS, [&project], workload::environment),
            )
        })
        .await
    }

    /// Deletes an environment that has no apps left.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown environment, [`DbError::InUse`]
    /// while it has apps, and the errors of writing.
    pub async fn delete_environment(
        &self,
        actor: &Actor,
        id: EnvironmentId,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "environment.delete", now, |tx| {
                let key = id.to_string();
                let decode = workload::environment;
                let environment = find(tx, sql::ENVIRONMENT, [&key], decode, "environment")?;
                let used = DbError::InUse {
                    what: "environment",
                    by: "apps",
                };
                refuse_if(tx, sql::ENVIRONMENT_HAS_APPS, [&key], used)?;
                let used = DbError::InUse {
                    what: "environment",
                    by: "databases",
                };
                refuse_if(tx, sql::ENVIRONMENT_HAS_DATABASES, [&key], used)?;
                tx.execute(sql::DELETE_ENVIRONMENT, [&key])?;
                Ok(((), target(environment.name.as_str(), &environment.id)))
            })
        })
        .await
    }

    /// Creates an app in an environment, to run on a server.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown environment or server,
    /// [`DbError::Duplicate`] when the name is taken, and the errors of
    /// writing.
    pub async fn create_app(&self, actor: &Actor, new: &NewApp) -> Result<App, DbError> {
        let app = App {
            id: AppId::generate(),
            environment_id: new.environment_id,
            server_id: new.server_id,
            name: new.name.clone(),
            memory: new.memory,
            cpu: new.cpu,
            runtime: new.runtime.clone(),
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = app.created_at_unix_ms;
            change(conn, &actor, "app.create", now, |tx| {
                let environment = app.environment_id.to_string();
                let decode = workload::environment;
                find(tx, sql::ENVIRONMENT, [&environment], decode, "environment")?;
                let server = app.server_id.to_string();
                find(tx, sql::SERVER, [&server], workload::server, "server")?;
                let name = app.name.as_str();
                let taken = DbError::Duplicate { what: "app name" };
                refuse_if(tx, sql::APP_NAME_TAKEN, [name], taken)?;
                // A deleted app of the name is still being cleaned up.
                let taken = DbError::Duplicate { what: "app name" };
                refuse_if(tx, sql::APP_NAME_CLEANING, [name], taken)?;
                // A database holds the identity `db-<name>`.
                if let Some(database) = name.strip_prefix("db-") {
                    let taken = DbError::Duplicate {
                        what: "database of the app's name",
                    };
                    refuse_if(tx, sql::DATABASE_NAME_TAKEN, [database], taken)?;
                }
                // At most 2^40 bytes, which an i64 holds. Were it ever not,
                // the CHECK on the column would refuse the saturated value.
                let memory = app
                    .memory
                    .map(|size| i64::try_from(size.bytes()).unwrap_or(i64::MAX));
                let cpu = app.cpu.map(u16::from);
                let id = app.id.to_string();
                let runtime = app.runtime.name();
                let container = app.runtime.container();
                let image = container
                    .and_then(|container| container.image.as_ref())
                    .map(rakitra_core::ImageRef::as_str);
                let port = container.map(|container| container.port.get());
                let writable_root =
                    container.is_some_and(|container| container.options.writable_root);
                let capabilities = container.map_or_else(String::new, |container| {
                    workload::capability_list(&container.options.capabilities)
                });
                let compose = container.is_some_and(|container| container.compose);
                let row = params![
                    id,
                    environment,
                    server,
                    name,
                    memory,
                    cpu,
                    now,
                    runtime,
                    image,
                    port,
                    writable_root,
                    capabilities,
                    compose
                ];
                tx.execute(sql::INSERT_APP, row)?;
                let target = target(name, &app.id);
                Ok((app, target))
            })
        })
        .await
    }

    /// The app with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn app(&self, id: AppId) -> Result<Option<App>, DbError> {
        self.read(move |conn| one(conn, sql::APP, [id.to_string()], workload::app))
            .await
    }

    /// The app named `name`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn app_by_name(&self, name: &AppName) -> Result<Option<App>, DbError> {
        let name = name.clone();
        self.read(move |conn| one(conn, sql::APP_BY_NAME, [name.as_str()], workload::app))
            .await
    }

    /// Every app with the project and environment it lives in, by name;
    /// only the app `name` when one is given.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn app_listings(&self, name: Option<&AppName>) -> Result<Vec<AppListing>, DbError> {
        let name = name.map(|name| name.as_str().to_owned());
        self.read(move |conn| rows(conn, sql::APP_LISTINGS, [name], workload::app_listing))
            .await
    }

    /// Every app of an environment, by name.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown environment, [`DbError::Corrupt`]
    /// for a row that does not decode, and the errors of reading.
    pub async fn apps(&self, environment_id: EnvironmentId) -> Result<Vec<App>, DbError> {
        let environment = environment_id.to_string();
        self.read(move |conn| {
            let decode = workload::environment;
            children(
                conn,
                |c| find(c, sql::ENVIRONMENT, [&environment], decode, "environment").map(drop),
                |c| rows(c, sql::APPS, [&environment], workload::app),
            )
        })
        .await
    }

    /// Replaces what relaxes a container app's defaults (ADR 0045), and
    /// records what it now is in the audit log. It takes effect at the next
    /// deployment.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app,
    /// [`DbError::NotContainerApp`] for a native one, and the errors of
    /// writing.
    pub async fn set_container_options(
        &self,
        actor: &Actor,
        id: AppId,
        options: &ContainerOptions,
    ) -> Result<App, DbError> {
        let (actor, options, now) = (actor.clone(), options.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "app.container_options", now, |tx| {
                let key = id.to_string();
                let mut app = find(tx, sql::APP, [&key], workload::app, "app")?;
                let AppRuntime::Container(container) = &mut app.runtime else {
                    return Err(DbError::NotContainerApp);
                };
                let capabilities = workload::capability_list(&options.capabilities);
                let row = params![key, options.writable_root, capabilities];
                tx.execute(sql::SET_CONTAINER_OPTIONS, row)?;
                let target = format!(
                    "{} writable_root={} capabilities={}",
                    app.name.as_str(),
                    options.writable_root,
                    if capabilities.is_empty() {
                        "none"
                    } else {
                        &capabilities
                    },
                );
                container.options = options;
                Ok((app, target))
            })
        })
        .await
    }

    /// Deletes an app that has no domains, env vars, deployments under way
    /// or connections from other apps left, with its connections, instances, deployments, releases and Git source,
    /// and records it in `app_cleanups` for the deploy engine to remove
    /// what runs on the server. Until that is done, no new app takes its name.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::InUse`] while
    /// it has domains, env vars, deployments under way or connections from
    /// other apps, and the errors of writing.
    pub async fn delete_app(&self, actor: &Actor, id: AppId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "app.delete", now, |tx| {
                let key = id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                let used = DbError::InUse {
                    what: "app",
                    by: "domains",
                };
                refuse_if(tx, sql::APP_HAS_DOMAINS, [&key], used)?;
                let used = DbError::InUse {
                    what: "app",
                    by: "env vars",
                };
                refuse_if(tx, sql::APP_HAS_ENV_VARS, [&key], used)?;
                let used = DbError::InUse {
                    what: "app",
                    by: "connections from other apps",
                };
                refuse_if(tx, sql::APP_HAS_CONNECTIONS_TO_IT, [&key], used)?;
                let used = DbError::InUse {
                    what: "app",
                    by: "deployments under way",
                };
                refuse_if(tx, sql::APP_HAS_UNFINISHED_DEPLOYMENTS, [&key], used)?;
                // Its instances and history go with it, by name rather than
                // in a cascade; the audit log keeps the record. What runs
                // on the server goes after: the deploy engine works through
                // app_cleanups.
                // Its cleanup comes first: the ports its units may still
                // listen on stay reserved until then.
                let server = app.server_id.to_string();
                tx.execute(
                    sql::INSERT_APP_CLEANUP,
                    params![app.name.as_str(), now, server],
                )?;
                tx.execute(sql::INSERT_CLEANUP_PORTS, params![&key, app.name.as_str()])?;
                tx.execute(sql::DELETE_APP_CONNECTIONS, [&key])?;
                tx.execute(sql::DELETE_APP_DATABASES, [&key])?;
                tx.execute(sql::DELETE_APP_INSTANCES, [&key])?;
                tx.execute(sql::DELETE_APP_SITE, [&key])?;
                tx.execute(sql::DELETE_APP_DEPLOYMENTS, [&key])?;
                tx.execute(sql::DELETE_APP_RELEASE_ARGS, [&key])?;
                tx.execute(sql::DELETE_APP_RELEASES, [&key])?;
                tx.execute(sql::DELETE_APP_WEBHOOK_DELIVERIES, [&key])?;
                tx.execute(sql::DELETE_GIT_WEBHOOK, [&key])?;
                tx.execute(sql::DELETE_GIT_TOKEN, [&key])?;
                tx.execute(sql::DELETE_GIT_SOURCE, [&key])?;
                tx.execute(sql::DELETE_APP, [&key])?;
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// Adds a domain to an app. Whether a wildcard can get a certificate is
    /// checked where domains are configured, not here.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Duplicate`]
    /// when any app already has the domain, [`DbError::Full`] when the
    /// server already holds [`MAX_DOMAINS`], and the errors of writing.
    pub async fn add_domain(
        &self,
        actor: &Actor,
        app_id: AppId,
        host: &DomainHost,
    ) -> Result<Domain, DbError> {
        self.insert_domain(actor, app_id, host, None).await
    }

    /// Adds a domain that only redirects to the hostname `target` of the
    /// same app.
    ///
    /// # Errors
    ///
    /// Those of [`Database::add_domain`], and [`DbError::Invalid`] unless
    /// `target` is a hostname of the app that does not itself redirect.
    pub async fn add_redirect(
        &self,
        actor: &Actor,
        app_id: AppId,
        host: &DomainHost,
        target: &Hostname,
    ) -> Result<Domain, DbError> {
        self.insert_domain(actor, app_id, host, Some(target)).await
    }

    async fn insert_domain(
        &self,
        actor: &Actor,
        app_id: AppId,
        host: &DomainHost,
        redirect_to: Option<&Hostname>,
    ) -> Result<Domain, DbError> {
        let domain = Domain {
            id: DomainId::generate(),
            app_id: Some(app_id),
            host: host.clone(),
            redirect_to: redirect_to.cloned(),
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = domain.created_at_unix_ms;
            change(conn, &actor, "domain.add", now, |tx| {
                let app = app_id.to_string();
                let owner = find(tx, sql::APP, [&app], workload::app, "app")?;
                let hostname = domain.host.hostname().as_str();
                let wildcard = domain.host.is_wildcard();
                let taken = DbError::Duplicate { what: "domain" };
                refuse_if(tx, sql::DOMAIN_TAKEN, params![hostname, wildcard], taken)?;
                let count: i64 = tx.query_row(sql::DOMAIN_COUNT, [], |row| row.get(0))?;
                if usize::try_from(count).map_or(true, |count| count >= MAX_DOMAINS) {
                    return Err(DbError::Full {
                        what: "server",
                        of: "domains",
                        max: MAX_DOMAINS,
                    });
                }
                let target = match &domain.redirect_to {
                    Some(host) => Some(redirect_target(tx, host, &app)?),
                    None => None,
                };
                let id = domain.id.to_string();
                let row = params![id, Some(&app), hostname, wildcard, now, target];
                tx.execute(sql::INSERT_DOMAIN, row)?;
                let target = domain_target(&domain.host, &owner.name);
                Ok((domain, target))
            })
        })
        .await
    }

    /// The panel's own domain, if one is set.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn panel_domain(&self) -> Result<Option<Domain>, DbError> {
        self.read(|conn| one(conn, sql::PANEL_DOMAIN, [], workload::domain))
            .await
    }

    /// The domain `*.base`, if there is one.
    ///
    /// # Errors
    ///
    /// Read errors.
    pub async fn wildcard_domain(&self, base: &str) -> Result<Option<Domain>, DbError> {
        let base = base.to_owned();
        self.read(move |conn| one(conn, sql::WILDCARD_DOMAIN, [&base], workload::domain))
            .await
    }

    /// Sets the panel's domain to the exact hostname `host`, replacing the
    /// one it had, with its certificate. Setting the one it has keeps the
    /// row and its certificate, and still goes in the audit log.
    ///
    /// # Errors
    ///
    /// [`DbError::Duplicate`] when an app already has the host,
    /// [`DbError::Full`] when the server already holds [`MAX_DOMAINS`], and
    /// the errors of writing.
    pub async fn set_panel_domain(
        &self,
        actor: &Actor,
        host: &Hostname,
    ) -> Result<Domain, DbError> {
        let domain = Domain {
            id: DomainId::generate(),
            app_id: None,
            host: DomainHost::Exact(host.clone()),
            redirect_to: None,
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = domain.created_at_unix_ms;
            change(conn, &actor, "panel.domain", now, |tx| {
                if crate::panel_mode::is_public(tx)? {
                    return Err(DbError::InUse {
                        what: "panel domain",
                        by: "a public panel",
                    });
                }
                let current = one(tx, sql::PANEL_DOMAIN, [], workload::domain)?;
                if let Some(current) = current {
                    if current.host == domain.host {
                        let label = domain_target(&current.host, &PANEL_LABEL);
                        return Ok((current, label));
                    }
                    let key = current.id.to_string();
                    tx.execute(sql::DELETE_CERTIFICATE, [&key])?;
                    tx.execute(sql::DELETE_DOMAIN, [&key])?;
                }
                let hostname = domain.host.hostname().as_str();
                let taken = DbError::Duplicate { what: "domain" };
                refuse_if(tx, sql::DOMAIN_TAKEN, params![hostname, false], taken)?;
                let count: i64 = tx.query_row(sql::DOMAIN_COUNT, [], |row| row.get(0))?;
                if usize::try_from(count).map_or(true, |count| count >= MAX_DOMAINS) {
                    return Err(DbError::Full {
                        what: "server",
                        of: "domains",
                        max: MAX_DOMAINS,
                    });
                }
                let id = domain.id.to_string();
                let row = params![id, None::<String>, hostname, false, now, None::<String>];
                tx.execute(sql::INSERT_DOMAIN, row)?;
                let label = domain_target(&domain.host, &PANEL_LABEL);
                Ok((domain, label))
            })
        })
        .await
    }

    /// The domain with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn domain(&self, id: DomainId) -> Result<Option<Domain>, DbError> {
        self.read(move |conn| one(conn, sql::DOMAIN, [id.to_string()], workload::domain))
            .await
    }

    /// Every domain of an app, by host, each hostname before the wildcard
    /// over it.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn domains(&self, app_id: AppId) -> Result<Vec<Domain>, DbError> {
        let app = app_id.to_string();
        self.read(move |conn| {
            children(
                conn,
                |c| find(c, sql::APP, [&app], workload::app, "app").map(drop),
                |c| rows(c, sql::DOMAINS, [&app], workload::domain),
            )
        })
        .await
    }

    /// Ends the wait after the failed orders of `domain`, so the next try may
    /// start now, and audits it as `domain.renew`. What was counted stays: the
    /// failures and the last error. A domain with no failed order is left
    /// as it is, and the change is still audited. The update is one
    /// statement, so a try that books its own result meanwhile is not
    /// overwritten.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown domain, [`DbError::SudoEnded`]
    /// when the actor's sudo has ended, and the errors of writing.
    pub async fn end_certificate_wait(
        &self,
        actor: &Actor,
        id: DomainId,
        now_unix_ms: i64,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms);
        self.write(move |conn| {
            change(conn, &actor, "domain.renew", now, |tx| {
                let key = id.to_string();
                let domain = find(tx, sql::DOMAIN, [&key], workload::domain, "domain")?;
                let owner = domain_owner(tx, &domain)?;
                tx.execute(sql::END_CERTIFICATE_WAIT, params![key, now])?;
                Ok(((), domain_target(&domain.host, &owner)))
            })
        })
        .await
    }

    /// Removes a domain, its certificate with it.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown domain, [`DbError::InUse`]
    /// while another domain redirects to it, and the errors of writing.
    pub async fn remove_domain(&self, actor: &Actor, id: DomainId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "domain.remove", now, |tx| {
                let key = id.to_string();
                let domain = find(tx, sql::DOMAIN, [&key], workload::domain, "domain")?;
                let owner = domain_owner(tx, &domain)?;
                let target = DbError::InUse {
                    what: "domain",
                    by: "redirects",
                };
                refuse_if(tx, sql::DOMAIN_IS_TARGET, [&key], target)?;
                tx.execute(sql::DELETE_CERTIFICATE, [&key])?;
                tx.execute(sql::DELETE_DOMAIN, [&key])?;
                Ok(((), domain_target(&domain.host, &owner)))
            })
        })
        .await
    }
}

/// What the audit trail names as the owner of the panel's domain.
pub(crate) const PANEL_LABEL: &str = "panel";

/// The audit name of what owns `domain`: its app, or the panel.
pub(crate) fn domain_owner(tx: &rusqlite::Connection, domain: &Domain) -> Result<String, DbError> {
    let Some(app_id) = domain.app_id else {
        return Ok(PANEL_LABEL.to_owned());
    };
    let key = app_id.to_string();
    let owner = find(tx, sql::APP, [&key], workload::app, "app")?;
    Ok(owner.name.to_string())
}
