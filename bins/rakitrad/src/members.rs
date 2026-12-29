//! Who may do what in a project or an environment (ADR 0058): seeing the
//! members of a scope, and giving and taking their roles there.

use rakitra_core::Username;
use rakitra_db::{Database, DbError, Grant, GrantRole, Scope};

use crate::access::{Authorized, ops};

/// Why a member could not be changed.
#[derive(Debug)]
pub(crate) enum MemberError {
    /// No such scope, user or grant.
    NotFound,
    /// The user is an owner, who needs no grant.
    Owner,
    /// Sudo mode ended before the change was written.
    SudoEnded,
    /// The database failed.
    Internal(DbError),
}

impl std::fmt::Display for MemberError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "not found",
            Self::Owner => "an owner needs no grant",
            Self::SudoEnded => "sudo mode ended before the change was written",
            Self::Internal(_) => "the database failed",
        })
    }
}

impl std::error::Error for MemberError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error),
            _ => None,
        }
    }
}

fn refused(error: DbError) -> MemberError {
    match error {
        DbError::NotFound { .. } => MemberError::NotFound,
        DbError::Invalid { what: "grant", .. } => MemberError::Owner,
        DbError::SudoEnded => MemberError::SudoEnded,
        other => MemberError::Internal(other),
    }
}

/// The grants made in `scope`.
///
/// # Errors
///
/// [`MemberError::NotFound`] for an unknown scope and
/// [`MemberError::Internal`] when reading fails.
pub(crate) async fn list(
    database: &Database,
    _permit: Authorized<'_, ops::Administer>,
    scope: Scope,
) -> Result<Vec<Grant>, MemberError> {
    database.grants_in(scope).await.map_err(refused)
}

/// Gives the user named `name` the role `role` in `scope`, and answers with
/// the grant.
///
/// # Errors
///
/// [`MemberError`] for an unknown scope or user, an owner, or a write that
/// did not go through.
pub(crate) async fn set(
    database: &Database,
    permit: Authorized<'_, ops::ManageMembers>,
    scope: Scope,
    name: &str,
    role: GrantRole,
) -> Result<Grant, MemberError> {
    let name: Username = name.parse().map_err(|_| MemberError::NotFound)?;
    let user = database
        .user_by_name(&name)
        .await
        .map_err(refused)?
        .ok_or(MemberError::NotFound)?;
    database
        .set_grant(permit.actor(), user.id, scope, role)
        .await
        .map_err(refused)?;
    // Read back for the ids of the scope, which an environment's does not
    // carry.
    let (project, environment) = match scope {
        Scope::Project(id) => (id, None),
        Scope::Environment(id) => {
            let found = database
                .environment(id)
                .await
                .map_err(refused)?
                .ok_or(MemberError::NotFound)?;
            (found.project_id, Some(id))
        }
    };
    Ok(Grant {
        user: user.id,
        username: name,
        project,
        environment,
        role,
    })
}

/// Takes back the role the user named `name` holds on `scope`.
///
/// # Errors
///
/// [`MemberError`] for an unknown scope, user or grant, or a write that did
/// not go through.
pub(crate) async fn remove(
    database: &Database,
    permit: Authorized<'_, ops::ManageMembers>,
    scope: Scope,
    name: &str,
) -> Result<(), MemberError> {
    let name: Username = name.parse().map_err(|_| MemberError::NotFound)?;
    let user = database
        .user_by_name(&name)
        .await
        .map_err(refused)?
        .ok_or(MemberError::NotFound)?;
    database
        .remove_grant(permit.actor(), user.id, scope)
        .await
        .map_err(refused)
}
