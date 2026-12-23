//! The ACME client (ADR 0019): one order for one name at a time.
//!
//! [`issue`] asks the CA for a certificate. It answers HTTP-01 first and,
//! when the CA rejects that, TLS-ALPN-01 in a second order, so one call makes
//! at most two validations. What the CA is to find is published through a
//! `watch` channel; the task that talks to the proxy (step 5.4c-3) sends it
//! on. The caller keeps the books of failures and waits ([`Failure`] says
//! which kind of wait the failure asks for).
//!
//! `instant-acme` does not hand over the `Retry-After` header of a rate
//! limit, so the wait for [`Failure::RateLimited`] is the base wait of the
//! caller, not the CA's own figure.

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use instant_acme::{
    Account, AccountBuilder, AccountCredentials, AuthorizationStatus, ChallengeType, Identifier,
    NewAccount, NewOrder, Order, OrderStatus, RetryPolicy,
};
use rakitra_core::Hostname;
use rakitra_crypto::Keyring;
use rakitra_db::{Actor, Database, DbError, MAX_ATTEMPT_ERROR_LEN};
use rakitra_dns::TxtValue;
use rakitra_ipc::proxy::{AcmeToken, ChainPem, Challenge, ChallengeList, KeyAuthorization, KeyPem};
use rcgen::{CertificateParams, CustomExtension, KeyPair};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::UnixTime;
use rustls::pki_types::pem::PemObject;
use tracing::warn;

use self::dns::{Dns, Published};
use webpki::{EndEntityCert, KeyUsage};
use zeroize::Zeroizing;

pub(crate) mod dns;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod dns_tests;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod fake;
pub(crate) mod orderer;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;

/// How long one validation may take before it counts as rejected.
pub const VALIDATION_WAIT: Duration = Duration::from_secs(120);

/// The first pause between two looks at an order.
pub const POLL_START: Duration = Duration::from_millis(500);

/// How long one order, with its one validation, may take in all.
pub const ATTEMPT_WAIT: Duration = Duration::from_secs(300);

/// How long finding or making the account may take.
pub const ACCOUNT_WAIT: Duration = Duration::from_secs(60);

/// The ACME error type for a rate limit (RFC 8555, section 6.7).
const RATE_LIMITED: &str = "urn:ietf:params:acme:error:rateLimited";

/// The ACME error types that say the CA has a problem of its own.
const SERVER_TROUBLE: [&str; 2] = [
    "urn:ietf:params:acme:error:serverInternal",
    "urn:ietf:params:acme:error:badNonce",
];

/// The ACME error type for an account the CA does not know (RFC 8555, 7.3.1).
const ACCOUNT_GONE: &str = "urn:ietf:params:acme:error:accountDoesNotExist";

/// Where what the CA is to find goes: to the proxy that answers it.
pub trait Publisher: Sync {
    /// Makes `list` the answers of the proxy, and returns once the proxy
    /// holds them, so the CA is asked to validate only after that.
    fn put(&self, list: ChallengeList) -> impl Future<Output = Result<(), String>> + Send;

    /// Takes every answer back. It must not wait, so it can run when a task
    /// is cancelled.
    fn clear(&self);
}

/// Takes the answers back when the order ends, however it ends.
struct Clear<'a, P: Publisher>(&'a P);

impl<P: Publisher> Drop for Clear<'_, P> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

/// What went wrong with an order, which decides how long to wait before the
/// next one (ADR 0019, "Backoff").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The CA could not be reached, or talked nonsense on the wire.
    Unreachable,
    /// The CA looked at the name and said no, or took too long to say yes.
    Rejected,
    /// The CA asks for fewer orders.
    RateLimited,
    /// The CA does not know the account: it has to be made again.
    AccountGone,
}

/// An order that did not end in a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueError {
    /// Which kind of failure it was.
    pub failure: Failure,
    /// How many failures to book: 2 when both challenges were rejected.
    pub weight: u32,
    /// What the CA or the connection said, at most 512 bytes.
    pub detail: String,
}

/// A certificate the CA issued, with the key made for it.
pub struct Issued {
    /// The chain as PEM, the name's own certificate first.
    pub chain: String,
    /// The private key as PEM, made for this order.
    pub key: Zeroizing<String>,
    /// When the certificate starts to be valid, in Unix milliseconds.
    pub not_before_unix_ms: i64,
    /// When it stops, in Unix milliseconds.
    pub not_after_unix_ms: i64,
}

impl std::fmt::Debug for Issued {
    /// Without the chain and the private key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued")
            .field("not_before_unix_ms", &self.not_before_unix_ms)
            .field("not_after_unix_ms", &self.not_after_unix_ms)
            .finish_non_exhaustive()
    }
}

/// How long each look at an order and the whole wait for it may take.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The first pause between two looks at the order; it doubles.
    pub poll_start: Duration,
    /// How long to wait for the CA to validate and to issue.
    pub wait: Duration,
    /// How long one whole order may take.
    pub attempt: Duration,
}

impl Timing {
    /// The values of ADR 0019.
    pub const STANDARD: Self = Self {
        poll_start: POLL_START,
        wait: VALIDATION_WAIT,
        attempt: ATTEMPT_WAIT,
    };

    fn policy(self) -> RetryPolicy {
        RetryPolicy::new()
            .initial_delay(self.poll_start)
            .timeout(self.wait)
    }
}

/// A failed order, and whether it failed at the validation.
struct Miss {
    error: IssueError,
    validation: bool,
}

impl Miss {
    fn other(error: IssueError) -> Self {
        Self {
            error,
            validation: false,
        }
    }

    fn at_validation(error: IssueError) -> Self {
        Self {
            error,
            validation: true,
        }
    }
}

/// Asks for a certificate for `host`, publishing what the CA is to find
/// through `publisher` while it looks. Nothing stays published when this
/// returns, or when the call is dropped.
///
/// The second kind of challenge is tried only after the CA turned down the
/// first one at the validation; any other failure ends the call.
///
/// # Errors
///
/// An [`IssueError`] that tells which kind of failure it was.
pub async fn issue<P: Publisher>(
    account: &Account,
    host: &Hostname,
    publisher: &P,
    timing: Timing,
) -> Result<Issued, IssueError> {
    issue_with(account, host, false, publisher, None, timing).await
}

/// [`issue`], with DNS-01 as the last kind of challenge when `dns` is given
/// (ADR 0042). The TXT records it publishes are taken back after each
/// validation, whatever came of it.
///
/// With `wildcard`, the order is for `*.host` and DNS-01 is the only kind
/// the CA offers for it, so nothing is asked without `dns`.
///
/// # Errors
///
/// An [`IssueError`] that tells which kind of failure it was.
pub async fn issue_with<P: Publisher>(
    account: &Account,
    host: &Hostname,
    wildcard: bool,
    publisher: &P,
    dns: Option<&Dns>,
    timing: Timing,
) -> Result<Issued, IssueError> {
    let _clear = Clear(publisher);
    let mut last = fail(Failure::Rejected, "no challenge was tried");
    let mut kinds = if wildcard {
        Vec::new()
    } else {
        vec![ChallengeType::Http01, ChallengeType::TlsAlpn01]
    };
    if dns.is_some() {
        kinds.push(ChallengeType::Dns01);
    }
    if kinds.is_empty() {
        return Err(fail(
            Failure::Rejected,
            "a wildcard needs a DNS provider for DNS-01",
        ));
    }
    let tried = u32::try_from(kinds.len()).unwrap_or(2);
    for kind in kinds {
        let posted = Published::default();
        let outcome = tokio::time::timeout(
            timing.attempt,
            attempt(
                account,
                &Subject {
                    host,
                    wildcard,
                    kind,
                },
                publisher,
                dns,
                &posted,
                timing,
            ),
        )
        .await
        .unwrap_or_else(|_| {
            Err(Miss::other(fail(
                Failure::Unreachable,
                "the order took too long",
            )))
        });
        publisher.clear();
        if let Some(dns) = dns {
            dns.cleanup(&posted).await;
        }
        match outcome {
            Ok(issued) => return Ok(issued),
            Err(Miss {
                error,
                validation: true,
            }) => last = error,
            Err(miss) => return Err(miss.error),
        }
    }
    // Every validation was rejected: the CA's last answer is the one kept.
    Err(IssueError {
        weight: tried,
        ..last
    })
}

/// What one order is for and how its name is validated.
struct Subject<'a> {
    host: &'a Hostname,
    wildcard: bool,
    kind: ChallengeType,
}

/// One order with one validation.
async fn attempt<P: Publisher>(
    account: &Account,
    subject: &Subject<'_>,
    publisher: &P,
    dns: Option<&Dns>,
    posted: &Published,
    timing: Timing,
) -> Result<Issued, Miss> {
    let Subject {
        host,
        wildcard,
        kind,
    } = subject;
    let other = |e: instant_acme::Error| Miss::other(classify(&e));
    let name = if *wildcard {
        format!("*.{host}")
    } else {
        host.as_str().to_owned()
    };
    let identifiers = [Identifier::Dns(name)];
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(other)?;
    answer_authorizations(&mut order, host, kind, publisher, dns, posted).await?;
    let policy = timing.policy();
    // The CA taking too long, or an order it has marked invalid (it then
    // explains why in the order itself), is a failed validation; any other
    // error of the poll says nothing about the challenge.
    let polled = order.poll_ready(&policy).await;
    let invalid = order.state().status == OrderStatus::Invalid;
    let status = polled.map_err(|e| Miss {
        validation: invalid || matches!(e, instant_acme::Error::Timeout(_)),
        error: classify(&e),
    })?;
    if status != OrderStatus::Ready {
        return Err(Miss::at_validation(fail(
            Failure::Rejected,
            "the CA did not validate the name",
        )));
    }
    let key = Zeroizing::new(order.finalize().await.map_err(other)?);
    let chain = order.poll_certificate(&policy).await.map_err(other)?;
    let (not_before_unix_ms, not_after_unix_ms) = validity_ms(&chain)
        .ok_or_else(|| Miss::other(fail(Failure::Rejected, "the certificate cannot be read")))?;
    Ok(Issued {
        chain,
        key,
        not_before_unix_ms,
        not_after_unix_ms,
    })
}

/// Publishes the answer for the order's one authorization and tells the CA
/// to look at it.
async fn answer_authorizations<P: Publisher>(
    order: &mut Order,
    host: &Hostname,
    kind: &ChallengeType,
    publisher: &P,
    dns: Option<&Dns>,
    posted: &Published,
) -> Result<(), Miss> {
    let other = |e: instant_acme::Error| Miss::other(classify(&e));

    let mut authorizations = order.authorizations();
    let mut seen = 0_u8;
    while let Some(next) = authorizations.next().await {
        let mut authorization = next.map_err(other)?;
        // One name, one authorization: a second would need answers of its
        // own, and what is published is replaced by each `put`.
        seen = seen.saturating_add(1);
        if seen > 1 {
            return Err(Miss::other(fail(
                Failure::Rejected,
                "the order has more than one authorization",
            )));
        }
        match authorization.status {
            AuthorizationStatus::Valid => continue,
            AuthorizationStatus::Pending => {}
            _ => {
                return Err(Miss::at_validation(fail(
                    Failure::Rejected,
                    "the authorization is not pending",
                )));
            }
        }
        let mut challenge = authorization.challenge(kind.clone()).ok_or_else(|| {
            Miss::at_validation(fail(Failure::Rejected, "the CA offers no such challenge"))
        })?;
        if *kind == ChallengeType::Dns01 {
            let dns = dns.ok_or_else(|| {
                Miss::other(fail(Failure::Rejected, "no DNS provider is configured"))
            })?;
            let value = TxtValue::parse(&challenge.key_authorization().dns_value())
                .map_err(|_| Miss::other(fail(Failure::Rejected, "the TXT value is not valid")))?;
            dns.present(host, &value, posted)
                .await
                .map_err(Miss::other)?;
            challenge.set_ready().await.map_err(other)?;
            continue;
        }
        let answer = answer(host, &challenge.token, &challenge.key_authorization(), kind)
            .map_err(Miss::other)?;
        let list = ChallengeList::try_from(vec![answer])
            .map_err(|_| Miss::other(fail(Failure::Rejected, "the challenge cannot be posted")))?;
        publisher
            .put(list)
            .await
            .map_err(|detail| Miss::other(fail(Failure::Unreachable, &detail)))?;
        challenge.set_ready().await.map_err(other)?;
    }
    Ok(())
}

/// What the proxy is to answer for one challenge.
fn answer(
    host: &Hostname,
    token: &str,
    authorization: &instant_acme::KeyAuthorization,
    kind: &ChallengeType,
) -> Result<Challenge, IssueError> {
    let refused = |_| fail(Failure::Rejected, "the challenge cannot be posted");
    if *kind == ChallengeType::Http01 {
        return Ok(Challenge::Http01 {
            host: host.clone(),
            token: AcmeToken::try_from(token.to_owned()).map_err(refused)?,
            key_authorization: KeyAuthorization::try_from(authorization.as_str().to_owned())
                .map_err(refused)?,
        });
    }
    let (chain, key) = alpn_certificate(host, authorization.digest().as_ref()).map_err(|_| {
        fail(
            Failure::Rejected,
            "the challenge certificate cannot be made",
        )
    })?;
    Ok(Challenge::TlsAlpn01 {
        host: host.clone(),
        chain: ChainPem::try_from(chain).map_err(refused_pem)?,
        key: KeyPem::try_from(key).map_err(refused_pem)?,
    })
}

fn refused_pem(_: rakitra_ipc::proxy::PemTooLong) -> IssueError {
    fail(Failure::Rejected, "the challenge cannot be posted")
}

/// The certificate of a TLS-ALPN-01 answer (RFC 8737): self-signed for
/// `host`, with the critical `acmeIdentifier` extension holding the SHA-256
/// digest of the key authorization.
fn alpn_certificate(
    host: &Hostname,
    digest: &[u8],
) -> Result<(String, Zeroizing<String>), rcgen::Error> {
    let mut params = CertificateParams::new(vec![host.as_str().to_owned()])?;
    params
        .custom_extensions
        .push(CustomExtension::new_acme_identifier(digest));
    let key = KeyPair::generate()?;
    let certificate = params.self_signed(&key)?;
    Ok((certificate.pem(), Zeroizing::new(key.serialize_pem())))
}

/// Which kind of failure an error from the CA is.
fn classify(error: &instant_acme::Error) -> IssueError {
    use instant_acme::Error;
    let failure = match error {
        Error::Api(problem) if problem.r#type.as_deref() == Some(RATE_LIMITED) => {
            Failure::RateLimited
        }
        Error::Api(problem) if problem.r#type.as_deref() == Some(ACCOUNT_GONE) => {
            Failure::AccountGone
        }
        Error::Api(problem)
            if problem.status.is_some_and(|status| status >= 500)
                || problem
                    .r#type
                    .as_deref()
                    .is_some_and(|kind| SERVER_TROUBLE.contains(&kind)) =>
        {
            Failure::Unreachable
        }
        Error::Api(_)
        | Error::Timeout(_)
        | Error::Json(_)
        | Error::Str(_)
        | Error::Unsupported(_) => Failure::Rejected,
        _ => Failure::Unreachable,
    };
    fail(failure, &error.to_string())
}

fn fail(failure: Failure, detail: &str) -> IssueError {
    let end = detail.floor_char_boundary(MAX_ATTEMPT_ERROR_LEN);
    IssueError {
        failure,
        weight: 1,
        detail: detail[..end].to_owned(),
    }
}

/// When the first certificate of `chain` starts and stops being valid, in
/// Unix milliseconds. webpki tells the two times only in the errors for a
/// moment outside them. It checks the dates before the key usage and the
/// chain, which the tests pin (a leaf with another usage still has dates).
fn validity_ms(chain: &str) -> Option<(i64, i64)> {
    let der = CertificateDer::from_pem_slice(chain.as_bytes()).ok()?;
    let certificate = EndEntityCert::try_from(&der).ok()?;
    let refused_at = |time| {
        certificate
            .verify_for_usage(&[], &[], &[], time, KeyUsage::server_auth(), None, None)
            .err()
    };
    let Some(webpki::Error::CertExpired {
        not_after: until, ..
    }) = refused_at(UnixTime::since_unix_epoch(Duration::MAX))
    else {
        return None;
    };
    let epoch = UnixTime::since_unix_epoch(Duration::ZERO);
    let from = match refused_at(epoch) {
        Some(webpki::Error::CertNotValidYet { not_before, .. }) => not_before,
        _ => epoch,
    };
    Some((millis(from)?, millis(until)?))
}

fn millis(time: UnixTime) -> Option<i64> {
    i64::try_from(time.as_secs()).ok()?.checked_mul(1000)
}

/// Which account to open and how.
#[derive(Debug, Clone, Copy)]
pub struct AccountSpec<'a> {
    /// The CA's directory URL.
    pub directory: &'a str,
    /// The contact address for the CA, if any.
    pub email: Option<&'a str>,
    /// Whether the owner agreed to the CA's terms of service.
    pub terms_agreed: bool,
    /// Make a new account even when one is stored, because the CA no longer
    /// knows it ([`Failure::AccountGone`]).
    pub replace: bool,
}

/// The account for `spec`: the stored one, or a new one that is stored.
/// An account whose credentials do not open (their key is gone) is replaced
/// by a new one; one the CA does not answer for is an error, so a CA that is
/// down does not make accounts. Nothing is sent to the CA unless the terms
/// are agreed.
///
/// # Errors
///
/// The terms are not agreed, the CA cannot be reached in time, or the
/// database fails.
pub async fn open_account<F>(
    database: &Database,
    keyring: &Keyring,
    actor: &Actor,
    spec: AccountSpec<'_>,
    builder: F,
) -> Result<Account>
where
    F: Fn() -> Result<AccountBuilder, instant_acme::Error>,
{
    if !spec.terms_agreed {
        bail!("the CA's terms of service are not agreed");
    }
    open_or_make(database, keyring, actor, spec, builder).await
}

/// Waits for the CA, but only that: the credentials of a new account are
/// stored outside the time limit, so a slow CA cannot lose them.
async fn bounded<T>(
    request: impl Future<Output = Result<T, instant_acme::Error>>,
    what: &'static str,
) -> Result<T> {
    tokio::time::timeout(ACCOUNT_WAIT, request)
        .await
        .map_err(|_| anyhow::anyhow!("the CA took too long to answer"))
        .context(what)?
        .context(what)
}

async fn open_or_make<F>(
    database: &Database,
    keyring: &Keyring,
    actor: &Actor,
    spec: AccountSpec<'_>,
    builder: F,
) -> Result<Account>
where
    F: Fn() -> Result<AccountBuilder, instant_acme::Error>,
{
    let stored = if spec.replace {
        Ok(None)
    } else {
        database.acme_account(keyring, spec.directory).await
    };
    match stored {
        Ok(Some(stored)) => {
            let credentials: AccountCredentials =
                serde_json::from_str(&stored).context("reading the stored ACME account")?;
            let client = builder().context("setting up the ACME client")?;
            return bounded(
                client.from_credentials(credentials),
                "opening the ACME account",
            )
            .await;
        }
        Ok(None) => {}
        Err(DbError::Crypto(_)) => {
            warn!("the stored ACME account does not open; registering a new one");
        }
        Err(error) => return Err(error).context("reading the ACME account"),
    }
    let contact = spec.email.map(|address| format!("mailto:{address}"));
    let contacts: Vec<&str> = contact.iter().map(String::as_str).collect();
    let new = NewAccount {
        contact: &contacts,
        terms_of_service_agreed: true,
        only_return_existing: false,
    };
    let client = builder().context("setting up the ACME client")?;
    let (account, credentials) = bounded(
        client.create(&new, spec.directory.to_owned(), None),
        "registering the ACME account",
    )
    .await?;
    let json = Zeroizing::new(serde_json::to_string(&credentials)?);
    database
        .set_acme_account(actor, keyring, spec.directory, &json)
        .await
        .context("storing the ACME account")?;
    Ok(account)
}
