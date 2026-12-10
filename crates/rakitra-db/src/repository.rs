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
    AppId, AppName, AuditEventId, DomainHost, DomainId, EnvironmentId, EnvironmentName, ProjectId,
    ProjectName, ServerId, ServerName,
};
use rusqlite::{Connection, Params, Row, params};

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::workload::{
    self, App, Domain, Environment, NewApp, Project, Server, ServerRole, target,
};
use crate::{Database, DbError, sql};

/// The first row `sql` finds, decoded.
fn one<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    decode: fn(&Row<'_>) -> Result<T, DbError>,
) -> Result<Option<T>, DbError> {
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query(params)?;
    rows.next()?.map(decode).transpose()
}

/// Every row `sql` finds, decoded.
fn all<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    decode: fn(&Row<'_>) -> Result<T, DbError>,
) -> Result<Vec<T>, DbError> {
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query(params)?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        found.push(decode(row)?);
    }
    Ok(found)
}

/// The answer of a `SELECT EXISTS (…)`.
fn exists(conn: &Connection, sql: &str, params: impl Params) -> Result<bool, DbError> {
    Ok(conn.query_row(sql, params, |row| row.get(0))?)
}

/// Records that `actor` did `action` to `target` at `now`.
fn audit(
    conn: &Connection,
    actor: &Actor,
    action: &str,
    target: &str,
    now: i64,
) -> Result<(), DbError> {
    let id = AuditEventId::generate().to_string();
    conn.execute(
        sql::APPEND_AUDIT,
        params![id, now, actor.name, action, target, actor.source],
    )?;
    Ok(())
}

/// [`DbError::NotFound`] for `what`.
const fn not_found(what: &'static str) -> DbError {
    DbError::NotFound { what }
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
            let tx = conn.transaction()?;
            if exists(&tx, sql::SERVER_NAME_TAKEN, [server.name.as_str()])? {
                return Err(DbError::Duplicate {
                    what: "server name",
                });
            }
            if role == ServerRole::Main && exists(&tx, sql::MAIN_SERVER_EXISTS, [])? {
                return Err(DbError::Duplicate {
                    what: "main server",
                });
            }
            tx.execute(
                sql::INSERT_SERVER,
                params![
                    server.id.to_string(),
                    server.name.as_str(),
                    role.as_str(),
                    server.created_at_unix_ms
                ],
            )?;
            let target = target(server.name.as_str(), &server.id);
            audit(
                &tx,
                &actor,
                "server.add",
                &target,
                server.created_at_unix_ms,
            )?;
            tx.commit()?;
            Ok(server)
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
        self.read(|conn| all(conn, sql::SERVERS, [], workload::server))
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
            let tx = conn.transaction()?;
            let key = id.to_string();
            let server =
                one(&tx, sql::SERVER, [&key], workload::server)?.ok_or(not_found("server"))?;
            if server.role == ServerRole::Main {
                return Err(DbError::Invalid {
                    what: "server",
                    rule: "the main server cannot be removed",
                });
            }
            if exists(&tx, sql::SERVER_HAS_APPS, [&key])? {
                return Err(DbError::InUse {
                    what: "server",
                    by: "apps",
                });
            }
            tx.execute(sql::DELETE_SERVER, [&key])?;
            let target = target(server.name.as_str(), &server.id);
            audit(&tx, &actor, "server.remove", &target, now)?;
            tx.commit()?;
            Ok(())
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
            let tx = conn.transaction()?;
            if exists(&tx, sql::PROJECT_NAME_TAKEN, [project.name.as_str()])? {
                return Err(DbError::Duplicate {
                    what: "project name",
                });
            }
            tx.execute(
                sql::INSERT_PROJECT,
                params![
                    project.id.to_string(),
                    project.name.as_str(),
                    project.created_at_unix_ms
                ],
            )?;
            let target = target(project.name.as_str(), &project.id);
            audit(
                &tx,
                &actor,
                "project.create",
                &target,
                project.created_at_unix_ms,
            )?;
            tx.commit()?;
            Ok(project)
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
        self.read(|conn| all(conn, sql::PROJECTS, [], workload::project))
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
            let tx = conn.transaction()?;
            let key = id.to_string();
            let project =
                one(&tx, sql::PROJECT, [&key], workload::project)?.ok_or(not_found("project"))?;
            if exists(&tx, sql::PROJECT_HAS_ENVIRONMENTS, [&key])? {
                return Err(DbError::InUse {
                    what: "project",
                    by: "environments",
                });
            }
            tx.execute(sql::DELETE_PROJECT, [&key])?;
            let target = target(project.name.as_str(), &project.id);
            audit(&tx, &actor, "project.delete", &target, now)?;
            tx.commit()?;
            Ok(())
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
            let tx = conn.transaction()?;
            let project = project_id.to_string();
            if one(&tx, sql::PROJECT, [&project], workload::project)?.is_none() {
                return Err(not_found("project"));
            }
            let name = environment.name.as_str();
            if exists(&tx, sql::ENVIRONMENT_NAME_TAKEN, [project.as_str(), name])? {
                return Err(DbError::Duplicate {
                    what: "environment name",
                });
            }
            tx.execute(
                sql::INSERT_ENVIRONMENT,
                params![
                    environment.id.to_string(),
                    project,
                    name,
                    environment.created_at_unix_ms
                ],
            )?;
            let target = target(name, &environment.id);
            let now = environment.created_at_unix_ms;
            audit(&tx, &actor, "environment.create", &target, now)?;
            tx.commit()?;
            Ok(environment)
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
        self.read(move |conn| {
            one(
                conn,
                sql::ENVIRONMENT,
                [id.to_string()],
                workload::environment,
            )
        })
        .await
    }

    /// Every environment of a project, by name.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown project, [`DbError::Corrupt`]
    /// for a row that does not decode, and the errors of reading.
    pub async fn environments(&self, project_id: ProjectId) -> Result<Vec<Environment>, DbError> {
        self.read(move |conn| {
            let project = project_id.to_string();
            if one(conn, sql::PROJECT, [&project], workload::project)?.is_none() {
                return Err(not_found("project"));
            }
            all(conn, sql::ENVIRONMENTS, [&project], workload::environment)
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
            let tx = conn.transaction()?;
            let key = id.to_string();
            let environment = one(&tx, sql::ENVIRONMENT, [&key], workload::environment)?
                .ok_or(not_found("environment"))?;
            if exists(&tx, sql::ENVIRONMENT_HAS_APPS, [&key])? {
                return Err(DbError::InUse {
                    what: "environment",
                    by: "apps",
                });
            }
            tx.execute(sql::DELETE_ENVIRONMENT, [&key])?;
            let target = target(environment.name.as_str(), &environment.id);
            audit(&tx, &actor, "environment.delete", &target, now)?;
            tx.commit()?;
            Ok(())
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
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let environment = app.environment_id.to_string();
            if one(&tx, sql::ENVIRONMENT, [&environment], workload::environment)?.is_none() {
                return Err(not_found("environment"));
            }
            let server = app.server_id.to_string();
            if one(&tx, sql::SERVER, [&server], workload::server)?.is_none() {
                return Err(not_found("server"));
            }
            if one(&tx, sql::APP_BY_NAME, [app.name.as_str()], workload::app)?.is_some() {
                return Err(DbError::Duplicate { what: "app name" });
            }
            // At most 2^40 bytes, which an i64 holds. Were it ever not, the
            // CHECK on the column would refuse the saturated value.
            let memory = app
                .memory
                .map(|size| i64::try_from(size.bytes()).unwrap_or(i64::MAX));
            let cpu = app.cpu.map(u16::from);
            tx.execute(
                sql::INSERT_APP,
                params![
                    app.id.to_string(),
                    environment,
                    server,
                    app.name.as_str(),
                    memory,
                    cpu,
                    app.created_at_unix_ms
                ],
            )?;
            let target = target(app.name.as_str(), &app.id);
            audit(&tx, &actor, "app.create", &target, app.created_at_unix_ms)?;
            tx.commit()?;
            Ok(app)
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

    /// Every app of an environment, by name.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown environment, [`DbError::Corrupt`]
    /// for a row that does not decode, and the errors of reading.
    pub async fn apps(&self, environment_id: EnvironmentId) -> Result<Vec<App>, DbError> {
        self.read(move |conn| {
            let environment = environment_id.to_string();
            if one(
                conn,
                sql::ENVIRONMENT,
                [&environment],
                workload::environment,
            )?
            .is_none()
            {
                return Err(not_found("environment"));
            }
            all(conn, sql::APPS, [&environment], workload::app)
        })
        .await
    }

    /// Deletes an app that has no domains left.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::InUse`] while
    /// it has domains, and the errors of writing.
    pub async fn delete_app(&self, actor: &Actor, id: AppId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let key = id.to_string();
            let app = one(&tx, sql::APP, [&key], workload::app)?.ok_or(not_found("app"))?;
            if exists(&tx, sql::APP_HAS_DOMAINS, [&key])? {
                return Err(DbError::InUse {
                    what: "app",
                    by: "domains",
                });
            }
            tx.execute(sql::DELETE_APP, [&key])?;
            let target = target(app.name.as_str(), &app.id);
            audit(&tx, &actor, "app.delete", &target, now)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Adds a domain to an app. Whether a wildcard can get a certificate is
    /// checked where domains are configured, not here.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Duplicate`]
    /// when any app already has the domain, and the errors of writing.
    pub async fn add_domain(
        &self,
        actor: &Actor,
        app_id: AppId,
        host: &DomainHost,
    ) -> Result<Domain, DbError> {
        let domain = Domain {
            id: DomainId::generate(),
            app_id,
            host: host.clone(),
            created_at_unix_ms: now_unix_ms(),
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let app = app_id.to_string();
            if one(&tx, sql::APP, [&app], workload::app)?.is_none() {
                return Err(not_found("app"));
            }
            let hostname = domain.host.hostname().as_str();
            let wildcard = domain.host.is_wildcard();
            if exists(&tx, sql::DOMAIN_TAKEN, params![hostname, wildcard])? {
                return Err(DbError::Duplicate { what: "domain" });
            }
            tx.execute(
                sql::INSERT_DOMAIN,
                params![
                    domain.id.to_string(),
                    app,
                    hostname,
                    wildcard,
                    domain.created_at_unix_ms
                ],
            )?;
            let target = domain.host.to_string();
            audit(
                &tx,
                &actor,
                "domain.add",
                &target,
                domain.created_at_unix_ms,
            )?;
            tx.commit()?;
            Ok(domain)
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
        self.read(move |conn| {
            let app = app_id.to_string();
            if one(conn, sql::APP, [&app], workload::app)?.is_none() {
                return Err(not_found("app"));
            }
            all(conn, sql::DOMAINS, [&app], workload::domain)
        })
        .await
    }

    /// Removes a domain.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown domain, and the errors of
    /// writing.
    pub async fn remove_domain(&self, actor: &Actor, id: DomainId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let key = id.to_string();
            let domain =
                one(&tx, sql::DOMAIN, [&key], workload::domain)?.ok_or(not_found("domain"))?;
            tx.execute(sql::DELETE_DOMAIN, [&key])?;
            audit(&tx, &actor, "domain.remove", &domain.host.to_string(), now)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }
}
