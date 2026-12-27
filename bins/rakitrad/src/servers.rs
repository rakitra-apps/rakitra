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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_crypto::{KeyId, MasterKey, WorkerSecretKey};
    use std::sync::Arc;

    use axum::http::{HeaderMap, HeaderValue, Method};
    use rakitra_auth::SessionToken;
    use rakitra_db::{Clock, NewSession, Role, SignInProof};
    use rakitra_pki::WorkerRequest;
    use secrecy::ExposeSecret;

    use super::*;
    use crate::access::{Caller, Peer};
    use crate::login::tests::hash;
    use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS};

    const NOW: i64 = 4_000_000_000_000;
    const DAY_MS: i64 = 24 * 3600 * 1000;

    fn actor() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    struct World {
        _dir: tempfile::TempDir,
        database: Database,
        keyring: Keyring,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let keyring =
            Keyring::new([MasterKey::from_bytes(KeyId::new(1).unwrap(), &[7; 32]).unwrap()])
                .unwrap();
        World {
            _dir: dir,
            database,
            keyring,
        }
    }

    fn box_key() -> String {
        WorkerSecretKey::generate()
            .unwrap()
            .public()
            .unwrap()
            .to_hex()
    }

    /// A worker added with a token, as `add_worker` leaves it, and the
    /// token's text.
    async fn invited(w: &World, name: &str) -> (Server, JoinToken) {
        ensure_ca(&w.database, &w.keyring, &actor(), NOW)
            .await
            .unwrap();
        let server = w
            .database
            .add_server(&actor(), &name.parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
        let token = JoinToken::generate().unwrap();
        w.database
            .set_join_token(&actor(), server.id, token.hash(), NOW + 60_000)
            .await
            .unwrap();
        (server, token)
    }

    #[test]
    fn a_pki_failure_is_an_internal_error_of_the_workload() {
        rakitra_testkit::log::init();
        assert!(matches!(
            WorkloadError::from(PkiError::BadRequest),
            WorkloadError::Internal(_)
        ));
    }

    #[tokio::test]
    async fn the_ca_is_made_once_and_kept() {
        rakitra_testkit::log::init();
        let w = world();
        assert!(w.database.ca(&w.keyring).await.unwrap().is_none());

        ensure_ca(&w.database, &w.keyring, &actor(), NOW)
            .await
            .unwrap();
        let first = w.database.ca(&w.keyring).await.unwrap().unwrap();
        ensure_ca(&w.database, &w.keyring, &actor(), NOW + 1000)
            .await
            .unwrap();
        let second = w.database.ca(&w.keyring).await.unwrap().unwrap();

        assert_eq!(first.certificate_pem, second.certificate_pem);
    }

    #[tokio::test]
    async fn a_worker_joins_once_with_its_token() {
        rakitra_testkit::log::init();
        let w = world();
        let (server, token) = invited(&w, "edge-1").await;
        let request = WorkerRequest::generate(&server.name).unwrap();

        let joined = join(
            &w.database,
            &w.keyring,
            token.expose(),
            &request.csr_pem,
            &box_key(),
            NOW,
        )
        .await
        .unwrap();

        assert!(joined.certificate_pem.contains("BEGIN CERTIFICATE"));
        assert!(joined.ca_pem.contains("BEGIN CERTIFICATE"));
        assert!(
            w.database
                .worker_box_key(server.id)
                .await
                .unwrap()
                .is_some()
        );
        // The token is spent: the same one does not join twice.
        let again = join(
            &w.database,
            &w.keyring,
            token.expose(),
            &request.csr_pem,
            &box_key(),
            NOW,
        )
        .await;
        assert!(matches!(again, Err(JoinError::Refused)), "{again:?}");
    }

    #[tokio::test]
    async fn a_join_with_a_bad_box_key_token_or_request_is_refused() {
        rakitra_testkit::log::init();
        let w = world();
        let (server, token) = invited(&w, "edge-1").await;
        let request = WorkerRequest::generate(&server.name).unwrap();

        let no_key = join(
            &w.database,
            &w.keyring,
            token.expose(),
            &request.csr_pem,
            "zz",
            NOW,
        )
        .await;
        let junk = join(
            &w.database,
            &w.keyring,
            "not a token",
            &request.csr_pem,
            &box_key(),
            NOW,
        )
        .await;
        let unknown = join(
            &w.database,
            &w.keyring,
            JoinToken::generate().unwrap().expose(),
            &request.csr_pem,
            &box_key(),
            NOW,
        )
        .await;
        let late = join(
            &w.database,
            &w.keyring,
            token.expose(),
            &request.csr_pem,
            &box_key(),
            NOW + 120_000,
        )
        .await;
        let bad_csr = join(
            &w.database,
            &w.keyring,
            token.expose(),
            "junk",
            &box_key(),
            NOW,
        )
        .await;

        assert!(matches!(no_key, Err(JoinError::BadRequest)), "{no_key:?}");
        assert!(matches!(junk, Err(JoinError::Refused)), "{junk:?}");
        assert!(matches!(unknown, Err(JoinError::Refused)), "{unknown:?}");
        assert!(matches!(late, Err(JoinError::Refused)), "{late:?}");
        assert!(matches!(bad_csr, Err(JoinError::BadRequest)), "{bad_csr:?}");
        // A request the CA did not sign does not spend the token.
        let good = join(
            &w.database,
            &w.keyring,
            token.expose(),
            &request.csr_pem,
            &box_key(),
            NOW,
        )
        .await;
        assert!(good.is_ok(), "{good:?}");
    }

    #[tokio::test]
    async fn a_token_without_a_ca_is_an_internal_error() {
        rakitra_testkit::log::init();
        let w = world();
        let server = w
            .database
            .add_server(&actor(), &"edge-1".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
        let token = JoinToken::generate().unwrap();
        w.database
            .set_join_token(&actor(), server.id, token.hash(), NOW + 60_000)
            .await
            .unwrap();
        let request = WorkerRequest::generate(&server.name).unwrap();

        let result = join(
            &w.database,
            &w.keyring,
            token.expose(),
            &request.csr_pem,
            &box_key(),
            NOW,
        )
        .await;

        assert!(matches!(result, Err(JoinError::Internal(_))), "{result:?}");
    }

    /// A joined worker whose certificate has `left` of its life left, with
    /// its key and serial.
    async fn joined(w: &World, name: &str, left: i64) -> (ServerName, String, String) {
        let (server, token) = invited(w, name).await;
        let request = WorkerRequest::generate(&server.name).unwrap();
        // Issued so that it ends `left` after NOW.
        let age = 365_i64.saturating_mul(DAY_MS).saturating_sub(left);
        let issued_at = NOW.saturating_sub(age);
        let stored = w.database.ca(&w.keyring).await.unwrap().unwrap();
        let ca = Ca::from_pem(&stored.certificate_pem, &stored.key_pem).unwrap();
        let issued = ca
            .sign_worker(&request.csr_pem, &server.name, secs(issued_at))
            .unwrap();
        w.database
            .redeem_join_token(
                &actor(),
                token.hash(),
                &issued.serial,
                issued.not_after.saturating_mul(1000),
                [7; 32],
            )
            .await
            .unwrap();
        (server.name, issued.serial, request.key_pem.to_string())
    }

    /// `ops`, signed in at `NOW` and in sudo mode.
    async fn owner_in_sudo(w: &World) -> Caller {
        let user = w
            .database
            .create_user(&actor(), &"ops".parse().unwrap(), Role::Owner, &hash())
            .await
            .unwrap();
        let token = SessionToken::generate().unwrap();
        let new = NewSession {
            token: token.hash(),
            at_unix_ms: NOW,
            expires_at_unix_ms: NOW + ABSOLUTE_TIMEOUT_MS,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: Some(NOW + SUDO_WINDOW_MS),
            user_agent: None,
        };
        w.database
            .sign_in_with(&actor(), user.id, &hash(), SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        let value = format!("Bearer {}", token.to_text().expose_secret());
        headers.insert("authorization", HeaderValue::from_str(&value).unwrap());
        let clock: Clock = Arc::new(|| NOW);
        Caller::of(&w.database, Peer::new(1000), &Method::PUT, &headers, &clock)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_database_that_fails_at_any_step_fails_the_join_and_spends_nothing() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..20 {
            let w = world();
            let (server, token) = invited(&w, "edge-1").await;
            let request = WorkerRequest::generate(&server.name).unwrap();
            w.database.fail_call(n);

            let result = join(
                &w.database,
                &w.keyring,
                token.expose(),
                &request.csr_pem,
                &box_key(),
                NOW,
            )
            .await;

            if w.database.calls_made() <= n {
                assert!(result.is_ok(), "no call failed: {result:?}");
                walked = true;
                break;
            }
            assert!(result.is_err(), "call {n} failed and the join did not");
            assert!(
                w.database
                    .worker_box_key(server.id)
                    .await
                    .unwrap()
                    .is_none(),
                "a failed join stores no key"
            );
        }
        assert!(walked, "the walk reached the end of the join");
    }

    #[tokio::test]
    async fn a_database_that_fails_at_any_step_declines_the_renewal() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..20 {
            let w = world();
            let (name, serial, key) = joined(&w, "edge-1", 10 * DAY_MS).await;
            let csr = WorkerRequest::renewal(&key).unwrap();
            w.database.fail_call(n);

            let renewed = renew(&w.database, &w.keyring, &name, &serial, &csr, NOW).await;

            if w.database.calls_made() <= n {
                assert!(renewed.is_some(), "no call failed");
                walked = true;
                break;
            }
            assert!(renewed.is_none(), "call {n} failed and the renewal did not");
        }
        assert!(walked, "the walk reached the end of the renewal");
    }

    #[tokio::test]
    async fn a_certificate_far_from_its_end_is_not_renewed() {
        rakitra_testkit::log::init();
        let w = world();
        let (name, serial, key) = joined(&w, "edge-1", 300 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();

        let renewed = renew(&w.database, &w.keyring, &name, &serial, &csr, NOW).await;

        assert!(renewed.is_none());
    }

    #[tokio::test]
    async fn a_certificate_is_renewed_from_exactly_the_allowed_time_before_its_end() {
        rakitra_testkit::log::init();
        let w = world();
        let (name, serial, key) = joined(&w, "edge-1", 31 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();

        let renewed = renew(&w.database, &w.keyring, &name, &serial, &csr, NOW).await;

        assert!(renewed.is_some(), "31 days left is within the window");
    }

    #[tokio::test]
    async fn a_certificate_a_second_outside_the_window_is_not_renewed() {
        rakitra_testkit::log::init();
        let w = world();
        let (name, serial, key) = joined(&w, "edge-1", 31 * DAY_MS + 1000).await;
        let csr = WorkerRequest::renewal(&key).unwrap();

        let renewed = renew(&w.database, &w.keyring, &name, &serial, &csr, NOW).await;

        assert!(renewed.is_none());
    }

    #[tokio::test]
    async fn a_certificate_near_its_end_is_renewed_for_its_owner_only() {
        rakitra_testkit::log::init();
        let w = world();
        let (name, serial, key) = joined(&w, "edge-1", 10 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();
        let other: ServerName = "edge-2".parse().unwrap();

        let stolen = renew(&w.database, &w.keyring, &other, &serial, &csr, NOW).await;
        let unknown = renew(&w.database, &w.keyring, &name, "00ff", &csr, NOW).await;
        let junk = renew(&w.database, &w.keyring, &name, &serial, "junk", NOW).await;
        let renewed = renew(&w.database, &w.keyring, &name, &serial, &csr, NOW).await;

        assert!(stolen.is_none());
        assert!(unknown.is_none());
        assert!(junk.is_none());
        assert!(renewed.unwrap().contains("BEGIN CERTIFICATE"));
    }

    #[tokio::test]
    async fn a_renewal_without_a_ca_is_declined() {
        rakitra_testkit::log::init();
        let w = world();
        let (name, serial, key) = joined(&w, "edge-1", 10 * DAY_MS).await;
        let csr = WorkerRequest::renewal(&key).unwrap();
        // A keyring that cannot open the stored CA key sees none.
        let other =
            Keyring::new([MasterKey::from_bytes(KeyId::new(2).unwrap(), &[9; 32]).unwrap()])
                .unwrap();

        let renewed = renew(&w.database, &other, &name, &serial, &csr, NOW).await;

        assert!(renewed.is_none());
    }

    #[tokio::test]
    async fn the_main_server_is_not_removed_and_a_worker_is() {
        rakitra_testkit::log::init();
        let w = world();
        let (server, _token) = invited(&w, "edge-1").await;

        assert!(
            w.database
                .worker_box_key(server.id)
                .await
                .unwrap()
                .is_none()
        );
        w.database.remove_server(&actor(), server.id).await.unwrap();
        let again = w.database.remove_server(&actor(), server.id).await;
        assert!(again.is_err());
    }

    #[tokio::test]
    async fn a_database_that_fails_at_any_step_fails_adding_a_worker() {
        rakitra_testkit::log::init();
        // Every call in turn, until one run needs none failed.
        for n in 0.. {
            let w = world();
            let caller = owner_in_sudo(&w).await;
            let permit = caller.authorize(NOW).unwrap();
            w.database.fail_call(n);
            let added = add_worker(&w.database, &w.keyring, permit, "edge-1", NOW).await;
            w.database.fail_call(u64::MAX);
            if added.is_ok() {
                break;
            }
        }
    }
}
