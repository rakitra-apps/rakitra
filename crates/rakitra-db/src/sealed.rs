//! Key rotation for the secrets kept sealed one per owner (the Git token
//! and webhook secret of an app, the private key of a domain's certificate):
//! how many each key seals, which keys open none of their rows, and
//! re-sealing onto the active key in batches.

use std::str::FromStr;

use rakitra_core::AuditEventId;
use rakitra_crypto::{CryptoError, KeyId, Keyring};
use rusqlite::params;

use crate::database::now_unix_ms;
use crate::env::Rekeyed;
use crate::repository::rows;
use crate::{Database, DbError, sql};

/// Rows a rotation re-seals in one transaction.
pub(crate) const REKEY_BATCH: i64 = 100;

/// Batches one rotation goes through at most; at 100 rows each, far more
/// than there can be apps or domains.
pub(crate) const MAX_REKEY_BATCHES: usize = 1_000;

/// Opens bytes sealed for an owner and seals them again with the active key;
/// `None` when they do not open.
pub(crate) type Reseal<Id> = fn(&Keyring, Id, &[u8]) -> Option<Result<Vec<u8>, CryptoError>>;

/// A secret kept sealed once per owner, in a table keyed by the owner's id.
pub(crate) struct PerOwner<Id> {
    /// What a key id that does not decode is reported as.
    pub(crate) key_id: &'static str,
    /// `key_id, count(*)` by key, lowest first.
    pub(crate) key_counts: &'static str,
    /// `owner, key_id, sealed`: up to three rows per key, by key.
    pub(crate) key_samples: &'static str,
    /// `owner, sealed` of rows on another key than ?1, after owner ?2, at
    /// most ?3.
    pub(crate) stale: &'static str,
    /// Sets key ?3 and bytes ?4 on owner ?1 if it still holds bytes ?2.
    pub(crate) rekey: &'static str,
    /// The audit action of a batch.
    pub(crate) action: &'static str,
    /// What the audit target counts, such as `Git tokens`.
    pub(crate) plural: &'static str,
    /// Whether the keyring opens the bytes sealed for the owner.
    pub(crate) opens: fn(&Keyring, Id, &[u8]) -> bool,
    /// The bytes opened and sealed again with the active key; `None` when
    /// they do not open.
    pub(crate) reseal: Reseal<Id>,
}

/// Decodes a stored key id.
pub(crate) fn stored_key_id(stored: i64, what: &'static str) -> Result<KeyId, DbError> {
    u32::try_from(stored)
        .ok()
        .and_then(KeyId::new)
        .ok_or(DbError::Corrupt { what })
}

impl Database {
    /// How many rows of `kind` each key seals, lowest key id first.
    pub(crate) async fn per_owner_key_counts<Id>(
        &self,
        kind: &'static PerOwner<Id>,
    ) -> Result<Vec<(KeyId, u64)>, DbError> {
        let counts = self
            .read(|conn| rows(conn, kind.key_counts, [], |row: (i64, i64)| Ok(row)))
            .await?;
        counts
            .into_iter()
            .map(|(key_id, count)| Ok((stored_key_id(key_id, kind.key_id)?, count.unsigned_abs())))
            .collect()
    }

    /// The keys, lowest id first, that open none of up to three rows of
    /// `kind` sealed with them. A row whose owner's id does not decode counts
    /// as one that does not open.
    pub(crate) async fn per_owner_keys_that_fail<Id>(
        &self,
        kind: &'static PerOwner<Id>,
        keyring: &Keyring,
    ) -> Result<Vec<KeyId>, DbError>
    where
        Id: FromStr,
    {
        let samples = self
            .read(|conn| {
                rows(conn, kind.key_samples, [], |row: (String, i64, Vec<u8>)| {
                    Ok(row)
                })
            })
            .await?;
        let mut keys: Vec<(KeyId, bool)> = Vec::new();
        for (owner, key_id, sealed) in samples {
            let key = stored_key_id(key_id, kind.key_id)?;
            let opened = owner
                .parse::<Id>()
                .is_ok_and(|owner| (kind.opens)(keyring, owner, &sealed));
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

    /// Re-seals with the keyring's active key every row of `kind` sealed
    /// with another key, in batches of `batch` rows, at most `max_batches`
    /// of them, each one transaction with a `kind.action` event (actor
    /// `rakitrad`, source `rotation`). A row that does not open is left as
    /// it is and counted in [`Rekeyed::unopened`]; one set again meanwhile
    /// is not overwritten.
    pub(crate) async fn rekey_per_owner<Id>(
        &self,
        kind: &'static PerOwner<Id>,
        keyring: &Keyring,
        batch: i64,
        max_batches: usize,
    ) -> Result<Rekeyed, DbError>
    where
        Id: FromStr,
    {
        let active = keyring.active();
        let (mut resealed, mut unopened): (usize, usize) = (0, 0);
        let mut after = String::new();
        for _ in 0..max_batches {
            let cursor = after.clone();
            let found = self
                .read(move |conn| {
                    rows(
                        conn,
                        kind.stale,
                        params![active.get(), cursor, batch],
                        |(owner, sealed): (String, Vec<u8>)| Ok((owner, sealed)),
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
            for (owner, old) in found {
                let fresh = owner
                    .parse::<Id>()
                    .ok()
                    .and_then(|id| (kind.reseal)(keyring, id, &old));
                let Some(new) = fresh else {
                    unopened = unopened.saturating_add(1);
                    continue;
                };
                resealing.push((owner, old, new?));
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
                        .map(|(owner, old, new)| {
                            tx.execute(kind.rekey, params![owner, old, active.get(), new])
                        })
                        .sum::<Result<usize, _>>()?;
                    if changed != 0 {
                        let id = AuditEventId::generate().to_string();
                        let target = format!("{changed} {} to key {active}", kind.plural);
                        let event = params![id, now, "rakitrad", kind.action, target, "rotation"];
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
                    kind.stale,
                    params![active.get(), after, 1],
                    |(owner, _): (String, Vec<u8>)| Ok(owner),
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
