//! Rakitra's SQLite store (`docs/08-data.md`, ADR 0003).
//!
//! - The data directory is `0700` and the database file `0600` from the
//!   moment they exist; links are never followed.
//! - One writer thread takes work from a bounded channel; reads run on a
//!   few read-only connections. WAL lets them run side by side.
//! - Every connection is hardened: defensive mode, no double-quoted string
//!   literals, `trusted_schema=OFF`, a busy timeout.
//! - The schema comes from forward-only migrations embedded in the binary.
//! - `audit_log` is append-only, enforced by triggers in the database; an
//!   event can only go once it is 90 days old and the oldest left
//!   (`Database::purge_audit`, ADR 0007).
//! - SQL is a fixed set of statements with bound parameters only.
//! - Every change to servers, projects, environments, apps, domains and env
//!   vars is stored in one transaction with the audit event that records
//!   it.
//! - Env var values are sealed by `rakitra-crypto` before they are written
//!   and opened after they are read: no plaintext in SQLite, and no key in
//!   the database layer (ADR 0008).
//! - So are Git tokens, webhook secrets and the private keys of
//!   certificates, each bound to its app or domain.
//! - User accounts keep only a password hash, a sealed TOTP secret and
//!   recovery code hashes; a TOTP step and a recovery code are each taken
//!   once, by a compare-and-set in SQL.
//! - Sessions are stored by the hash of their token, opened in the
//!   transaction of the sign-in that makes them, and revoked with every
//!   other one of the user's when the password changes.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

// The test helpers never ship: a release build has debug assertions off.
#[cfg(all(feature = "testing", not(debug_assertions)))]
compile_error!("the `testing` feature is for tests only and must not be in a release build");

mod accounts;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod accounts_tests;
mod acme;
mod acme_consent;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod acme_consent_tests;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod acme_tests;
mod api_tokens;
#[cfg(test)]
mod api_tokens_tests;
mod app_connections;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod app_connections_tests;
mod backups;
mod certificates;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod certificates_tests;
mod connection;
mod container_items;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod container_items_tests;
mod database;
mod databases;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod databases_tests;
mod deploys;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod deploys_tests;
mod dns_providers;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod dns_providers_tests;
mod env;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod env_tests;
mod error;
mod faults;
mod files;
mod git;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod git_tests;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod git_token_tests;
mod grants;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod grants_tests;
mod host;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod host_tests;
mod migrate;
mod model;
mod panel_mode;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod panel_mode_tests;
mod passkeys;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod passkeys_tests;
mod pki;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod pki_tests;
mod repository;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod repository_tests;
mod retention;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod schema_tests;
mod sealed;
mod server_items;
mod sessions;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod sessions_tests;
mod sql;
mod storage;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod storage_tests;
mod uploads;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod uploads_tests;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod walk_tests;
mod webhooks;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod webhooks_tests;
mod workload;

pub use accounts::{Role, SignInProof, StoredRecoveryCode, Totp, User};
pub use acme::{
    AcmeCandidate, CertificateAttempt, DomainCertificate, MAX_ACME_DIRECTORY_LEN,
    MAX_ATTEMPT_ERROR_LEN, MAX_ATTEMPT_FAILURES,
};
pub use acme_consent::{AcmeCa, AcmeConsent};
pub use api_tokens::{ApiTokenRecord, MAX_API_TOKENS, NewApiToken, TokenAccess, TokenHolder};
pub use app_connections::{
    AppConnection, AppNetwork, ConnectionTarget, NetworkedApp, NewTarget, ServerNetwork,
};
pub use certificates::{
    MAX_CERTIFICATE_CHAIN_LEN, NewCertificate, StoredCertificate, StoredCertificateKey,
};
pub use container_items::ContainerItemsRecord;
pub use database::{Database, MAX_AUDIT_PAGE};
pub use databases::{DatabaseApp, ManagedDatabase, NewDatabase};
pub use deploys::{
    AppCleanup, Deployment, DeploymentFailure, DeploymentKind, DeploymentState, Failed, Instance,
    InstanceRole, KEPT_RELEASES, MAX_DEPLOYMENT_PAGE, MAX_QUEUED_DEPLOYMENTS, Release, ReleaseRun,
    ServedDomain, SiteLive, StartCommand, StartProgram, WentLive,
};
pub use dns_providers::{
    DnsProviderRecord, MAX_DNS_PROVIDER_CONFIG_LEN, MAX_DNS_PROVIDER_KIND_LEN,
    MAX_DNS_PROVIDER_NAME_LEN, MAX_DNS_PROVIDERS, NewDnsProvider, OpenedDnsProvider,
};
pub use env::{EnvVar, MAX_ENV_BYTES_PER_APP, MAX_ENV_VARS_PER_APP, Rekeyed, env_bytes};
pub use error::DbError;
pub use git::{GitAuth, GitSource};
pub use grants::{Grant, GrantRole, Need, Scope};
pub use migrate::SCHEMA_VERSION;
pub use model::{
    Actor, AuditEvent, MAX_AUDIT_TEXT_LEN, MAX_SETTING_KEY_LEN, MAX_SETTING_VALUE_LEN,
    NewAuditEvent, SettingKey,
};
pub use panel_mode::PanelRevert;
pub use passkeys::{MAX_PASSKEYS, NewPasskey, PasskeyRecord};
pub use pki::{StoredCa, Worker};
pub use repository::MAX_DOMAINS;
pub use retention::{AuditRetention, ParseAuditRetentionError};
pub use server_items::{MAX_SERVER_ITEMS, ServerItemRecord};
pub use sessions::{
    Clock, Keep, MAX_SESSIONS_PER_USER, NewSession, Reauthentication, Session, SessionTime,
    TOUCH_EVERY_MS, UserAgent,
};
pub use storage::{
    Backup, BackupSchedule, BackupState, BackupSubject, BackupTarget, Restore, RestoreState,
};
pub use webhooks::{WEBHOOK_DELIVERY_KEPT_MS, WebhookPush};
pub use workload::{App, AppListing, Domain, Environment, NewApp, Project, Server, ServerRole};
#[cfg(test)]
mod server_items_tests;
