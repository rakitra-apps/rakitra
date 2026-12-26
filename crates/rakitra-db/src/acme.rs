//! The ACME client's state (migration 0016, ADR 0019): the account of each
//! CA directory, its credentials sealed and bound to the directory, and
//! what a failed order leaves for its domain.
//!
//! Nothing here talks to a CA. `rakitrad` does, and stores what it learns.

use rakitra_core::{AppId, DomainHost, DomainId};
use rakitra_crypto::{Keyring, sealed_key_id};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, one, rows};
use crate::sealed::stored_key_id;
use crate::workload::{domain_host, parse};
use crate::{Database, DbError, sql};

/// The longest CA directory URL, in bytes: it is also an audit target.
pub const MAX_ACME_DIRECTORY_LEN: usize = 200;

/// The longest failure message kept, in bytes.
pub const MAX_ATTEMPT_ERROR_LEN: usize = 512;

/// The most failures in a row one domain can record.
pub const MAX_ATTEMPT_FAILURES: u32 = 1_000_000;

/// What failed orders left for a domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateAttempt {
    /// How many orders failed in a row.
    pub failures: u32,
    /// When the next order may start, in Unix milliseconds.
    pub next_attempt_unix_ms: i64,
    /// Why the last one failed.
    pub last_error: String,
}

/// What a domain shows of its certificate and of the orders that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainCertificate {
    /// The domain.
    pub domain_id: DomainId,
    /// When its certificate ends, in Unix milliseconds; `None` for a domain
    /// without one.
    pub not_after_unix_ms: Option<i64>,
    /// What its failed orders left, if any.
    pub attempt: Option<CertificateAttempt>,
}

/// The columns of [`sql::APP_CERTIFICATES`].
type CertificateRow = (
    String,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

/// Reads one row of [`sql::APP_CERTIFICATES`] or [`sql::DOMAIN_CERTIFICATE`].
fn domain_certificate_row(
    (id, not_after, failures, next, last_error): CertificateRow,
) -> Result<DomainCertificate, DbError> {
    let attempt = match (failures, next, last_error) {
        (Some(failures), Some(next_attempt_unix_ms), Some(last_error)) => {
            Some(CertificateAttempt {
                failures: u32::try_from(failures).map_err(|_| DbError::Corrupt {
                    what: "certificate attempt",
                })?,
                next_attempt_unix_ms,
                last_error,
            })
        }
        _ => None,
    };
    Ok(DomainCertificate {
        domain_id: parse(&id, "domain id")?,
        not_after_unix_ms: not_after,
        attempt,
    })
}

/// A domain that needs an order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AcmeCandidate {
    /// The domain.
    pub domain_id: DomainId,
    /// Its hostname.
    pub host: DomainHost,
    /// When its certificate ends, in Unix milliseconds; `None` for a domain
    /// without one.
    pub not_after_unix_ms: Option<i64>,
}

/// Checks a directory URL against the column's rules.
fn checked_directory(directory: &str) -> Result<(), DbError> {
    let fits = (9..=MAX_ACME_DIRECTORY_LEN).contains(&directory.len())
        && directory.starts_with("https://")
        && directory.bytes().all(|byte| (b' '..=b'~').contains(&byte));
    if fits {
        Ok(())
    } else {
        Err(DbError::Invalid {
            what: "ACME directory",
            rule: "an https URL of printable ASCII, at most 200 bytes",
        })
    }
}

/// `text` cut to at most [`MAX_ATTEMPT_ERROR_LEN`] bytes on a character
/// boundary.
fn clipped(text: &str) -> &str {
    let end = text.floor_char_boundary(MAX_ATTEMPT_ERROR_LEN);
    text.get(..end).unwrap_or_default()
}

impl Database {
    /// The credentials of the account at `directory` opened with `keyring`,
    /// or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a directory that is not an https URL,
    /// [`DbError::Crypto`] for credentials that do not open (their key
    /// missing, or their bytes changed), [`DbError::Corrupt`] for a row that
    /// does not decode, and the errors of reading.
    pub async fn acme_account(
        &self,
        keyring: &Keyring,
        directory: &str,
    ) -> Result<Option<Zeroizing<String>>, DbError> {
        checked_directory(directory)?;
        let url = directory.to_owned();
        let found = self
            .read(move |conn| {
                one(
                    conn,
                    sql::ACME_ACCOUNT,
                    params![url],
                    |(key_id, sealed): (i64, Vec<u8>)| {
                        let key_id = stored_key_id(key_id, "ACME account key id")?;
                        if sealed_key_id(&sealed).ok() != Some(key_id) {
                            return Err(DbError::Corrupt {
                                what: "ACME account",
                            });
                        }
                        Ok(sealed)
                    },
                )
            })
            .await?;
        let Some(sealed) = found else {
            return Ok(None);
        };
        let opened = keyring.open_acme_account(directory, &sealed)?;
        Ok(Some(opened))
    }

    /// Stores the credentials of the account at `directory`, in place of
    /// those it had, sealed with the keyring's active key (audit
    /// `acme.account.set`, the directory as target).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a directory that is not an https URL,
    /// [`DbError::Crypto`] for credentials that cannot be sealed, and the
    /// errors of writing.
    pub async fn set_acme_account(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        directory: &str,
        credentials: &Zeroizing<String>,
    ) -> Result<(), DbError> {
        checked_directory(directory)?;
        let sealed = keyring.seal_acme_account(directory, credentials)?;
        let key_id = i64::from(keyring.active().get());
        let (url, actor, now) = (directory.to_owned(), actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "acme.account.set", now, |tx| {
                tx.execute(sql::SET_ACME_ACCOUNT, params![url, sealed, key_id, now])?;
                Ok(((), url.clone()))
            })
        })
        .await
    }

    /// What failed orders left for `domain`, or `None` when none failed.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn certificate_attempt(
        &self,
        domain: DomainId,
    ) -> Result<Option<CertificateAttempt>, DbError> {
        let key = domain.to_string();
        self.read(move |conn| {
            one(
                conn,
                sql::CERTIFICATE_ATTEMPT,
                params![key],
                |(failures, next, last_error): (i64, i64, String)| {
                    Ok(CertificateAttempt {
                        failures: u32::try_from(failures).map_err(|_| DbError::Corrupt {
                            what: "certificate attempt",
                        })?,
                        next_attempt_unix_ms: next,
                        last_error,
                    })
                },
            )
        })
        .await
    }

    /// What each domain of `app` shows of its certificate and of its failed
    /// orders, by host, each hostname before the wildcard over it.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn app_certificates(&self, app: AppId) -> Result<Vec<DomainCertificate>, DbError> {
        let key = app.to_string();
        self.read(move |conn| {
            rows(
                conn,
                sql::APP_CERTIFICATES,
                params![key],
                domain_certificate_row,
            )
        })
        .await
    }

    /// What `domain` shows of its certificate and of its failed orders, or
    /// `None` for a domain that does not exist.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn domain_certificate(
        &self,
        domain: DomainId,
    ) -> Result<Option<DomainCertificate>, DbError> {
        let key = domain.to_string();
        self.read(move |conn| {
            one(
                conn,
                sql::DOMAIN_CERTIFICATE,
                params![key],
                domain_certificate_row,
            )
        })
        .await
    }

    /// Records that an order for `domain` failed: how many failed in a row,
    /// when the next may start and why (`error` cut to
    /// [`MAX_ATTEMPT_ERROR_LEN`] bytes; it must name neither a challenge nor
    /// a key). It replaces what was recorded. The time is stored as given:
    /// the caller owns the backoff and its bounds (ADR 0019). No audit event: it is the
    /// client's own bookkeeping, not a change anyone made.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for no failures or more than [`MAX_ATTEMPT_FAILURES`], [`DbError::NotFound`] for an
    /// unknown domain, and the errors of writing.
    pub async fn record_certificate_failure(
        &self,
        domain: DomainId,
        failures: u32,
        next_attempt_unix_ms: i64,
        error: &str,
    ) -> Result<(), DbError> {
        if !(1..=MAX_ATTEMPT_FAILURES).contains(&failures) {
            return Err(DbError::Invalid {
                what: "certificate failures",
                rule: "1 to 1000000",
            });
        }
        let (key, error, now) = (domain.to_string(), clipped(error).to_owned(), now_unix_ms());
        let changed = self
            .write(move |conn| {
                let row = params![key, i64::from(failures), next_attempt_unix_ms, error, now];
                Ok(conn.execute(sql::SET_CERTIFICATE_ATTEMPT, row)?)
            })
            .await?;
        if changed == 0 {
            return Err(DbError::NotFound { what: "domain" });
        }
        Ok(())
    }

    /// Forgets the failures of `domain`; a domain with none is left as it
    /// is.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn clear_certificate_attempt(&self, domain: DomainId) -> Result<(), DbError> {
        let key = domain.to_string();
        self.write(move |conn| {
            conn.execute(sql::DELETE_CERTIFICATE_ATTEMPT, params![key])?;
            Ok(())
        })
        .await
    }

    /// The domains that need an order at `now` (wildcards only with
    /// `wildcards`, since they need DNS-01): without
    /// a certificate, or with one that ends within `renew_before_ms`, and
    /// whose next attempt has come. Those without a certificate come first,
    /// then the soonest to expire; at most `limit`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn acme_candidates(
        &self,
        now_unix_ms: i64,
        renew_before_ms: i64,
        limit: u32,
        wildcards: bool,
    ) -> Result<Vec<AcmeCandidate>, DbError> {
        let horizon = now_unix_ms.saturating_add(renew_before_ms);
        self.read(move |conn| {
            rows(
                conn,
                sql::ACME_CANDIDATES,
                params![horizon, now_unix_ms, i64::from(limit), i64::from(wildcards)],
                |(id, host, wildcard, not_after): (String, String, i64, Option<i64>)| {
                    Ok(AcmeCandidate {
                        domain_id: parse(&id, "domain id")?,
                        host: domain_host(&host, wildcard)?,
                        not_after_unix_ms: not_after,
                    })
                },
            )
        })
        .await
    }

    /// Notes that an order starts at `now_unix_ms`, and forgets the orders
    /// older than `keep_ms` before it.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn record_acme_order(&self, now_unix_ms: i64, keep_ms: i64) -> Result<(), DbError> {
        let oldest = now_unix_ms.saturating_sub(keep_ms);
        self.write(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(sql::PRUNE_ACME_ORDERS, params![oldest])?;
            tx.execute(sql::INSERT_ACME_ORDER, params![now_unix_ms])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// How many orders started at `since_unix_ms` or later.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn acme_orders_since(&self, since_unix_ms: i64) -> Result<u32, DbError> {
        self.read(move |conn| {
            let count: i64 =
                conn.query_row(sql::COUNT_ACME_ORDERS, params![since_unix_ms], |row| {
                    row.get(0)
                })?;
            Ok(u32::try_from(count).unwrap_or(u32::MAX))
        })
        .await
    }
}
