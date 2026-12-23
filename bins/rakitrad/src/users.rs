//! Users (step 2.5c, `docs/04-security.md`): listing, creating and
//! deleting them, and root's emergency path (ADR 0009) to reset a user's
//! password or second factor and revoke their sessions.
//!
//! Every operation takes the permit for itself, so its audit actor comes
//! from it. A user's permit for a sudo operation acts through their
//! session, which must still be in sudo mode when the change is written
//! ([`rakitra_db::Actor::in_sudo`]).

use rakitra_core::{UserId, Username};
use rakitra_db::{Database, DbError, Role, User};
use secrecy::SecretString;

use crate::access::{Authorized, ops};
use crate::account::{AccountError, hash_password};

/// Why an operation on users did not go through.
#[derive(Debug)]
#[non_exhaustive]
pub enum UserError {
    /// The username breaks the rules for usernames.
    UsernameInvalid,
    /// Another user has the username.
    UsernameTaken,
    /// There is no such user.
    NotFound,
    /// The user is the last owner, who stays.
    LastOwner,
    /// A first owner was asked for, but a user exists.
    NotFirst,
    /// The password did not go through, or sudo mode ended before the
    /// change was written.
    Credentials(AccountError),
    /// The database failed.
    Internal(anyhow::Error),
}

impl std::fmt::Display for UserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UsernameInvalid => f.write_str("the username breaks the rules"),
            Self::UsernameTaken => f.write_str("another user has the username"),
            Self::NotFound => f.write_str("there is no such user"),
            Self::LastOwner => f.write_str("the last owner stays"),
            Self::NotFirst => f.write_str("a user exists already"),
            Self::Credentials(error) => error.fmt(f),
            Self::Internal(_) => f.write_str("the database failed"),
        }
    }
}

impl std::error::Error for UserError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Credentials(error) => Some(error),
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<AccountError> for UserError {
    fn from(error: AccountError) -> Self {
        Self::Credentials(error)
    }
}

/// The error of writing a change to user `id`.
fn refused(error: DbError) -> UserError {
    match error {
        DbError::NotFound { what: "user" } => UserError::NotFound,
        DbError::Duplicate { what: "username" } => UserError::UsernameTaken,
        DbError::InUse {
            by: "the last owner",
            ..
        } => UserError::LastOwner,
        DbError::SudoEnded => UserError::Credentials(AccountError::SudoEnded),
        other => UserError::Internal(other.into()),
    }
}

/// Every user, by username.
///
/// # Errors
///
/// [`UserError::Internal`] when the database fails.
pub async fn list(
    database: &Database,
    _permit: Authorized<'_, ops::ListUsers>,
) -> Result<Vec<User>, UserError> {
    database.users().await.map_err(refused)
}

/// The username `typed`, by the rules for usernames.
fn username(typed: &str) -> Result<Username, UserError> {
    typed.parse().map_err(|_| UserError::UsernameInvalid)
}

/// Creates the first user, an owner, while there is no user at all: root's
/// emergency path. Two tries at once make one owner.
///
/// # Errors
///
/// [`UserError::UsernameInvalid`], [`UserError::NotFirst`] once a user
/// exists, and [`UserError::Credentials`] for the password or the writing.
pub async fn create_first_owner(
    database: &Database,
    permit: Authorized<'_, ops::CreateFirstOwner>,
    typed: &str,
    password: &SecretString,
) -> Result<User, UserError> {
    let name = username(typed)?;
    // Cheaply first, before Argon2id; the transaction checks again.
    if !database.users().await.map_err(refused)?.is_empty() {
        return Err(UserError::NotFirst);
    }
    let hash = hash_password(password).await?;
    match database
        .create_first_owner(permit.actor(), &name, &hash)
        .await
    {
        Err(DbError::Invalid {
            what: "first owner",
            ..
        }) => Err(UserError::NotFirst),
        other => other.map_err(refused),
    }
}

/// Creates a user, an owner: every user is one until roles come.
///
/// # Errors
///
/// [`UserError::UsernameInvalid`], [`UserError::UsernameTaken`], and
/// [`UserError::Credentials`] for the password or the writing.
pub async fn create(
    database: &Database,
    permit: Authorized<'_, ops::ManageUsers>,
    typed: &str,
    password: &SecretString,
) -> Result<User, UserError> {
    let name = username(typed)?;
    // Cheaply first, before Argon2id; the insert checks again.
    if database
        .user_by_name(&name)
        .await
        .map_err(refused)?
        .is_some()
    {
        return Err(UserError::UsernameTaken);
    }
    let hash = hash_password(password).await?;
    database
        .create_user(permit.actor(), &name, Role::Owner, &hash)
        .await
        .map_err(refused)
}

/// Deletes user `id`, their credentials and their sessions.
///
/// # Errors
///
/// [`UserError::NotFound`], [`UserError::LastOwner`], and
/// [`UserError::Credentials`] for the writing.
pub async fn delete(
    database: &Database,
    permit: Authorized<'_, ops::ManageUsers>,
    id: UserId,
) -> Result<(), UserError> {
    database
        .delete_user(permit.actor(), id)
        .await
        .map_err(refused)
}

/// Sets user `id`'s password, revoking every session of theirs.
///
/// # Errors
///
/// [`UserError::NotFound`], and [`UserError::Credentials`] for the
/// password or the writing.
pub async fn reset_password(
    database: &Database,
    permit: Authorized<'_, ops::ResetPassword>,
    id: UserId,
    password: &SecretString,
) -> Result<(), UserError> {
    let hash = hash_password(password).await?;
    database
        .set_password(permit.actor(), id, &hash, None)
        .await
        .map_err(refused)
}

/// Removes user `id`'s TOTP and recovery codes, revoking every session of
/// theirs: they enroll again after signing in.
///
/// # Errors
///
/// [`UserError::NotFound`], and [`UserError::Credentials`] for the
/// writing.
pub async fn reset_second_factor(
    database: &Database,
    permit: Authorized<'_, ops::ResetSecondFactor>,
    id: UserId,
) -> Result<(), UserError> {
    database
        .reset_second_factor(permit.actor(), id)
        .await
        .map_err(refused)
}

/// Revokes every session of user `id` at `now_unix_ms`, and returns how
/// many went.
///
/// # Errors
///
/// [`UserError::NotFound`], and [`UserError::Credentials`] for the
/// writing.
pub async fn revoke_sessions(
    database: &Database,
    permit: Authorized<'_, ops::RevokeSessions>,
    id: UserId,
    now_unix_ms: i64,
) -> Result<usize, UserError> {
    database
        .revoke_sessions(permit.actor(), id, None, now_unix_ms)
        .await
        .map_err(refused)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn every_error_says_what_went_wrong() {
        rakitra_testkit::log::init();
        let said: Vec<String> = [
            UserError::UsernameInvalid,
            UserError::UsernameTaken,
            UserError::NotFound,
            UserError::LastOwner,
            UserError::NotFirst,
            UserError::Credentials(AccountError::SudoEnded),
        ]
        .iter()
        .map(ToString::to_string)
        .collect();

        assert_eq!(
            said,
            [
                "the username breaks the rules",
                "another user has the username",
                "there is no such user",
                "the last owner stays",
                "a user exists already",
                "sudo mode ended before the change was written",
            ]
        );
        let wrapped = UserError::from(AccountError::Busy);
        assert!(std::error::Error::source(&wrapped).is_some());
        let broken = UserError::Internal(anyhow::anyhow!("disk on fire"));
        assert_eq!(broken.to_string(), "the database failed");
        assert!(std::error::Error::source(&broken).is_some());
        assert!(std::error::Error::source(&UserError::NotFound).is_none());
    }

    #[test]
    fn database_errors_become_what_the_caller_can_act_on() {
        rakitra_testkit::log::init();
        let cases = [
            (DbError::NotFound { what: "user" }, "there is no such user"),
            (
                DbError::Duplicate { what: "username" },
                "another user has the username",
            ),
            (
                DbError::InUse {
                    what: "user",
                    by: "the last owner",
                },
                "the last owner stays",
            ),
            (
                DbError::SudoEnded,
                "sudo mode ended before the change was written",
            ),
            (DbError::NotFound { what: "session" }, "the database failed"),
        ];

        for (error, said) in cases {
            assert_eq!(refused(error).to_string(), said);
        }
    }
}
