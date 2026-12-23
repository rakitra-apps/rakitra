//! The credentials of DNS providers (migration 0023, ADR 0042): which
//! provider code reads them, what is not secret in plain JSON, and the
//! secret itself sealed and bound to the row's id.
//!
//! Nothing here talks to a provider. `rakitrad` does, and reads the opened
//! credentials only to build one. Listing never returns the sealed bytes.

use rakitra_core::DnsProviderId;
use rakitra_crypto::{CryptoError, KeyId, Keyring, sealed_key_id};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::database::now_unix_ms;
use crate::env::Rekeyed;
use crate::model::Actor;
use crate::repository::{change, one, refuse_if, rows};
use crate::sealed::{MAX_REKEY_BATCHES, PerOwner, REKEY_BATCH, stored_key_id};
use crate::workload::parse;
use crate::{Database, DbError, sql};

/// The most providers one install keeps.
pub const MAX_DNS_PROVIDERS: usize = 32;

/// The longest name, in bytes.
pub const MAX_DNS_PROVIDER_NAME_LEN: usize = 63;

/// The longest kind, in bytes.
pub const MAX_DNS_PROVIDER_KIND_LEN: usize = 32;

/// The longest plain configuration, in bytes.
pub const MAX_DNS_PROVIDER_CONFIG_LEN: usize = 2048;

/// DNS provider credentials, for key rotation.
static DNS_PROVIDERS: PerOwner<DnsProviderId> = PerOwner {
    key_id: "DNS provider key id",
    key_counts: sql::DNS_PROVIDER_KEY_COUNTS,
    key_samples: sql::DNS_PROVIDER_KEY_SAMPLES,
    stale: sql::DNS_PROVIDER_STALE,
    rekey: sql::REKEY_DNS_PROVIDER,
    action: "dns_provider.rekey",
    plural: "DNS provider credentials",
    opens: |keyring, id, sealed| keyring.open_dns_provider(id, sealed).is_ok(),
    reseal: |keyring, id, sealed| {
        let credentials = keyring.open_dns_provider(id, sealed).ok()?;
        Some(keyring.seal_dns_provider(id, &credentials))
    },
};

/// A provider to store.
pub struct NewDnsProvider {
    /// Its id, new for every provider.
    pub id: DnsProviderId,
    /// What the owner calls it: lowercase letters, digits and hyphens, not
    /// starting or ending with a hyphen.
    pub name: String,
    /// Which provider's code reads it, such as `cloudflare`; the same
    /// alphabet as the name, at most 32 bytes.
    pub kind: String,
    /// What is not secret, as a JSON object of at most 2048 bytes.
    pub config: String,
    /// The secret (a token, a TSIG key), 1 to 4096 bytes. It is sealed
    /// before it is written.
    pub credentials: Zeroizing<String>,
}

/// A stored provider, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsProviderRecord {
    /// Its id.
    pub id: DnsProviderId,
    /// Its name.
    pub name: String,
    /// Which provider's code reads it.
    pub kind: String,
    /// What is not secret, as JSON.
    pub config: String,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// A stored provider with its secret, opened.
pub struct OpenedDnsProvider {
    /// Its id.
    pub id: DnsProviderId,
    /// Which provider's code reads it.
    pub kind: String,
    /// What is not secret, as JSON.
    pub config: String,
    /// The secret, or why it does not open (its key is not held, or its
    /// bytes changed): one broken provider must not hide the others.
    pub credentials: Result<Zeroizing<String>, CryptoError>,
}

impl std::fmt::Debug for OpenedDnsProvider {
    /// Without the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedDnsProvider")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("opens", &self.credentials.is_ok())
            .finish_non_exhaustive()
    }
}

/// Whether `text` is 1 to `max` bytes of lowercase letters, digits and
/// hyphens, not starting or ending with a hyphen.
fn slug(text: &str, max: usize, hyphen_ends: bool) -> bool {
    (1..=max).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && (hyphen_ends || !(text.starts_with('-') || text.ends_with('-')))
}

fn checked(new: &NewDnsProvider) -> Result<(), DbError> {
    if !slug(&new.name, MAX_DNS_PROVIDER_NAME_LEN, false) {
        return Err(DbError::Invalid {
            what: "DNS provider name",
            rule: "1 to 63 lowercase letters, digits and hyphens, none at either end",
        });
    }
    if !slug(&new.kind, MAX_DNS_PROVIDER_KIND_LEN, true) {
        return Err(DbError::Invalid {
            what: "DNS provider kind",
            rule: "1 to 32 lowercase letters, digits and hyphens",
        });
    }
    let object = new.config.trim_start().starts_with('{') && new.config.trim_end().ends_with('}');
    if new.config.len() > MAX_DNS_PROVIDER_CONFIG_LEN || !object {
        return Err(DbError::Invalid {
            what: "DNS provider config",
            rule: "a JSON object of at most 2048 bytes",
        });
    }
    Ok(())
}

type RecordRow = (String, String, String, String, i64);

fn record((id, name, kind, config, created): RecordRow) -> Result<DnsProviderRecord, DbError> {
    Ok(DnsProviderRecord {
        id: parse(&id, "DNS provider id")?,
        name,
        kind,
        config,
        created_at_unix_ms: created,
    })
}

impl Database {
    /// Stores a provider, its secret sealed with the keyring's active key
    /// (audit `dns_provider.add`, the name as target).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a name, kind or config that breaks a rule,
    /// [`DbError::Duplicate`] for a name that is taken, [`DbError::Full`]
    /// when [`MAX_DNS_PROVIDERS`] are stored, [`DbError::Crypto`] for a
    /// secret that cannot be sealed, and the errors of writing.
    pub async fn add_dns_provider(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        new: NewDnsProvider,
    ) -> Result<(), DbError> {
        checked(&new)?;
        let sealed = keyring.seal_dns_provider(new.id, &new.credentials)?;
        let key_id = i64::from(keyring.active().get());
        let actor = actor.clone();
        let now = now_unix_ms();
        self.write(move |conn| {
            change(conn, &actor, "dns_provider.add", now, |tx| {
                let taken = DbError::Duplicate {
                    what: "DNS provider name",
                };
                refuse_if(tx, sql::DNS_PROVIDER_NAME_TAKEN, [&new.name], taken)?;
                let count = rows(tx, sql::DNS_PROVIDER_COUNT, [], |(n,): (i64,)| Ok(n))?;
                if usize::try_from(count.first().copied().unwrap_or(0)).unwrap_or(usize::MAX)
                    >= MAX_DNS_PROVIDERS
                {
                    return Err(DbError::Full {
                        what: "install",
                        of: "DNS providers",
                        max: MAX_DNS_PROVIDERS,
                    });
                }
                tx.execute(
                    sql::INSERT_DNS_PROVIDER,
                    params![
                        new.id.to_string(),
                        new.name,
                        new.kind,
                        new.config,
                        sealed,
                        key_id,
                        now
                    ],
                )?;
                Ok(((), new.name.clone()))
            })
        })
        .await
    }

    /// Every provider by name, without its secret.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn dns_providers(&self) -> Result<Vec<DnsProviderRecord>, DbError> {
        self.read(|conn| rows(conn, sql::DNS_PROVIDERS, [], record))
            .await
    }

    /// Every provider with its secret opened, by name. A secret that does
    /// not open is in the provider's own `credentials`, not an error of the
    /// call.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn open_dns_providers(
        &self,
        keyring: &Keyring,
    ) -> Result<Vec<OpenedDnsProvider>, DbError> {
        type Row = (String, String, String, i64, Vec<u8>);
        let stored = self
            .read(|conn| rows(conn, sql::DNS_PROVIDER_CREDENTIALS, [], |row: Row| Ok(row)))
            .await?;
        stored
            .into_iter()
            .map(|(id, kind, config, key_id, sealed)| {
                let id: DnsProviderId = parse(&id, "DNS provider id")?;
                let key_id = stored_key_id(key_id, "DNS provider key id")?;
                if sealed_key_id(&sealed).ok() != Some(key_id) {
                    return Err(DbError::Corrupt {
                        what: "DNS provider",
                    });
                }
                Ok(OpenedDnsProvider {
                    id,
                    kind,
                    config,
                    credentials: keyring.open_dns_provider(id, &sealed),
                })
            })
            .collect()
    }

    /// Removes the provider called `name` (audit `dns_provider.remove`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when there is none, and the errors of writing.
    pub async fn remove_dns_provider(&self, actor: &Actor, name: &str) -> Result<(), DbError> {
        let (actor, name, now) = (actor.clone(), name.to_owned(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "dns_provider.remove", now, |tx| {
                let id = one(tx, sql::DNS_PROVIDER_BY_NAME, [&name], |(id,): (String,)| {
                    Ok(id)
                })?
                .ok_or(DbError::NotFound {
                    what: "DNS provider",
                })?;
                tx.execute(sql::DELETE_DNS_PROVIDER, [&id])?;
                Ok(((), name.clone()))
            })
        })
        .await
    }

    /// How many providers each key seals, lowest key id first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn dns_provider_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.per_owner_key_counts(&DNS_PROVIDERS).await
    }

    /// The keys, lowest id first, that open none of up to three providers
    /// sealed with them.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading.
    pub async fn dns_provider_keys_that_fail(
        &self,
        keyring: &Keyring,
    ) -> Result<Vec<KeyId>, DbError> {
        self.per_owner_keys_that_fail(&DNS_PROVIDERS, keyring).await
    }

    /// Re-seals with the keyring's active key every provider sealed with
    /// another key, in batches of 100 (audit `dns_provider.rekey`, actor
    /// `rakitrad`, source `rotation`). A secret that does not open is left
    /// as it is and counted in [`Rekeyed::unopened`].
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a secret cannot be sealed again, and the
    /// errors of reading and writing; batches already done stay done.
    pub async fn rekey_dns_providers(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_per_owner(&DNS_PROVIDERS, keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }
}
