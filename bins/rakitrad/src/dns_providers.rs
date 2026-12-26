//! DNS providers for DNS-01 (step 9.4, ADR 0042): adding one after its
//! credentials are checked against the provider, listing them without the
//! secret, and removing one.
//!
//! The check is the provider's own zone listing: a token that cannot list
//! zones cannot change records either, and a provider that lists zones
//! with a scope that is too narrow shows it when the first order fails, not
//! here (the limit is written in ADR 0042).

use std::sync::Arc;
use std::time::Duration;

use rakitra_core::DnsProviderId;
use rakitra_db::{Database, DbError, DnsProviderRecord, NewDnsProvider};
use rakitra_dns::{BuildError, DnsError, DnsProvider, KINDS};
use zeroize::Zeroizing;

use crate::access::{Authorized, ops};
use rakitra_crypto::Keyring;

/// How long the provider has to answer the check.
const CHECK_WAIT: Duration = Duration::from_secs(30);

/// How a provider is set up from its kind, config and credentials. It is
/// [`rakitra_dns::build`], and a fake in tests.
pub(crate) type Builder =
    Arc<dyn Fn(&str, &str, &str) -> Result<Arc<dyn DnsProvider>, BuildError> + Send + Sync>;

/// The builder a real server uses.
pub(crate) fn real_builder() -> Builder {
    Arc::new(rakitra_dns::build)
}

/// Why a provider operation did not go through.
#[derive(Debug)]
#[non_exhaustive]
pub(crate) enum DnsProviderError {
    /// The name breaks the rules for names.
    NameInvalid,
    /// The kind is unknown, the config or credentials do not fit it, or the
    /// provider refused the credentials.
    Invalid,
    /// Another provider has the name.
    NameTaken,
    /// The server holds as many providers as it may.
    Full,
    /// There is no provider with that name.
    NotFound,
    /// Sudo mode ended before the change was written.
    SudoEnded,
    /// The provider could not be reached, or asked to slow down.
    Unavailable,
    /// The database failed.
    Internal(anyhow::Error),
}

impl From<DbError> for DnsProviderError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::NotFound { .. } => Self::NotFound,
            DbError::Duplicate { .. } => Self::NameTaken,
            DbError::Full { .. } => Self::Full,
            DbError::SudoEnded => Self::SudoEnded,
            DbError::Invalid {
                what: "DNS provider name",
                ..
            } => Self::NameInvalid,
            DbError::Invalid { .. } => Self::Invalid,
            other => Self::Internal(other.into()),
        }
    }
}

/// What to add.
pub(crate) struct NewProvider<'a> {
    /// Its name.
    pub name: &'a str,
    /// Its kind, one of [`KINDS`].
    pub kind: &'a str,
    /// Its config, a JSON object.
    pub config: &'a str,
    /// Its secret.
    pub credentials: &'a str,
}

/// Every provider, by name, without its secret.
///
/// # Errors
///
/// [`DnsProviderError::Internal`].
pub(crate) async fn providers(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
) -> Result<Vec<DnsProviderRecord>, DnsProviderError> {
    Ok(database.dns_providers().await?)
}

/// Checks `new` against its provider, then stores it with its secret
/// sealed.
///
/// # Errors
///
/// [`DnsProviderError::NameInvalid`], [`DnsProviderError::Invalid`] for an
/// unknown kind, a setup that does not fit and credentials the provider
/// refuses, [`DnsProviderError::Unavailable`] when the provider cannot be
/// asked, [`DnsProviderError::NameTaken`], [`DnsProviderError::Full`],
/// [`DnsProviderError::SudoEnded`] and [`DnsProviderError::Internal`].
pub(crate) async fn add_provider(
    database: &Database,
    keyring: &Keyring,
    permit: Authorized<'_, ops::ManageServers>,
    builder: &Builder,
    new: NewProvider<'_>,
) -> Result<DnsProviderRecord, DnsProviderError> {
    if !KINDS.contains(&new.kind) {
        return Err(DnsProviderError::Invalid);
    }
    let provider =
        builder(new.kind, new.config, new.credentials).map_err(|_| DnsProviderError::Invalid)?;
    check(&*provider).await?;
    let id = DnsProviderId::generate();
    database
        .add_dns_provider(
            permit.actor(),
            keyring,
            NewDnsProvider {
                id,
                name: new.name.to_owned(),
                kind: new.kind.to_owned(),
                config: new.config.to_owned(),
                credentials: Zeroizing::new(new.credentials.to_owned()),
            },
        )
        .await?;
    let stored = database.dns_providers().await?;
    stored
        .into_iter()
        .find(|record| record.id == id)
        .ok_or(DnsProviderError::NotFound)
}

/// Whether `provider` accepts its credentials: it lists its zones.
async fn check(provider: &dyn DnsProvider) -> Result<(), DnsProviderError> {
    let listed = tokio::time::timeout(CHECK_WAIT, provider.zones())
        .await
        .map_err(|_| DnsProviderError::Unavailable)?;
    match listed {
        Ok(_) => Ok(()),
        Err(DnsError::Auth | DnsError::ZoneNotFound | DnsError::Rejected) => {
            Err(DnsProviderError::Invalid)
        }
        Err(DnsError::RateLimited | DnsError::Unavailable) => Err(DnsProviderError::Unavailable),
    }
}

/// Removes the provider called `name`.
///
/// # Errors
///
/// [`DnsProviderError::NotFound`], [`DnsProviderError::SudoEnded`] and
/// [`DnsProviderError::Internal`].
pub(crate) async fn remove_provider(
    database: &Database,
    permit: Authorized<'_, ops::ManageServers>,
    name: &str,
) -> Result<(), DnsProviderError> {
    Ok(database.remove_dns_provider(permit.actor(), name).await?)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_dns::{FakeProvider, ZoneName};

    use super::*;

    fn provider() -> FakeProvider {
        FakeProvider::new(vec![ZoneName::parse("example.com").unwrap()])
    }

    #[tokio::test]
    async fn a_provider_that_lists_its_zones_passes() {
        assert!(check(&provider()).await.is_ok());
    }

    #[tokio::test]
    async fn refused_credentials_are_invalid_and_an_outage_is_unavailable() {
        for (error, wanted) in [
            (DnsError::Auth, "invalid"),
            (DnsError::ZoneNotFound, "invalid"),
            (DnsError::Rejected, "invalid"),
            (DnsError::RateLimited, "unavailable"),
            (DnsError::Unavailable, "unavailable"),
        ] {
            let fake = provider();
            fake.fail_zones(error);

            let got = check(&fake).await.unwrap_err();

            let named = match got {
                DnsProviderError::Invalid => "invalid",
                DnsProviderError::Unavailable => "unavailable",
                other => panic!("{other:?}"),
            };
            assert_eq!(named, wanted, "{error:?}");
        }
    }

    #[test]
    fn database_errors_map_to_what_the_owner_can_act_on() {
        let invalid = |what| DbError::Invalid { what, rule: "r" };
        let full = DbError::Full {
            what: "install",
            of: "DNS providers",
            max: 32,
        };
        let kinds = [
            (DbError::NotFound { what: "x" }, "not_found"),
            (DbError::Duplicate { what: "x" }, "name_taken"),
            (full, "full"),
            (DbError::SudoEnded, "sudo_ended"),
            (invalid("DNS provider name"), "name_invalid"),
            (invalid("DNS provider config"), "invalid"),
        ];
        for (error, wanted) in kinds {
            let named = match DnsProviderError::from(error) {
                DnsProviderError::NotFound => "not_found",
                DnsProviderError::NameTaken => "name_taken",
                DnsProviderError::Full => "full",
                DnsProviderError::SudoEnded => "sudo_ended",
                DnsProviderError::NameInvalid => "name_invalid",
                DnsProviderError::Invalid => "invalid",
                other => panic!("{other:?}"),
            };
            assert_eq!(named, wanted);
        }
    }
}
