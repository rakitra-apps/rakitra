//! API tokens (ADR 0059). Only a token's hash is stored.

use rakitra_core::{ApiTokenId, ProjectId, TokenName, UserId};
use rusqlite::{Connection, params};

use crate::accounts::{User, find_user};
use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, find, one, refuse_if, rows};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, sql};

/// The most tokens one user may have.
pub const MAX_API_TOKENS: usize = 32;

/// What a token may do in its project, never more than its user may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TokenAccess {
    /// Read, as a viewer.
    Read,
    /// Also create, change and deploy, as a developer.
    Write,
}

impl TokenAccess {
    /// The stored spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// A token to store.
#[derive(Debug, Clone)]
pub struct NewApiToken {
    /// Whose it is.
    pub user: UserId,
    /// The one project it may act in.
    pub project: ProjectId,
    /// What its user calls it.
    pub name: TokenName,
    /// What it may do.
    pub access: TokenAccess,
    /// The hash of the token.
    pub hash: [u8; 32],
    /// When it stops working, in Unix milliseconds.
    pub expires_at_unix_ms: i64,
}

/// A stored token, without its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiTokenRecord {
    /// Its id.
    pub id: ApiTokenId,
    /// Whose it is.
    pub user: UserId,
    /// The one project it may act in.
    pub project: ProjectId,
    /// What its user calls it.
    pub name: TokenName,
    /// What it may do.
    pub access: TokenAccess,
    /// When it was made, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it stops working, in Unix milliseconds.
    pub expires_at_unix_ms: i64,
    /// When it was last used, to the minute.
    pub last_used_at_unix_ms: Option<i64>,
}

/// A token that may be used now, with its user.
#[derive(Debug, Clone)]
pub struct TokenHolder {
    /// The token.
    pub token: ApiTokenRecord,
    /// Whom it acts for.
    pub user: User,
}

/// The columns of an `API_TOKEN*` statement.
type TokenRow = (
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
);

fn record(
    (id, user, project, name, access, created, expires, last_use): TokenRow,
) -> Result<ApiTokenRecord, DbError> {
    Ok(ApiTokenRecord {
        id: parse(&id, "token id")?,
        user: parse(&user, "user id")?,
        project: parse(&project, "project id")?,
        name: parse(&name, "token name")?,
        access: match access.as_str() {
            "read" => TokenAccess::Read,
            "write" => TokenAccess::Write,
            _ => {
                return Err(DbError::Corrupt {
                    what: "token access",
                });
            }
        },
        created_at_unix_ms: created,
        expires_at_unix_ms: expires,
        last_used_at_unix_ms: last_use,
    })
}

/// The audit target of a token.
fn token_target(token: &ApiTokenRecord) -> String {
    target(token.name.as_str(), &token.id)
}

fn count(conn: &Connection, user: &str) -> Result<i64, DbError> {
    let found = rows(conn, sql::API_TOKEN_COUNT, [user], |(count,): (i64,)| {
        Ok(count)
    })?;
    Ok(found.first().copied().unwrap_or_default())
}

impl Database {
    /// Stores a token (`token.create`), removing the user's expired ones.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user or project,
    /// [`DbError::Duplicate`] for a name the user already gave a token,
    /// [`DbError::Full`] past [`MAX_API_TOKENS`], and the errors of writing.
    pub async fn create_api_token(
        &self,
        actor: &Actor,
        new: NewApiToken,
    ) -> Result<ApiTokenRecord, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "token.create", now, |tx| {
                find_user(tx, new.user)?;
                let project = new.project.to_string();
                find(tx, sql::PROJECT, [&project], workload::project, "project")?;
                let user = new.user.to_string();
                tx.execute(sql::DELETE_EXPIRED_API_TOKENS_OF, params![user, now])?;
                let taken = DbError::Duplicate { what: "token name" };
                refuse_if(
                    tx,
                    sql::API_TOKEN_NAMED,
                    params![user, new.name.as_str()],
                    taken,
                )?;
                if usize::try_from(count(tx, &user)?).is_ok_and(|held| held >= MAX_API_TOKENS) {
                    return Err(DbError::Full {
                        what: "user",
                        of: "API tokens",
                        max: MAX_API_TOKENS,
                    });
                }
                let id = ApiTokenId::generate();
                tx.execute(
                    sql::INSERT_API_TOKEN,
                    params![
                        id.to_string(),
                        user,
                        project,
                        new.name.as_str(),
                        new.access.as_str(),
                        new.hash,
                        now,
                        new.expires_at_unix_ms
                    ],
                )?;
                let made = ApiTokenRecord {
                    id,
                    user: new.user,
                    project: new.project,
                    name: new.name.clone(),
                    access: new.access,
                    created_at_unix_ms: now,
                    expires_at_unix_ms: new.expires_at_unix_ms,
                    last_used_at_unix_ms: None,
                };
                let target = token_target(&made);
                Ok((made, target))
            })
        })
        .await
    }

    /// The tokens of `user`, by name.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn api_tokens(&self, user: UserId) -> Result<Vec<ApiTokenRecord>, DbError> {
        self.read(move |conn| rows(conn, sql::API_TOKENS_OF, [user.to_string()], record))
            .await
    }

    /// Deletes the token `id` of `user` (`token.delete`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when `user` has no such token, and the errors
    /// of writing.
    pub async fn delete_api_token(
        &self,
        actor: &Actor,
        user: UserId,
        id: ApiTokenId,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "token.delete", now, |tx| {
                let found = find(
                    tx,
                    sql::API_TOKEN,
                    [id.to_string(), user.to_string()],
                    record,
                    "token",
                )?;
                tx.execute(sql::DELETE_API_TOKEN, [id.to_string()])?;
                Ok(((), token_target(&found)))
            })
        })
        .await
    }

    /// The token with `hash` that has not expired at `now_unix_ms`, with
    /// its user, recording the use to the minute when `touch`.
    ///
    /// # Errors
    ///
    /// The errors of reading and writing.
    pub async fn api_token_holder(
        &self,
        hash: [u8; 32],
        now_unix_ms: i64,
        touch: bool,
    ) -> Result<Option<TokenHolder>, DbError> {
        let found = self
            .read(move |conn| {
                let Some(token) = one(
                    conn,
                    sql::API_TOKEN_BY_HASH,
                    params![hash, now_unix_ms],
                    record,
                )?
                else {
                    return Ok(None);
                };
                let user = find_user(conn, token.user)?;
                Ok(Some(TokenHolder { token, user }))
            })
            .await?;
        if let Some(holder) = &found
            && touch
            && holder
                .token
                .last_used_at_unix_ms
                .is_none_or(|used| used <= now_unix_ms.saturating_sub(60_000))
        {
            let id = holder.token.id.to_string();
            self.write(move |conn| {
                conn.execute(sql::TOUCH_API_TOKEN, params![id, now_unix_ms])?;
                Ok(())
            })
            .await?;
        }
        Ok(found)
    }
}
