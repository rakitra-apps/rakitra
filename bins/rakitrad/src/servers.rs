//! Worker servers and how they join (step 7.1, ADR 0026): adding a worker
//! with its one-time token, removing it (which revokes its certificate),
//! and the join that spends the token for a signed certificate.
//!
//! The CA is made on the first worker added, and its key is stored sealed.
//! A join answers one thing for every refusal, so a token that is unknown,
//! spent or expired is not told apart.

use rakitra_core::{ServerId, ServerName};
use rakitra_crypto::{Keyring, WorkerPublicKey};
use rakitra_db::{Actor, Database, DbError, Server, ServerRole};
use rakitra_pki::{Ca, JOIN_TOKEN_TTL_SECS, JoinToken, PkiError, RENEW_ALLOWED_SECS};
use tracing::{info, warn};

use crate::access::{Authorized, ops};
use crate::workloads::WorkloadError;

/// The actor a join is audited under; its source is the worker's name.
const JOINER: &str = "agent";

/// A worker that was added, and the token it joins with.
#[derive(Debug)]
pub(crate) struct Invite {
    /// The worker, not joined yet.
    pub server: Server,
    /// The token, to show once.
    pub token: JoinToken,
    /// When the token ends, in Unix milliseconds.
    pub expires_unix_ms: i64,
}

/// What a join gives the worker.
#[derive(Debug)]
pub(crate) struct Joined {
    /// Its client certificate, PEM.
    pub certificate_pem: String,
    /// The CA's certificate, PEM.
    pub ca_pem: String,
}

/// Why a join did not go through.
#[derive(Debug)]
#[non_exhaustive]
pub(crate) enum JoinError {
    /// The token is unknown, spent or expired.
    Refused,
    /// The certificate request is not one the CA signs.
    BadRequest,
    /// The database or the CA failed.
    Internal(anyhow::Error),
}

impl From<PkiError> for WorkloadError {
    fn from(error: PkiError) -> Self {
        Self::Internal(error.into())
    }
}

/// Seconds, from milliseconds.
fn secs(unix_ms: i64) -> i64 {
    unix_ms.div_euclid(1000)
}

/// The CA, made and stored when none exists yet. Two callers that race
/// both end with the stored one.
async fn ensure_ca(
    database: &Database,
    keyring: &Keyring,
    actor: &Actor,
    now_ms: i64,
) -> Result<(), WorkloadError> {
    if database.ca(keyring).await?.is_some() {
        return Ok(());
    }
    let (ca, key) = Ca::generate(secs(now_ms))?;
    if database
        .store_ca(actor, keyring, ca.certificate_pem(), &key)
        .await?
    {
        info!("made the internal CA");
    }
    Ok(())
}

/// Adds the worker `typed` and a token for it to join with. The first
/// worker added makes the CA.
///
/// # Errors
///
/// [`WorkloadError::NameInvalid`], [`WorkloadError::NameTaken`],
/// [`WorkloadError::SudoEnded`] and [`WorkloadError::Internal`].
pub(crate) async fn add_worker(
    database: &Database,
    keyring: &Keyring,
    permit: Authorized<'_, ops::ManageServers>,
    typed: &str,
    now_ms: i64,
) -> Result<Invite, WorkloadError> {
    let name: ServerName = typed.parse().map_err(|_| WorkloadError::NameInvalid)?;
    let actor = permit.actor();
    ensure_ca(database, keyring, actor, now_ms).await?;
    let server = database
        .add_server(actor, &name, ServerRole::Worker)
        .await?;
    let token = JoinToken::generate()?;
    let expires_unix_ms = now_ms.saturating_add(JOIN_TOKEN_TTL_SECS.saturating_mul(1000));
    if let Err(cause) = database
        .set_join_token(actor, server.id, token.hash(), expires_unix_ms)
        .await
    {
        // A worker nobody can join helps no one: take it back.
        if let Err(undo) = database.remove_server(actor, server.id).await {
            warn!(error = %undo, "a worker whose token failed could not be taken back");
        }
        return Err(cause.into());
    }
    Ok(Invite {
        server,
        token,
        expires_unix_ms,
    })
}

/// Removes the worker `id`: its certificate and token go with it, so its
/// connection is refused from then on.
///
/// # Errors
///
/// [`WorkloadError::NotFound`], [`WorkloadError::InUse`] while apps run on
/// it and for the main server,
/// [`WorkloadError::SudoEnded`] and [`WorkloadError::Internal`].
pub(crate) async fn remove_server(
    database: &Database,
    permit: Authorized<'_, ops::ManageServers>,
    id: ServerId,
) -> Result<(), WorkloadError> {
    match database.remove_server(permit.actor(), id).await {
        Ok(()) => Ok(()),
        // The main server is not removed.
        Err(DbError::Invalid { .. }) => Err(WorkloadError::InUse),
        Err(other) => Err(other.into()),
    }
}

/// Spends the join token `token`, signs `csr_pem` for its worker and keeps
/// `box_public_key`, the key its secrets are sealed to.
///
/// # Errors
///
/// [`JoinError::Refused`] for a token that is not valid,
/// [`JoinError::BadRequest`] for a request the CA does not sign (the token
/// is not spent), and [`JoinError::Internal`].
pub(crate) async fn join(
    database: &Database,
    keyring: &Keyring,
    token: &str,
    csr_pem: &str,
    box_public_key: &str,
    now_ms: i64,
) -> Result<Joined, JoinError> {
    let box_key = WorkerPublicKey::from_hex(box_public_key).map_err(|_| JoinError::BadRequest)?;
    let internal = |cause: anyhow::Error| JoinError::Internal(cause);
    let hash = JoinToken::parse(token).ok_or(JoinError::Refused)?.hash();
    let server = database
        .join_token_server(hash, now_ms)
        .await
        .map_err(|cause| internal(cause.into()))?
        .ok_or(JoinError::Refused)?;
    let stored = database
        .ca(keyring)
        .await
        .map_err(|cause| internal(cause.into()))?
        .ok_or_else(|| internal(anyhow::anyhow!("a join token exists but there is no CA")))?;
    let ca = Ca::from_pem(&stored.certificate_pem, &stored.key_pem)
        .map_err(|cause| internal(cause.into()))?;
    let issued = match ca.sign_worker(csr_pem, &server.name, secs(now_ms)) {
        Ok(issued) => issued,
        Err(PkiError::BadRequest) => return Err(JoinError::BadRequest),
        Err(other) => return Err(internal(other.into())),
    };
    let actor = Actor::new(JOINER, server.name.as_str()).map_err(|cause| internal(cause.into()))?;
    database
        .redeem_join_token(
            &actor,
            hash,
            &issued.serial,
            issued.not_after.saturating_mul(1000),
            *box_key.as_bytes(),
        )
        .await
        .map_err(|cause| match cause {
            // Spent or removed between the look and the write.
            DbError::NotFound { .. } => JoinError::Refused,
            other => internal(other.into()),
        })?;
    info!(server = %server.name, "a worker joined");
    Ok(Joined {
        certificate_pem: issued.certificate_pem,
        ca_pem: stored.certificate_pem,
    })
}

/// A new certificate for the worker `name` that holds the certificate
/// `serial`, when it asks within the renewal window (ADR 0038): the PEM, or
/// `None` when main declines. A refusal says nothing about why; the worker
/// tries again later.
///
/// The old certificate is not revoked: the worker may not have received the
/// new one yet, and it keeps the same key.
pub(crate) async fn renew(
    database: &Database,
    keyring: &Keyring,
    name: &ServerName,
    serial: &str,
    csr_pem: &str,
    now_ms: i64,
) -> Option<String> {
    match try_renew(database, keyring, name, serial, csr_pem, now_ms).await {
        Ok(issued) => issued,
        Err(cause) => {
            warn!(server = %name, error = %cause, "a renewal failed");
            None
        }
    }
}

async fn try_renew(
    database: &Database,
    keyring: &Keyring,
    name: &ServerName,
    serial: &str,
    csr_pem: &str,
    now_ms: i64,
) -> anyhow::Result<Option<String>> {
    let Some(server) = database.worker_of_certificate(serial, now_ms).await? else {
        return Ok(None);
    };
    if server.name != *name {
        return Ok(None);
    }
    let Some(not_after_ms) = database.certificate_not_after(serial).await? else {
        return Ok(None);
    };
    let left_secs = secs(not_after_ms).saturating_sub(secs(now_ms));
    if left_secs > RENEW_ALLOWED_SECS {
        return Ok(None);
    }
    let Some(stored) = database.ca(keyring).await? else {
        return Ok(None);
    };
    let ca = Ca::from_pem(&stored.certificate_pem, &stored.key_pem)?;
    let issued = match ca.sign_worker(csr_pem, name, secs(now_ms)) {
        Ok(issued) => issued,
        Err(PkiError::BadRequest) => return Ok(None),
        Err(other) => return Err(other.into()),
    };
    let actor = Actor::new(JOINER, name.as_str())?;
    database
        .renew_certificate(
            &actor,
            server.id,
            &issued.serial,
            issued.not_after.saturating_mul(1000),
        )
        .await?;
    info!(server = %name, "a worker's certificate was renewed");
    Ok(Some(issued.certificate_pem))
}
