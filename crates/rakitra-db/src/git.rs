//! Each app's Git source (migration 0010, ADR 0011 amendment 3.5c): the
//! repository and branch a `git` deployment fetches.
//!
//! Setting and deleting are stored with their audit event in one
//! transaction; the event names the app. The URL never holds credentials
//! (`GitUrl` refuses them), so it is safe to keep in plain text.
//!
//! A source may have an HTTPS token (migration 0011, amendment 3.5d),
//! sealed by `rakitra-crypto` with its own key before it is written and
//! opened only for a fetch. Pointing the source at another origin drops the
//! token in the same transaction, so a token given for one server is never
//! sent to another.

use rakitra_core::{AppId, AuditEventId, GitBranch, GitToken, GitUrl, GitUsername};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::{Connection, params};

use crate::database::now_unix_ms;
use crate::env::Rekeyed;
use crate::model::Actor;
use crate::repository::{change, find, one, rows};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, sql};

/// Tokens a rotation re-seals in one transaction.
const REKEY_BATCH: i64 = 100;

/// Batches one rotation goes through at most; at 100 tokens each, far more
/// than there can be apps.
const MAX_REKEY_BATCHES: usize = 1_000;

/// An app's Git source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSource {
    /// The app it belongs to.
    pub app_id: AppId,
    /// The repository, `https` only, without credentials.
    pub url: GitUrl,
    /// The branch whose last commit is deployed.
    pub branch: GitBranch,
    /// When it was first set, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last changed, in Unix milliseconds.
    pub updated_at_unix_ms: i64,
    /// The username sent with its HTTPS token, or `None` when it has no
    /// token. The token itself is read only by [`Database::git_fetch`].
    pub token_username: Option<GitUsername>,
}

/// What a fetch sends to the Git server: a username and an opened token.
/// Its `Debug` never shows the token.
#[derive(Debug)]
pub struct GitAuth {
    /// The username, `x-access-token` unless one was given.
    pub username: GitUsername,
    /// The token, opened.
    pub token: GitToken,
}

/// The columns of [`sql::GIT_SOURCE`].
type GitSourceRow = (String, String, String, i64, i64, Option<String>);

/// Decodes a stored Git source.
fn git_source(
    (app_id, url, branch, created, updated, username): GitSourceRow,
) -> Result<GitSource, DbError> {
    Ok(GitSource {
        app_id: parse(&app_id, "git source app id")?,
        url: parse(&url, "git source url")?,
        branch: parse(&branch, "git source branch")?,
        created_at_unix_ms: created,
        updated_at_unix_ms: updated,
        token_username: username
            .map(|name| parse(&name, "git token username"))
            .transpose()?,
    })
}

/// Decodes a stored key id.
fn stored_key_id(stored: i64) -> Result<KeyId, DbError> {
    u32::try_from(stored)
        .ok()
        .and_then(KeyId::new)
        .ok_or(DbError::Corrupt {
            what: "git token key id",
        })
}

/// The columns of [`sql::GIT_TOKEN`].
type GitTokenRow = (String, i64, Vec<u8>);

/// A stored token: its username, and its key id with the sealed bytes,
/// which must name that key.
fn git_token((username, key_id, sealed): GitTokenRow) -> Result<(GitUsername, Vec<u8>), DbError> {
    let username = parse(&username, "git token username")?;
    if sealed_key_id(&sealed).ok() != Some(stored_key_id(key_id)?) {
        return Err(DbError::Corrupt { what: "git token" });
    }
    Ok((username, sealed))
}

/// Appends an audit event of `actor` for `action` on `target`, in `tx`.
fn audit(
    tx: &Connection,
    actor: &Actor,
    action: &str,
    target: &str,
    now: i64,
) -> Result<(), DbError> {
    let id = AuditEventId::generate().to_string();
    let event = params![id, now, actor.name, action, target, actor.source];
    tx.execute(sql::APPEND_AUDIT, event)?;
    Ok(())
}

/// The Git source of the app `app`, if it has one.
pub(crate) fn find_git_source(conn: &Connection, app: &str) -> Result<Option<GitSource>, DbError> {
    one(conn, sql::GIT_SOURCE, [app], git_source)
}

impl Database {
    /// Sets an app's Git source, in place of the one it had.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, and the errors of writing.
    pub async fn set_git_source(
        &self,
        actor: &Actor,
        app_id: AppId,
        url: &GitUrl,
        branch: &GitBranch,
    ) -> Result<GitSource, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        let (url, branch) = (url.clone(), branch.clone());
        self.write(move |conn| {
            change(conn, &actor, "git_source.set", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                let target = target(app.name.as_str(), &app.id);
                // A stored URL that no longer reads counts as another
                // origin: the token is never kept on a guess.
                let old = one(tx, sql::GIT_SOURCE_URL, [&key], |(url,): (String,)| Ok(url))?;
                let same = old.is_some_and(|old| {
                    old.parse::<GitUrl>().is_ok_and(|old| old.same_origin(&url))
                });
                let mut token_username = None;
                if same {
                    let token = one(tx, sql::GIT_TOKEN, [&key], git_token)?;
                    token_username = token.map(|(username, _)| username);
                } else if tx.execute(sql::DELETE_GIT_TOKEN, [&key])? != 0 {
                    audit(tx, &actor, "git_source.token_delete", &target, now)?;
                }
                let row = params![key, url.as_str(), branch.as_str(), now];
                let created: i64 = tx.query_row(sql::SET_GIT_SOURCE, row, |row| row.get(0))?;
                let set = GitSource {
                    app_id,
                    url,
                    branch,
                    created_at_unix_ms: created,
                    updated_at_unix_ms: now,
                    token_username,
                };
                Ok((set, target))
            })
        })
        .await
    }

    /// An app's Git source, if it has one.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn git_source(&self, app_id: AppId) -> Result<Option<GitSource>, DbError> {
        let key = app_id.to_string();
        self.read(move |conn| {
            // Only reads; dropping it ends it.
            let snapshot = conn.unchecked_transaction()?;
            find(&snapshot, sql::APP, [&key], workload::app, "app")?;
            find_git_source(&snapshot, &key)
        })
        .await
    }

    /// Deletes an app's Git source.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or one without a Git
    /// source, and the errors of writing.
    pub async fn delete_git_source(&self, actor: &Actor, app_id: AppId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "git_source.delete", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                // Its token goes with it.
                tx.execute(sql::DELETE_GIT_TOKEN, [&key])?;
                if tx.execute(sql::DELETE_GIT_SOURCE, [&key])? == 0 {
                    return Err(DbError::NotFound { what: "git source" });
                }
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// Sets the HTTPS token of an app's Git source, in place of the one it
    /// had, sealed with the keyring's active key.
    ///
    /// `for_url` is the source URL the token was given for, as the caller
    /// saw it. The token is stored only while the source still points to
    /// that origin: a source moved to another server in the meantime never
    /// gets a token meant for the first one.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or one without a Git
    /// source, [`DbError::GitOriginChanged`] when the source points to
    /// another origin than `for_url`, [`DbError::Crypto`] when the token
    /// cannot be sealed, and the errors of writing.
    pub async fn set_git_token(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        app_id: AppId,
        for_url: &GitUrl,
        username: &GitUsername,
        token: &GitToken,
    ) -> Result<(), DbError> {
        let sealed = keyring.seal_git_token(app_id, token)?;
        let key_id = i64::from(keyring.active().get());
        let (actor, now, username) = (actor.clone(), now_unix_ms(), username.clone());
        let for_url = for_url.clone();
        self.write(move |conn| {
            change(conn, &actor, "git_source.token_set", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                let Some(stored) =
                    one(tx, sql::GIT_SOURCE_URL, [&key], |(url,): (String,)| Ok(url))?
                else {
                    return Err(DbError::NotFound { what: "git source" });
                };
                // A stored URL that no longer reads is never a match.
                if !stored
                    .parse::<GitUrl>()
                    .is_ok_and(|stored| stored.same_origin(&for_url))
                {
                    return Err(DbError::GitOriginChanged);
                }
                let row = params![key, username.as_str(), sealed, key_id, now];
                tx.execute(sql::SET_GIT_TOKEN, row)?;
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// Deletes the HTTPS token of an app's Git source.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or one without a token, and
    /// the errors of writing.
    pub async fn delete_git_token(&self, actor: &Actor, app_id: AppId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "git_source.token_delete", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                if tx.execute(sql::DELETE_GIT_TOKEN, [&key])? == 0 {
                    return Err(DbError::NotFound { what: "git token" });
                }
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// An app's Git source and, if it has one, its token opened with
    /// `keyring`, read together for a fetch.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Crypto`] for a
    /// token that does not open (its key missing or wrong, or its bytes
    /// changed), [`DbError::Corrupt`] for a row that does not decode, and
    /// the errors of reading.
    pub async fn git_fetch(
        &self,
        keyring: &Keyring,
        app_id: AppId,
    ) -> Result<Option<(GitSource, Option<GitAuth>)>, DbError> {
        let key = app_id.to_string();
        let found = self
            .read(move |conn| {
                // Only reads; dropping it ends it.
                let snapshot = conn.unchecked_transaction()?;
                find(&snapshot, sql::APP, [&key], workload::app, "app")?;
                let token = one(&snapshot, sql::GIT_TOKEN, [&key], git_token)?;
                let source = find_git_source(&snapshot, &key)?;
                Ok(source.map(|source| (source, token)))
            })
            .await?;
        let Some((source, token)) = found else {
            return Ok(None);
        };
        let auth = match token {
            Some((username, sealed)) => Some(GitAuth {
                username,
                token: keyring.open_git_token(app_id, &sealed)?,
            }),
            None => None,
        };
        Ok(Some((source, auth)))
    }

    /// How many Git tokens each key seals, lowest key id first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn git_token_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                sql::GIT_TOKEN_KEY_COUNTS,
                [],
                |(key_id, count): (i64, i64)| Ok((stored_key_id(key_id)?, count.unsigned_abs())),
            )
        })
        .await
    }

    /// The keys, lowest id first, that open none of up to three Git tokens
    /// sealed with them, as [`Self::env_keys_that_fail`] does for env vars.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading. A row whose app id does not decode counts as one that does
    /// not open.
    pub async fn git_token_keys_that_fail(&self, keyring: &Keyring) -> Result<Vec<KeyId>, DbError> {
        let samples = self
            .read(|conn| {
                rows(
                    conn,
                    sql::GIT_TOKEN_KEY_SAMPLES,
                    [],
                    |(app, key_id, sealed): (String, i64, Vec<u8>)| {
                        Ok((stored_key_id(key_id)?, app, sealed))
                    },
                )
            })
            .await?;
        let mut keys: Vec<(KeyId, bool)> = Vec::new();
        for (key, app, sealed) in samples {
            let opened = app
                .parse::<AppId>()
                .is_ok_and(|app| keyring.open_git_token(app, &sealed).is_ok());
            match keys.last_mut() {
                Some((last, any)) if *last == key => *any |= opened,
                _ => keys.push((key, opened)),
            }
        }
        Ok(keys
            .into_iter()
            .filter_map(|(key, any)| (!any).then_some(key))
            .collect())
    }

    /// Re-seals with the keyring's active key every Git token sealed with
    /// another key, in batches of 100, each one transaction with a
    /// `git_source.token.rekey` event (actor `rakitrad`, source
    /// `rotation`). A token that does not open is left as it is and counted
    /// in [`Rekeyed::unopened`]; one set again meanwhile is not
    /// overwritten.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a token cannot be sealed again, and the
    /// errors of reading and writing; batches already done stay done.
    pub async fn rekey_git_tokens(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_git_tokens_in(keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }

    /// [`Self::rekey_git_tokens`] with batches of `batch` rows, at most
    /// `max_batches` of them.
    pub(crate) async fn rekey_git_tokens_in(
        &self,
        keyring: &Keyring,
        batch: i64,
        max_batches: usize,
    ) -> Result<Rekeyed, DbError> {
        let active = keyring.active();
        let (mut resealed, mut unopened): (usize, usize) = (0, 0);
        let mut after = String::new();
        for _ in 0..max_batches {
            let cursor = after.clone();
            let found = self
                .read(move |conn| {
                    rows(
                        conn,
                        sql::GIT_TOKEN_STALE,
                        params![active.get(), cursor, batch],
                        |(app, sealed): (String, Vec<u8>)| Ok((app, sealed)),
                    )
                })
                .await?;
            let Some((last, _)) = found.last() else {
                return Ok(Rekeyed {
                    resealed,
                    unopened,
                    complete: true,
                });
            };
            after.clone_from(last);
            let mut resealing = Vec::with_capacity(found.len());
            for (app, old) in found {
                let opened = app
                    .parse::<AppId>()
                    .ok()
                    .and_then(|id| Some((id, keyring.open_git_token(id, &old).ok()?)));
                let Some((id, token)) = opened else {
                    unopened = unopened.saturating_add(1);
                    continue;
                };
                let new = keyring.seal_git_token(id, &token)?;
                resealing.push((app, old, new));
            }
            if resealing.is_empty() {
                continue;
            }
            let now = now_unix_ms();
            let changed = self
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let changed = resealing
                        .iter()
                        .map(|(app, old, new)| {
                            tx.execute(sql::REKEY_GIT_TOKEN, params![app, old, active.get(), new])
                        })
                        .sum::<Result<usize, _>>()?;
                    if changed != 0 {
                        let id = AuditEventId::generate().to_string();
                        let target = format!("{changed} Git tokens to key {active}");
                        let event = params![
                            id,
                            now,
                            "rakitrad",
                            "git_source.token.rekey",
                            target,
                            "rotation"
                        ];
                        tx.execute(sql::APPEND_AUDIT, event)?;
                    }
                    tx.commit()?;
                    Ok(changed)
                })
                .await?;
            resealed = resealed.saturating_add(changed);
        }
        let left = self
            .read(move |conn| {
                rows(
                    conn,
                    sql::GIT_TOKEN_STALE,
                    params![active.get(), after, 1],
                    |(app, _): (String, Vec<u8>)| Ok(app),
                )
            })
            .await?;
        Ok(Rekeyed {
            resealed,
            unopened,
            complete: left.is_empty(),
        })
    }
}
