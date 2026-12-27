//! Rakitra's own secrets and configs (migration 0030, ADR 0052): a value per
//! server, kind and name, sealed and bound to all three.

use rakitra_core::{ServerId, ServerItem, ServerItemKind};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::params;
use secrecy::SecretString;

use crate::database::now_unix_ms;
use crate::env::Rekeyed;
use crate::model::Actor;
use crate::repository::{change, one, rows};
use crate::sealed::{MAX_REKEY_BATCHES, PerOwner, REKEY_BATCH, stored_key_id};
use crate::{Database, DbError, sql};

/// The most secrets, and the most configs, one server has.
pub const MAX_SERVER_ITEMS: usize = 128;

/// Secrets and configs, for key rotation.
static SERVER_ITEMS: PerOwner<ServerItem> = PerOwner {
    key_id: "server item key id",
    key_counts: sql::SERVER_ITEM_KEY_COUNTS,
    key_samples: sql::SERVER_ITEM_KEY_SAMPLES,
    stale: sql::SERVER_ITEM_STALE,
    rekey: sql::REKEY_SERVER_ITEM,
    action: "server_item.rekey",
    plural: "secrets and configs",
    opens: |keyring, item, sealed| keyring.open_server_item(&item, sealed).is_ok(),
    reseal: |keyring, item, sealed| {
        let value = keyring.open_server_item(&item, sealed).ok()?;
        Some(keyring.seal_server_item(&item, &value))
    },
};

/// A stored secret or config, without its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerItemRecord {
    /// Its name.
    pub name: String,
    /// When it was last set, in Unix milliseconds.
    pub updated_at_unix_ms: i64,
}

/// The audit action of setting or removing an item of `kind`.
const fn action(kind: ServerItemKind, remove: bool) -> &'static str {
    match (kind, remove) {
        (ServerItemKind::Secret, false) => "server.secret.set",
        (ServerItemKind::Secret, true) => "server.secret.remove",
        (ServerItemKind::Config, false) => "server.config.set",
        (ServerItemKind::Config, true) => "server.config.remove",
    }
}

impl Database {
    /// Stores `value` as `item`, replacing what it held (audit
    /// `server.secret.set` or `server.config.set`, the server and name as
    /// target).
    ///
    /// # Errors
    ///
    /// [`DbError::Full`] when the server has [`MAX_SERVER_ITEMS`] of the kind
    /// and this is a new one, [`DbError::Crypto`] for a value that cannot be
    /// sealed, and the errors of writing (a server that is gone is one).
    pub async fn set_server_item(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        item: &ServerItem,
        value: &SecretString,
    ) -> Result<(), DbError> {
        let sealed = keyring.seal_server_item(item, value)?;
        let key_id = i64::from(keyring.active().get());
        let (actor, item, now) = (actor.clone(), item.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, action(item.kind, false), now, |tx| {
                let id = item.to_string();
                let server = item.server.to_string();
                let exists = one(tx, sql::SERVER_ITEM_VALUE, [&id], |row: (i64, Vec<u8>)| {
                    Ok(row)
                })?
                .is_some();
                if !exists {
                    let count = one(
                        tx,
                        sql::SERVER_ITEM_COUNT,
                        [server.as_str(), item.kind.as_str()],
                        |(n,): (i64,)| Ok(n),
                    )?
                    .unwrap_or(0);
                    if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_SERVER_ITEMS {
                        return Err(DbError::Full {
                            what: "server",
                            of: "secrets or configs",
                            max: MAX_SERVER_ITEMS,
                        });
                    }
                }
                tx.execute(
                    sql::PUT_SERVER_ITEM,
                    params![
                        id,
                        server,
                        item.kind.as_str(),
                        item.name.as_str(),
                        sealed,
                        key_id,
                        now
                    ],
                )?;
                Ok(((), format!("{server} {}", item.name)))
            })
        })
        .await
    }

    /// The secrets or the configs of `server` by name, without their values.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn server_items(
        &self,
        server: ServerId,
        kind: ServerItemKind,
    ) -> Result<Vec<ServerItemRecord>, DbError> {
        let server = server.to_string();
        self.read(move |conn| {
            rows(
                conn,
                sql::SERVER_ITEMS,
                [server.as_str(), kind.as_str()],
                |(name, updated_at_unix_ms): (String, i64)| {
                    Ok(ServerItemRecord {
                        name,
                        updated_at_unix_ms,
                    })
                },
            )
        })
        .await
    }

    /// The value of `item`, opened, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode,
    /// [`DbError::Crypto`] for a value that does not open, and the errors of
    /// reading.
    pub async fn server_item(
        &self,
        keyring: &Keyring,
        item: &ServerItem,
    ) -> Result<Option<SecretString>, DbError> {
        let id = item.to_string();
        let stored = self
            .read(move |conn| {
                one(
                    conn,
                    sql::SERVER_ITEM_VALUE,
                    [&id],
                    |row: (i64, Vec<u8>)| Ok(row),
                )
            })
            .await?;
        let Some((key_id, sealed)) = stored else {
            return Ok(None);
        };
        let key_id = stored_key_id(key_id, "server item key id")?;
        if sealed_key_id(&sealed).ok() != Some(key_id) {
            return Err(DbError::Corrupt {
                what: "secret or config",
            });
        }
        Ok(Some(keyring.open_server_item(item, &sealed)?))
    }

    /// Removes `item` (audit `server.secret.remove` or
    /// `server.config.remove`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when there is none, [`DbError::InUse`] while a
    /// container uses it, and the errors of writing.
    pub async fn remove_server_item(
        &self,
        actor: &Actor,
        item: &ServerItem,
    ) -> Result<(), DbError> {
        let (actor, item, now) = (actor.clone(), item.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, action(item.kind, true), now, |tx| {
                let server = item.server.to_string();
                let users = one(
                    tx,
                    sql::SERVER_ITEM_USERS,
                    [server.as_str(), item.kind.as_str(), item.name.as_str()],
                    |(n,): (i64,)| Ok(n),
                )?
                .unwrap_or(0);
                if users > 0 {
                    return Err(DbError::InUse {
                        what: "secret or config",
                        by: "containers",
                    });
                }
                if tx.execute(sql::DELETE_SERVER_ITEM, [item.to_string()])? == 0 {
                    return Err(DbError::NotFound {
                        what: "secret or config",
                    });
                }
                Ok(((), format!("{} {}", item.server, item.name)))
            })
        })
        .await
    }

    /// How many secrets and configs each key seals, lowest key id first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn server_item_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.per_owner_key_counts(&SERVER_ITEMS).await
    }

    /// The keys, lowest id first, that open none of up to three secrets or
    /// configs sealed with them.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading.
    pub async fn server_item_keys_that_fail(
        &self,
        keyring: &Keyring,
    ) -> Result<Vec<KeyId>, DbError> {
        self.per_owner_keys_that_fail(&SERVER_ITEMS, keyring).await
    }

    /// Re-seals with the keyring's active key every secret and config sealed
    /// with another key, as [`Database::rekey_dns_providers`] does.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a value cannot be sealed again, and the
    /// errors of reading and writing; batches already done stay done.
    pub async fn rekey_server_items(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_per_owner(&SERVER_ITEMS, keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }
}
