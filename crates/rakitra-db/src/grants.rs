//! What a member may do in which project or environment (ADR 0058).

use rakitra_core::{EnvironmentId, ProjectId, UserId, Username};
use rusqlite::{Connection, params};

use crate::accounts::{Role, find_user, user_target};
use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, children, find, rows};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, sql};

/// What a member may do inside a granted scope, each role also everything
/// the ones before it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum GrantRole {
    /// Read.
    Viewer,
    /// Also create, change and deploy apps.
    Developer,
    /// Also delete, read secrets and manage the scope's members.
    Admin,
}

impl GrantRole {
    /// The stored spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Developer => "developer",
            Self::Admin => "admin",
        }
    }
}

/// Where a grant applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// A project and every environment it has or gets.
    Project(ProjectId),
    /// One environment.
    Environment(EnvironmentId),
}

/// One user's role in one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// Whose it is.
    pub user: UserId,
    /// Their name.
    pub username: Username,
    /// The project, or the one the environment is in.
    pub project: ProjectId,
    /// The environment, or `None` for the whole project.
    pub environment: Option<EnvironmentId>,
    /// What they may do there.
    pub role: GrantRole,
}

/// A role a member's grants must give in a scope for a change to be
/// written ([`Actor::requiring`](crate::Actor::requiring)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Need {
    /// Who must hold it.
    pub user: UserId,
    /// Where.
    pub scope: Scope,
    /// At least this role.
    pub role: GrantRole,
}

/// Refuses as [`DbError::NotFound`] unless the grants still give what
/// `need` asks: a member whose grant was taken back finds nothing there.
pub(crate) fn require(conn: &Connection, need: Need) -> Result<(), DbError> {
    let held = match need.scope {
        Scope::Project(id) => highest(conn, sql::PROJECT_ROLES, need.user, id.to_string())?,
        Scope::Environment(id) => highest(conn, sql::ENVIRONMENT_ROLES, need.user, id.to_string())?,
    };
    if held.is_some_and(|held| held >= need.role) {
        Ok(())
    } else {
        Err(DbError::NotFound { what: "grant" })
    }
}

/// The columns of a `GRANTS_OF_*` statement.
type GrantRow = (String, String, String, Option<String>, String);

fn role(stored: &str) -> Result<GrantRole, DbError> {
    match stored {
        "viewer" => Ok(GrantRole::Viewer),
        "developer" => Ok(GrantRole::Developer),
        "admin" => Ok(GrantRole::Admin),
        _ => Err(DbError::Corrupt { what: "grant role" }),
    }
}

fn grant((user, username, project, environment, stored): GrantRow) -> Result<Grant, DbError> {
    Ok(Grant {
        user: parse(&user, "user id")?,
        username: parse(&username, "username")?,
        project: parse(&project, "project id")?,
        environment: environment
            .map(|id| parse(&id, "environment id"))
            .transpose()?,
        role: role(&stored)?,
    })
}

/// A scope that exists: its stored ids and its audit target.
struct Found {
    project: String,
    environment: Option<String>,
    target: String,
}

fn find_scope(conn: &Connection, scope: Scope) -> Result<Found, DbError> {
    Ok(match scope {
        Scope::Project(id) => {
            let key = id.to_string();
            let project = find(conn, sql::PROJECT, [&key], workload::project, "project")?;
            Found {
                project: key,
                environment: None,
                target: target(project.name.as_str(), &id),
            }
        }
        Scope::Environment(id) => {
            let key = id.to_string();
            let environment = find(
                conn,
                sql::ENVIRONMENT,
                [&key],
                workload::environment,
                "environment",
            )?;
            Found {
                project: environment.project_id.to_string(),
                environment: Some(key),
                target: target(environment.name.as_str(), &id),
            }
        }
    })
}

/// The highest of the roles `statement` finds.
fn highest(
    conn: &Connection,
    statement: &str,
    user: UserId,
    scope: String,
) -> Result<Option<GrantRole>, DbError> {
    let found = rows(
        conn,
        statement,
        [user.to_string(), scope],
        |(stored,): (String,)| role(&stored),
    )?;
    Ok(found.into_iter().max())
}

impl Database {
    /// Gives `user` the role `role` in `scope`, in place of the one they
    /// held on that very scope (`grant.set`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, project or environment,
    /// [`DbError::Invalid`] for an owner, who needs no grant, and the
    /// errors of writing.
    pub async fn set_grant(
        &self,
        actor: &Actor,
        user: UserId,
        scope: Scope,
        role: GrantRole,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "grant.set", now, |tx| {
                let holder = find_user(tx, user)?;
                if holder.role == Role::Owner {
                    return Err(DbError::Invalid {
                        what: "grant",
                        rule: "an owner needs none",
                    });
                }
                let found = find_scope(tx, scope)?;
                let key = user.to_string();
                tx.execute(
                    sql::DELETE_GRANT,
                    params![key, found.project, found.environment],
                )?;
                tx.execute(
                    sql::INSERT_GRANT,
                    params![key, found.project, found.environment, role.as_str(), now],
                )?;
                let target = format!(
                    "{} {} on {}",
                    user_target(&holder),
                    role.as_str(),
                    found.target
                );
                Ok(((), target))
            })
        })
        .await
    }

    /// Takes back the grant `user` holds on `scope` (`grant.remove`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user or scope, or when there is
    /// no such grant, and the errors of writing.
    pub async fn remove_grant(
        &self,
        actor: &Actor,
        user: UserId,
        scope: Scope,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "grant.remove", now, |tx| {
                let holder = find_user(tx, user)?;
                let found = find_scope(tx, scope)?;
                let removed = tx.execute(
                    sql::DELETE_GRANT,
                    params![user.to_string(), found.project, found.environment],
                )?;
                if removed == 0 {
                    return Err(DbError::NotFound { what: "grant" });
                }
                let target = format!("{} on {}", user_target(&holder), found.target);
                Ok(((), target))
            })
        })
        .await
    }

    /// Every grant `user` holds.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn grants_of_user(&self, user: UserId) -> Result<Vec<Grant>, DbError> {
        let key = user.to_string();
        self.read(move |conn| rows(conn, sql::GRANTS_OF_USER, [key], grant))
            .await
    }

    /// The grants made in `scope`: for a project those on it and on its
    /// environments, for an environment its own only.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown scope, [`DbError::Corrupt`] for
    /// a row that does not decode, and the errors of reading.
    pub async fn grants_in(&self, scope: Scope) -> Result<Vec<Grant>, DbError> {
        self.read(move |conn| {
            let (statement, key) = match scope {
                Scope::Project(id) => (sql::GRANTS_OF_PROJECT, id.to_string()),
                Scope::Environment(id) => (sql::GRANTS_OF_ENVIRONMENT, id.to_string()),
            };
            children(
                conn,
                |conn| find_scope(conn, scope).map(drop),
                |conn| rows(conn, statement, [key], grant),
            )
        })
        .await
    }

    /// The role `user`'s grants give them in `scope`: in an environment the
    /// higher of its grant and its project's. `None` when they give none,
    /// as for a scope that does not exist.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a role that does not decode, and the errors
    /// of reading.
    pub async fn granted_role(
        &self,
        user: UserId,
        scope: Scope,
    ) -> Result<Option<GrantRole>, DbError> {
        self.read(move |conn| match scope {
            Scope::Project(id) => highest(conn, sql::PROJECT_ROLES, user, id.to_string()),
            Scope::Environment(id) => highest(conn, sql::ENVIRONMENT_ROLES, user, id.to_string()),
        })
        .await
    }
}
