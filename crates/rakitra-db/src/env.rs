//! Env vars (migration 0004, ADR 0008): set, read, list, delete and
//! rotate.
//!
//! A value is sealed by `rakitra-crypto` before it reaches the writer and
//! opened after it leaves a reader, so plaintext never goes into SQLite
//! and no key is held by the database. Each sealed value is bound to its
//! app and name. Setting and deleting are stored with their audit event in
//! one transaction; the event names the variable and its app, never the
//! value.

use rakitra_core::{AppId, AppName, AuditEventId, EnvVarName};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::params;
use secrecy::SecretString;

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, children, find, one, refuse_if, rows};
use crate::workload::{self, parse};
use crate::{Database, DbError, sql};

/// The most env vars one app may have (ADR 0008). Migration 0004's trigger
/// holds the database to the same number.
pub const MAX_ENV_VARS_PER_APP: usize = 256;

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

/// A row to re-seal: where it is, the sealed value read and its nonce,
/// which tells whether the row still holds that value when it is written.
struct Stale {
    app_id: AppId,
    name: EnvVarName,
    sealed: Vec<u8>,
    nonce: Vec<u8>,
}

/// Decodes a row of `ENV_STALE` or `ENV_KEY_SAMPLES`.
fn stale(
    (app_id, name, sealed, nonce): (String, String, Vec<u8>, Vec<u8>),
) -> Result<Stale, DbError> {
    Ok(Stale {
        app_id: parse(&app_id, "env var app id")?,
        name: parse(&name, "env var name")?,
        sealed,
        nonce,
    })
}

/// What a rotation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rekeyed {
    /// Rows re-sealed with the active key.
    pub resealed: usize,
    /// Whether it stopped because no row was left on another key. `false`
    /// means it reached its batch limit and rows may be left: run it again,
    /// and never throw a key away before [`Database::env_key_counts`] stops
    /// listing it.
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

impl Database {
    /// Sets an env var of an app, creating it or replacing its value. The
    /// value is sealed with the keyring's active key.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Full`] for a
    /// new variable when the app has [`MAX_ENV_VARS_PER_APP`],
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
        let (actor, name, now) = (actor.clone(), name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "env.set", now, |tx| {
                let app_key = app_id.to_string();
                let app = find(tx, sql::APP, [&app_key], workload::app, "app")?;
                let key = params![app_key, name.as_str()];
                let row = params![app_key, name.as_str(), key_id.get(), sealed, now];
                let created = if let Some(old) = one(tx, sql::ENV_VAR, key, env_var)? {
                    tx.execute(sql::UPDATE_ENV_VAR, row)?;
                    old.created_at_unix_ms
                } else {
                    let full = DbError::Full {
                        what: "app",
                        of: "env vars",
                        max: MAX_ENV_VARS_PER_APP,
                    };
                    refuse_if(tx, sql::APP_ENV_VARS_FULL, [&app_key], full)?;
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
                let decode =
                    |(key_id, sealed): (i64, Vec<u8>)| Ok((stored_key_id(key_id)?, sealed));
                find(
                    &snapshot,
                    sql::ENV_VALUE,
                    params![app_key, text],
                    decode,
                    "env var",
                )
            })
            .await?;
        if sealed_key_id(&sealed).ok() != Some(key_id) {
            return Err(DbError::Corrupt {
                what: "env var value",
            });
        }
        Ok(keyring.open_env(app_id, name, &sealed)?)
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

    /// The keys, lowest id first, that do not open the env vars they seal.
    /// For each key that seals any env var, one of them is opened with
    /// `keyring` and dropped at once. A key missing from the keyring is
    /// listed, and so is a key held under the right id but with other
    /// bytes, such as a wrong key file restored: better found at start than
    /// at the next deploy.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn env_keys_that_fail(&self, keyring: &Keyring) -> Result<Vec<KeyId>, DbError> {
        let samples = self
            .read(|conn| rows(conn, sql::ENV_KEY_SAMPLES, [], stale))
            .await?;
        let mut failing = Vec::new();
        for sample in samples {
            let key = sealed_key_id(&sample.sealed).map_err(|_| DbError::Corrupt {
                what: "env var value",
            })?;
            if keyring
                .open_env(sample.app_id, &sample.name, &sample.sealed)
                .is_err()
            {
                failing.push(key);
            }
        }
        Ok(failing)
    }

    /// Re-seals with the keyring's active key every env var sealed with
    /// another key. Each batch (100 rows or about 1 MiB of values, whichever
    /// comes first) is one transaction with an `env.rekey` audit event
    /// (actor `rakitrad`, source `rotation`) that gives the count and the
    /// key, never names or values. A value set or
    /// deleted while this runs is kept as it is, not overwritten with the
    /// older one.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a value cannot be opened (a key missing
    /// from the keyring, or a value changed outside Rakitra); batches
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
        let mut resealed: usize = 0;
        for _ in 0..max_batches {
            let found = self
                .read(move |conn| {
                    rows(
                        conn,
                        sql::ENV_STALE,
                        params![active.get(), limit, bytes],
                        stale,
                    )
                })
                .await?;
            if found.is_empty() {
                return Ok(Rekeyed {
                    resealed,
                    complete: true,
                });
            }
            let mut batch = Vec::with_capacity(found.len());
            for row in found {
                let value = keyring.open_env(row.app_id, &row.name, &row.sealed)?;
                let sealed = keyring.seal_env(row.app_id, &row.name, &value)?;
                batch.push((
                    row.app_id.to_string(),
                    row.name.to_string(),
                    row.nonce,
                    sealed,
                ));
                // Up to 64 KiB of AEAD each way per row: give other tasks
                // on this thread a turn.
                tokio::task::yield_now().await;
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
        Ok(Rekeyed {
            resealed,
            complete: false,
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
}
