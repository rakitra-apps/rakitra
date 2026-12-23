//! The [`Orderer`] that talks to a CA: it keeps the account open between
//! orders and makes a new one when the CA no longer knows it.

use std::sync::atomic::{AtomicBool, Ordering};

use instant_acme::{Account, AccountBuilder};
use rakitra_core::Hostname;
use rakitra_crypto::Keyring;
use rakitra_db::{Actor, Database};
use tokio::sync::Mutex;

use super::dns::Dns;
use super::{
    AccountSpec, Failure, IssueError, Issued, Publisher, Timing, issue_with, open_account,
};
use crate::acme_scheduler::Orderer;

/// How to build the ACME client: with the operating system's roots, plus
/// the one in `ca_file` for a test CA.
pub(crate) fn builder_for(
    ca_file: Option<std::path::PathBuf>,
) -> impl Fn() -> Result<AccountBuilder, instant_acme::Error> + Send + Sync {
    move || match &ca_file {
        Some(path) => Account::builder_with_root(path),
        None => Account::builder(),
    }
}

/// Orders from one CA directory, through one publisher of challenges.
pub(crate) struct CaOrderer<P, B> {
    pub(crate) database: Database,
    pub(crate) keyring: std::sync::Arc<Keyring>,
    pub(crate) directory: String,
    pub(crate) email: Option<String>,
    pub(crate) publisher: P,
    pub(crate) builder: B,
    pub(crate) timing: Timing,
    pub(crate) dns: Option<Dns>,
    /// Whether the DNS providers are read from the database at each order,
    /// so one added with `rakitra dns add` counts at once.
    pub(crate) live_dns: bool,
    account: Mutex<Option<Account>>,
    replace: AtomicBool,
}

impl<P, B> CaOrderer<P, B> {
    pub(crate) fn new(
        database: Database,
        keyring: std::sync::Arc<Keyring>,
        directory: String,
        email: Option<String>,
        publisher: P,
        builder: B,
    ) -> Self {
        Self {
            database,
            keyring,
            directory,
            email,
            publisher,
            builder,
            timing: Timing::STANDARD,
            dns: None,
            live_dns: false,
            account: Mutex::new(None),
            replace: AtomicBool::new(false),
        }
    }
}

impl<P, B> CaOrderer<P, B>
where
    P: Publisher,
    B: Fn() -> Result<AccountBuilder, instant_acme::Error> + Sync,
{
    /// The open account, made or read on first use.
    async fn account(&self) -> anyhow::Result<Account> {
        let mut open = self.account.lock().await;
        if let Some(account) = open.as_ref() {
            return Ok(account.clone());
        }
        let spec = AccountSpec {
            directory: &self.directory,
            email: self.email.as_deref(),
            terms_agreed: true,
            replace: self.replace.swap(false, Ordering::SeqCst),
        };
        let actor = Actor::new("rakitrad", "acme")?;
        let account =
            open_account(&self.database, &self.keyring, &actor, spec, &self.builder).await?;
        *open = Some(account.clone());
        Ok(account)
    }

    /// The CA does not know the account: the next order makes a new one.
    async fn forget_account(&self) {
        *self.account.lock().await = None;
        self.replace.store(true, Ordering::SeqCst);
    }
}

impl<P, B> Orderer for CaOrderer<P, B>
where
    P: Publisher + Send,
    B: Fn() -> Result<AccountBuilder, instant_acme::Error> + Send + Sync,
{
    async fn wildcards(&self) -> bool {
        if self.live_dns {
            Dns::load(&self.database, &self.keyring).await.is_some()
        } else {
            self.dns.is_some()
        }
    }

    async fn order(&self, host: &Hostname, wildcard: bool) -> Result<Issued, IssueError> {
        let account = self.account().await.map_err(|error| IssueError {
            failure: Failure::Unreachable,
            weight: 1,
            detail: format!("{error:#}"),
        })?;
        let loaded = if self.live_dns {
            Dns::load(&self.database, &self.keyring).await
        } else {
            None
        };
        let dns = loaded.as_ref().or(self.dns.as_ref());
        let result = issue_with(&account, host, wildcard, &self.publisher, dns, self.timing).await;
        if matches!(&result, Err(error) if error.failure == Failure::AccountGone) {
            self.forget_account().await;
        }
        result
    }
}
