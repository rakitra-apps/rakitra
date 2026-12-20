//! The certificate of each domain (migration 0014, ADR 0018): its chain, and
//! its private key sealed with its own key and bound to the domain.
//!
//! Nothing here reads the certificates themselves. Whoever stores one knows
//! that its key fits and which names it is for, and `rakitra-proxy` checks
//! both again before it serves it.

use std::fmt;

use rakitra_core::{CertificateId, DomainHost, DomainId};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::database::now_unix_ms;
use crate::env::Rekeyed;
use crate::model::Actor;
use crate::repository::{change, find, one, rows};
use crate::sealed::{MAX_REKEY_BATCHES, PerOwner, REKEY_BATCH, stored_key_id};
use crate::workload::{self, domain_host, domain_target, parse};
use crate::{Database, DbError, sql};

/// The longest certificate chain, as PEM, in bytes.
pub const MAX_CERTIFICATE_CHAIN_LEN: usize = 64 * 1024;

/// The private keys of certificates, for key rotation.
static CERTIFICATES: PerOwner<DomainId> = PerOwner {
    key_id: "certificate key id",
    key_counts: sql::CERTIFICATE_KEY_COUNTS,
    key_samples: sql::CERTIFICATE_KEY_SAMPLES,
    stale: sql::CERTIFICATE_STALE,
    rekey: sql::REKEY_CERTIFICATE,
    action: "certificate.rekey",
    plural: "certificate keys",
    opens: |keyring, domain, sealed| keyring.open_certificate_key(domain, sealed).is_ok(),
    reseal: |keyring, domain, sealed| {
        let pem = keyring.open_certificate_key(domain, sealed).ok()?;
        Some(keyring.seal_certificate_key(domain, &pem))
    },
};

/// A certificate to store for a domain.
pub struct NewCertificate {
    /// Its id, new for every certificate.
    pub id: CertificateId,
    /// The chain as PEM, the domain's own certificate first.
    pub chain: String,
    /// The private key as PEM.
    pub key: Zeroizing<String>,
    /// When it starts to be valid, in Unix milliseconds.
    pub not_before_unix_ms: i64,
    /// When it stops being valid, in Unix milliseconds.
    pub not_after_unix_ms: i64,
}

impl fmt::Debug for NewCertificate {
    /// Without the chain and the private key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewCertificate")
            .field("id", &self.id)
            .field("not_before_unix_ms", &self.not_before_unix_ms)
            .field("not_after_unix_ms", &self.not_after_unix_ms)
            .finish_non_exhaustive()
    }
}

/// Which certificate a domain has.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoredCertificate {
    /// The domain.
    pub host: DomainHost,
    /// The certificate.
    pub id: CertificateId,
}

/// A stored chain with its private key opened.
#[non_exhaustive]
pub struct StoredCertificateKey {
    /// The chain as PEM, the domain's own certificate first.
    pub chain: String,
    /// The private key as PEM.
    pub key: Zeroizing<String>,
}

impl fmt::Debug for StoredCertificateKey {
    /// Neither the chain nor the private key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCertificateKey")
            .finish_non_exhaustive()
    }
}

/// The columns of [`sql::CERTIFICATE`].
type CertificateRow = (String, String, i64, Vec<u8>);

impl Database {
    /// Stores the certificate of a domain, in place of the one it had, its
    /// private key sealed with the keyring's active key. The failed orders
    /// the domain had left (see [`Self::certificate_attempt`]) go with it,
    /// in the same transaction.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for an empty chain, one over
    /// [`MAX_CERTIFICATE_CHAIN_LEN`] bytes or a validity that ends before
    /// it starts, [`DbError::Crypto`] for a private key that cannot be
    /// sealed, [`DbError::NotFound`] for an unknown domain, and the errors
    /// of writing.
    pub async fn set_certificate(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        domain_id: DomainId,
        new: &NewCertificate,
    ) -> Result<(), DbError> {
        if !(1..=MAX_CERTIFICATE_CHAIN_LEN).contains(&new.chain.len()) {
            return Err(DbError::Invalid {
                what: "certificate chain",
                rule: "1 to 65536 bytes",
            });
        }
        let (not_before, not_after) = (new.not_before_unix_ms, new.not_after_unix_ms);
        if not_before >= not_after {
            return Err(DbError::Invalid {
                what: "certificate validity",
                rule: "it starts before it ends",
            });
        }
        let sealed = keyring.seal_certificate_key(domain_id, &new.key)?;
        let key_id = i64::from(keyring.active().get());
        let (id, chain) = (new.id.to_string(), new.chain.clone());
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "certificate.set", now, |tx| {
                let key = domain_id.to_string();
                let domain = find(tx, sql::DOMAIN, [&key], workload::domain, "domain")?;
                let app = domain.app_id.to_string();
                let owner = find(tx, sql::APP, [&app], workload::app, "app")?;
                let row = params![key, id, chain, sealed, key_id, not_before, not_after, now];
                tx.execute(sql::SET_CERTIFICATE, row)?;
                // A certificate ends the run of failed orders for the domain.
                tx.execute(sql::DELETE_CERTIFICATE_ATTEMPT, params![key])?;
                Ok(((), domain_target(&domain.host, &owner.name)))
            })
        })
        .await
    }

    /// Every domain that has a certificate and which one, by host, each
    /// hostname before the wildcard over it. One that expired is listed
    /// too: it is served until another takes its place.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn certificates(&self) -> Result<Vec<StoredCertificate>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                sql::CERTIFICATES,
                [],
                |(host, wildcard, id): (String, i64, String)| {
                    Ok(StoredCertificate {
                        host: domain_host(&host, wildcard)?,
                        id: parse(&id, "certificate id")?,
                    })
                },
            )
        })
        .await
    }

    /// The chain of `certificate` and its private key opened with
    /// `keyring`, or `None` when the domain no longer has that certificate.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] for a private key that does not open (its key
    /// missing or wrong, or its bytes changed), [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn certificate_key(
        &self,
        keyring: &Keyring,
        certificate: &StoredCertificate,
    ) -> Result<Option<StoredCertificateKey>, DbError> {
        let host = certificate.host.hostname().to_string();
        let (wildcard, id) = (certificate.host.is_wildcard(), certificate.id.to_string());
        let found = self
            .read(move |conn| {
                one(
                    conn,
                    sql::CERTIFICATE,
                    params![host, wildcard, id],
                    |(domain, chain, key_id, sealed): CertificateRow| {
                        let domain: DomainId = parse(&domain, "domain id")?;
                        let key_id = stored_key_id(key_id, "certificate key id")?;
                        if sealed_key_id(&sealed).ok() != Some(key_id) {
                            return Err(DbError::Corrupt {
                                what: "certificate key",
                            });
                        }
                        Ok((domain, chain, sealed))
                    },
                )
            })
            .await?;
        let Some((domain, chain, sealed)) = found else {
            return Ok(None);
        };
        let key = keyring.open_certificate_key(domain, &sealed)?;
        Ok(Some(StoredCertificateKey { chain, key }))
    }

    /// How many private keys of certificates each key seals, lowest key id
    /// first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn certificate_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.per_owner_key_counts(&CERTIFICATES).await
    }

    /// The keys, lowest id first, that open none of up to three private
    /// keys of certificates sealed with them, as
    /// [`Self::env_keys_that_fail`] does for env vars.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading. A row whose domain id does not decode counts as one that
    /// does not open.
    pub async fn certificate_keys_that_fail(
        &self,
        keyring: &Keyring,
    ) -> Result<Vec<KeyId>, DbError> {
        self.per_owner_keys_that_fail(&CERTIFICATES, keyring).await
    }

    /// Re-seals with the keyring's active key every private key of a
    /// certificate sealed with another key, in batches of 100, each one
    /// transaction with a `certificate.rekey` event (actor `rakitrad`,
    /// source `rotation`). One that does not open is left as it is and
    /// counted in [`Rekeyed::unopened`]; one replaced meanwhile is not
    /// overwritten.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a private key cannot be sealed again, and
    /// the errors of reading and writing; batches already done stay done.
    pub async fn rekey_certificates(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_per_owner(&CERTIFICATES, keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }
}
