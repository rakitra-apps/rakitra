//! The HTTP routes of the API (ADR 0004, `docs/api/openapi.json`).
//!
//! Every answer with a body is JSON, including the failures, and every
//! answer carries `Cache-Control: no-store` and `X-Content-Type-Options:
//! nosniff`. Only `POST`, `PUT` and `PATCH` may carry a body, of at most
//! [`MAX_BODY_BYTES`] and as `application/json`; another request that
//! declares one, or one that declares more, is refused unread.

/// The caller of a request, or, returned from the handler, the answer
/// when it has none.
macro_rules! caller {
    ($app:expr, $peer:expr, $method:expr, $headers:expr) => {
        match $crate::api::caller_of(&$app, $peer, $method, $headers).await {
            Ok(caller) => caller,
            Err(refused) => return refused,
        }
    };
}

/// The caller's permit for the operation `$op`, or, returned from the
/// handler, the answer denying it.
macro_rules! permit {
    ($caller:expr, $app:expr, $op:ty) => {
        match $caller.authorize::<$op>($app.now()) {
            Ok(permit) => permit,
            Err(why) => return $crate::api::denied(why),
        }
    };
}

/// As [`permit!`], for the operation `$op` on `$resource`, which a member
/// may hold by a grant.
macro_rules! permit_on {
    ($caller:expr, $app:expr, $op:ty, $resource:expr) => {
        match $caller
            .authorize_on::<$op>(&$app.database, $resource, $app.now())
            .await
        {
            Ok(permit) => permit,
            Err(why) => return $crate::api::denied(why),
        }
    };
}

/// A permit to list and what to narrow the listing to, or, returned from
/// the handler, the answer denying it.
macro_rules! permit_listing {
    ($caller:expr, $app:expr) => {
        match $caller.authorize_listing(&$app.database, $app.now()).await {
            Ok(found) => found,
            Err(why) => return $crate::api::denied(why),
        }
    };
}

/// The id in `$uri`, or, returned from the handler, `404` when it names
/// nothing.
macro_rules! id {
    ($uri:expr) => {
        match $crate::api::path_segment($uri, 3) {
            Some(id) => id,
            None => return $crate::api::failure(rakitra_api::ErrorCode::NotFound),
        }
    };
}

/// The JSON body of `$request`, or, returned from the handler, the answer
/// refusing it.
macro_rules! body {
    ($request:expr, $type:ty) => {
        match $crate::api::body::<$type>($request).await {
            Ok(body) => body,
            Err(refused) => return refused,
        }
    };
}

mod account;
mod acme;
mod app_config;
mod audit;
mod backups;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod database_tests;
mod databases;
mod deployments;
mod dns_providers;
mod hooks;
mod logs;
mod members;
mod tokens;
#[cfg(feature = "fuzzing")]
pub(crate) use logs::read_request as read_log_request;
pub(crate) use server_management::kept::keep_containers;
mod host;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod matrix;
mod panel;
mod panel_mode;
mod passkeys;
mod places;
mod server_management;
mod servers;
mod session;
mod usage;
mod users;
mod workloads;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{FromRequest, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER, TRANSFER_ENCODING, WWW_AUTHENTICATE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use rakitra_api::{
    ACCOUNT_PASSKEY_CHALLENGE_PATH, ACCOUNT_PASSKEY_PATH, ACCOUNT_PASSKEYS_PATH,
    ACCOUNT_SESSION_PATH, ACCOUNT_SESSIONS_PATH, ACCOUNT_TOKEN_PATH, ACCOUNT_TOKENS_PATH,
    AGENT_JOIN_PATH, API_VERSION, APP_CONNECTION_PATH, APP_CONNECTIONS_PATH, APP_CONTAINER_PATH,
    APP_DEPLOYMENTS_PATH, APP_DOMAINS_PATH, APP_ENV_PATH, APP_ENV_VAR_PATH, APP_GIT_PATH,
    APP_GIT_TOKEN_PATH, APP_GIT_WEBHOOK_PATH, APP_LOG_STREAM_PATH, APP_LOGS_PATH, APP_PATH,
    APP_RELEASES_PATH, APP_STRICT_PATH, APP_USAGE_PATH, APPS_PATH, AUDIT_PATH,
    BACKUP_SCHEDULE_PATH, BACKUP_STORAGE_PATH, BACKUPS_PATH, DATABASE_APP_PATH, DATABASE_APPS_PATH,
    DATABASE_BACKUP_SCHEDULE_PATH, DATABASE_BACKUPS_PATH, DATABASE_PATH, DATABASE_RESTORE_PATH,
    DATABASES_PATH, DEPLOYMENT_BUILD_LOG_PATH, DEPLOYMENT_PATH, DNS_PROVIDER_PATH,
    DNS_PROVIDERS_PATH, DOMAIN_PATH, DOMAIN_RENEW_PATH, ENVIRONMENT_APPS_PATH,
    ENVIRONMENT_DATABASES_PATH, ENVIRONMENT_GRANT_PATH, ENVIRONMENT_GRANTS_PATH, ENVIRONMENT_PATH,
    ErrorBody, ErrorCode, GITHUB_HOOK_PATH, GITLAB_HOOK_PATH, GZIP, HEALTH_PATH, HOST_ACME_PATH,
    HOST_FIREWALL_CONFIRM_PATH, HOST_FIREWALL_PATH, HOST_HARDEN_PATH, Health, JSON,
    MAX_HOOK_BODY_BYTES, MAX_UPLOAD_BYTES, PANEL_CONFIRM_PATH, PANEL_DOMAIN_PATH, PANEL_MODE_PATH,
    PANEL_PATH, PASSKEY_CHALLENGE_PATH, PASSKEY_REAUTH_PATH, PASSKEY_SIGN_IN_PATH, PASSWORD_PATH,
    PROJECT_ENVIRONMENTS_PATH, PROJECT_GRANT_PATH, PROJECT_GRANTS_PATH, PROJECT_PATH,
    PROJECTS_PATH, REAUTH_PATH, RECOVERY_CODES_PATH, SERVER_CONFIG_PATH, SERVER_CONFIGS_PATH,
    SERVER_CONTAINER_ACTIONS_PATH, SERVER_CONTAINER_LOGS_PATH, SERVER_CONTAINER_PATH,
    SERVER_CONTAINER_TERMINAL_PATH, SERVER_CONTAINER_USAGE_PATH, SERVER_CONTAINERS_PATH,
    SERVER_IMAGE_BUILD_PATH, SERVER_IMAGE_PRUNE_PATH, SERVER_IMAGE_PULL_PATH,
    SERVER_IMAGE_PUSH_PATH, SERVER_IMAGE_REMOVE_PATH, SERVER_IMAGE_TAG_PATH, SERVER_INVENTORY_PATH,
    SERVER_MANAGEMENT_PATH, SERVER_NETWORK_CREATE_PATH, SERVER_NETWORK_PRUNE_PATH,
    SERVER_NETWORK_REMOVE_PATH, SERVER_PATH, SERVER_POD_ACTIONS_PATH, SERVER_POD_PATH,
    SERVER_PODS_PATH, SERVER_REGISTRIES_PATH, SERVER_REGISTRY_PATH, SERVER_SECRET_PATH,
    SERVER_SECRETS_PATH, SERVER_SERVICE_ACTIONS_PATH, SERVER_SERVICE_LOGS_PATH,
    SERVER_SERVICES_PATH, SERVER_STACKS_PATH, SERVER_USAGE_PATH, SERVER_VOLUME_CREATE_PATH,
    SERVER_VOLUME_PRUNE_PATH, SERVER_VOLUME_REMOVE_PATH, SERVERS_PATH, SESSION_PATH, TOTP_PATH,
    USER_PASSWORD_PATH, USER_PATH, USER_SECOND_FACTOR_PATH, USER_SESSIONS_PATH, USERS_PATH,
    VERSION_PATH, VersionInfo,
};
use rakitra_crypto::Keyring;
use rakitra_db::{Database, SCHEMA_VERSION};
use rakitra_ipc::PROTOCOL_VERSION;
use rakitra_runtime::HelperClient;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{error, warn};

use crate::access::{Caller, Denied, Peer};
use crate::account::Enrollments;
use crate::acme_control::AcmeControl;
use crate::proxy_routes::RoutesChanged;
use crate::server::{Lease, Leases};
use crate::session::AuthError;
use crate::throttle::Throttle;

/// Where the webhook receivers' paths start.
const HOOKS_PREFIX: &str = "/v1/hooks/";

/// The largest body a request may carry: 64 KiB.
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;

/// The body sent when even serializing an answer failed.
const INTERNAL_BODY: &str =
    r#"{"error":{"code":"internal","message":"rakitrad failed to answer; see its log"}}"#;

/// What a 401 answer names as the way to authenticate.
const CHALLENGE: &str = "Bearer realm=\"rakitra\"";

/// A secret of ours, written into an answer straight from where it is
/// kept, without another copy.
struct Shown<'a>(&'a str);

impl<'a> Shown<'a> {
    /// `secret`, to show.
    fn secret(secret: &'a SecretString) -> Self {
        Self(secret.expose_secret())
    }
}

impl Serialize for Shown<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

/// Now, in Unix milliseconds.
pub(crate) use rakitra_db::Clock;

/// What the routes share: the database, the keys that open TOTP secrets,
/// the sign-in throttle and the clock.
#[derive(Clone)]
pub(crate) struct App {
    database: Database,
    deploys: crate::deploy::Deploys,
    keyring: Arc<Keyring>,
    throttle: Arc<Throttle>,
    enrollments: Arc<Enrollments>,
    /// Passkey challenges waiting for an answer.
    ceremonies: Arc<crate::passkey::Ceremonies>,
    receivers: Arc<hooks::Receivers>,
    /// Webhook deliveries that failed, per client, on `panel.sock`.
    hook_failures: Arc<crate::throttle::Failures>,
    /// The same for joins of workers.
    join_failures: Arc<crate::throttle::Failures>,
    log_streams: Arc<logs::LogStreams>,
    /// How the host's firewall and hardening are asked of the helper.
    helper: HelperClient,
    /// The server side of the managed databases.
    databases: crate::databases::DatabaseHost,
    /// Where backups are put together.
    backups: crate::backups::Spool,
    /// Told when a domain is added or removed, so the proxy follows.
    routes: RoutesChanged,
    /// Whether certificates are ordered, which a domain without one shows.
    acme: AcmeControl,
    /// When each domain last asked for a certificate order.
    renewals: Arc<crate::renewals::Renewals>,
    clock: Clock,
}

impl App {
    /// The state for `database` and `keyring`, telling the time by `clock`.
    pub(crate) fn new(database: Database, keyring: Arc<Keyring>, clock: Clock) -> Self {
        let throttle = Arc::new(Throttle::new(clock()));
        Self {
            database,
            deploys: crate::deploy::Deploys::detached(),
            keyring,
            throttle,
            enrollments: Arc::default(),
            ceremonies: Arc::default(),
            receivers: Arc::default(),
            hook_failures: Arc::default(),
            join_failures: Arc::default(),
            log_streams: Arc::new(logs::LogStreams::new(logs::LogTiming::default())),
            helper: HelperClient::default(),
            databases: crate::databases::DatabaseHost::default(),
            backups: crate::backups::Spool::default(),
            routes: RoutesChanged::default(),
            acme: AcmeControl::default(),
            renewals: Arc::default(),
            clock,
        }
    }

    /// The state for `database`, with one fixed key and the wall clock:
    /// for tests and the fuzz targets, never for a real server.
    ///
    /// # Errors
    ///
    /// When the key cannot be made.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn with_test_key(database: Database) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        let id = rakitra_crypto::KeyId::new(1).context("key 1 is a key id")?;
        let key = rakitra_crypto::MasterKey::from_bytes(id, &[1; 32])?;
        let keyring = Keyring::new([key])?;
        Ok(Self::new(
            database,
            Arc::new(keyring),
            Arc::new(crate::now_unix_ms),
        ))
    }

    /// The same state, talking to the deploy engine through `deploys`.
    pub(crate) fn with_deploys(self, deploys: crate::deploy::Deploys) -> Self {
        Self { deploys, ..self }
    }

    /// The same state, putting backups together in `spool`.
    pub(crate) fn with_backups(self, backups: crate::backups::Spool) -> Self {
        Self { backups, ..self }
    }

    /// What backups work with.
    pub(crate) fn backups(&self) -> crate::backups::Backups {
        crate::backups::Backups {
            database: self.database.clone(),
            keyring: Arc::clone(&self.keyring),
            helper: self.helper.clone(),
            databases: self.databases.clone(),
            spool: self.backups.clone(),
        }
    }

    /// The same state, making databases as `databases` says.
    pub(crate) fn with_databases(self, databases: crate::databases::DatabaseHost) -> Self {
        Self { databases, ..self }
    }

    /// The same state, asking `helper` to change the host.
    #[cfg(test)]
    pub(crate) fn with_helper(self, helper: HelperClient) -> Self {
        Self { helper, ..self }
    }

    /// The same state, telling `routes` when a domain changes.
    pub(crate) fn with_routes(self, routes: RoutesChanged) -> Self {
        Self { routes, ..self }
    }

    /// The same state, ordering certificates as `acme` says.
    pub(crate) fn with_acme(self, acme: AcmeControl) -> Self {
        Self { acme, ..self }
    }

    /// The same state, ordering certificates or not.
    #[cfg(test)]
    pub(crate) fn with_ordering(self, ordering: bool) -> Self {
        let consent = rakitra_db::AcmeConsent {
            ca: rakitra_db::AcmeCa::Production,
            email: None,
        };
        self.with_acme(AcmeControl::new(None, ordering.then_some(&consent), true))
    }

    /// The same state, with log streams at `timing`'s pace.
    #[cfg(test)]
    pub(crate) fn with_log_timing(self, timing: logs::LogTiming) -> Self {
        Self {
            log_streams: Arc::new(logs::LogStreams::new(timing)),
            ..self
        }
    }

    /// Now, in Unix milliseconds.
    fn now(&self) -> i64 {
        (self.clock)()
    }
}

/// The routes, with `app` as their state and every request limited to
/// `timeout`.
pub(crate) fn router(app: App, timeout: Duration) -> Router {
    routes()
        .with_state(app)
        .layer(middleware::from_fn(local_only))
        .layer(middleware::from_fn_with_state(timeout, guard))
}

/// [`router`] as `panel.sock` serves it: behind the gate of the panel's
/// mode and client address (ADR 0022).
pub(crate) fn panel_router(app: App, timeout: Duration) -> Router {
    // Its own sign-in throttle: the internet cannot make the local socket,
    // the way back in after a lockout, wait.
    let app = App {
        throttle: Arc::new(Throttle::new(app.now())),
        ..app
    };
    routes()
        .with_state(app.clone())
        .layer(middleware::from_fn_with_state(app, panel::gate))
        .layer(middleware::from_fn_with_state(timeout, guard))
}

/// Every path of the API.
fn routes() -> Router<App> {
    account_routes()
        .merge(workload_routes())
        .merge(server_routes())
        .merge(app_routes())
        .merge(host_routes())
        .merge(database_routes())
        .merge(backup_routes())
        .fallback(page_or_not_found)
        .method_not_allowed_fallback(method_not_allowed)
}

/// The managed databases.
fn database_routes() -> Router<App> {
    Router::new()
        .route(DATABASES_PATH, get(databases::list))
        .route(ENVIRONMENT_DATABASES_PATH, post(databases::create))
        .route(DATABASE_PATH, get(databases::get).delete(databases::delete))
        .route(DATABASE_APPS_PATH, post(databases::attach))
        .route(DATABASE_APP_PATH, delete(databases::detach))
}

/// Where backups go, the backups and their schedules.
fn backup_routes() -> Router<App> {
    Router::new()
        .route(
            BACKUP_STORAGE_PATH,
            get(backups::storage)
                .put(backups::set_storage)
                .delete(backups::remove_storage),
        )
        .route(BACKUPS_PATH, get(backups::all).post(backups::start_own))
        .route(
            BACKUP_SCHEDULE_PATH,
            get(backups::own_schedule)
                .put(backups::set_own_schedule)
                .delete(backups::remove_own_schedule),
        )
        .route(
            DATABASE_BACKUPS_PATH,
            get(backups::list).post(backups::start),
        )
        .route(DATABASE_RESTORE_PATH, post(backups::restore))
        .route(
            DATABASE_BACKUP_SCHEDULE_PATH,
            put(backups::set_schedule).delete(backups::remove_schedule),
        )
}

/// Health, sessions, the signed-in account and user management.
fn account_routes() -> Router<App> {
    Router::new()
        .route(HEALTH_PATH, get(health))
        .route(VERSION_PATH, get(version))
        .route(
            SESSION_PATH,
            get(session::current)
                .post(session::sign_in)
                .delete(session::sign_out),
        )
        .route(REAUTH_PATH, post(session::reauth))
        .route(PASSKEY_CHALLENGE_PATH, post(passkeys::challenge))
        .route(PASSKEY_SIGN_IN_PATH, post(passkeys::sign_in))
        .route(PASSKEY_REAUTH_PATH, post(passkeys::reauth))
        .route(
            ACCOUNT_PASSKEYS_PATH,
            get(passkeys::list).post(passkeys::register),
        )
        .route(
            ACCOUNT_PASSKEY_CHALLENGE_PATH,
            post(passkeys::registration_challenge),
        )
        .route(ACCOUNT_PASSKEY_PATH, delete(passkeys::delete))
        .route(ACCOUNT_SESSIONS_PATH, get(account::own_sessions))
        .route(ACCOUNT_SESSION_PATH, delete(account::revoke_own_session))
        .route(PASSWORD_PATH, put(account::set_password))
        .route(
            TOTP_PATH,
            post(account::start_totp)
                .put(account::confirm_totp)
                .delete(account::remove_totp),
        )
        .route(RECOVERY_CODES_PATH, post(account::new_recovery_codes))
        .route(ACCOUNT_TOKENS_PATH, get(tokens::list).post(tokens::create))
        .route(ACCOUNT_TOKEN_PATH, delete(tokens::delete))
        .route(USERS_PATH, get(users::list).post(users::create))
        .route(USER_PATH, delete(users::delete))
        .route(USER_PASSWORD_PATH, put(users::reset_password))
        .route(USER_SECOND_FACTOR_PATH, delete(users::reset_second_factor))
        .route(USER_SESSIONS_PATH, delete(users::revoke_sessions))
        .route(
            PROJECT_GRANTS_PATH,
            get(members::project_grants).put(members::set_project_grant),
        )
        .route(PROJECT_GRANT_PATH, delete(members::remove_project_grant))
        .route(
            ENVIRONMENT_GRANTS_PATH,
            get(members::environment_grants).put(members::set_environment_grant),
        )
        .route(
            ENVIRONMENT_GRANT_PATH,
            delete(members::remove_environment_grant),
        )
}

/// Projects, environments and apps.
fn workload_routes() -> Router<App> {
    Router::new()
        .route(
            PROJECTS_PATH,
            get(workloads::projects).post(workloads::create_project),
        )
        .route(
            PROJECT_PATH,
            get(workloads::project).delete(workloads::delete_project),
        )
        .route(
            PROJECT_ENVIRONMENTS_PATH,
            get(workloads::environments).post(workloads::create_environment),
        )
        .route(
            ENVIRONMENT_PATH,
            get(workloads::environment).delete(workloads::delete_environment),
        )
        .route(
            ENVIRONMENT_APPS_PATH,
            get(workloads::apps).post(workloads::create_app),
        )
        .route(APPS_PATH, get(workloads::app_listings))
        .route(APP_PATH, get(workloads::app).delete(workloads::delete_app))
        .route(APP_CONTAINER_PATH, put(workloads::set_container_options))
        .route(
            APP_CONNECTIONS_PATH,
            get(workloads::app_connections).post(workloads::add_connection),
        )
        .route(APP_CONNECTION_PATH, delete(workloads::delete_connection))
        .route(APP_STRICT_PATH, put(workloads::set_strict))
}

/// Servers, what runs on them outside apps, and DNS providers.
fn server_routes() -> Router<App> {
    Router::new()
        .route(
            SERVERS_PATH,
            get(workloads::servers).post(workloads::add_server),
        )
        .route(SERVER_PATH, delete(workloads::remove_server))
        .route(
            SERVER_MANAGEMENT_PATH,
            get(server_management::level).put(server_management::lower),
        )
        .route(SERVER_INVENTORY_PATH, get(server_management::inventory))
        .route(
            SERVER_CONTAINERS_PATH,
            post(server_management::create_container),
        )
        .route(SERVER_PODS_PATH, post(server_management::create_pod))
        .route(
            SERVER_SERVICES_PATH,
            get(server_management::services::list_services),
        )
        .route(
            SERVER_SERVICE_ACTIONS_PATH,
            post(server_management::services::act_on_service),
        )
        .route(
            SERVER_SERVICE_LOGS_PATH,
            get(server_management::services::service_logs),
        )
        .route(
            SERVER_STACKS_PATH,
            post(server_management::stacks::create_stack),
        )
        .merge(resource_routes())
        .route(
            SERVER_CONTAINER_PATH,
            get(server_management::container).delete(server_management::remove_container),
        )
        .route(
            SERVER_CONTAINER_ACTIONS_PATH,
            post(server_management::act_on_container),
        )
        .route(SERVER_CONTAINER_USAGE_PATH, get(server_management::usage))
        .route(SERVER_CONTAINER_LOGS_PATH, get(server_management::logs))
        .route(
            SERVER_CONTAINER_TERMINAL_PATH,
            get(server_management::terminal::terminal),
        )
        .route(SERVER_POD_PATH, delete(server_management::remove_pod))
        .route(SERVER_POD_ACTIONS_PATH, post(server_management::act_on_pod))
        .route(
            DNS_PROVIDERS_PATH,
            get(dns_providers::list).post(dns_providers::add),
        )
        .route(DNS_PROVIDER_PATH, delete(dns_providers::remove))
        .route(AGENT_JOIN_PATH, post(servers::join))
}

/// The volumes, networks, images, registries, secrets and configs of a
/// server.
fn resource_routes() -> Router<App> {
    Router::new()
        .route(
            SERVER_VOLUME_CREATE_PATH,
            post(server_management::resources::create_volume),
        )
        .route(
            SERVER_VOLUME_REMOVE_PATH,
            post(server_management::resources::remove_volume),
        )
        .route(
            SERVER_VOLUME_PRUNE_PATH,
            post(server_management::resources::prune_volumes),
        )
        .route(
            SERVER_NETWORK_CREATE_PATH,
            post(server_management::resources::create_network),
        )
        .route(
            SERVER_NETWORK_REMOVE_PATH,
            post(server_management::resources::remove_network),
        )
        .route(
            SERVER_NETWORK_PRUNE_PATH,
            post(server_management::resources::prune_networks),
        )
        .route(
            SERVER_IMAGE_PULL_PATH,
            post(server_management::images::pull),
        )
        .route(SERVER_IMAGE_TAG_PATH, post(server_management::images::tag))
        .route(
            SERVER_IMAGE_PUSH_PATH,
            post(server_management::images::push),
        )
        .route(
            SERVER_IMAGE_REMOVE_PATH,
            post(server_management::images::remove),
        )
        .route(
            SERVER_IMAGE_PRUNE_PATH,
            post(server_management::images::prune),
        )
        .route(
            SERVER_IMAGE_BUILD_PATH,
            post(server_management::images::build),
        )
        .route(
            SERVER_REGISTRIES_PATH,
            get(server_management::images::registries),
        )
        .route(
            SERVER_REGISTRY_PATH,
            put(server_management::images::log_in).delete(server_management::images::log_out),
        )
        .route(SERVER_SECRETS_PATH, get(server_management::items::secrets))
        .route(
            SERVER_SECRET_PATH,
            put(server_management::items::set_secret)
                .delete(server_management::items::remove_secret),
        )
        .route(SERVER_CONFIGS_PATH, get(server_management::items::configs))
        .route(
            SERVER_CONFIG_PATH,
            get(server_management::items::config)
                .put(server_management::items::set_config)
                .delete(server_management::items::remove_config),
        )
}

/// What belongs to one app: domains, variables, deployments, source, logs
/// and the git hooks.
fn app_routes() -> Router<App> {
    Router::new()
        .route(
            APP_DOMAINS_PATH,
            get(app_config::domains).post(app_config::add_domain),
        )
        .route(
            DOMAIN_PATH,
            get(app_config::domain).delete(app_config::remove_domain),
        )
        .route(DOMAIN_RENEW_PATH, post(app_config::renew_domain))
        .route(APP_ENV_PATH, get(app_config::env_vars))
        .route(AUDIT_PATH, get(audit::events))
        .route(
            APP_DEPLOYMENTS_PATH,
            get(deployments::deployments).post(deployments::create),
        )
        .route(DEPLOYMENT_PATH, get(deployments::deployment))
        .route(APP_RELEASES_PATH, get(deployments::releases))
        .route(APP_USAGE_PATH, get(usage::app))
        .route(DEPLOYMENT_BUILD_LOG_PATH, get(usage::build_log))
        .route(SERVER_USAGE_PATH, get(usage::server))
        .route(
            APP_ENV_VAR_PATH,
            get(app_config::reveal_env_var)
                .put(app_config::set_env_var)
                .delete(app_config::delete_env_var),
        )
        .route(
            APP_GIT_PATH,
            get(app_config::git_source)
                .put(app_config::set_git_source)
                .delete(app_config::delete_git_source),
        )
        .route(
            APP_GIT_TOKEN_PATH,
            put(app_config::set_git_token).delete(app_config::delete_git_token),
        )
        .route(
            APP_GIT_WEBHOOK_PATH,
            post(app_config::create_git_webhook).delete(app_config::delete_git_webhook),
        )
        .route(APP_LOGS_PATH, get(logs::logs))
        .route(APP_LOG_STREAM_PATH, get(logs::stream))
        .route(GITHUB_HOOK_PATH, post(hooks::github))
        .route(GITLAB_HOOK_PATH, post(hooks::gitlab))
}

/// The host and the panel itself.
fn host_routes() -> Router<App> {
    Router::new()
        .route(HOST_FIREWALL_PATH, post(host::apply_firewall))
        .route(HOST_FIREWALL_CONFIRM_PATH, post(host::confirm_firewall))
        .route(HOST_HARDEN_PATH, post(host::harden))
        .route(HOST_ACME_PATH, get(acme::status).put(acme::agree))
        .route(PANEL_PATH, get(panel_mode::show))
        .route(PANEL_MODE_PATH, put(panel_mode::set))
        .route(PANEL_CONFIRM_PATH, post(panel_mode::confirm))
        .route(
            PANEL_DOMAIN_PATH,
            get(app_config::panel_domain).put(app_config::set_panel_domain),
        )
}

tokio::task_local! {
    /// The deadlines of the request being answered, so that a handler can
    /// push them back once it starts something slow.
    static LEASES: Leases;
}

/// Gives the request being answered at least `lasting` from now. Call it only
/// once the caller is known to be allowed: a request nobody allowed must not
/// hold its connection open.
fn allow(lasting: Duration) {
    // Outside a request there is no deadline to move.
    let _ = LEASES.try_with(|leases| leases.extend(lasting));
}

/// Refuses bodies a request may not carry, limits the time a request may
/// take, and adds the headers every answer carries.
async fn guard(State(timeout): State<Duration>, mut request: Request, next: Next) -> Response {
    let mut response = if refuses_body(request.method(), request.uri(), request.headers()) {
        failure(ErrorCode::PayloadTooLarge)
    } else {
        let started = tokio::time::Instant::now();
        let lease = Lease::new(timeout);
        let connection = request.extensions().get::<Lease>().cloned();
        let leases = Leases {
            connection,
            request: lease.clone(),
        };
        request.extensions_mut().insert(leases.clone());
        tokio::select! {
            response = LEASES.scope(leases, next.run(request)) => response,
            () = lease.expired() => {
                // The handler may have moved the deadline: say how long it was.
                warn!(lasted_ms = started.elapsed().as_millis(), "a request took too long");
                failure(ErrorCode::Unavailable)
            }
        }
    };
    let cacheable = response
        .extensions()
        .get::<crate::web::Cacheable>()
        .is_some();
    let headers = response.headers_mut();
    if !cacheable {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// Whether a `method` request to `uri` with `headers` is refused before
/// it is read: a body on a method that takes none, or a declared length
/// over [`MAX_BODY_BYTES`], over [`MAX_HOOK_BODY_BYTES`] for a `POST` to a
/// webhook receiver, or over [`MAX_UPLOAD_BYTES`] for another `POST` of
/// [`GZIP`] (only the deployments of an app take one, and only from a
/// caller who may deploy). A body sent in chunks is cut off at the limit
/// while it is read ([`Json`], the receivers, the upload).
fn refuses_body(method: &Method, uri: &axum::http::Uri, headers: &HeaderMap) -> bool {
    if ![Method::POST, Method::PUT, Method::PATCH].contains(method) {
        return declares_body(headers);
    }
    let max = if *method == Method::POST && uri.path().starts_with(HOOKS_PREFIX) {
        u64::try_from(MAX_HOOK_BODY_BYTES).unwrap_or(u64::MAX)
    } else if *method == Method::POST && has_type(headers, GZIP) {
        MAX_UPLOAD_BYTES
    } else {
        u64::try_from(MAX_BODY_BYTES).unwrap_or(u64::MAX)
    };
    headers.get_all(CONTENT_LENGTH).iter().any(|length| {
        length
            .to_str()
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .is_none_or(|length| length > max)
    })
}

/// Whether a request says it carries a body. HTTP/1.1 has one only with a
/// `Transfer-Encoding` or a non-zero `Content-Length`.
fn declares_body(headers: &HeaderMap) -> bool {
    headers.contains_key(TRANSFER_ENCODING)
        || headers
            .get_all(CONTENT_LENGTH)
            .iter()
            .any(|length| length.as_bytes() != b"0")
}

/// A JSON body, read up to [`MAX_BODY_BYTES`] and parsed into `T`, whose
/// request types refuse unknown fields. Refused with the answer to send:
/// 415 when it is not sent as `application/json`, 413 when it is larger
/// (or cut short: the client is gone then), and 400 when it does not
/// parse.
pub(crate) struct Json<T>(pub(crate) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = Response;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Response> {
        if !is_json(request.headers()) {
            return Err(failure(ErrorCode::UnsupportedMediaType));
        }
        let bytes = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES)
            .await
            .map_err(|_| failure(ErrorCode::PayloadTooLarge))?;
        serde_json::from_slice(&bytes)
            .map(Self)
            .map_err(|_| failure(ErrorCode::BadRequest))
    }
}

/// Whether `headers` hold exactly one `Content-Type`, and it is
/// `application/json`, with or without parameters.
fn is_json(headers: &HeaderMap) -> bool {
    has_type(headers, JSON)
}

/// Whether `headers` hold exactly one `Content-Type`, and it is `media`,
/// with or without parameters.
pub(crate) fn has_type(headers: &HeaderMap, media: &str) -> bool {
    let mut types = headers.get_all(CONTENT_TYPE).iter();
    let (Some(found), None) = (types.next(), types.next()) else {
        return false;
    };
    let essence = found
        .as_bytes()
        .split(|&byte| byte == b';')
        .next()
        .unwrap_or_default();
    essence.trim_ascii().eq_ignore_ascii_case(media.as_bytes())
}

async fn health(State(app): State<App>) -> Response {
    match app.database.check().await {
        Ok(()) => answer(StatusCode::OK, &Health::OK),
        Err(error) => {
            warn!(%error, "health check: the database cannot be read");
            failure(ErrorCode::Unavailable)
        }
    }
}

async fn version() -> Response {
    answer(
        StatusCode::OK,
        &VersionInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            api: API_VERSION,
            ipc: PROTOCOL_VERSION,
            schema: SCHEMA_VERSION,
        },
    )
}

/// A path that is no route: a page of the web UI (ADR 0054), or, under
/// `/v1` and for anything but a read, not found.
async fn page_or_not_found(method: Method, uri: axum::http::Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    let api = path == "/v1" || path.starts_with("/v1/");
    if !api
        && [Method::GET, Method::HEAD].contains(&method)
        && let Some(page) = crate::web::serve(path, &headers)
    {
        return page;
    }
    failure(ErrorCode::NotFound)
}

/// Refuses on `api.sock` what only a web page sends (ADR 0054). Through an
/// SSH tunnel a browser reaches this socket, and a request without a session
/// may be root's: a name that resolves to this machine (DNS rebinding) or
/// another site's page must not get an answer.
async fn local_only(request: Request, next: Next) -> Response {
    if local_request(request.headers()) {
        next.run(request).await
    } else {
        failure(ErrorCode::Forbidden)
    }
}

/// The names `api.sock` answers to: the CLI's, and those of a tunnel's end.
const LOCAL_NAMES: [&str; 4] = ["rakitra", "localhost", "127.0.0.1", "[::1]"];

/// Whether `Host`, when sent, is a local name, and `Origin`, when sent, is
/// that same place over HTTP.
fn local_request(headers: &HeaderMap) -> bool {
    let text = |name| match headers.get(name) {
        None => Some(None),
        Some(value) => value.to_str().ok().map(Some),
    };
    let (Some(host), Some(origin)) = (
        text(axum::http::header::HOST),
        text(axum::http::header::ORIGIN),
    ) else {
        return false;
    };
    let local = host.is_none_or(|host| LOCAL_NAMES.contains(&without_port(host)));
    let same = origin.is_none_or(|origin| {
        let named = origin.strip_prefix("http://");
        named.is_some() && named == host
    });
    local && same
}

/// `host` without a `:port` at its end.
fn without_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

async fn method_not_allowed() -> Response {
    failure(ErrorCode::MethodNotAllowed)
}

/// The error answer for `code`. A 401 also names the scheme to
/// authenticate with.
fn failure(code: ErrorCode) -> Response {
    let status = StatusCode::from_u16(code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = answer(status, &ErrorBody::new(code));
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(WWW_AUTHENTICATE, HeaderValue::from_static(CHALLENGE));
    }
    response
}

/// The answer to a request turned away for `secs` seconds.
fn throttled(secs: i64) -> Response {
    let mut response = failure(ErrorCode::TooManyRequests);
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(secs));
    response
}

/// The answer to a request without a session to act with.
fn unauthenticated(error: &AuthError) -> Response {
    match error {
        AuthError::Missing | AuthError::Invalid => failure(ErrorCode::Unauthorized),
        AuthError::Ambiguous => failure(ErrorCode::BadRequest),
        AuthError::Csrf => failure(ErrorCode::CsrfFailed),
        AuthError::Database(cause) => {
            error!(error = %cause, "reading a request's session failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// The caller of a request from `peer` with `method` and `headers`, or the
/// answer when it has none.
async fn caller_of(
    app: &App,
    peer: Peer,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Caller, Response> {
    Caller::of(&app.database, peer, method, headers, &app.clock)
        .await
        .map_err(|error| unauthenticated(&error))
}

/// Segment `n` of the path of `uri`, counted from the empty one before
/// the first `/`, as a `T`: the `{id}` of `/v1/<things>/{id}…` is
/// segment 3. A segment that does not parse, percent escapes included,
/// names nothing.
fn path_segment<T: std::str::FromStr>(uri: &axum::http::Uri, n: usize) -> Option<T> {
    uri.path()
        .split('/')
        .nth(n)
        .and_then(|segment| segment.parse().ok())
}

/// The JSON body of `request`, or the answer refusing it.
async fn body<T: DeserializeOwned>(request: Request) -> Result<T, Response> {
    Json::<T>::from_request(request, &())
        .await
        .map(|Json(body)| body)
}

/// The answer to a caller who may not do what it asked.
fn denied(denied: Denied) -> Response {
    failure(match denied {
        Denied::SignInRequired => ErrorCode::Unauthorized,
        Denied::ReauthRequired => ErrorCode::ReauthRequired,
        Denied::Forbidden => ErrorCode::Forbidden,
        Denied::NotFound => ErrorCode::NotFound,
        Denied::Failed => ErrorCode::Internal,
    })
}

/// `body` as JSON with `status`.
fn answer<T: Serialize>(status: StatusCode, body: &T) -> Response {
    match serde_json::to_vec(body) {
        Ok(bytes) => (
            status,
            [(CONTENT_TYPE, HeaderValue::from_static(JSON))],
            bytes,
        )
            .into_response(),
        Err(error) => {
            error!(%error, "serializing an answer failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(CONTENT_TYPE, HeaderValue::from_static(JSON))],
                INTERNAL_BODY,
            )
                .into_response()
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::HashMap;

    use axum::body::to_bytes;
    use axum::http::Uri;
    use serde_json::json;

    use super::*;
    use crate::server::tests::{Answer, exchange, get, settings, start, start_with};

    const TIMEOUT: Duration = Duration::from_secs(10);

    pub(super) fn assert_error(answer: &Answer, code: ErrorCode) {
        assert_eq!(answer.status, code.status(), "{answer:?}");
        assert_eq!(
            answer.json(),
            serde_json::to_value(ErrorBody::new(code)).unwrap()
        );
        assert_hardened(answer);
    }

    pub(super) fn assert_hardened(answer: &Answer) {
        assert_eq!(answer.header("content-type"), Some(JSON), "{answer:?}");
        assert_eq!(
            answer.header("cache-control"),
            Some("no-store"),
            "{answer:?}"
        );
        assert_eq!(
            answer.header("x-content-type-options"),
            Some("nosniff"),
            "{answer:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_handler_can_ask_for_more_time() {
        let lease = crate::server::Lease::new(TIMEOUT);
        let leases = Leases {
            connection: None,
            request: lease.clone(),
        };

        // Outside a request there is nothing to move.
        allow(TIMEOUT * 9);
        LEASES.scope(leases, async { allow(TIMEOUT * 6) }).await;

        let early = tokio::time::timeout(TIMEOUT * 3, lease.expired()).await;
        assert!(early.is_err());
        lease.expired().await;
    }

    #[tokio::test]
    async fn the_routes_given_are_the_ones_told() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let routes = RoutesChanged::default();
        let told = routes.subscribe();
        let app = App::with_test_key(database.clone())
            .unwrap()
            .with_routes(routes);

        app.routes.notify();

        assert!(told.has_changed().unwrap());
        database.close().await.unwrap();
    }

    #[tokio::test]
    async fn health_is_ok_while_the_database_reads() {
        let running = start(settings(), TIMEOUT);

        let answer = get(&running.path, HEALTH_PATH).await;

        assert_eq!(answer.status, 200);
        assert_eq!(answer.json(), json!({"status": "ok"}));
        assert_hardened(&answer);
        running.stop().await;
    }

    #[tokio::test]
    async fn health_is_unavailable_once_the_database_is_closed() {
        let log = rakitra_testkit::log::capture();
        let running = start(settings(), TIMEOUT);
        running.database.clone().close().await.unwrap();

        let answer = get(&running.path, HEALTH_PATH).await;

        assert_error(&answer, ErrorCode::Unavailable);
        // The reason goes to the log only, never to the client.
        let text = log.text();
        assert!(
            text.contains("health check: the database cannot be read error=the database is closed"),
            "{text}"
        );
        assert!(!answer.body.contains("closed"), "{}", answer.body);
        running.stop().await;
    }

    #[tokio::test]
    async fn version_names_the_release_and_every_protocol() {
        let running = start(settings(), TIMEOUT);

        let answer = get(&running.path, VERSION_PATH).await;

        assert_eq!(answer.status, 200);
        assert_eq!(
            answer.json(),
            json!({
                "version": env!("CARGO_PKG_VERSION"),
                "api": 1,
                "ipc": 21,
                "schema": 36,
            })
        );
        assert_hardened(&answer);
        running.stop().await;
    }

    #[tokio::test]
    async fn every_documented_operation_has_a_route() {
        let running = start(settings(), TIMEOUT);
        let document = serde_json::to_value(rakitra_api::openapi()).unwrap();
        let mut seen = 0;

        for (path, item) in document["paths"].as_object().unwrap() {
            for method in item.as_object().unwrap().keys() {
                let method = method.to_ascii_uppercase();
                let request = format!(
                    "{method} {path} HTTP/1.1\r\nHost: rakitra\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
                );
                let request = if method == "POST" {
                    request
                } else {
                    format!("{method} {path} HTTP/1.1\r\nHost: rakitra\r\n\r\n")
                };
                let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
                assert!(
                    ![404, 405].contains(&answer.status),
                    "{method} {path}: {answer:?}"
                );
                seen += 1;
            }
        }
        assert_eq!(seen, 156);
        for path in [HEALTH_PATH, VERSION_PATH] {
            assert_eq!(get(&running.path, path).await.status, 200, "{path}");
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn unknown_paths_are_not_found() {
        let running = start(settings(), TIMEOUT);

        for path in [
            "/v1",
            "/v1/",
            "/v1/health/",
            "/v1/health/../version",
            "/v1/%68ealth",
            "/v1//health",
        ] {
            assert_error(&get(&running.path, path).await, ErrorCode::NotFound);
        }
        // Outside `/v1` a read is a page of the web UI (ADR 0054).
        for path in ["/", "/V1/HEALTH", "/v2/health"] {
            let post =
                format!("POST {path} HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 0\r\n\r\n");
            let answer = exchange(&running.path, post.as_bytes()).await.unwrap();
            assert_error(&answer, ErrorCode::NotFound);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn head_answers_like_get_without_a_body() {
        let running = start(settings(), TIMEOUT);

        for path in [HEALTH_PATH, VERSION_PATH] {
            let request = format!("HEAD {path} HTTP/1.1\r\nHost: rakitra\r\n\r\n");
            let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
            assert_eq!(answer.status, 200, "{path}");
            assert_eq!(answer.body, "", "{path}");
            assert_hardened(&answer);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn a_query_string_does_not_change_the_route() {
        let running = start(settings(), TIMEOUT);

        let answer = get(&running.path, "/v1/version?format=xml").await;

        assert_eq!(answer.status, 200);
        running.stop().await;
    }

    #[tokio::test]
    async fn other_methods_are_not_allowed() {
        let running = start(settings(), TIMEOUT);

        for (method, path) in [
            ("POST", HEALTH_PATH),
            ("PUT", HEALTH_PATH),
            ("DELETE", HEALTH_PATH),
            ("PATCH", VERSION_PATH),
            ("OPTIONS", HEALTH_PATH),
            ("PUT", SESSION_PATH),
            ("PATCH", SESSION_PATH),
            ("GET", REAUTH_PATH),
            ("DELETE", REAUTH_PATH),
        ] {
            let request = format!("{method} {path} HTTP/1.1\r\nHost: rakitra\r\n\r\n");
            let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
            assert_error(&answer, ErrorCode::MethodNotAllowed);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn bodies_where_none_is_taken_are_refused_unread() {
        let running = start(settings(), TIMEOUT);

        for request in [
            "GET /v1/version HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 2\r\n\r\n{}",
            "DELETE /v1/session HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 2\r\n\r\n{}",
            "HEAD /v1/health HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 2\r\n\r\n{}",
            "GET /nowhere HTTP/1.1\r\nHost: rakitra\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "POST /v1/session HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 65537\r\n\r\n",
        ] {
            let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
            assert_eq!(answer.status, 413, "{request}: {answer:?}");
        }
        // A method that takes a body goes on to its route.
        let post = "POST /v1/health HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 5\r\n\r\nhello";
        let answer = exchange(&running.path, post.as_bytes()).await.unwrap();
        assert_error(&answer, ErrorCode::MethodNotAllowed);
        running.stop().await;
    }

    #[tokio::test]
    async fn malformed_requests_get_no_route() {
        let log = rakitra_testkit::log::capture();
        let running = start(settings(), TIMEOUT);

        for request in [
            &b"NOT HTTP\r\n\r\n"[..],
            b"GET /v1/health HTTP/9.9\r\n\r\n",
            b"GET /v1/health HTTP/1.1\r\nHost: rakitra\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
            b"\x00\xff\r\n\r\n",
        ] {
            let answer = exchange(&running.path, request).await;
            // hyper answers 400 or closes; nothing reaches a route.
            assert!(
                answer.as_ref().is_none_or(|answer| answer.status == 400),
                "{request:?}: {answer:?}"
            );
        }
        let text = log.text();
        assert!(text.contains("a connection ended with an error"), "{text}");
        running.stop().await;
    }

    #[tokio::test]
    async fn a_route_that_takes_too_long_is_unavailable() {
        let running = start_with(settings(), |_| {
            Router::new()
                .route(
                    "/stuck",
                    axum::routing::get(std::future::pending::<Response>),
                )
                .layer(middleware::from_fn_with_state(
                    Duration::from_millis(10),
                    guard,
                ))
        });

        let answer = get(&running.path, "/stuck").await;

        assert_error(&answer, ErrorCode::Unavailable);
        running.stop().await;
    }

    #[test]
    fn internal_body_is_the_internal_error_answer() {
        let expected = serde_json::to_string(&ErrorBody::new(ErrorCode::Internal)).unwrap();

        assert_eq!(INTERNAL_BODY, expected);
    }

    #[tokio::test]
    async fn an_answer_that_does_not_serialize_becomes_an_internal_error() {
        let log = rakitra_testkit::log::capture();
        // JSON object keys must be strings; a tuple key cannot be written.
        let unwritable = HashMap::from([((1_u8, 2_u8), 3_u8)]);

        let response = answer(StatusCode::OK, &unwritable);

        let text = log.text();
        assert!(
            text.contains("ERROR")
                && text.contains("serializing an answer failed error=key must be a string"),
            "{text}"
        );
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()[CONTENT_TYPE], JSON);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, INTERNAL_BODY.as_bytes());
    }

    #[test]
    fn every_error_code_has_a_valid_status_and_401s_name_the_scheme() {
        for code in ErrorCode::ALL {
            let response = failure(code);
            assert_eq!(response.status().as_u16(), code.status(), "{code:?}");
            let challenge = response.headers().get(WWW_AUTHENTICATE);
            if code.status() == 401 {
                assert_eq!(challenge.unwrap(), r#"Bearer realm="rakitra""#, "{code:?}");
            } else {
                assert_eq!(challenge, None, "{code:?}");
            }
        }
    }

    #[test]
    fn a_throttled_answer_says_when_to_try_again() {
        let response = throttled(7);

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[RETRY_AFTER], "7");
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn only_methods_that_take_a_body_may_declare_one_up_to_the_limit() {
        let none = headers(&[]);
        let small = headers(&[("content-length", "65536")]);
        let large = headers(&[("content-length", "65537")]);
        let chunked = headers(&[("transfer-encoding", "chunked")]);
        let odd = headers(&[("content-length", "five")]);
        let api = Uri::from_static("/v1/users");

        for method in [Method::POST, Method::PUT, Method::PATCH] {
            assert!(!refuses_body(&method, &api, &none), "{method}");
            assert!(!refuses_body(&method, &api, &small), "{method}");
            assert!(!refuses_body(&method, &api, &chunked), "{method}");
            assert!(refuses_body(&method, &api, &large), "{method}");
            assert!(refuses_body(&method, &api, &odd), "{method}");
        }
        for method in [Method::GET, Method::HEAD, Method::DELETE, Method::OPTIONS] {
            assert!(!refuses_body(&method, &api, &none), "{method}");
            assert!(refuses_body(&method, &api, &small), "{method}");
            assert!(refuses_body(&method, &api, &chunked), "{method}");
        }
        assert_eq!(MAX_BODY_BYTES, 65_536);
    }

    #[test]
    fn only_a_post_of_gzip_may_declare_an_upload_up_to_its_limit() {
        let at = headers(&[
            ("content-type", "application/gzip"),
            ("content-length", "536870912"),
        ]);
        let over = headers(&[
            ("content-type", "application/gzip"),
            ("content-length", "536870913"),
        ]);
        let json = headers(&[
            ("content-type", "application/json"),
            ("content-length", "536870912"),
        ]);
        let twice = headers(&[
            ("content-type", "application/gzip"),
            ("content-type", "application/gzip"),
            ("content-length", "536870912"),
        ]);
        let huge = headers(&[
            ("content-type", "application/gzip"),
            ("content-length", "99999999999999999999999"),
        ]);
        let api = Uri::from_static("/v1/apps/x/deployments");

        assert!(!refuses_body(&Method::POST, &api, &at));
        assert!(refuses_body(&Method::POST, &api, &over));
        assert!(refuses_body(&Method::POST, &api, &json));
        assert!(refuses_body(&Method::POST, &api, &twice));
        assert!(refuses_body(&Method::POST, &api, &huge));
        for method in [Method::PUT, Method::PATCH, Method::GET, Method::DELETE] {
            assert!(refuses_body(&method, &api, &at), "{method}");
        }
        assert_eq!(MAX_UPLOAD_BYTES, 512 * 1024 * 1024);
    }

    #[test]
    fn only_a_post_to_a_webhook_receiver_may_declare_up_to_one_mib() {
        let at = headers(&[("content-length", "1048576")]);
        let over = headers(&[("content-length", "1048577")]);
        let gzip = headers(&[
            ("content-type", "application/gzip"),
            ("content-length", "1048577"),
        ]);
        let chunked = headers(&[("transfer-encoding", "chunked")]);
        let hooks = [
            Uri::from_static("/v1/hooks/x/github"),
            Uri::from_static("/v1/hooks/x/gitlab"),
            Uri::from_static("/v1/hooks/"),
        ];

        for hook in &hooks {
            assert!(!refuses_body(&Method::POST, hook, &at), "{hook}");
            assert!(!refuses_body(&Method::POST, hook, &chunked), "{hook}");
            assert!(refuses_body(&Method::POST, hook, &over), "{hook}");
            // A receiver never takes an upload's limit.
            assert!(refuses_body(&Method::POST, hook, &gzip), "{hook}");
            for method in [Method::PUT, Method::PATCH] {
                assert!(refuses_body(&method, hook, &at), "{method} {hook}");
            }
            assert!(refuses_body(&Method::GET, hook, &chunked), "{hook}");
        }
        for other in [
            "/v1/hooks",
            "/v1/hookss/x/github",
            "/v2/hooks/x/github",
            "/v1/users",
        ] {
            let other = Uri::from_static(other);
            assert!(refuses_body(&Method::POST, &other, &at), "{other}");
        }
        assert!(GITHUB_HOOK_PATH.starts_with(HOOKS_PREFIX));
        assert!(GITLAB_HOOK_PATH.starts_with(HOOKS_PREFIX));
        assert_eq!(MAX_HOOK_BODY_BYTES, 1024 * 1024);
    }

    #[test]
    fn a_content_type_is_one_media_type_whatever_its_case_and_parameters() {
        assert!(has_type(
            &headers(&[("content-type", "Application/GZIP")]),
            GZIP
        ));
        assert!(has_type(
            &headers(&[("content-type", "application/gzip; x=y")]),
            GZIP
        ));
        assert!(!has_type(
            &headers(&[("content-type", "application/x-gzip")]),
            GZIP
        ));
        assert!(!has_type(
            &headers(&[("content-type", "application/json")]),
            GZIP
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_may_take_longer_once_it_extends_its_lease() {
        let running = start_with(settings(), |_| {
            Router::new()
                .route(
                    "/long",
                    axum::routing::get(
                        |axum::Extension(leases): axum::Extension<Leases>| async move {
                            assert!(leases.connection.is_some());
                            leases.extend(Duration::from_secs(5));
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            "done"
                        },
                    ),
                )
                .route(
                    "/short",
                    axum::routing::get(|| async {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        "done"
                    }),
                )
                .layer(middleware::from_fn_with_state(
                    Duration::from_millis(50),
                    guard,
                ))
        });

        let long = get(&running.path, "/long").await;
        let short = get(&running.path, "/short").await;

        assert_eq!(long.status, 200);
        assert_eq!(long.body, "done");
        assert_error(&short, ErrorCode::Unavailable);
        running.stop().await;
    }

    #[test]
    fn only_one_application_json_content_type_is_json() {
        for yes in [
            "application/json",
            "APPLICATION/JSON",
            "application/json; charset=utf-8",
            " application/json ;x=y",
        ] {
            assert!(is_json(&headers(&[("content-type", yes)])), "{yes}");
        }
        for no in [
            "",
            "text/json",
            "application/json5",
            "application/jsonx; a=b",
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=application/json",
        ] {
            assert!(!is_json(&headers(&[("content-type", no)])), "{no}");
        }
        assert!(!is_json(&headers(&[])));
        assert!(!is_json(&headers(&[
            ("content-type", "application/json"),
            ("content-type", "application/json"),
        ])));
    }

    #[test]
    fn only_a_transfer_encoding_or_a_non_zero_length_declares_a_body() {
        assert!(!declares_body(&headers(&[])));
        assert!(!declares_body(&headers(&[("content-length", "0")])));
        assert!(!declares_body(&headers(&[(
            "content-type",
            "application/json"
        )])));
        assert!(declares_body(&headers(&[("content-length", "1")])));
        assert!(declares_body(&headers(&[("content-length", "00")])));
        assert!(declares_body(&headers(&[("transfer-encoding", "chunked")])));
        assert!(declares_body(&headers(&[(
            "transfer-encoding",
            "identity"
        )])));
        assert!(declares_body(&headers(&[
            ("content-length", "0"),
            ("content-length", "5")
        ])));
    }

    #[test]
    fn api_sock_answers_to_local_names_only() {
        use axum::http::header::{HOST, ORIGIN};
        let with = |host: &str, origin: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert(HOST, HeaderValue::from_str(host).unwrap());
            if let Some(origin) = origin {
                headers.insert(ORIGIN, HeaderValue::from_str(origin).unwrap());
            }
            local_request(&headers)
        };
        assert!(local_request(&HeaderMap::new()));
        for host in [
            "rakitra",
            "localhost:8080",
            "127.0.0.1:1",
            "[::1]:8080",
            "[::1]",
        ] {
            assert!(with(host, None), "{host}");
        }
        for host in [
            "evil.example",
            "localhost.evil.example",
            "localhost:x",
            "",
            "127.0.0.2",
        ] {
            assert!(!with(host, None), "{host}");
        }
        assert!(with("localhost:8080", Some("http://localhost:8080")));
        for origin in [
            "http://evil.example",
            "http://localhost:9",
            "https://localhost:8080",
            "null",
        ] {
            assert!(!with("localhost:8080", Some(origin)), "{origin}");
        }
    }

    /// The status `api.sock` answers to `request_line` with `headers`.
    async fn status_of(
        f: &super::session::tests::Fixture,
        request_line: &str,
        headers: &str,
    ) -> u16 {
        let raw = format!("{request_line} HTTP/1.1\r\n{headers}\r\n");
        f.raw(raw.as_bytes()).await.status
    }

    #[tokio::test]
    async fn only_a_local_name_and_its_own_origin_are_answered() {
        let f = super::session::tests::fixture().await;

        for headers in [
            "",
            "Host: rakitra\r\n",
            "Host: localhost:8443\r\n",
            "Host: [::1]:80\r\nOrigin: http://[::1]:80\r\n",
        ] {
            let status = status_of(&f, "GET /v1/version", headers).await;
            assert_eq!(status, 200, "{headers:?}");
        }
        for headers in [
            "Host: example.com\r\n",
            "Host: localhost:web\r\n",
            "Host: localhost:\r\n",
            "Host: rakitra\r\nOrigin: http://example.com\r\n",
            "Host: rakitra\r\nOrigin: https://rakitra\r\n",
            "Origin: http://rakitra\r\n",
            "Host: caf\u{e9}\r\n",
            "Host: rakitra\r\nOrigin: http://caf\u{e9}\r\n",
        ] {
            let status = status_of(&f, "GET /v1/version", headers).await;
            assert_eq!(status, 403, "{headers:?}");
        }
    }

    #[tokio::test]
    async fn a_path_that_is_no_route_is_a_page_only_to_a_read_outside_the_api() {
        let f = super::session::tests::fixture().await;

        for line in [
            "GET /v1",
            "GET /v1/nothing",
            "POST /projects",
            "GET /_app/gone.js",
            "HEAD /_app/gone.js",
        ] {
            assert_eq!(status_of(&f, line, "").await, 404, "{line}");
        }
        // The index of the web UI, or nothing in a build without one.
        let status = status_of(&f, "GET /projects", "").await;
        assert!([200, 404].contains(&status), "{status}");
    }
}
