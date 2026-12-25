//! The DNS-01 side of an order (ADR 0042): publish the TXT record through
//! the provider that holds the zone, wait until the zone's own name servers
//! show it, and take it back when the order ends.

use std::sync::Mutex;
use std::time::Duration;

use rakitra_core::Hostname;
use rakitra_dns::{
    DnsError, DnsProvider, Propagation, PropagationError, RecordHandle, RecordName, Registry,
    TxtValue, ZoneName,
};
use std::sync::Arc;
use tracing::warn;

use super::{Failure, IssueError, fail};

/// How long taking one record back may take.
const CLEANUP_WAIT: Duration = Duration::from_secs(30);

/// How long publishing one record may take.
const PRESENT_WAIT: Duration = Duration::from_secs(60);

/// What is needed to answer DNS-01: the providers and the check.
pub struct Dns {
    registry: Registry,
    propagation: Propagation,
}

/// A record published for one order, to be taken back.
struct Presented {
    provider: Arc<dyn DnsProvider>,
    zone: ZoneName,
    handle: RecordHandle,
}

/// The records an order has published and not yet taken back. It lives
/// outside the order, so a timeout that drops the order still leaves the
/// list to clean.
#[derive(Default)]
pub struct Published(Mutex<Vec<Presented>>);

impl Published {
    fn push(&self, presented: Presented) {
        if let Ok(mut list) = self.0.lock() {
            list.push(presented);
        }
    }

    fn take(&self) -> Vec<Presented> {
        self.0
            .lock()
            .map_or_default(|mut list| std::mem::take(&mut *list))
    }
}

impl Dns {
    /// The providers the database holds, opened with `keyring`, and the
    /// check against the system's resolvers. `None` without a provider
    /// that works: a provider that cannot be opened or built is left out,
    /// with a warning that never holds a credential.
    pub async fn load(
        database: &rakitra_db::Database,
        keyring: &rakitra_crypto::Keyring,
    ) -> Option<Self> {
        let opened = match database.open_dns_providers(keyring).await {
            Ok(opened) => opened,
            Err(error) => {
                warn!(%error, "the DNS providers could not be read");
                return None;
            }
        };
        let mut registry = Registry::new();
        for provider in opened {
            let Ok(credentials) = provider.credentials else {
                warn!(id = %provider.id, kind = %provider.kind, "a DNS provider's credentials do not open with the keys held");
                continue;
            };
            match rakitra_dns::build(&provider.kind, &provider.config, &credentials) {
                Ok(built) => registry.add(built),
                Err(error) => {
                    warn!(id = %provider.id, kind = %provider.kind, %error, "a DNS provider could not be set up");
                }
            }
        }
        if registry.is_empty() {
            return None;
        }
        let conf = tokio::task::spawn_blocking(|| std::fs::read_to_string("/etc/resolv.conf"))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let propagation = Propagation::new(
            Arc::new(rakitra_dns::Network),
            Arc::new(rakitra_dns::System),
            rakitra_dns::parse_resolv_conf(&conf),
        );
        Some(Self::new(registry, propagation))
    }

    /// DNS-01 through `registry`, checked by `propagation`.
    #[must_use]
    pub fn new(registry: Registry, propagation: Propagation) -> Self {
        Self {
            registry,
            propagation,
        }
    }

    /// Publishes `value` for the challenge of `host` and returns once every
    /// name server of the zone shows it. The record is noted in `published`
    /// as soon as the provider made it.
    ///
    /// # Errors
    ///
    /// An [`IssueError`]: the provider's refusal (a long wait), its outage
    /// or limit, or a check that ran out of time.
    pub async fn present(
        &self,
        host: &Hostname,
        value: &TxtValue,
        published: &Published,
    ) -> Result<(), IssueError> {
        let name = RecordName::challenge(host.as_str())
            .map_err(|_| fail(Failure::Rejected, "the challenge name is not valid"))?;
        // A CNAME at the challenge name delegates it (acme-dns, or a zone
        // that is not ours): the record goes where it points.
        let target = self
            .propagation
            .cname_target(&name)
            .await
            .map_err(propagation_failure)?
            .unwrap_or_else(|| name.clone());
        let mut listed = self.registry.choose(&target).await;
        if !matches!(listed, Ok(Some(_))) && target != name {
            // acme-dns: the CNAME points at its own domain, which no zone
            // of the operator holds; its zones are the delegating ones.
            // Another provider that fails to list its zones must not stop
            // this one.
            if let Some(found) = self.registry.choose_delegated(&name).await {
                listed = Ok(Some(found));
            }
        }
        let chosen = listed.map_err(provider_failure)?;
        let (provider, zone) =
            chosen.ok_or_else(|| fail(Failure::Rejected, "no DNS provider holds the zone"))?;
        let handle = tokio::time::timeout(PRESENT_WAIT, provider.present(&zone, &target, value))
            .await
            .map_err(|_| fail(Failure::Unreachable, "the DNS provider took too long"))?
            .map_err(provider_failure)?;
        published.push(Presented {
            provider,
            zone,
            handle,
        });
        self.propagation
            .wait(&target, value)
            .await
            .map_err(propagation_failure)
    }

    /// Takes every record of `published` back; a failure is logged, because
    /// the order's own outcome matters more.
    pub async fn cleanup(&self, published: &Published) {
        for item in published.take() {
            let done = tokio::time::timeout(
                CLEANUP_WAIT,
                item.provider.cleanup(&item.zone, &item.handle),
            )
            .await;
            match done {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    warn!(%error, "a DNS challenge record could not be removed");
                }
                Err(_) => warn!("removing a DNS challenge record took too long"),
            }
        }
    }
}

fn provider_failure(error: DnsError) -> IssueError {
    let failure = match error {
        DnsError::Auth | DnsError::ZoneNotFound | DnsError::Rejected => Failure::Rejected,
        DnsError::RateLimited => Failure::RateLimited,
        DnsError::Unavailable => Failure::Unreachable,
    };
    fail(failure, &error.to_string())
}

fn propagation_failure(error: PropagationError) -> IssueError {
    let failure = match error {
        // The record never showed: the CA would not see it either.
        PropagationError::Timeout
        | PropagationError::ZoneNotFound
        | PropagationError::NoNameserver
        | PropagationError::CnameChain => Failure::Rejected,
        PropagationError::NoResolver | PropagationError::Unavailable => Failure::Unreachable,
    };
    fail(failure, &error.to_string())
}
