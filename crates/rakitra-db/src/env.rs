//! Env vars (migration 0004, ADR 0008): set, read, list, delete and
//! rotate.
//!
//! A value is sealed by `rakitra-crypto` before it reaches the writer and
//! opened after it leaves a reader, so plaintext never goes into SQLite
//! and no key is held by the database. Each sealed value is bound to its
//! app and name. Setting, deleting and revealing are stored with their
//! audit event in one transaction; the event names the variable and its
//! app, never the value.

use std::sync::Arc;

use rakitra_core::{AppId, AppName, AuditEventId, EnvVarName};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::{OptionalExtension as _, params};
use secrecy::{ExposeSecret as _, SecretString};

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, children, find, one, refuse_if, rows};
use crate::workload::{self, parse};
use crate::{Database, DbError, sql};

/// The most env vars one app may have (ADR 0008). Migration 0004's trigger
/// holds the database to the same number.
pub const MAX_ENV_VARS_PER_APP: usize = 256;

/// The most bytes one app's env vars may take (ADR 0015), each counted
/// as a process environment holds it: [`env_bytes`]. Migration 0013's
/// triggers hold the database to the same number.
pub const MAX_ENV_BYTES_PER_APP: usize = 1 << 20;

/// The bytes an env var takes in a process environment: its name, `=`,
/// its value and a closing NUL.
#[must_use]
pub const fn env_bytes(name_len: usize, value_len: usize) -> usize {
    name_len.saturating_add(value_len).saturating_add(2)
}

/// Rows re-sealed in one transaction by [`Database::rekey_env`].
const REKEY_BATCH: usize = 100;

/// Bytes of sealed values one rotation batch reads: a batch stops once it
/// holds this many, so even 100 values of 64 KiB never sit in memory at
/// once (about 1 MiB read and 1 MiB re-sealed, plus one value).
const REKEY_BATCH_BYTES: i64 = 1 << 20;

/// The most batches one [`Database::rekey_env`] runs: 100 000 rows, far
/// more than 256 env vars for each of a few hundred apps.
const MAX_REKEY_BATCHES: usize = 1_000;

/// An env var as listed: its name and the key that sealed it, never its
/// value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvVar {
    /// The app it belongs to.
    pub app_id: AppId,
    /// Its name.
    pub name: EnvVarName,
    /// The master key its value is sealed with.
    pub key_id: KeyId,
    /// When it was first set, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When its value last changed, in Unix milliseconds. Rotation does
    /// not count as a change.
    pub updated_at_unix_ms: i64,
}

/// The columns of `SELECT app_id, name, key_id, created_at, updated_at
/// FROM env_vars`.
type EnvVarRow = (String, String, i64, i64, i64);

/// Decodes a stored env var.
fn env_var((app_id, name, key_id, created, updated): EnvVarRow) -> Result<EnvVar, DbError> {
    Ok(EnvVar {
        app_id: parse(&app_id, "env var app id")?,
        name: parse(&name, "env var name")?,
        key_id: stored_key_id(key_id)?,
        created_at_unix_ms: created,
        updated_at_unix_ms: updated,
    })
}

/// Decodes a stored key id.
fn stored_key_id(stored: i64) -> Result<KeyId, DbError> {
    u32::try_from(stored)
        .ok()
        .and_then(KeyId::new)
        .ok_or(DbError::Corrupt {
            what: "env var key id",
        })
}

/// A row to re-seal or to sample: where it is, as stored, the sealed value
/// read and its nonce, which tells whether the row still holds that value
/// when it is written. The app id and name stay as stored, so a row
/// changed outside Rakitra so that they no longer decode is still found
/// and passed, never a reason to stop.
struct Stale {
    app_id: String,
    name: String,
    sealed: Vec<u8>,
    nonce: Vec<u8>,
}

impl Stale {
    /// The row's app, name and opened value, or `None` when any of them
    /// does not decode or open.
    fn open(&self, keyring: &Keyring) -> Option<(AppId, EnvVarName, SecretString)> {
        let app_id: AppId = self.app_id.parse().ok()?;
        let name: EnvVarName = self.name.parse().ok()?;
        let value = keyring.open_env(app_id, &name, &self.sealed).ok()?;
        Some((app_id, name, value))
    }
}

/// The columns of `ENV_STALE`.
type StaleRow = (String, String, Vec<u8>, Vec<u8>);

impl From<StaleRow> for Stale {
    fn from((app_id, name, sealed, nonce): StaleRow) -> Self {
        Self {
            app_id,
            name,
            sealed,
            nonce,
        }
    }
}

/// Reads a row of `ENV_KEY_SAMPLES`: its key, and the row (no nonce).
fn sample(
    (app_id, name, key_id, sealed): (String, String, i64, Vec<u8>),
) -> Result<(KeyId, Stale), DbError> {
    let row = Stale {
        app_id,
        name,
        sealed,
        nonce: Vec::new(),
    };
    Ok((stored_key_id(key_id)?, row))
}

/// What a rotation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rekeyed {
    /// Rows re-sealed with the active key.
    pub resealed: usize,
    /// Rows left on their old key because their value did not open
    /// (changed outside Rakitra, or its key missing or wrong). They keep
    /// that key in use, so it must not be thrown away.
    pub unopened: usize,
    /// Whether it went through every row on another key. `false` means it
    /// reached its batch limit and rows may be left: run it again, and never
    /// throw a key away before [`Database::env_key_counts`],
    /// [`Database::totp_key_counts`] and [`Database::git_token_key_counts`]
    /// all stop listing it.
    pub complete: bool,
}

/// The audit target of a rotation batch, or none when it re-sealed
/// nothing (every row it read changed in between): such a batch writes no
/// event.
fn rekey_target(changed: usize, key: KeyId) -> Option<String> {
    (changed != 0).then(|| format!("{changed} env vars to key {key}"))
}

/// The audit target of an env var: `NAME (app)`, at most 128 + 32 bytes.
fn target(name: &EnvVarName, app: &AppName) -> String {
    format!("{name} ({app})")
}

/// The key id and sealed value of the env var `name` of the app
/// `app_key`.
fn sealed_value(
    conn: &rusqlite::Connection,
    app_key: &str,
    name: &str,
) -> Result<(KeyId, Vec<u8>), DbError> {
    let decode = |(key_id, sealed): (i64, Vec<u8>)| Ok((stored_key_id(key_id)?, sealed));
    find(
        conn,
        sql::ENV_VALUE,
        params![app_key, name],
        decode,
        "env var",
    )
}

/// `sealed`, stored under `key_id`, opened with `keyring`.
fn open_value(
    keyring: &Keyring,
    app_id: AppId,
    name: &EnvVarName,
    key_id: KeyId,
    sealed: &[u8],
) -> Result<SecretString, DbError> {
    if sealed_key_id(sealed).ok() != Some(key_id) {
        return Err(DbError::Corrupt {
            what: "env var value",
        });
    }
    Ok(keyring.open_env(app_id, name, sealed)?)
}

/// Refuses a value of `value_len` bytes for `name` when the app's env vars
/// would then take more than [`MAX_ENV_BYTES_PER_APP`] and the value does
/// not shrink, as migration 0013's triggers do.
fn refuse_too_large(
    tx: &rusqlite::Connection,
    app_key: &str,
    name: &EnvVarName,
    value_len: usize,
) -> Result<(), DbError> {
    let key = params![app_key, name.as_str()];
    let old: Option<i64> = tx
        .query_row(sql::ENV_VALUE_LEN, key, |row| row.get(0))
        .optional()?;
    let others: i64 = tx.query_row(sql::ENV_TOTAL_OTHERS, key, |row| row.get(0))?;
    let grows = old.is_none_or(|old| usize::try_from(old).map_or(true, |old| value_len > old));
    // Rows changed outside Rakitra may count below zero: none takes room.
    let total = usize::try_from(others.max(0))
        .unwrap_or(usize::MAX)
        .saturating_add(env_bytes(name.as_str().len(), value_len));
    if grows && total > MAX_ENV_BYTES_PER_APP {
        return Err(DbError::TooLarge {
            what: "app",
            of: "env vars",
            max: MAX_ENV_BYTES_PER_APP,
        });
    }
    Ok(())
}

/// Adds the env var `name`, which the app must not have yet, inside the
/// caller's transaction.
pub(crate) fn insert(
    tx: &rusqlite::Connection,
    keyring: &Keyring,
    app_id: AppId,
    name: &EnvVarName,
    value: &SecretString,
    now: i64,
) -> Result<(), DbError> {
    let app_key = app_id.to_string();
    let taken = DbError::Duplicate { what: "env var" };
    if one(tx, sql::ENV_VAR, params![app_key, name.as_str()], env_var)?.is_some() {
        return Err(taken);
    }
    let full = DbError::Full {
        what: "app",
        of: "env vars",
        max: MAX_ENV_VARS_PER_APP,
    };
    refuse_if(tx, sql::APP_ENV_VARS_FULL, [&app_key], full)?;
    refuse_too_large(tx, &app_key, name, value.expose_secret().len())?;
    let sealed = keyring.seal_env(app_id, name, value)?;
    let key_id = keyring.active().get();
    let row = params![app_key, name.as_str(), key_id, sealed, now];
    tx.execute(sql::INSERT_ENV_VAR, row)?;
    Ok(())
}

impl Database {
    /// Sets an env var of an app, creating it or replacing its value. The
    /// value is sealed with the keyring's active key.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Full`] for a
    /// new variable when the app has [`MAX_ENV_VARS_PER_APP`],
    /// [`DbError::TooLarge`] when the app's env vars would take more than
    /// [`MAX_ENV_BYTES_PER_APP`] (a value that shrinks is always taken),
    /// [`DbError::Crypto`] for a value that cannot be sealed (over 64 KiB,
    /// or with a NUL) or a failing random source, and the errors of
    /// writing.
    pub async fn set_env_var(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        app_id: AppId,
        name: &EnvVarName,
        value: &SecretString,
    ) -> Result<EnvVar, DbError> {
        let sealed = keyring.seal_env(app_id, name, value)?;
        let key_id = keyring.active();
        let value_len = value.expose_secret().len();
        let (actor, name, now) = (actor.clone(), name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "env.set", now, |tx| {
                let app_key = app_id.to_string();
                let app = find(tx, sql::APP, [&app_key], workload::app, "app")?;
                let key = params![app_key, name.as_str()];
                let row = params![app_key, name.as_str(), key_id.get(), sealed, now];
                let created = if let Some(old) = one(tx, sql::ENV_VAR, key, env_var)? {
                    refuse_too_large(tx, &app_key, &name, value_len)?;
                    tx.execute(sql::UPDATE_ENV_VAR, row)?;
                    old.created_at_unix_ms
                } else {
                    let full = DbError::Full {
                        what: "app",
                        of: "env vars",
                        max: MAX_ENV_VARS_PER_APP,
                    };
                    refuse_if(tx, sql::APP_ENV_VARS_FULL, [&app_key], full)?;
                    refuse_too_large(tx, &app_key, &name, value_len)?;
                    tx.execute(sql::INSERT_ENV_VAR, row)?;
                    now
                };
                let target = target(&name, &app.name);
                let set = EnvVar {
                    app_id,
                    name,
                    key_id,
                    created_at_unix_ms: created,
                    updated_at_unix_ms: now,
                };
                Ok((set, target))
            })
        })
        .await
    }

    /// The value of an app's env var, opened with `keyring`.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or variable,
    /// [`DbError::Crypto`] when the keyring lacks the key or the stored
    /// value was changed, [`DbError::Corrupt`] when its key id column and
    /// its header disagree, and the errors of reading.
    pub async fn env_var(
        &self,
        keyring: &Keyring,
        app_id: AppId,
        name: &EnvVarName,
    ) -> Result<SecretString, DbError> {
        let (app_key, text) = (app_id.to_string(), name.to_string());
        let (key_id, sealed) = self
            .read(move |conn| {
                // Only reads; dropping it ends it.
                let snapshot = conn.unchecked_transaction()?;
                find(&snapshot, sql::APP, [&app_key], workload::app, "app")?;
                sealed_value(&snapshot, &app_key, &text)
            })
            .await?;
        open_value(keyring, app_id, name, key_id, &sealed)
    }

    /// Every env var of an app with its value, opened with `keyring`, by
    /// name: what `rakitrad` writes to the app's env file when it starts
    /// an instance. Not audited, as [`Database::env_var`]. All values are
    /// read in one snapshot.
    ///
    /// # Errors
    ///
    /// [`DbError::TooLarge`] when the app's env vars take more than
    /// [`MAX_ENV_BYTES_PER_APP`], as rows stored before migration 0013 may:
    /// none is read then. The errors of [`Database::env_var`], for any one
    /// of the values.
    pub async fn env_values(
        &self,
        keyring: &Keyring,
        app_id: AppId,
    ) -> Result<Vec<(EnvVarName, SecretString)>, DbError> {
        let app_key = app_id.to_string();
        let sealed = self
            .read(move |conn| {
                // Only reads; dropping it ends it.
                let snapshot = conn.unchecked_transaction()?;
                find(&snapshot, sql::APP, [&app_key], workload::app, "app")?;
                let total: i64 =
                    snapshot.query_row(sql::ENV_TOTAL, [&app_key], |row| row.get(0))?;
                if usize::try_from(total).is_ok_and(|total| total > MAX_ENV_BYTES_PER_APP) {
                    return Err(DbError::TooLarge {
                        what: "app",
                        of: "env vars",
                        max: MAX_ENV_BYTES_PER_APP,
                    });
                }
                rows(
                    &snapshot,
                    sql::ENV_VALUES,
                    [&app_key],
                    |(name, key_id, sealed): (String, i64, Vec<u8>)| {
                        Ok((
                            parse(&name, "env var name")?,
                            stored_key_id(key_id)?,
                            sealed,
                        ))
                    },
                )
            })
            .await?;
        sealed
            .into_iter()
            .map(|(name, key_id, sealed)| {
                let value = open_value(keyring, app_id, &name, key_id, &sealed)?;
                Ok((name, value))
            })
            .collect()
    }

    /// Every env var of every app placed on `server`, opened with
    /// `keyring`, by app and name: what main seals to that worker's key
    /// (ADR 0029). An app of another server never appears. Not audited. All
    /// values are read in one snapshot.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode or whose value
    /// names another key than its header, and the errors of opening a
    /// value.
    pub async fn server_env_values(
        &self,
        keyring: &Keyring,
        server: rakitra_core::ServerId,
    ) -> Result<Vec<(AppId, EnvVarName, SecretString)>, DbError> {
        let key = server.to_string();
        let sealed = self
            .read(move |conn| {
                rows(
                    conn,
                    sql::SERVER_ENV_VALUES,
                    [&key],
                    |(app, name, key_id, sealed): (String, String, i64, Vec<u8>)| {
                        Ok((
                            parse::<AppId>(&app, "app id")?,
                            parse::<EnvVarName>(&name, "env var name")?,
                            stored_key_id(key_id)?,
                            sealed,
                        ))
                    },
                )
            })
            .await?;
        sealed
            .into_iter()
            .map(|(app, name, key_id, sealed)| {
                let value = open_value(keyring, app, &name, key_id, &sealed)?;
                Ok((app, name, value))
            })
            .collect()
    }

    /// The value of an app's env var for a person to see, opened with
    /// `keyring`, and written to the audit log as `env.reveal` (the
    /// variable and its app, never the value). One transaction checks that
    /// an actor in sudo mode ([`Actor::in_sudo`]) is still in it, then
    /// reads the value, opens it and writes the event: a value is never
    /// opened for an actor whose sudo mode ended, one that does not open
    /// is not audited, and the event names the value that was shown. The
    /// keyring is shared with the writer for that, hence the [`Arc`].
    ///
    /// # Errors
    ///
    /// The errors of [`Database::env_var`], [`DbError::SudoEnded`], and
    /// the errors of writing.
    pub async fn reveal_env_var(
        &self,
        actor: &Actor,
        keyring: &Arc<Keyring>,
        app_id: AppId,
        name: &EnvVarName,
    ) -> Result<SecretString, DbError> {
        let (actor, owned, now) = (actor.clone(), name.clone(), now_unix_ms());
        let keyring = Arc::clone(keyring);
        self.write(move |conn| {
            change(conn, &actor, "env.reveal", now, |tx| {
                let app_key = app_id.to_string();
                let app = find(tx, sql::APP, [&app_key], workload::app, "app")?;
                let (key_id, sealed) = sealed_value(tx, &app_key, owned.as_str())?;
                let value = open_value(&keyring, app_id, &owned, key_id, &sealed)?;
                Ok((value, target(&owned, &app.name)))
            })
        })
        .await
    }

    /// Every env var of an app, by name, without values.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn env_vars(&self, app_id: AppId) -> Result<Vec<EnvVar>, DbError> {
        let app = app_id.to_string();
        self.read(move |conn| {
            children(
                conn,
                |c| find(c, sql::APP, [&app], workload::app, "app").map(drop),
                |c| rows(c, sql::ENV_VARS, [&app], env_var),
            )
        })
        .await
    }

    /// Deletes an app's env var.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or variable, and the errors
    /// of writing.
    pub async fn delete_env_var(
        &self,
        actor: &Actor,
        app_id: AppId,
        name: &EnvVarName,
    ) -> Result<(), DbError> {
        let (actor, name, now) = (actor.clone(), name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "env.delete", now, |tx| {
                let app_key = app_id.to_string();
                let app = find(tx, sql::APP, [&app_key], workload::app, "app")?;
                let removed = tx.execute(sql::DELETE_ENV_VAR, params![app_key, name.as_str()])?;
                if removed == 0 {
                    return Err(DbError::NotFound { what: "env var" });
                }
                Ok(((), target(&name, &app.name)))
            })
        })
        .await
    }

    /// How many env vars each key seals, lowest key id first. A key with
    /// none is not listed, and may be thrown away.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn env_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                sql::ENV_KEY_COUNTS,
                [],
                |(key_id, count): (i64, i64)| {
                    // A count is never negative.
                    Ok((stored_key_id(key_id)?, count.unsigned_abs()))
                },
            )
        })
        .await
    }

    /// The keys, lowest id first, that open none of the env vars sampled
    /// for them. For each key that seals any env var, up to three of them
    /// are opened with `keyring` and dropped at once, so one value changed
    /// outside Rakitra does not condemn a good key. A key missing from the
    /// keyring is listed, and so is a key held under the right id but with
    /// other bytes, such as a wrong key file restored: better found at
    /// start than at the next deploy.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading. A row whose app id, name or value does not decode counts
    /// as one that does not open.
    pub async fn env_keys_that_fail(&self, keyring: &Keyring) -> Result<Vec<KeyId>, DbError> {
        let samples = self
            .read(|conn| rows(conn, sql::ENV_KEY_SAMPLES, [], sample))
            .await?;
        // Samples come by key: (key, whether any of its samples opened).
        let mut keys: Vec<(KeyId, bool)> = Vec::new();
        for (key, row) in samples {
            let opened = row.open(keyring).is_some();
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

    /// Re-seals with the keyring's active key every env var sealed with
    /// another key. Each batch (100 rows or about 1 MiB of values, whichever
    /// comes first) is one transaction with an `env.rekey` audit event
    /// (actor `rakitrad`, source `rotation`) that gives the count and the
    /// key, never names or values. A value set or deleted while this runs
    /// is kept as it is, not overwritten with the older one. A row that
    /// does not open (a key missing from the keyring, or a value, app id or
    /// name changed outside Rakitra) is left as it is and counted in
    /// [`Rekeyed::unopened`], so one bad row never holds back the rest.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a value cannot be sealed again; batches
    /// already done stay done. Also the errors of reading and writing.
    pub async fn rekey_env(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_env_in(keyring, (REKEY_BATCH, REKEY_BATCH_BYTES), MAX_REKEY_BATCHES)
            .await
    }

    /// [`Self::rekey_env`] with batches of at most `rows` rows and about
    /// `bytes` bytes, and at most `max_batches` of them.
    pub(crate) async fn rekey_env_in(
        &self,
        keyring: &Keyring,
        (rows_per_batch, bytes): (usize, i64),
        max_batches: usize,
    ) -> Result<Rekeyed, DbError> {
        let active = keyring.active();
        let limit = i64::try_from(rows_per_batch).unwrap_or(i64::MAX);
        let (mut resealed, mut unopened): (usize, usize) = (0, 0);
        // The last row looked at; an app id is never empty, so this comes
        // before every row.
        let mut after = (String::new(), String::new());
        for _ in 0..max_batches {
            let cursor = after.clone();
            let found = self
                .read(move |conn| {
                    rows(
                        conn,
                        sql::ENV_STALE,
                        params![active.get(), limit, bytes, cursor.0, cursor.1],
                        |row: StaleRow| Ok(Stale::from(row)),
                    )
                })
                .await?;
            let Some(last) = found.last() else {
                return Ok(Rekeyed {
                    resealed,
                    unopened,
                    complete: true,
                });
            };
            after = (last.app_id.clone(), last.name.clone());
            let mut batch = Vec::with_capacity(found.len());
            for row in found {
                let Some((app_id, name, value)) = row.open(keyring) else {
                    unopened = unopened.saturating_add(1);
                    continue;
                };
                let sealed = keyring.seal_env(app_id, &name, &value)?;
                // Written back where it was read, as stored.
                batch.push((row.app_id, row.name, row.nonce, sealed));
                // Up to 64 KiB of AEAD each way per row: give other tasks
                // on this thread a turn.
                tokio::task::yield_now().await;
            }
            if batch.is_empty() {
                continue;
            }
            let now = now_unix_ms();
            let changed = self
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let changed = batch
                        .iter()
                        .map(|(app, name, nonce, new)| {
                            let row = params![app, name, nonce, active.get(), new];
                            tx.execute(sql::REKEY_ENV_VAR, row)
                        })
                        .sum::<Result<usize, _>>()?;
                    if let Some(target) = rekey_target(changed, active) {
                        let id = AuditEventId::generate().to_string();
                        let event = params![id, now, "rakitrad", "env.rekey", target, "rotation"];
                        tx.execute(sql::APPEND_AUDIT, event)?;
                    }
                    tx.commit()?;
                    Ok(changed)
                })
                .await?;
            resealed = resealed.saturating_add(changed);
        }
        // The last batch allowed may have taken the last rows: look for one
        // more before saying rows are left.
        let left = self
            .read(move |conn| {
                rows(
                    conn,
                    sql::ENV_STALE,
                    params![active.get(), 1, bytes, after.0, after.1],
                    |row: StaleRow| Ok(Stale::from(row)),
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_batch_that_changed_nothing_has_no_audit_target() {
        let key = KeyId::new(2).unwrap();

        assert_eq!(rekey_target(0, key), None);
        assert_eq!(rekey_target(1, key).as_deref(), Some("1 env vars to key 2"));
        assert_eq!(
            rekey_target(100, key).as_deref(),
            Some("100 env vars to key 2")
        );
    }

    #[test]
    fn the_limit_in_sql_is_the_rust_constant() {
        let limit = format!(">= {MAX_ENV_VARS_PER_APP}");
        let migration = include_str!("../migrations/0004_env_vars.sql");

        assert!(
            sql::APP_ENV_VARS_FULL.contains(&limit),
            "{}",
            sql::APP_ENV_VARS_FULL
        );
        assert!(
            migration.contains(&format!("{limit}\nBEGIN")),
            "the trigger"
        );
        assert!(migration.contains(&format!("at most {MAX_ENV_VARS_PER_APP} env vars")));
    }

    #[test]
    fn the_byte_limit_in_sql_is_the_rust_constant() {
        let migration = include_str!("../migrations/0013_env_total.sql");
        // A sealed value is 45 bytes longer than its plain value, so
        // `length(value) - 43` is the value's length plus `=` and NUL.
        let around = i64::try_from(rakitra_crypto::MIN_SEALED_LEN).unwrap();

        assert_eq!(MAX_ENV_BYTES_PER_APP, 1_048_576);
        assert_eq!(around, 45);
        assert_eq!(env_bytes(4, 10), 16);
        assert_eq!(migration.matches("> 1048576").count(), 2);
        assert_eq!(migration.matches("length(value) - 43), 0)").count(), 2);
        assert_eq!(
            migration
                .matches("RAISE(ABORT, 'an app holds at most 1 MiB of env vars')")
                .count(),
            2
        );
        assert!(sql::ENV_TOTAL_OTHERS.contains("length(value) - 43"));
        assert!(sql::ENV_VALUE_LEN.contains(&format!("length(value) - {around}")));
    }
}
