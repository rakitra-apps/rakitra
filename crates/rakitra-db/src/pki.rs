//! The internal CA and the workers that join it (migration 0021, ADR 0026).
//!
//! Nothing here makes a certificate: `rakitrad` does, with `rakitra-pki`,
//! and stores what it made. The CA's private key is sealed here by
//! `rakitra-crypto` before it is written.

use rakitra_core::ServerId;
use rakitra_crypto::{Keyring, sealed_key_id};
use rusqlite::{OptionalExtension as _, params};
use zeroize::Zeroizing;

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, find, one, refuse_if, rows};
use crate::sealed::stored_key_id;
use crate::workload;
use crate::workload::{Server, ServerRole};
use crate::{Database, DbError, sql};

/// What the CA's key is bound to when sealed. There is one CA.
const CA_NAME: &str = "rakitra";

/// The CA as stored: its certificate, and its private key opened.
pub struct StoredCa {
    /// The certificate, PEM.
    pub certificate_pem: String,
    /// The private key, PEM.
    pub key_pem: Zeroizing<String>,
}

/// A worker server and where it is in joining.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worker {
    /// The server row.
    pub server: Server,
    /// When its newest valid certificate ends, in Unix milliseconds; `None`
    /// while it has not joined (or its certificate ended).
    pub certificate_not_after_unix_ms: Option<i64>,
    /// When its pending join token ends, in Unix milliseconds, if one waits.
    pub token_expires_unix_ms: Option<i64>,
}

type WorkerRow = (String, String, String, i64, Option<i64>, Option<i64>);

fn worker((id, name, role, created, certificate, token): WorkerRow) -> Result<Worker, DbError> {
    Ok(Worker {
        server: workload::server((id, name, role, created))?,
        certificate_not_after_unix_ms: certificate,
        token_expires_unix_ms: token,
    })
}

impl Database {
    /// The CA, with its key opened, or `None` before the first worker is
    /// added.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] for a key that does not open, [`DbError::Corrupt`]
    /// for a row that does not decode, and the errors of reading.
    pub async fn ca(&self, keyring: &Keyring) -> Result<Option<StoredCa>, DbError> {
        let found = self
            .read(|conn| {
                one(
                    conn,
                    sql::CA,
                    [],
                    |(certificate, key_id, sealed): (String, i64, Vec<u8>)| {
                        let key_id = stored_key_id(key_id, "CA key id")?;
                        if sealed_key_id(&sealed).ok() != Some(key_id) {
                            return Err(DbError::Corrupt { what: "CA key" });
                        }
                        Ok((certificate, sealed))
                    },
                )
            })
            .await?;
        let Some((certificate_pem, sealed)) = found else {
            return Ok(None);
        };
        let key_pem = keyring.open_ca_key(CA_NAME, &sealed)?;
        Ok(Some(StoredCa {
            certificate_pem,
            key_pem,
        }))
    }

    /// Stores the CA unless one is stored already, and says whether this
    /// one was stored (audit `ca.create`). Two callers that race both
    /// succeed, one with `false`: the loser must read the CA back.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] for a key that cannot be sealed, and the errors
    /// of writing.
    pub async fn store_ca(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        certificate_pem: &str,
        key_pem: &Zeroizing<String>,
    ) -> Result<bool, DbError> {
        let sealed = keyring.seal_ca_key(CA_NAME, key_pem)?;
        let key_id = i64::from(keyring.active().get());
        let (certificate, actor, now) = (certificate_pem.to_owned(), actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "ca.create", now, |tx| {
                let stored =
                    tx.execute(sql::INSERT_CA, params![certificate, sealed, key_id, now])?;
                Ok((stored == 1, CA_NAME.to_owned()))
            })
        })
        .await
    }

    /// Makes `hash` the one pending join token of the worker `id`, valid
    /// until `expires_unix_ms`, in place of any it had (audit
    /// `server.token`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown server, [`DbError::Invalid`]
    /// for the main server, [`DbError::Duplicate`] for a worker that has
    /// joined (remove it and add it again to join it anew), and the errors
    /// of writing.
    pub async fn set_join_token(
        &self,
        actor: &Actor,
        id: ServerId,
        hash: [u8; 32],
        expires_unix_ms: i64,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "server.token", now, |tx| {
                let key = id.to_string();
                let server = find(tx, sql::SERVER, [&key], workload::server, "server")?;
                if server.role != ServerRole::Worker {
                    return Err(DbError::Invalid {
                        what: "server",
                        rule: "only a worker joins",
                    });
                }
                let joined = DbError::Duplicate {
                    what: "joined worker",
                };
                refuse_if(tx, sql::SERVER_HAS_CERTIFICATE, params![key, now], joined)?;
                tx.execute(
                    sql::REPLACE_JOIN_TOKEN,
                    params![key, hash.as_slice(), now, expires_unix_ms],
                )?;
                Ok(((), server.name.to_string()))
            })
        })
        .await
    }

    /// The worker whose pending join token has `hash`, if it is still
    /// valid at `now_unix_ms`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn join_token_server(
        &self,
        hash: [u8; 32],
        now_unix_ms: i64,
    ) -> Result<Option<Server>, DbError> {
        self.read(move |conn| {
            one(
                conn,
                sql::JOIN_TOKEN_SERVER,
                params![hash.as_slice(), now_unix_ms],
                workload::server,
            )
        })
        .await
    }

    /// Spends the token with `hash`, records the certificate `serial` that
    /// was made for its worker and the public key `box_public_key` its
    /// secrets are sealed to, in one transaction (audit `server.join`).
    /// `actor` is the worker joining.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when the token was spent, expired, or its
    /// worker removed meanwhile, and the errors of writing.
    pub async fn redeem_join_token(
        &self,
        actor: &Actor,
        hash: [u8; 32],
        serial: &str,
        not_after_unix_ms: i64,
        box_public_key: [u8; 32],
    ) -> Result<Server, DbError> {
        let (actor, serial, now) = (actor.clone(), serial.to_owned(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "server.join", now, |tx| {
                let server = find(
                    tx,
                    sql::JOIN_TOKEN_SERVER,
                    params![hash.as_slice(), now],
                    workload::server,
                    "join token",
                )?;
                tx.execute(sql::DELETE_JOIN_TOKEN, params![hash.as_slice(), now])?;
                tx.execute(
                    sql::INSERT_WORKER_CERTIFICATE,
                    params![serial, server.id.to_string(), now, not_after_unix_ms],
                )?;
                tx.execute(
                    sql::INSERT_WORKER_KEY,
                    params![server.id.to_string(), box_public_key.as_slice(), now],
                )?;
                let name = server.name.to_string();
                Ok((server, name))
            })
        })
        .await
    }

    /// The worker that holds the certificate `serial`, while the
    /// certificate is neither revoked nor expired at `now_unix_ms`. Anything
    /// else is `None`: an unknown serial is refused.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn worker_of_certificate(
        &self,
        serial: &str,
        now_unix_ms: i64,
    ) -> Result<Option<Server>, DbError> {
        let serial = serial.to_owned();
        self.read(move |conn| {
            one(
                conn,
                sql::CERTIFICATE_SERVER,
                params![serial, now_unix_ms],
                workload::server,
            )
        })
        .await
    }

    /// When the certificate `serial` stops being valid, in milliseconds,
    /// while it is not revoked: `None` for an unknown or revoked serial.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn certificate_not_after(&self, serial: &str) -> Result<Option<i64>, DbError> {
        let serial = serial.to_owned();
        self.read(move |conn| {
            Ok(conn
                .query_row(sql::CERTIFICATE_NOT_AFTER, [&serial], |row| row.get(0))
                .optional()?)
        })
        .await
    }

    /// Records the certificate `serial` that was issued to `server` to
    /// replace one that is running out (audit `server.renew`). The old
    /// certificate stays valid until it expires or is revoked: the worker
    /// may not have received the new one yet.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when `server` was removed meanwhile, and the
    /// errors of writing.
    pub async fn renew_certificate(
        &self,
        actor: &Actor,
        server: ServerId,
        serial: &str,
        not_after_unix_ms: i64,
    ) -> Result<(), DbError> {
        let (actor, serial, now) = (actor.clone(), serial.to_owned(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "server.renew", now, |tx| {
                let server = find(
                    tx,
                    sql::SERVER,
                    [server.to_string()],
                    workload::server,
                    "server",
                )?;
                tx.execute(
                    sql::INSERT_WORKER_CERTIFICATE,
                    params![serial, server.id.to_string(), now, not_after_unix_ms],
                )?;
                Ok(((), server.name.to_string()))
            })
        })
        .await
    }

    /// Every worker, by name, with how far its joining got.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn workers(&self) -> Result<Vec<Worker>, DbError> {
        let now = now_unix_ms();
        self.read(move |conn| rows(conn, sql::WORKERS, [now], worker))
            .await
    }

    /// The public key that `server`'s secrets are sealed to: `None` for a
    /// server that has not joined, or joined before the key existed.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key that is not 32 bytes, and the errors
    /// of reading.
    pub async fn worker_box_key(&self, server: ServerId) -> Result<Option<[u8; 32]>, DbError> {
        let key = server.to_string();
        let stored: Option<Vec<u8>> = self
            .read(move |conn| {
                Ok(conn
                    .query_row(sql::WORKER_KEY, [&key], |row| row.get(0))
                    .optional()?)
            })
            .await?;
        stored
            .map(|bytes| {
                <[u8; 32]>::try_from(bytes.as_slice())
                    .map_err(|_| DbError::Corrupt { what: "worker key" })
            })
            .transpose()
    }
}
