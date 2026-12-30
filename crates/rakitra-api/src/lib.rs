//! Types of rakitrad's HTTP API and the `OpenAPI` document that describes them
//! (ADR 0004).
//!
//! - Every path starts with the API version, `/v1`.
//! - Bodies are JSON, sent with `Content-Type: application/json`. A failed
//!   request answers [`ErrorBody`], whose message is fixed per [`ErrorCode`]
//!   and never carries internal details.
//! - Response types do not reject unknown fields, so a client keeps working
//!   when a later `v1` server adds one. Request types do: a field the
//!   server does not know is an error, not something silently ignored.
//! - Enums in answers may gain values within `v1`. A client reads a value
//!   it does not know as `Unknown` and goes by the HTTP status; the server
//!   never sends `Unknown`, and the `OpenAPI` document does not list it.
//! - Passwords, codes and tokens are [`Secret`]s, whose `Debug` hides them.
//!
//! [`openapi`] builds the document: the schemas are derived from these
//! types, the paths are listed by hand. Tests check the schemas against what
//! the types serialize to, and `docs/api/openapi.json` against [`openapi`].

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

mod app_config;
mod audit;
mod backups;
mod connections;
mod databases;
mod deployments;
mod dns;
mod hooks;
mod host;
mod logs;
mod members;
mod panel;
mod passkeys;
mod server_management;
mod servers;
mod tokens;
mod usage;
mod workloads;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::header::HeaderBuilder;
use utoipa::openapi::path::{
    HttpMethod, Operation, OperationBuilder, ParameterBuilder, ParameterIn, PathItem,
    PathItemBuilder,
};
use utoipa::openapi::request_body::RequestBodyBuilder;
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::security::{
    ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityRequirement, SecurityScheme,
};
use utoipa::openapi::{
    ContentBuilder, InfoBuilder, LicenseBuilder, OpenApi, PathsBuilder, Ref, Required,
    ResponseBuilder, Responses, ResponsesBuilder,
};

pub use app_config::{
    APP_DOMAINS_PATH, APP_ENV_PATH, APP_ENV_VAR_PATH, APP_GIT_PATH, APP_GIT_TOKEN_PATH,
    APP_GIT_WEBHOOK_PATH, CertificateInfo, CertificateState, DOMAIN_PATH, DOMAIN_RENEW_PATH,
    DomainInfo, Domains, EnvValue, EnvValueRequest, EnvVarInfo, EnvVars, GitSourceInfo,
    GitSourceRequest, GitTokenRequest, GitWebhookSecret, NewDomainRequest,
};
pub use audit::{AUDIT_PATH, AuditEventInfo, AuditEvents, DEFAULT_AUDIT_LIMIT, MAX_AUDIT_LIMIT};
pub use backups::{
    BACKUP_SCHEDULE_PATH, BACKUP_STORAGE_PATH, BACKUPS_PATH, BackupInfo, BackupScheduleInfo,
    BackupStorage, BackupStorageInfo, Backups, DATABASE_BACKUP_SCHEDULE_PATH,
    DATABASE_BACKUPS_PATH, DATABASE_RESTORE_PATH, DatabaseBackups, OwnBackupSchedule, RestoreInfo,
    RestoreRequest, SetBackupStorageRequest,
};
pub use connections::{
    APP_CONNECTION_PATH, APP_CONNECTIONS_PATH, APP_STRICT_PATH, AppNetworkInfo, ConnectionInfo,
    NewConnectionRequest, StrictRequest,
};
pub use databases::{
    AttachDatabaseRequest, AttachedApp, DATABASE_APP_PATH, DATABASE_APPS_PATH, DATABASE_PATH,
    DATABASES_PATH, DEFAULT_DATABASE_ENV, DatabaseInfo, Databases, ENVIRONMENT_DATABASES_PATH,
    NewDatabaseRequest,
};
pub use deployments::{
    APP_DEPLOYMENTS_PATH, APP_RELEASES_PATH, DEFAULT_DEPLOYMENT_LIMIT, DEPLOYMENT_PATH,
    DeploymentFailure, DeploymentInfo, DeploymentKind, DeploymentState, Deployments, GZIP,
    MAX_DEPLOYMENT_LIMIT, MAX_UPLOAD_BYTES, NewDeploymentRequest, ProgramPlace, ReleaseInfo,
    Releases,
};
pub use dns::{
    DNS_PROVIDER_PATH, DNS_PROVIDERS_PATH, DnsProviderInfo, DnsProviders, NewDnsProviderRequest,
};
pub use hooks::{GITHUB_HOOK_PATH, GITLAB_HOOK_PATH, MAX_HOOK_BODY_BYTES};
pub use host::{
    ACME_TERMS_URL, AcmeCaName, AcmeRequest, AcmeStatus, FirewallRequest, HOST_ACME_PATH,
    HOST_FIREWALL_CONFIRM_PATH, HOST_FIREWALL_PATH, HOST_HARDEN_PATH, HardenRequest, HardenStep,
};
pub use logs::{
    APP_LOG_STREAM_PATH, APP_LOGS_PATH, DEFAULT_LOG_LINES, EVENT_STREAM, LogEntryInfo, Logs,
    MAX_LOG_LINES, MAX_LOG_STREAM_SECS, MAX_LOG_STREAMS,
};
pub use members::{
    ENVIRONMENT_GRANT_PATH, ENVIRONMENT_GRANTS_PATH, GrantInfo, GrantRole, Grants,
    PROJECT_GRANT_PATH, PROJECT_GRANTS_PATH, SetGrantRequest,
};
pub use panel::{
    PANEL_CONFIRM_PATH, PANEL_DOMAIN_PATH, PANEL_MODE_PATH, PANEL_PATH, PanelDomain,
    PanelDomainRequest, PanelMode, PanelModeRequest, PanelPending, PanelStatus,
};
pub use passkeys::{
    ACCOUNT_PASSKEY_CHALLENGE_PATH, ACCOUNT_PASSKEY_PATH, ACCOUNT_PASSKEYS_PATH, CreatedPasskey,
    NewPasskeyRequest, PASSKEY_CHALLENGE_PATH, PASSKEY_REAUTH_PATH, PASSKEY_SIGN_IN_PATH,
    PasskeyAssertion, PasskeyChallenge, PasskeyInfo, PasskeySignInRequest, Passkeys,
};
pub use server_management::{
    ContainerActionName, ContainerActionRequest, ContainerInfo, ContainerLogEntry, ContainerLogs,
    ContainerUsageInfo, CreatedResource, CreatedStack, InventoryEntry, InventoryList,
    ManagementInfo, ManagementLevelName, ManagementRequest, NewContainerEnv, NewContainerPort,
    NewContainerVolume, NewServerContainer, NewServerPod, NewServerStack, RegistryLoginRequest,
    SERVER_CONFIG_PATH, SERVER_CONFIGS_PATH, SERVER_CONTAINER_ACTIONS_PATH,
    SERVER_CONTAINER_LOGS_PATH, SERVER_CONTAINER_PATH, SERVER_CONTAINER_TERMINAL_PATH,
    SERVER_CONTAINER_USAGE_PATH, SERVER_CONTAINERS_PATH, SERVER_IMAGE_BUILD_PATH,
    SERVER_IMAGE_PRUNE_PATH, SERVER_IMAGE_PULL_PATH, SERVER_IMAGE_PUSH_PATH,
    SERVER_IMAGE_REMOVE_PATH, SERVER_IMAGE_TAG_PATH, SERVER_INVENTORY_PATH, SERVER_MANAGEMENT_PATH,
    SERVER_NETWORK_CREATE_PATH, SERVER_NETWORK_PRUNE_PATH, SERVER_NETWORK_REMOVE_PATH,
    SERVER_POD_ACTIONS_PATH, SERVER_POD_PATH, SERVER_PODS_PATH, SERVER_REGISTRIES_PATH,
    SERVER_REGISTRY_PATH, SERVER_SECRET_PATH, SERVER_SECRETS_PATH, SERVER_SERVICE_ACTIONS_PATH,
    SERVER_SERVICE_LOGS_PATH, SERVER_SERVICES_PATH, SERVER_STACKS_PATH, SERVER_VOLUME_CREATE_PATH,
    SERVER_VOLUME_PRUNE_PATH, SERVER_VOLUME_REMOVE_PATH, ServerConfigValue,
    ServerImageBuildRequest, ServerImageRequest, ServerImageTagRequest, ServerItemList,
    ServerItemSummary, ServerItemValueRequest, ServerNetworkRemoveRequest, ServerNetworkRequest,
    ServerRegistries, ServerVolumeRequest, ServiceActionName, ServiceActionRequest, ServiceEntry,
    ServiceList,
};
pub use servers::{
    AGENT_JOIN_PATH, JoinRequest, JoinResponse, NewServerRequest, SERVER_PATH, WorkerInvite,
};
pub use tokens::{
    ACCOUNT_TOKEN_PATH, ACCOUNT_TOKENS_PATH, ApiTokenInfo, ApiTokens, CreatedApiToken,
    NewApiTokenRequest, TokenAccess,
};
pub use usage::{
    APP_USAGE_PATH, AppUsageInfo, BuildLogChunk, DEPLOYMENT_BUILD_LOG_PATH, SERVER_USAGE_PATH,
    ServerUsage,
};
pub use workloads::{
    APP_CONTAINER_PATH, APP_PATH, APPS_PATH, AppContainer, AppInfo, AppListing, AppListings, Apps,
    ContainerOptionsRequest, ENVIRONMENT_APPS_PATH, ENVIRONMENT_PATH, EnvironmentInfo,
    Environments, NewAppRequest, NewContainer, NewEnvironmentRequest, NewProjectRequest,
    PROJECT_ENVIRONMENTS_PATH, PROJECT_PATH, PROJECTS_PATH, ProjectInfo, Projects, SERVERS_PATH,
    ServerInfo, ServerRole, Servers,
};

/// The major version of the API, the `1` in `/v1`.
pub const API_VERSION: u32 = 1;

/// `GET`: whether rakitrad is up and its database readable ([`Health`]).
pub const HEALTH_PATH: &str = "/v1/health";

/// `GET`: the versions this rakitrad speaks ([`VersionInfo`]).
pub const VERSION_PATH: &str = "/v1/version";

/// The request's own session: `POST` signs in ([`SignInRequest`]), `GET`
/// reads it ([`CurrentSession`]), `DELETE` signs out.
pub const SESSION_PATH: &str = "/v1/session";

/// `POST`: re-authenticates the request's session for sudo mode
/// ([`ReauthRequest`]).
pub const REAUTH_PATH: &str = "/v1/session/reauth";

/// `GET`: the caller's own sessions ([`Sessions`]).
pub const ACCOUNT_SESSIONS_PATH: &str = "/v1/account/sessions";

/// `DELETE`: revokes one of the caller's own sessions, by its id.
pub const ACCOUNT_SESSION_PATH: &str = "/v1/account/sessions/{id}";

/// `PUT`: sets the caller's own password ([`NewPasswordRequest`]). Sudo
/// mode.
pub const PASSWORD_PATH: &str = "/v1/account/password";

/// The caller's own TOTP, in sudo mode: `POST` starts enrolling
/// ([`TotpEnrollment`]), `PUT` confirms it with a code
/// ([`TotpConfirmation`]) and answers new [`RecoveryCodes`], `DELETE`
/// removes it.
pub const TOTP_PATH: &str = "/v1/account/totp";

/// `POST`: replaces the caller's own recovery codes ([`RecoveryCodes`]).
/// Sudo mode.
pub const RECOVERY_CODES_PATH: &str = "/v1/account/recovery-codes";

/// List users (`GET`), or create one (`POST`): the first owner, by root
/// without a session while there is no user, or any other, by an owner.
pub const USERS_PATH: &str = "/v1/users";

/// Delete a user (`DELETE`).
pub const USER_PATH: &str = "/v1/users/{id}";

/// Reset a user's password (`PUT`), revoking every session of theirs.
pub const USER_PASSWORD_PATH: &str = "/v1/users/{id}/password";

/// Remove a user's TOTP and recovery codes (`DELETE`), revoking every
/// session of theirs.
pub const USER_SECOND_FACTOR_PATH: &str = "/v1/users/{id}/second-factor";

/// Revoke every session of a user (`DELETE`).
pub const USER_SESSIONS_PATH: &str = "/v1/users/{id}/sessions";

/// Every path of the API, in the order of the `OpenAPI` document: sorted.
pub const PATHS: &[&str] = &[
    ACCOUNT_PASSKEYS_PATH,
    ACCOUNT_PASSKEY_CHALLENGE_PATH,
    ACCOUNT_PASSKEY_PATH,
    PASSWORD_PATH,
    RECOVERY_CODES_PATH,
    ACCOUNT_SESSIONS_PATH,
    ACCOUNT_SESSION_PATH,
    ACCOUNT_TOKENS_PATH,
    ACCOUNT_TOKEN_PATH,
    TOTP_PATH,
    AGENT_JOIN_PATH,
    APPS_PATH,
    APP_PATH,
    APP_CONNECTIONS_PATH,
    APP_CONNECTION_PATH,
    APP_CONTAINER_PATH,
    APP_DEPLOYMENTS_PATH,
    APP_DOMAINS_PATH,
    APP_ENV_PATH,
    APP_ENV_VAR_PATH,
    APP_GIT_PATH,
    APP_GIT_TOKEN_PATH,
    APP_GIT_WEBHOOK_PATH,
    APP_LOGS_PATH,
    APP_LOG_STREAM_PATH,
    APP_RELEASES_PATH,
    APP_STRICT_PATH,
    APP_USAGE_PATH,
    AUDIT_PATH,
    BACKUP_SCHEDULE_PATH,
    BACKUP_STORAGE_PATH,
    BACKUPS_PATH,
    DATABASES_PATH,
    DATABASE_PATH,
    DATABASE_APPS_PATH,
    DATABASE_APP_PATH,
    DATABASE_BACKUP_SCHEDULE_PATH,
    DATABASE_BACKUPS_PATH,
    DATABASE_RESTORE_PATH,
    DEPLOYMENT_PATH,
    DEPLOYMENT_BUILD_LOG_PATH,
    DNS_PROVIDERS_PATH,
    DNS_PROVIDER_PATH,
    DOMAIN_PATH,
    DOMAIN_RENEW_PATH,
    ENVIRONMENT_PATH,
    ENVIRONMENT_APPS_PATH,
    ENVIRONMENT_DATABASES_PATH,
    ENVIRONMENT_GRANTS_PATH,
    ENVIRONMENT_GRANT_PATH,
    HEALTH_PATH,
    GITHUB_HOOK_PATH,
    GITLAB_HOOK_PATH,
    HOST_ACME_PATH,
    HOST_FIREWALL_PATH,
    HOST_FIREWALL_CONFIRM_PATH,
    HOST_HARDEN_PATH,
    PANEL_PATH,
    PANEL_CONFIRM_PATH,
    PANEL_DOMAIN_PATH,
    PANEL_MODE_PATH,
    PROJECTS_PATH,
    PROJECT_PATH,
    PROJECT_ENVIRONMENTS_PATH,
    PROJECT_GRANTS_PATH,
    PROJECT_GRANT_PATH,
    SERVERS_PATH,
    SERVER_PATH,
    SERVER_CONFIGS_PATH,
    SERVER_CONFIG_PATH,
    SERVER_CONTAINERS_PATH,
    SERVER_CONTAINER_PATH,
    SERVER_CONTAINER_ACTIONS_PATH,
    SERVER_CONTAINER_LOGS_PATH,
    SERVER_CONTAINER_TERMINAL_PATH,
    SERVER_CONTAINER_USAGE_PATH,
    SERVER_IMAGE_BUILD_PATH,
    SERVER_IMAGE_PRUNE_PATH,
    SERVER_IMAGE_PULL_PATH,
    SERVER_IMAGE_PUSH_PATH,
    SERVER_IMAGE_REMOVE_PATH,
    SERVER_IMAGE_TAG_PATH,
    SERVER_INVENTORY_PATH,
    SERVER_MANAGEMENT_PATH,
    SERVER_NETWORK_CREATE_PATH,
    SERVER_NETWORK_PRUNE_PATH,
    SERVER_NETWORK_REMOVE_PATH,
    SERVER_PODS_PATH,
    SERVER_POD_PATH,
    SERVER_POD_ACTIONS_PATH,
    SERVER_REGISTRIES_PATH,
    SERVER_REGISTRY_PATH,
    SERVER_SECRETS_PATH,
    SERVER_SECRET_PATH,
    SERVER_SERVICES_PATH,
    SERVER_SERVICE_ACTIONS_PATH,
    SERVER_SERVICE_LOGS_PATH,
    SERVER_STACKS_PATH,
    SERVER_USAGE_PATH,
    SERVER_VOLUME_CREATE_PATH,
    SERVER_VOLUME_PRUNE_PATH,
    SERVER_VOLUME_REMOVE_PATH,
    SESSION_PATH,
    PASSKEY_SIGN_IN_PATH,
    PASSKEY_CHALLENGE_PATH,
    REAUTH_PATH,
    PASSKEY_REAUTH_PATH,
    USERS_PATH,
    USER_PATH,
    USER_PASSWORD_PATH,
    USER_SECOND_FACTOR_PATH,
    USER_SESSIONS_PATH,
    VERSION_PATH,
];

/// The media type of every body.
pub const JSON: &str = "application/json";

/// The name of the session cookie, for the browser.
pub const SESSION_COOKIE: &str = "__Host-rakitra-session";

/// The answer of `GET /v1/health` when rakitrad is healthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Health {
    /// Always `ok`; an unhealthy rakitrad answers with the error code
    /// `unavailable` instead.
    pub status: HealthStatus,
}

impl Health {
    /// The healthy answer.
    pub const OK: Self = Self {
        status: HealthStatus::Ok,
    };
}

/// The state in a health answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HealthStatus {
    /// rakitrad is serving and its database can be read.
    Ok,
    /// A state this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// The answer of `GET /v1/version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VersionInfo {
    /// The Rakitra release, such as `0.1.0`.
    pub version: String,
    /// The API's major version: the `1` in `/v1`.
    pub api: u32,
    /// The IPC protocol version rakitrad speaks to the other binaries.
    pub ipc: u16,
    /// The database schema version rakitrad migrates to.
    pub schema: u32,
}

/// Text that must not show up in a log: a password, a code or a token.
/// Its `Debug` hides it. It is plain text otherwise, so whoever receives
/// one moves it into their own secret type right away.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
#[schema(value_type = String, format = Password)]
pub struct Secret(String);

impl Secret {
    /// `text` as a secret.
    #[must_use]
    pub const fn new(text: String) -> Self {
        Self(text)
    }

    /// The text, to move into the receiver's secret type.
    #[must_use]
    pub fn expose(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The body of `POST /v1/session`: signing in.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SignInRequest {
    /// The username.
    pub username: String,
    /// The password.
    pub password: Secret,
    /// For an account with TOTP: a code from the authenticator app or a
    /// recovery code. Without it, a right password answers
    /// `second_factor_required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_factor: Option<SecondFactor>,
    /// How the client keeps the session.
    pub transport: Transport,
}

/// The body of `POST /v1/session/reauth`: proving the password again for
/// sudo mode.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReauthRequest {
    /// The password.
    pub password: Secret,
    /// For an account with a second factor, as when signing in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_factor: Option<SecondFactor>,
}

/// The second factor of a sign-in: one of the three.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecondFactor {
    /// A code from the authenticator app.
    Totp(Secret),
    /// One of the account's recovery codes; each works once.
    RecoveryCode(Secret),
    /// A passkey's answer to a challenge from
    /// [`PASSKEY_CHALLENGE_PATH`].
    Passkey(PasskeyAssertion),
}

/// How a client keeps its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// The token comes in the answer, and the client sends it as
    /// `Authorization: Bearer`. For the CLI and other programs.
    Bearer,
    /// The token comes only in a `Set-Cookie` the page's scripts cannot
    /// read; the answer carries the CSRF token to send in `X-CSRF-Token`
    /// with every request that may change something. For the browser.
    Cookie,
}

/// The answer of a sign-in or a re-authentication: the session, under a
/// new token.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SignedIn {
    /// The session.
    pub session: SessionInfo,
    /// With the bearer transport, the session's token: shown this once.
    /// `null` with the cookie transport.
    #[schema(required = true)]
    pub token: Option<Secret>,
    /// With the cookie transport, the CSRF token. `null` with the bearer
    /// transport, which needs none.
    #[schema(required = true)]
    pub csrf_token: Option<Secret>,
}

/// The answer of `GET /v1/session`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CurrentSession {
    /// The session.
    pub session: SessionInfo,
    /// For a session in the cookie, its CSRF token again, for a page that
    /// was reloaded; `null` for a bearer session.
    #[schema(required = true)]
    pub csrf_token: Option<Secret>,
}

/// The answer of `GET /v1/account/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Sessions {
    /// The id of the session the request came with.
    pub current: String,
    /// Every session of the caller's that is still good, the one used last
    /// first.
    pub sessions: Vec<SessionInfo>,
}

/// The answer of `GET /v1/users`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Users {
    /// Every user, by username.
    pub users: Vec<UserInfo>,
}

/// The body of `POST /v1/users`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewUserRequest {
    /// The name to sign in with: 1 to 32 lowercase letters, digits and
    /// single hyphens, starting with a letter and not ending with a hyphen.
    /// `root` and `rakitrad` are kept for Rakitra.
    pub username: String,
    /// The password, by the rules of [`NewPasswordRequest`].
    pub password: Secret,
    /// What the user may do: `member` when left out. The first user is
    /// always an `owner`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
}

/// The body of `PUT /v1/account/password`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPasswordRequest {
    /// The new password: 12 characters or more, at most 1024 bytes once
    /// normalized, without control, unassigned or private-use characters.
    pub password: Secret,
}

/// The answer of `POST /v1/account/totp`: a secret waiting to be confirmed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TotpEnrollment {
    /// The `otpauth://` URI to show as a QR code, or to type its `secret`
    /// into an authenticator app. Shown this once.
    pub otpauth_uri: Secret,
    /// When the secret is forgotten unless confirmed, in Unix
    /// milliseconds.
    pub expires_at_unix_ms: i64,
}

/// The body of `PUT /v1/account/totp`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TotpConfirmation {
    /// A code the authenticator app shows for the new secret.
    pub code: Secret,
}

/// New recovery codes, shown this once. Each signs in once, in place of a
/// TOTP code.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RecoveryCodes {
    /// The codes, as `XXXX-XXXX-XXXX-XXXX`.
    pub codes: Vec<Secret>,
}

/// A session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SessionInfo {
    /// Its id.
    pub id: String,
    /// Whose it is.
    pub user: UserInfo,
    /// When it began, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it was last used, to within a minute, in Unix milliseconds.
    pub last_seen_at_unix_ms: i64,
    /// When it ends however much it is used, in Unix milliseconds. It also
    /// ends after 30 minutes unused.
    pub expires_at_unix_ms: i64,
    /// Until when sensitive operations are allowed (sudo mode), in Unix
    /// milliseconds; `null` when it never was in sudo mode.
    #[schema(required = true)]
    pub sudo_until_unix_ms: Option<i64>,
    /// Where it signed in from, such as `socket:uid=1000`.
    pub source: String,
    /// The client's `User-Agent` when it signed in, made printable.
    #[schema(required = true)]
    pub user_agent: Option<String>,
}

/// A user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserInfo {
    /// Its id.
    pub id: String,
    /// The name it signs in with.
    pub username: String,
    /// What it may do.
    pub role: Role,
}

/// What a user may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Role {
    /// Everything.
    Owner,
    /// What their grants give them in a project or an environment.
    Member,
    /// A role this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// The body of every failed request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
    /// What went wrong.
    pub error: ErrorDetail,
}

impl ErrorBody {
    /// The body for `code`, with its fixed message.
    #[must_use]
    pub fn new(code: ErrorCode) -> Self {
        Self {
            error: ErrorDetail {
                code,
                message: code.message().to_owned(),
            },
        }
    }
}

/// What went wrong with a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ErrorDetail {
    /// A stable code to act on.
    pub code: ErrorCode,
    /// A sentence for people; it may change between releases.
    pub message: String,
}

const CONTAINER_IMAGE_RULE: &str = "an image is named with its registry, such as docker.io/library/nginx:1.27, at most 255 characters";
const CONTAINER_CAPABILITY_RULE: &str =
    "a container app may get CHOWN, NET_BIND_SERVICE, SETGID and SETUID";
const CONTAINER_ENGINE_RULE: &str =
    "the engine is podman or docker; Docker runs no Compose file and relaxes no default";
const CONNECTION_RULE: &str = "a connection reaches another app on the same server, or one loopback or private ip:port outside 20000 to 30999";
const PANEL_PATH_RULE: &str = "use the other path: the server's own socket to go private or to confirm that, the panel domain to confirm going public";
const PANEL_READY_RULE: &str = "the panel needs a domain with a valid certificate and an owner with a second factor before it goes public";

/// Why a request failed. Each code has one HTTP status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// The body is not what the endpoint takes, or the session is sent in
    /// more than one way (400).
    BadRequest,
    /// The uploaded archive is not a `.tar.gz` Rakitra extracts: it does
    /// not unpack, or an entry breaks the rules for archives, such as a
    /// path with `..` or a symlink that points outside it (400).
    ArchiveInvalid,
    /// No session that is still good came with the request (401).
    Unauthorized,
    /// The username, the password or the code is wrong (401).
    SignInFailed,
    /// The password is right; the account also needs a TOTP code or a
    /// recovery code (401).
    SecondFactorRequired,
    /// A cookie session without its CSRF token, or with a wrong one, on a
    /// request that may change something (403).
    CsrfFailed,
    /// This caller may never do this (403).
    Forbidden,
    /// A sensitive operation, allowed only within 10 minutes of signing in
    /// or re-authenticating: re-authenticate first (403).
    ReauthRequired,
    /// This is done through the other path: going private, and confirming
    /// a switch to private, from the server's own socket; confirming a
    /// switch to public, through the panel domain (403).
    PanelWrongPath,
    /// No such path (404).
    NotFound,
    /// The app keeps no release with that id (404).
    ReleaseNotFound,
    /// The path exists but not for this method (405).
    MethodNotAllowed,
    /// The request does not fit the current state, such as confirming a
    /// TOTP secret that was never started or has expired (409).
    Conflict,
    /// Another user already has the username (409).
    UsernameTaken,
    /// The last owner cannot be deleted: nobody could sign in again (409).
    LastOwner,
    /// Another project, environment of the same project, or app already
    /// has the name (409).
    NameTaken,
    /// Something still belongs to it, such as an environment to a project:
    /// delete that first (409).
    InUse,
    /// An app, this one or another, already has the domain (409).
    DomainTaken,
    /// The app, or the installation, has as many connections as it may
    /// (409).
    ConnectionLimitReached,
    /// The server already holds as many domains as it may (409).
    DomainLimitReached,
    /// The server already holds as many DNS providers as it may (409).
    DnsProviderLimitReached,
    /// Another domain still redirects to this one (409).
    DomainRedirectTarget,
    /// The domain's certificate is not due for renewal yet (409).
    CertificateNotDue,
    /// The server cannot order this domain's certificate (409).
    CertificateNotOrderable,
    /// The app already has as many env vars as it may (409).
    TooManyEnvVars,
    /// The app's env vars would take more than 1 MiB (409).
    EnvTooLarge,
    /// The app already has as many deployments waiting as it may (409).
    DeployQueueFull,
    /// A deployment from Git, or a token, for an app with no Git source
    /// (409).
    NoGitSource,
    /// A token given for a Git source that has since moved to another
    /// server (409).
    GitSourceChanged,
    /// The panel is public: its domain changes only while it is private
    /// (409).
    PanelIsPublic,
    /// The panel cannot go public yet: it needs a domain with a valid
    /// certificate, and an owner with a second factor (409).
    PanelNotReady,
    /// An owner or admin's last second factor stays while the panel is
    /// public (409).
    SecondFactorKept,
    /// A container app with an image takes no Git source or upload (409).
    ContainerApp,
    /// Only a container app is deployed from an image (409).
    NotContainerApp,
    /// A container app built from its source takes no image (409).
    BuiltFromSource,
    /// The body is larger than the endpoint takes, or the endpoint takes
    /// none (413).
    PayloadTooLarge,
    /// The body is not sent as `application/json` (415).
    UnsupportedMediaType,
    /// A new password has fewer than 12 characters (422).
    PasswordTooShort,
    /// A new password is longer than 1024 bytes once normalized (422).
    PasswordTooLong,
    /// A new password holds a control, unassigned or private-use
    /// character, or too many combining marks in a row (422).
    PasswordCharacter,
    /// The code is wrong (422).
    CodeRejected,
    /// The username breaks the rules for usernames (422).
    UsernameInvalid,
    /// The name breaks the rules for names (422).
    NameInvalid,
    /// The memory limit is not a size rakitrad takes (422).
    MemoryInvalid,
    /// The CPU limit is not a quota rakitrad takes (422).
    CpuInvalid,
    /// The domain is neither a hostname nor a wildcard (422).
    DomainInvalid,
    /// The app cannot redirect to that hostname (422).
    RedirectInvalid,
    /// The env var name breaks the rules for env var names (422).
    EnvNameInvalid,
    /// The env var value is not one rakitrad can store (422).
    EnvValueInvalid,
    /// The Git source's URL or branch breaks the rules for them (422).
    GitSourceInvalid,
    /// The Git token or its username breaks the rules for them (422).
    GitTokenInvalid,
    /// The DNS provider's kind, config or credentials are not ones it takes, or
    /// the provider refuses the credentials (422).
    DnsProviderInvalid,
    /// The image is not a reference that names its registry (422).
    ContainerImageInvalid,
    /// The container port is not a port from 1 to 65535 (422).
    ContainerPortInvalid,
    /// A capability is not one a container app may get (422).
    ContainerCapabilityInvalid,
    /// The engine is not one, or cannot do what was asked: Docker runs no
    /// Compose file and relaxes no default (422).
    ContainerEngineUnsupported,
    /// A connection does not name one app on the source's server, other
    /// than itself, or one loopback or private address (422).
    ConnectionInvalid,
    /// Too many tries: wait the seconds `Retry-After` gives (429).
    TooManyRequests,
    /// The most log streams rakitrad serves at once are open (429).
    TooManyLogStreams,
    /// Something failed inside rakitrad (500).
    Internal,
    /// rakitrad cannot serve right now, for example because its database
    /// cannot be read or the answer took too long (503).
    Unavailable,
    /// A code this build does not know, sent by a later server; go by the
    /// HTTP status. Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

impl ErrorCode {
    /// Every code the server sends, in the order of their statuses.
    pub const ALL: [Self; 61] = [
        Self::BadRequest,
        Self::ArchiveInvalid,
        Self::Unauthorized,
        Self::SignInFailed,
        Self::SecondFactorRequired,
        Self::CsrfFailed,
        Self::Forbidden,
        Self::ReauthRequired,
        Self::PanelWrongPath,
        Self::NotFound,
        Self::ReleaseNotFound,
        Self::MethodNotAllowed,
        Self::Conflict,
        Self::UsernameTaken,
        Self::LastOwner,
        Self::NameTaken,
        Self::InUse,
        Self::DomainTaken,
        Self::ConnectionLimitReached,
        Self::DomainLimitReached,
        Self::DnsProviderLimitReached,
        Self::DomainRedirectTarget,
        Self::CertificateNotDue,
        Self::CertificateNotOrderable,
        Self::TooManyEnvVars,
        Self::EnvTooLarge,
        Self::DeployQueueFull,
        Self::NoGitSource,
        Self::GitSourceChanged,
        Self::PanelIsPublic,
        Self::PanelNotReady,
        Self::SecondFactorKept,
        Self::ContainerApp,
        Self::NotContainerApp,
        Self::BuiltFromSource,
        Self::PayloadTooLarge,
        Self::UnsupportedMediaType,
        Self::PasswordTooShort,
        Self::PasswordTooLong,
        Self::PasswordCharacter,
        Self::CodeRejected,
        Self::UsernameInvalid,
        Self::NameInvalid,
        Self::MemoryInvalid,
        Self::CpuInvalid,
        Self::DomainInvalid,
        Self::RedirectInvalid,
        Self::EnvNameInvalid,
        Self::EnvValueInvalid,
        Self::GitSourceInvalid,
        Self::GitTokenInvalid,
        Self::DnsProviderInvalid,
        Self::ContainerImageInvalid,
        Self::ContainerPortInvalid,
        Self::ContainerCapabilityInvalid,
        Self::ContainerEngineUnsupported,
        Self::ConnectionInvalid,
        Self::TooManyRequests,
        Self::TooManyLogStreams,
        Self::Internal,
        Self::Unavailable,
    ];

    /// The HTTP status that goes with the code.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::BadRequest | Self::ArchiveInvalid => 400,
            Self::Unauthorized | Self::SignInFailed | Self::SecondFactorRequired => 401,
            Self::CsrfFailed | Self::Forbidden | Self::ReauthRequired | Self::PanelWrongPath => 403,
            Self::NotFound | Self::ReleaseNotFound => 404,
            Self::MethodNotAllowed => 405,
            Self::Conflict
            | Self::UsernameTaken
            | Self::LastOwner
            | Self::NameTaken
            | Self::InUse
            | Self::DomainTaken
            | Self::ConnectionLimitReached
            | Self::DomainLimitReached
            | Self::DnsProviderLimitReached
            | Self::DomainRedirectTarget
            | Self::CertificateNotDue
            | Self::CertificateNotOrderable
            | Self::TooManyEnvVars
            | Self::EnvTooLarge
            | Self::DeployQueueFull
            | Self::NoGitSource
            | Self::GitSourceChanged
            | Self::PanelIsPublic
            | Self::PanelNotReady
            | Self::SecondFactorKept
            | Self::ContainerApp
            | Self::NotContainerApp
            | Self::BuiltFromSource => 409,
            Self::PayloadTooLarge => 413,
            Self::UnsupportedMediaType => 415,
            Self::PasswordTooShort
            | Self::PasswordTooLong
            | Self::PasswordCharacter
            | Self::CodeRejected
            | Self::UsernameInvalid
            | Self::NameInvalid
            | Self::MemoryInvalid
            | Self::CpuInvalid
            | Self::DomainInvalid
            | Self::RedirectInvalid
            | Self::EnvNameInvalid
            | Self::EnvValueInvalid
            | Self::GitSourceInvalid
            | Self::GitTokenInvalid
            | Self::DnsProviderInvalid
            | Self::ContainerImageInvalid
            | Self::ContainerPortInvalid
            | Self::ContainerCapabilityInvalid
            | Self::ContainerEngineUnsupported
            | Self::ConnectionInvalid => 422,
            Self::TooManyRequests | Self::TooManyLogStreams => 429,
            Self::Internal | Self::Unknown => 500,
            Self::Unavailable => 503,
        }
    }

    /// The code as it appears in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::ArchiveInvalid => "archive_invalid",
            Self::Unauthorized => "unauthorized",
            Self::SignInFailed => "sign_in_failed",
            Self::SecondFactorRequired => "second_factor_required",
            Self::CsrfFailed => "csrf_failed",
            Self::Forbidden => "forbidden",
            Self::ReauthRequired => "reauth_required",
            Self::NotFound => "not_found",
            Self::ReleaseNotFound => "release_not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::Conflict => "conflict",
            Self::UsernameTaken => "username_taken",
            Self::LastOwner => "last_owner",
            Self::NameTaken => "name_taken",
            Self::InUse => "in_use",
            Self::DomainTaken => "domain_taken",
            Self::ConnectionLimitReached => "connection_limit_reached",
            Self::DomainLimitReached => "domain_limit_reached",
            Self::DnsProviderLimitReached => "dns_provider_limit_reached",
            Self::DomainRedirectTarget => "domain_redirect_target",
            Self::CertificateNotDue => "certificate_not_due",
            Self::CertificateNotOrderable => "certificate_not_orderable",
            Self::TooManyEnvVars => "too_many_env_vars",
            Self::EnvTooLarge => "env_too_large",
            Self::DeployQueueFull => "deploy_queue_full",
            Self::NoGitSource => "no_git_source",
            Self::GitSourceChanged => "git_source_changed",
            Self::PanelIsPublic => "panel_is_public",
            Self::PanelNotReady => "panel_not_ready",
            Self::SecondFactorKept => "second_factor_kept",
            Self::ContainerApp => "container_app",
            Self::NotContainerApp => "not_container_app",
            Self::BuiltFromSource => "built_from_source",
            Self::PanelWrongPath => "panel_wrong_path",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::PasswordTooShort => "password_too_short",
            Self::PasswordTooLong => "password_too_long",
            Self::PasswordCharacter => "password_character",
            Self::CodeRejected => "code_rejected",
            Self::UsernameInvalid => "username_invalid",
            Self::NameInvalid => "name_invalid",
            Self::MemoryInvalid => "memory_invalid",
            Self::CpuInvalid => "cpu_invalid",
            Self::DomainInvalid => "domain_invalid",
            Self::RedirectInvalid => "redirect_invalid",
            Self::EnvNameInvalid => "env_name_invalid",
            Self::EnvValueInvalid => "env_value_invalid",
            Self::GitSourceInvalid => "git_source_invalid",
            Self::GitTokenInvalid => "git_token_invalid",
            Self::DnsProviderInvalid => "dns_provider_invalid",
            Self::ContainerImageInvalid => "container_image_invalid",
            Self::ContainerPortInvalid => "container_port_invalid",
            Self::ContainerCapabilityInvalid => "container_capability_invalid",
            Self::ContainerEngineUnsupported => "container_engine_unsupported",
            Self::ConnectionInvalid => "connection_invalid",
            Self::TooManyRequests => "too_many_requests",
            Self::TooManyLogStreams => "too_many_log_streams",
            Self::Internal => "internal",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }

    /// The fixed message for the code.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::BadRequest => "the request is not what this endpoint takes",
            Self::ArchiveInvalid => "the archive is not a .tar.gz that can be deployed",
            Self::Unauthorized => "sign in first",
            Self::SignInFailed => "the username, password or code is wrong",
            Self::SecondFactorRequired => "a TOTP code or a recovery code is needed",
            Self::CsrfFailed => "the CSRF token is missing or wrong",
            Self::Forbidden => "this is not allowed",
            Self::ReauthRequired => "re-authenticate first; this needs a recent sign-in",
            Self::NotFound => "there is no such path, or nothing at it",
            Self::ReleaseNotFound => "the app keeps no release with that id",
            Self::MethodNotAllowed => "this path does not accept that method",
            Self::Conflict => "this does not fit the current state; read it and try again",
            Self::UsernameTaken => "another user has that username",
            Self::LastOwner => "the last owner stays, or nobody could sign in",
            Self::NameTaken => "that name is taken",
            Self::InUse => "something still belongs to it; delete that first",
            Self::DomainTaken => "an app already has that domain",
            Self::DnsProviderLimitReached => {
                "a server holds at most 32 DNS providers; remove one first"
            }
            Self::ConnectionLimitReached => {
                "an app has at most 16 connections and an installation at most 1000; remove one first"
            }
            Self::DomainLimitReached => "a server holds at most 2000 domains; remove one first",
            Self::PanelIsPublic => {
                "the panel is public; make it private before changing its domain"
            }
            Self::PanelNotReady => PANEL_READY_RULE,
            Self::SecondFactorKept => {
                "this is the only second factor of an owner or admin and the panel is public; add another one first, or make the panel private"
            }
            Self::ContainerApp => "a container app is deployed from its image",
            Self::NotContainerApp => "only a container app has an image and container options",
            Self::BuiltFromSource => "the app is built from its source, so it takes no image",
            Self::ContainerImageInvalid => CONTAINER_IMAGE_RULE,
            Self::ContainerPortInvalid => "a container port is a number from 1 to 65535",
            Self::ContainerCapabilityInvalid => CONTAINER_CAPABILITY_RULE,
            Self::ContainerEngineUnsupported => CONTAINER_ENGINE_RULE,
            Self::ConnectionInvalid => CONNECTION_RULE,
            Self::PanelWrongPath => PANEL_PATH_RULE,
            Self::DomainRedirectTarget => "another domain redirects to it; delete that one first",
            Self::CertificateNotDue => {
                "the certificate is valid for more than 30 days; it is renewed then"
            }
            Self::CertificateNotOrderable => {
                "this server cannot order a certificate for the domain (wildcard, or ordering is off)"
            }
            Self::TooManyEnvVars => "an app holds at most 256 env vars",
            Self::EnvTooLarge => {
                "an app's env vars hold at most 1 MiB, counting each name, value and 2 bytes"
            }
            Self::DeployQueueFull => "at most 10 deployments of an app may wait; try again later",
            Self::NoGitSource => "the app has no Git source; set one first",
            Self::GitSourceChanged => {
                "the app's Git source now points to another server; read it and try again"
            }
            Self::PayloadTooLarge => "the request body is too large for this endpoint",
            Self::UnsupportedMediaType => "send the body as application/json",
            Self::PasswordTooShort => "the password needs at least 12 characters",
            Self::PasswordTooLong => "the password may hold at most 1024 bytes",
            Self::PasswordCharacter => "the password holds a character it may not",
            Self::CodeRejected => "the code is wrong",
            Self::UsernameInvalid => {
                "a username is 1 to 32 lowercase letters, digits and single hyphens, starting with a letter and not ending with a hyphen; root and rakitrad are kept"
            }
            Self::NameInvalid => {
                "a name is lowercase letters, digits and single hyphens, starting with a letter and not ending with a hyphen; at most 29 characters for an app, 63 for the rest"
            }
            Self::MemoryInvalid => {
                "a memory limit is a whole number followed by K, M or G, from 16M to 1024G"
            }
            Self::CpuInvalid => {
                "a CPU limit is a whole number of percent of one core, from 1% to 10000%"
            }
            Self::DomainInvalid => {
                "a domain is a hostname such as shop.example.com, or a wildcard such as *.example.com"
            }
            Self::RedirectInvalid => {
                "a redirect goes to a hostname the same app already has and that does not redirect itself"
            }
            Self::EnvNameInvalid => {
                "an env var name is 1 to 128 letters, digits and _, not starting with a digit; rakitra sets PORT and every RAKITRA_* variable"
            }
            Self::EnvValueInvalid => "an env var value is UTF-8 without NUL, at most 65536 bytes",
            Self::GitSourceInvalid => {
                "a Git source is an https URL without a user, password, query or fragment, at most 512 characters, and a branch name git takes"
            }
            Self::GitTokenInvalid => {
                "a Git token is 1 to 1024 visible ASCII characters; a username is 1 to 64 letters, digits and ._@+-"
            }
            Self::DnsProviderInvalid => {
                "a DNS provider needs a known kind, a config and credentials that fit it, and a provider that accepts them"
            }
            Self::TooManyRequests => "too many tries; wait as Retry-After says",
            Self::TooManyLogStreams => "too many log streams are open; close one first",
            Self::Internal => "rakitrad failed to answer; see its log",
            Self::Unavailable => "rakitrad cannot serve right now; see its log",
            Self::Unknown => "an error this client does not know; see the HTTP status",
        }
    }
}

/// The schemas of every type above.
#[derive(utoipa::OpenApi)]
#[openapi(components(schemas(
    BackupInfo,
    OwnBackupSchedule,
    BackupScheduleInfo,
    RestoreInfo,
    RestoreRequest,
    BackupStorage,
    BackupStorageInfo,
    Backups,
    DatabaseBackups,
    SetBackupStorageRequest,
    AttachDatabaseRequest,
    AttachedApp,
    DatabaseInfo,
    Databases,
    NewDatabaseRequest,
    Health,
    HealthStatus,
    VersionInfo,
    Secret,
    SignInRequest,
    ReauthRequest,
    SecondFactor,
    Transport,
    SignedIn,
    CurrentSession,
    Sessions,
    Users,
    NewUserRequest,
    NewPasswordRequest,
    TotpEnrollment,
    TotpConfirmation,
    RecoveryCodes,
    SessionInfo,
    UserInfo,
    Role,
    GrantRole,
    GrantInfo,
    Grants,
    SetGrantRequest,
    PasskeyChallenge,
    PasskeyAssertion,
    PasskeySignInRequest,
    PasskeyInfo,
    Passkeys,
    NewPasskeyRequest,
    CreatedPasskey,
    TokenAccess,
    ApiTokenInfo,
    ApiTokens,
    NewApiTokenRequest,
    CreatedApiToken,
    ProjectInfo,
    Projects,
    NewProjectRequest,
    EnvironmentInfo,
    Environments,
    NewEnvironmentRequest,
    AppInfo,
    Apps,
    AppListing,
    AppListings,
    NewAppRequest,
    NewContainer,
    AppContainer,
    ContainerOptionsRequest,
    AppNetworkInfo,
    ConnectionInfo,
    NewConnectionRequest,
    StrictRequest,
    ServerInfo,
    ServerRole,
    ManagementLevelName,
    ManagementInfo,
    ContainerActionRequest,
    ContainerInfo,
    ContainerUsageInfo,
    ServerUsage,
    AppUsageInfo,
    BuildLogChunk,
    ContainerLogs,
    ContainerLogEntry,
    ContainerActionName,
    NewContainerEnv,
    NewContainerPort,
    NewContainerVolume,
    NewServerContainer,
    NewServerPod,
    NewServerStack,
    CreatedStack,
    ServiceActionName,
    ServiceActionRequest,
    ServiceEntry,
    ServiceList,
    CreatedResource,
    ServerImageRequest,
    ServerImageTagRequest,
    ServerImageBuildRequest,
    ServerVolumeRequest,
    ServerNetworkRequest,
    ServerNetworkRemoveRequest,
    ServerItemSummary,
    ServerItemList,
    ServerItemValueRequest,
    ServerConfigValue,
    RegistryLoginRequest,
    ServerRegistries,
    ManagementRequest,
    InventoryList,
    InventoryEntry,
    Servers,
    NewServerRequest,
    DnsProviderInfo,
    DnsProviders,
    NewDnsProviderRequest,
    WorkerInvite,
    JoinRequest,
    JoinResponse,
    DomainInfo,
    CertificateInfo,
    CertificateState,
    Domains,
    NewDomainRequest,
    EnvVarInfo,
    EnvVars,
    EnvValueRequest,
    EnvValue,
    GitSourceRequest,
    GitSourceInfo,
    GitTokenRequest,
    GitWebhookSecret,
    AuditEventInfo,
    AuditEvents,
    AcmeCaName,
    AcmeStatus,
    AcmeRequest,
    FirewallRequest,
    HardenStep,
    HardenRequest,
    PanelDomain,
    PanelDomainRequest,
    PanelMode,
    PanelModeRequest,
    PanelPending,
    PanelStatus,
    LogEntryInfo,
    Logs,
    DeploymentKind,
    DeploymentState,
    DeploymentFailure,
    DeploymentInfo,
    Deployments,
    ProgramPlace,
    ReleaseInfo,
    Releases,
    NewDeploymentRequest,
    ErrorBody,
    ErrorDetail,
    ErrorCode
)))]
struct Schemas;

/// The security scheme of a bearer session.
const BEARER: &str = "bearer";

/// The security scheme of a cookie session.
const COOKIE: &str = "cookie";

/// The `OpenAPI` document of the API.
#[must_use]
pub fn openapi() -> OpenApi {
    let mut document = <Schemas as utoipa::OpenApi>::openapi();
    document.info = InfoBuilder::new()
        .title("Rakitra API")
        .version(API_VERSION.to_string())
        .description(Some(
            "rakitrad's local API, on the Unix socket /run/rakitra/rakitrad/api.sock \
             for rakitrad's own user, root, and the group rakitra when it has one. \
             A request carries its session either as `Authorization: Bearer` or in \
             the cookie __Host-rakitra-session; with the cookie, a request that \
             may change something also carries X-CSRF-Token.",
        ))
        .license(Some(
            LicenseBuilder::new()
                .name("AGPL-3.0-only")
                .identifier(Some("AGPL-3.0-only"))
                .build(),
        ))
        .build();
    // The derive always gives components, holding the schemas.
    let mut components = document.components.take().unwrap_or_default();
    components.add_security_scheme(
        BEARER,
        SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
    );
    components.add_security_scheme(
        COOKIE,
        SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(SESSION_COOKIE))),
    );
    document.components = Some(components);
    document.paths = paths();
    document
}

/// Every path of the API.
fn paths() -> utoipa::openapi::Paths {
    let accounts = passkeys::add_paths(tokens::add_paths(members::add_paths(
        workloads::add_paths(account_paths()),
    )));
    let apps = audit::add_paths(app_config::add_paths(connections::add_paths(accounts)));
    let panel = logs::add_paths(panel::add_paths(hooks::add_paths(deployments::add_paths(
        apps,
    ))));
    let hosts = servers::add_paths(host::add_paths(panel));
    let hosts = backups::add_paths(databases::add_paths(hosts));
    usage::add_paths(server_management::add_paths(dns::add_paths(hosts))).build()
}

/// The paths of sessions, accounts, users and rakitrad itself.
fn account_paths() -> PathsBuilder {
    let health = operation(
        "health",
        "Whether rakitrad is serving and its database can be read",
        ok("rakitrad is healthy", "Health").response("503", error("The database cannot be read")),
    );
    let version = operation(
        "version",
        "The versions this rakitrad speaks",
        ok("The versions", "VersionInfo"),
    );
    PathsBuilder::new()
        .path(
            HEALTH_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, health)
                .build(),
        )
        .path(
            VERSION_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, version)
                .build(),
        )
        .path(SESSION_PATH, session_item())
        .path(
            ACCOUNT_SESSIONS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, own_sessions())
                .build(),
        )
        .path(
            ACCOUNT_SESSION_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, revoke_own_session())
                .build(),
        )
        .path(
            PASSWORD_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Put, set_password())
                .build(),
        )
        .path(TOTP_PATH, totp_item())
        .path(
            RECOVERY_CODES_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, new_recovery_codes())
                .build(),
        )
        .path(
            REAUTH_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, reauth())
                .build(),
        )
        .path(USERS_PATH, users_item())
        .path(
            USER_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, delete_user())
                .build(),
        )
        .path(
            USER_PASSWORD_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Put, reset_password())
                .build(),
        )
        .path(
            USER_SECOND_FACTOR_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, reset_second_factor())
                .build(),
        )
        .path(
            USER_SESSIONS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, revoke_sessions())
                .build(),
        )
}

/// `/v1/users`: list users and create one.
fn users_item() -> PathItem {
    let list = emergency(operation(
        "users",
        "Every user, by username",
        ok("The users", "Users")
            .response("401", error(NO_SESSION))
            .response(
                "403",
                error("forbidden for a role this build does not know"),
            ),
    ));
    let create = emergency(with_body(
        operation(
            "create_user",
            "Creates a user, a member unless an owner is asked for. Root \
             without a session may create only the first owner, while there is no user",
            Responses::builder()
                .response("201", json_response("The new user", "UserInfo"))
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response(
                    "409",
                    error("username_taken, or conflict for root once a user exists"),
                )
                .response(
                    "422",
                    error("username_invalid, or a password the rules refuse"),
                )
                .response(
                    "429",
                    error("Too many passwords are being hashed; see Retry-After"),
                ),
        ),
        "NewUserRequest",
    ));
    PathItemBuilder::new()
        .operation(HttpMethod::Get, list)
        .operation(HttpMethod::Post, create)
        .build()
}

/// `DELETE /v1/users/{id}`.
fn delete_user() -> Operation {
    with_id(
        signed_in(operation(
            "delete_user",
            "Deletes a user, their credentials and their sessions",
            Responses::builder()
                .response("204", ResponseBuilder::new().description("Deleted").build())
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response("404", error(NO_USER))
                .response("409", error("last_owner")),
        )),
        "The user's id",
    )
}

/// `PUT /v1/users/{id}/password`.
fn reset_password() -> Operation {
    with_id(
        emergency(with_body(
            operation(
                "reset_password",
                "Sets a user's password and revokes every session of theirs",
                Responses::builder()
                    .response("204", ResponseBuilder::new().description("Set").build())
                    .response("401", error(NO_SESSION))
                    .response("403", error(SUDO))
                    .response("404", error(NO_USER))
                    .response(
                        "422",
                        error("password_too_short, password_too_long or password_character"),
                    )
                    .response(
                        "429",
                        error("Too many passwords are being hashed; see Retry-After"),
                    ),
            ),
            "NewPasswordRequest",
        )),
        "The user's id",
    )
}

/// `DELETE /v1/users/{id}/second-factor`.
fn reset_second_factor() -> Operation {
    with_id(
        emergency(operation(
            "reset_second_factor",
            "Removes a user's TOTP and recovery codes, whichever they have, and \
             revokes every session of theirs; they enroll again after signing in",
            Responses::builder()
                .response("204", ResponseBuilder::new().description("Removed").build())
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response("404", error(NO_USER)),
        )),
        "The user's id",
    )
}

/// `DELETE /v1/users/{id}/sessions`.
fn revoke_sessions() -> Operation {
    with_id(
        emergency(operation(
            "revoke_sessions",
            "Revokes every session of a user, the caller's own included",
            Responses::builder()
                .response("204", ResponseBuilder::new().description("Revoked").build())
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response("404", error(NO_USER)),
        )),
        "The user's id",
    )
}

/// Why an operation on a user answers 404.
const NO_USER: &str = "No such user";

/// `operation`, taking the `id` in its path.
fn with_id(mut operation: Operation, what: &str) -> Operation {
    operation.parameters = Some(vec![
        ParameterBuilder::new()
            .name("id")
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .description(Some(what))
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .build(),
    ]);
    operation
}

/// `operation`, for a signed-in caller, or for root on the socket without
/// a session (the emergency path, ADR 0009).
fn emergency(mut operation: Operation) -> Operation {
    let none: [&str; 0] = [];
    operation.security = Some(vec![
        SecurityRequirement::new(BEARER, none),
        SecurityRequirement::new(COOKIE, none),
        SecurityRequirement::default(),
    ]);
    operation
}

/// `/v1/session`: sign in, read the session, sign out.
fn session_item() -> PathItem {
    let sign_in = with_body(
        operation(
            "sign_in",
            "Signs in and opens a session, in sudo mode for 10 minutes",
            Responses::builder()
                .response(
                    "200",
                    with_cookie(json_response("Signed in", "SignedIn"), SET_SESSION),
                )
                .response("400", error("The body is not a sign-in"))
                .response("401", error("sign_in_failed, or second_factor_required"))
                .response("429", error("Too many tries; see Retry-After")),
        ),
        "SignInRequest",
    );
    let session = signed_in(operation(
        "session",
        "The request's session",
        ok("The session", "CurrentSession")
            .response("401", error("No session came with the request")),
    ));
    let sign_out = signed_in(operation(
        "sign_out",
        "Ends the request's session",
        Responses::builder()
            .response(
                "204",
                with_cookie(
                    ResponseBuilder::new().description("Signed out").build(),
                    DROP_SESSION,
                ),
            )
            .response(
                "401",
                with_cookie(
                    error("No session came with the request, or it has ended"),
                    "With a session cookie that holds no session still good: drops it",
                ),
            )
            .response("403", error("The CSRF token is missing or wrong")),
    ));
    PathItemBuilder::new()
        .operation(HttpMethod::Get, session)
        .operation(HttpMethod::Post, sign_in)
        .operation(HttpMethod::Delete, sign_out)
        .build()
}

/// `GET /v1/account/sessions`.
fn own_sessions() -> Operation {
    signed_in(operation(
        "own_sessions",
        "The caller's own sessions that are still good",
        ok("The sessions", "Sessions").response("401", error(NO_SESSION)),
    ))
}

/// `DELETE /v1/account/sessions/{id}`.
fn revoke_own_session() -> Operation {
    let mut revoke = signed_in(operation(
        "revoke_own_session",
        "Revokes one of the caller's own sessions",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Revoked").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CSRF))
            .response("404", error("No such session of the caller's")),
    ));
    revoke.parameters = Some(vec![
        ParameterBuilder::new()
            .name("id")
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .description(Some("The session's id"))
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .build(),
    ]);
    revoke
}

/// `PUT /v1/account/password`.
fn set_password() -> Operation {
    signed_in(with_body(
        operation(
            "set_password",
            "Sets the caller's own password; every other session of theirs is revoked",
            Responses::builder()
                .response("204", ResponseBuilder::new().description("Set").build())
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response(
                    "422",
                    error("password_too_short, password_too_long or password_character"),
                )
                .response(
                    "429",
                    error("Too many passwords are being hashed; see Retry-After"),
                ),
        ),
        "NewPasswordRequest",
    ))
}

/// `/v1/account/totp`: start, confirm and remove TOTP.
fn totp_item() -> PathItem {
    let start = signed_in(operation(
        "start_totp",
        "Makes a new TOTP secret for the caller, to confirm from this session \
         within 10 minutes or before its sudo mode ends, whichever is first",
        ok("The secret", "TotpEnrollment")
            .response("401", error(NO_SESSION))
            .response("403", error(SUDO))
            .response("429", error("Too many enrollments wait; see Retry-After")),
    ));
    let confirm = signed_in(with_body(
        operation(
            "confirm_totp",
            "Confirms the secret started with a code, turning TOTP on with new \
             recovery codes; every other session of the caller's is revoked",
            ok("TOTP is on", "RecoveryCodes")
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response(
                    "409",
                    error("No secret was started for this session, or it expired"),
                )
                .response("422", error("The code is wrong")),
        ),
        "TotpConfirmation",
    ));
    let remove = signed_in(operation(
        "remove_totp",
        "Turns the caller's TOTP off; every other session of theirs is revoked",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Removed").build())
            .response("401", error(NO_SESSION))
            .response("403", error(SUDO))
            .response(
                "409",
                error("The caller has no TOTP, or second_factor_kept"),
            ),
    ));
    PathItemBuilder::new()
        .operation(HttpMethod::Post, start)
        .operation(HttpMethod::Put, confirm)
        .operation(HttpMethod::Delete, remove)
        .build()
}

/// `POST /v1/account/recovery-codes`.
fn new_recovery_codes() -> Operation {
    signed_in(operation(
        "new_recovery_codes",
        "Replaces the caller's recovery codes; every other session of theirs is revoked",
        ok("The new codes", "RecoveryCodes")
            .response("401", error(NO_SESSION))
            .response("403", error(SUDO))
            .response("409", error("The caller has no second factor")),
    ))
}

/// Why a signed-in operation answers 401.
const NO_SESSION: &str = "No session came with the request";

/// Why a cookie request answers 403.
const CSRF: &str = "The CSRF token is missing or wrong";

/// Why a sensitive operation answers 403.
const SUDO: &str = "csrf_failed, forbidden for a role this build does not know, or \
                    reauth_required outside sudo mode";

/// `POST /v1/session/reauth`.
fn reauth() -> Operation {
    signed_in(with_body(
        operation(
            "reauth",
            "Proves the password again: the session goes on under a new token, \
             in sudo mode for 10 minutes, and the old token stops working",
            Responses::builder()
                .response(
                    "200",
                    with_cookie(json_response("Re-authenticated", "SignedIn"), SET_SESSION),
                )
                .response("400", error("The body is not a re-authentication"))
                .response(
                    "401",
                    error("No session, sign_in_failed, or second_factor_required"),
                )
                .response("403", error("The CSRF token is missing or wrong"))
                .response("429", error("Too many tries; see Retry-After")),
        ),
        "ReauthRequest",
    ))
}

/// What `Set-Cookie` does on an answer that hands out a session.
const SET_SESSION: &str = "With the cookie transport: the session cookie";

/// What `Set-Cookie` does on a sign-out.
const DROP_SESSION: &str = "With a session cookie: drops it";

/// `response`, which may also carry `Set-Cookie`, as `what` says.
fn with_cookie(mut response: utoipa::openapi::Response, what: &str) -> utoipa::openapi::Response {
    let header = HeaderBuilder::new()
        .schema(ObjectBuilder::new().schema_type(Type::String))
        .description(Some(what))
        .build();
    response.headers.insert("Set-Cookie".to_owned(), header);
    response
}

/// An operation whose other failures answer [`ErrorBody`].
fn operation(id: &str, summary: &str, responses: ResponsesBuilder) -> Operation {
    OperationBuilder::new()
        .operation_id(Some(id))
        .summary(Some(summary))
        .responses(
            responses
                .response("default", error("The request failed"))
                .build(),
        )
        .build()
}

/// `operation`, taking a JSON body of the schema `name`. It answers 400
/// for a body that is not one, unless the operation says more about its
/// 400 already; 413 and 415 are left to `default`.
fn with_body(mut operation: Operation, name: &str) -> Operation {
    operation
        .responses
        .responses
        .entry("400".to_owned())
        .or_insert_with(|| error("The body is not what this endpoint takes").into());
    operation.request_body = Some(
        RequestBodyBuilder::new()
            .content(
                JSON,
                ContentBuilder::new()
                    .schema(Some(Ref::from_schema_name(name)))
                    .build(),
            )
            .required(Some(Required::True))
            .build(),
    );
    operation
}

/// `operation`, for a signed-in caller: with a bearer token or the cookie.
fn signed_in(mut operation: Operation) -> Operation {
    let none: [&str; 0] = [];
    operation.security = Some(vec![
        SecurityRequirement::new(BEARER, none),
        SecurityRequirement::new(COOKIE, none),
    ]);
    operation
}

/// Responses with a `200` whose body is the schema `name`.
fn ok(description: &str, name: &str) -> ResponsesBuilder {
    Responses::builder().response("200", json_response(description, name))
}

/// A response whose body is an [`ErrorBody`].
fn error(description: &str) -> utoipa::openapi::Response {
    json_response(description, "ErrorBody")
}

fn json_response(description: &str, name: &str) -> utoipa::openapi::Response {
    ResponseBuilder::new()
        .description(description)
        .content(
            JSON,
            ContentBuilder::new()
                .schema(Some(Ref::from_schema_name(name)))
                .build(),
        )
        .build()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::*;

    /// The document as JSON, the form clients read.
    pub(crate) fn document() -> Value {
        serde_json::to_value(openapi()).unwrap()
    }

    fn schema(name: &str) -> Value {
        document()["components"]["schemas"][name].clone()
    }

    /// The property names of an object schema, and the required ones.
    pub(crate) fn properties(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
        let schema = schema(name);
        let names = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let required = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();
        (names, required)
    }

    fn keys(value: &Value) -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    }

    fn enum_values(name: &str) -> Vec<String> {
        schema(name)["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect()
    }

    fn version_info() -> VersionInfo {
        VersionInfo {
            version: "0.1.0".to_owned(),
            api: 1,
            ipc: 1,
            schema: 1,
        }
    }

    #[test]
    fn every_reference_resolves() {
        let document = document();
        let mut pending = vec![&document];
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(map) => {
                    if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                        let pointer = reference.strip_prefix('#').unwrap();
                        assert!(document.pointer(pointer).is_some(), "{reference}");
                    }
                    pending.extend(map.values());
                }
                Value::Array(items) => pending.extend(items),
                _ => {}
            }
        }
    }

    #[test]
    fn health_serializes_as_documented() {
        let value = serde_json::to_value(Health::OK).unwrap();

        assert_eq!(value, json!({"status": "ok"}));
        let (names, required) = properties("Health");
        assert_eq!(names, keys(&value));
        assert_eq!(required, names);
        assert_eq!(enum_values("HealthStatus"), ["ok"]);
    }

    #[test]
    fn version_info_serializes_as_documented() {
        let value = serde_json::to_value(version_info()).unwrap();

        assert_eq!(
            value,
            json!({"version": "0.1.0", "api": 1, "ipc": 1, "schema": 1})
        );
        let (names, required) = properties("VersionInfo");
        assert_eq!(names, keys(&value));
        assert_eq!(required, names);
        for name in ["api", "ipc", "schema"] {
            let property = &schema("VersionInfo")["properties"][name];
            assert_eq!(property["type"], "integer", "{name}");
            assert_eq!(property["minimum"], 0, "{name}");
        }
    }

    #[test]
    fn error_body_serializes_as_documented() {
        let value = serde_json::to_value(ErrorBody::new(ErrorCode::NotFound)).unwrap();

        assert_eq!(
            value,
            json!({"error": {"code": "not_found", "message": "there is no such path, or nothing at it"}})
        );
        let (names, required) = properties("ErrorBody");
        assert_eq!((names.clone(), required), (keys(&value), names));
        let (names, required) = properties("ErrorDetail");
        assert_eq!((names.clone(), required), (keys(&value["error"]), names));
    }

    #[test]
    fn every_error_code_is_documented_with_its_json_name() {
        let serialized: Vec<String> = ErrorCode::ALL
            .iter()
            .map(|code| {
                serde_json::to_value(code)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let named: Vec<&str> = ErrorCode::ALL.iter().map(|code| code.as_str()).collect();

        assert_eq!(serialized, named);
        assert_eq!(enum_values("ErrorCode"), named);
    }

    /// Each code the server sends, with its status and message.
    fn error_table() -> Vec<(u16, &'static str, &'static str)> {
        ErrorCode::ALL
            .iter()
            .map(|code| (code.status(), code.as_str(), code.message()))
            .collect()
    }

    #[test]
    fn errors_up_to_409_map_to_fixed_statuses_and_messages() {
        assert_eq!(
            error_table()[..23],
            [
                (
                    400,
                    "bad_request",
                    "the request is not what this endpoint takes"
                ),
                (
                    400,
                    "archive_invalid",
                    "the archive is not a .tar.gz that can be deployed"
                ),
                (401, "unauthorized", "sign in first"),
                (
                    401,
                    "sign_in_failed",
                    "the username, password or code is wrong"
                ),
                (
                    401,
                    "second_factor_required",
                    "a TOTP code or a recovery code is needed"
                ),
                (403, "csrf_failed", "the CSRF token is missing or wrong"),
                (403, "forbidden", "this is not allowed"),
                (
                    403,
                    "reauth_required",
                    "re-authenticate first; this needs a recent sign-in"
                ),
                (
                    403,
                    "panel_wrong_path",
                    "use the other path: the server's own socket to go private or to confirm that, the panel domain to confirm going public"
                ),
                (404, "not_found", "there is no such path, or nothing at it"),
                (
                    404,
                    "release_not_found",
                    "the app keeps no release with that id"
                ),
                (
                    405,
                    "method_not_allowed",
                    "this path does not accept that method"
                ),
                (
                    409,
                    "conflict",
                    "this does not fit the current state; read it and try again"
                ),
                (409, "username_taken", "another user has that username"),
                (
                    409,
                    "last_owner",
                    "the last owner stays, or nobody could sign in"
                ),
                (409, "name_taken", "that name is taken"),
                (
                    409,
                    "in_use",
                    "something still belongs to it; delete that first"
                ),
                (409, "domain_taken", "an app already has that domain"),
                (
                    409,
                    "connection_limit_reached",
                    "an app has at most 16 connections and an installation at most 1000; remove one first"
                ),
                (
                    409,
                    "domain_limit_reached",
                    "a server holds at most 2000 domains; remove one first"
                ),
                (
                    409,
                    "dns_provider_limit_reached",
                    "a server holds at most 32 DNS providers; remove one first"
                ),
                (
                    409,
                    "domain_redirect_target",
                    "another domain redirects to it; delete that one first"
                ),
                (
                    409,
                    "certificate_not_due",
                    "the certificate is valid for more than 30 days; it is renewed then"
                ),
            ]
        );
    }

    #[test]
    fn errors_up_to_409_map_to_fixed_statuses_and_messages_continued() {
        assert_eq!(
            error_table()[23..35],
            [
                (
                    409,
                    "certificate_not_orderable",
                    "this server cannot order a certificate for the domain (wildcard, or ordering is off)"
                ),
                (
                    409,
                    "too_many_env_vars",
                    "an app holds at most 256 env vars"
                ),
                (
                    409,
                    "env_too_large",
                    "an app's env vars hold at most 1 MiB, counting each name, value and 2 bytes"
                ),
                (
                    409,
                    "deploy_queue_full",
                    "at most 10 deployments of an app may wait; try again later"
                ),
                (
                    409,
                    "no_git_source",
                    "the app has no Git source; set one first"
                ),
                (
                    409,
                    "git_source_changed",
                    "the app's Git source now points to another server; read it and try again"
                ),
                (
                    409,
                    "panel_is_public",
                    "the panel is public; make it private before changing its domain"
                ),
                (
                    409,
                    "panel_not_ready",
                    "the panel needs a domain with a valid certificate and an owner with a second factor before it goes public"
                ),
                (
                    409,
                    "second_factor_kept",
                    "this is the only second factor of an owner or admin and the panel is public; add another one first, or make the panel private"
                ),
                (
                    409,
                    "container_app",
                    "a container app is deployed from its image"
                ),
                (
                    409,
                    "not_container_app",
                    "only a container app has an image and container options"
                ),
                (
                    409,
                    "built_from_source",
                    "the app is built from its source, so it takes no image"
                ),
            ]
        );
    }

    #[test]
    fn errors_from_413_map_to_fixed_statuses_and_messages() {
        assert_eq!(
            error_table()[35..41],
            [
                (
                    413,
                    "payload_too_large",
                    "the request body is too large for this endpoint"
                ),
                (
                    415,
                    "unsupported_media_type",
                    "send the body as application/json"
                ),
                (
                    422,
                    "password_too_short",
                    "the password needs at least 12 characters"
                ),
                (
                    422,
                    "password_too_long",
                    "the password may hold at most 1024 bytes"
                ),
                (
                    422,
                    "password_character",
                    "the password holds a character it may not"
                ),
                (422, "code_rejected", "the code is wrong"),
            ]
        );
    }

    #[test]
    fn errors_from_422_map_to_fixed_statuses_and_messages() {
        assert_eq!(
            error_table()[41..43],
            [
                (
                    422,
                    "username_invalid",
                    "a username is 1 to 32 lowercase letters, digits and single hyphens, starting with a letter and not ending with a hyphen; root and rakitrad are kept"
                ),
                (
                    422,
                    "name_invalid",
                    "a name is lowercase letters, digits and single hyphens, starting with a letter and not ending with a hyphen; at most 29 characters for an app, 63 for the rest"
                ),
            ]
        );
    }

    #[test]
    fn errors_of_app_settings_map_to_fixed_statuses_and_messages() {
        assert_eq!(
            error_table()[43..],
            [
                (
                    422,
                    "memory_invalid",
                    "a memory limit is a whole number followed by K, M or G, from 16M to 1024G"
                ),
                (
                    422,
                    "cpu_invalid",
                    "a CPU limit is a whole number of percent of one core, from 1% to 10000%"
                ),
                (
                    422,
                    "domain_invalid",
                    "a domain is a hostname such as shop.example.com, or a wildcard such as *.example.com"
                ),
                (
                    422,
                    "redirect_invalid",
                    "a redirect goes to a hostname the same app already has and that does not redirect itself"
                ),
                (
                    422,
                    "env_name_invalid",
                    "an env var name is 1 to 128 letters, digits and _, not starting with a digit; rakitra sets PORT and every RAKITRA_* variable"
                ),
                (
                    422,
                    "env_value_invalid",
                    "an env var value is UTF-8 without NUL, at most 65536 bytes"
                ),
                (
                    422,
                    "git_source_invalid",
                    "a Git source is an https URL without a user, password, query or fragment, at most 512 characters, and a branch name git takes"
                ),
                (
                    422,
                    "git_token_invalid",
                    "a Git token is 1 to 1024 visible ASCII characters; a username is 1 to 64 letters, digits and ._@+-"
                ),
                (
                    422,
                    "dns_provider_invalid",
                    "a DNS provider needs a known kind, a config and credentials that fit it, and a provider that accepts them"
                ),
                (
                    422,
                    "container_image_invalid",
                    "an image is named with its registry, such as docker.io/library/nginx:1.27, at most 255 characters"
                ),
                (
                    422,
                    "container_port_invalid",
                    "a container port is a number from 1 to 65535"
                ),
                (
                    422,
                    "container_capability_invalid",
                    "a container app may get CHOWN, NET_BIND_SERVICE, SETGID and SETUID"
                ),
                (
                    422,
                    "container_engine_unsupported",
                    "the engine is podman or docker; Docker runs no Compose file and relaxes no default"
                ),
                (
                    422,
                    "connection_invalid",
                    "a connection reaches another app on the same server, or one loopback or private ip:port outside 20000 to 30999"
                ),
                (
                    429,
                    "too_many_requests",
                    "too many tries; wait as Retry-After says"
                ),
                (
                    429,
                    "too_many_log_streams",
                    "too many log streams are open; close one first"
                ),
                (500, "internal", "rakitrad failed to answer; see its log"),
                (
                    503,
                    "unavailable",
                    "rakitrad cannot serve right now; see its log"
                ),
            ]
        );
    }

    #[test]
    fn answers_survive_a_round_trip_through_json() {
        let health: Health = serde_json::from_str(r#"{"status":"ok"}"#).unwrap();
        assert_eq!(health, Health::OK);
        let version = version_info();
        let back: VersionInfo =
            serde_json::from_str(&serde_json::to_string(&version).unwrap()).unwrap();
        assert_eq!(back, version);
        for code in ErrorCode::ALL {
            let body = ErrorBody::new(code);
            let back: ErrorBody =
                serde_json::from_str(&serde_json::to_string(&body).unwrap()).unwrap();
            assert_eq!(back, body);
        }
    }

    #[test]
    fn clients_accept_fields_a_later_v1_server_adds() {
        let health: Health = serde_json::from_str(r#"{"status":"ok","uptime":5}"#).unwrap();

        assert_eq!(health, Health::OK);
    }

    #[test]
    fn values_a_later_server_adds_are_read_as_unknown() {
        let health: Health = serde_json::from_str(r#"{"status":"degraded"}"#).unwrap();
        assert_eq!(health.status, HealthStatus::Unknown);
        let body: ErrorBody =
            serde_json::from_str(r#"{"error":{"code":"teapot","message":"short and stout"}}"#)
                .unwrap();
        assert_eq!(body.error.code, ErrorCode::Unknown);
        assert_eq!(body.error.code.status(), 500);
        // Other spellings of known values are not those values.
        for text in [r#""NotFound""#, r#""not-found""#, r#""unknown""#] {
            assert_eq!(
                serde_json::from_str::<ErrorCode>(text).unwrap(),
                ErrorCode::Unknown
            );
        }
        assert!(serde_json::from_str::<Health>("{}").is_err());
        assert!(serde_json::from_str::<ErrorCode>("1").is_err());
    }

    #[test]
    fn unknown_values_are_never_sent_or_documented() {
        assert!(serde_json::to_string(&ErrorCode::Unknown).is_err());
        assert!(serde_json::to_string(&HealthStatus::Unknown).is_err());
        assert!(serde_json::to_string(&Role::Unknown).is_err());
        assert!(!enum_values("Role").contains(&"unknown".to_owned()));
        assert!(!ErrorCode::ALL.contains(&ErrorCode::Unknown));
        assert!(!enum_values("ErrorCode").contains(&"unknown".to_owned()));
        assert!(!enum_values("HealthStatus").contains(&"unknown".to_owned()));
        assert_eq!(ErrorCode::Unknown.as_str(), "unknown");
        assert_eq!(
            ErrorCode::Unknown.message(),
            "an error this client does not know; see the HTTP status"
        );
    }

    /// The methods the document lists for each path, in its order.
    fn methods(document: &Value) -> Vec<(String, BTreeSet<String>)> {
        document["paths"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(path, item)| (path.clone(), keys(item)))
            .collect()
    }

    pub(crate) fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    /// The paths and methods up to the servers, in the order of the document.
    fn paths_before_servers() -> Vec<(String, BTreeSet<String>)> {
        vec![
            (ACCOUNT_PASSKEYS_PATH.to_owned(), set(&["get", "post"])),
            (ACCOUNT_PASSKEY_CHALLENGE_PATH.to_owned(), set(&["post"])),
            (ACCOUNT_PASSKEY_PATH.to_owned(), set(&["delete"])),
            (PASSWORD_PATH.to_owned(), set(&["put"])),
            (RECOVERY_CODES_PATH.to_owned(), set(&["post"])),
            (ACCOUNT_SESSIONS_PATH.to_owned(), set(&["get"])),
            (ACCOUNT_SESSION_PATH.to_owned(), set(&["delete"])),
            (ACCOUNT_TOKENS_PATH.to_owned(), set(&["get", "post"])),
            (ACCOUNT_TOKEN_PATH.to_owned(), set(&["delete"])),
            (TOTP_PATH.to_owned(), set(&["post", "put", "delete"])),
            (AGENT_JOIN_PATH.to_owned(), set(&["post"])),
            (APPS_PATH.to_owned(), set(&["get"])),
            (APP_PATH.to_owned(), set(&["get", "delete"])),
            (APP_CONNECTIONS_PATH.to_owned(), set(&["get", "post"])),
            (APP_CONNECTION_PATH.to_owned(), set(&["delete"])),
            (APP_CONTAINER_PATH.to_owned(), set(&["put"])),
            (APP_DEPLOYMENTS_PATH.to_owned(), set(&["get", "post"])),
            (APP_DOMAINS_PATH.to_owned(), set(&["get", "post"])),
            (APP_ENV_PATH.to_owned(), set(&["get"])),
            (APP_ENV_VAR_PATH.to_owned(), set(&["get", "put", "delete"])),
            (APP_GIT_PATH.to_owned(), set(&["get", "put", "delete"])),
            (APP_GIT_TOKEN_PATH.to_owned(), set(&["put", "delete"])),
            (APP_GIT_WEBHOOK_PATH.to_owned(), set(&["post", "delete"])),
            (APP_LOGS_PATH.to_owned(), set(&["get"])),
            (APP_LOG_STREAM_PATH.to_owned(), set(&["get"])),
            (APP_RELEASES_PATH.to_owned(), set(&["get"])),
            (APP_STRICT_PATH.to_owned(), set(&["put"])),
            (APP_USAGE_PATH.to_owned(), set(&["get"])),
            (AUDIT_PATH.to_owned(), set(&["get"])),
            (
                BACKUP_SCHEDULE_PATH.to_owned(),
                set(&["get", "put", "delete"]),
            ),
            (
                BACKUP_STORAGE_PATH.to_owned(),
                set(&["get", "put", "delete"]),
            ),
            (BACKUPS_PATH.to_owned(), set(&["get", "post"])),
            (DATABASES_PATH.to_owned(), set(&["get"])),
            (DATABASE_PATH.to_owned(), set(&["get", "delete"])),
            (DATABASE_APPS_PATH.to_owned(), set(&["post"])),
            (DATABASE_APP_PATH.to_owned(), set(&["delete"])),
            (
                DATABASE_BACKUP_SCHEDULE_PATH.to_owned(),
                set(&["put", "delete"]),
            ),
            (DATABASE_BACKUPS_PATH.to_owned(), set(&["get", "post"])),
            (DATABASE_RESTORE_PATH.to_owned(), set(&["post"])),
            (DEPLOYMENT_PATH.to_owned(), set(&["get"])),
            (DEPLOYMENT_BUILD_LOG_PATH.to_owned(), set(&["get"])),
            (DNS_PROVIDERS_PATH.to_owned(), set(&["get", "post"])),
            (DNS_PROVIDER_PATH.to_owned(), set(&["delete"])),
            (DOMAIN_PATH.to_owned(), set(&["get", "delete"])),
            (DOMAIN_RENEW_PATH.to_owned(), set(&["post"])),
            (ENVIRONMENT_PATH.to_owned(), set(&["get", "delete"])),
            (ENVIRONMENT_APPS_PATH.to_owned(), set(&["get", "post"])),
            (ENVIRONMENT_DATABASES_PATH.to_owned(), set(&["post"])),
            (ENVIRONMENT_GRANTS_PATH.to_owned(), set(&["get", "put"])),
            (ENVIRONMENT_GRANT_PATH.to_owned(), set(&["delete"])),
            (HEALTH_PATH.to_owned(), set(&["get"])),
            (GITHUB_HOOK_PATH.to_owned(), set(&["post"])),
            (GITLAB_HOOK_PATH.to_owned(), set(&["post"])),
            (HOST_ACME_PATH.to_owned(), set(&["get", "put"])),
            (HOST_FIREWALL_PATH.to_owned(), set(&["post"])),
            (HOST_FIREWALL_CONFIRM_PATH.to_owned(), set(&["post"])),
            (HOST_HARDEN_PATH.to_owned(), set(&["post"])),
            (PANEL_PATH.to_owned(), set(&["get"])),
            (PANEL_CONFIRM_PATH.to_owned(), set(&["post"])),
            (PANEL_DOMAIN_PATH.to_owned(), set(&["get", "put"])),
            (PANEL_MODE_PATH.to_owned(), set(&["put"])),
            (PROJECTS_PATH.to_owned(), set(&["get", "post"])),
            (PROJECT_PATH.to_owned(), set(&["get", "delete"])),
            (PROJECT_ENVIRONMENTS_PATH.to_owned(), set(&["get", "post"])),
            (PROJECT_GRANTS_PATH.to_owned(), set(&["get", "put"])),
            (PROJECT_GRANT_PATH.to_owned(), set(&["delete"])),
        ]
    }

    /// The paths and methods from the servers on, in the order of the document.
    fn paths_from_servers() -> Vec<(String, BTreeSet<String>)> {
        vec![
            (SERVERS_PATH.to_owned(), set(&["get", "post"])),
            (SERVER_PATH.to_owned(), set(&["delete"])),
            (SERVER_CONFIGS_PATH.to_owned(), set(&["get"])),
            (
                SERVER_CONFIG_PATH.to_owned(),
                set(&["get", "put", "delete"]),
            ),
            (SERVER_CONTAINERS_PATH.to_owned(), set(&["post"])),
            (SERVER_CONTAINER_PATH.to_owned(), set(&["get", "delete"])),
            (SERVER_CONTAINER_ACTIONS_PATH.to_owned(), set(&["post"])),
            (SERVER_CONTAINER_LOGS_PATH.to_owned(), set(&["get"])),
            (SERVER_CONTAINER_TERMINAL_PATH.to_owned(), set(&["get"])),
            (SERVER_CONTAINER_USAGE_PATH.to_owned(), set(&["get"])),
            (SERVER_IMAGE_BUILD_PATH.to_owned(), set(&["post"])),
            (SERVER_IMAGE_PRUNE_PATH.to_owned(), set(&["post"])),
            (SERVER_IMAGE_PULL_PATH.to_owned(), set(&["post"])),
            (SERVER_IMAGE_PUSH_PATH.to_owned(), set(&["post"])),
            (SERVER_IMAGE_REMOVE_PATH.to_owned(), set(&["post"])),
            (SERVER_IMAGE_TAG_PATH.to_owned(), set(&["post"])),
            (SERVER_INVENTORY_PATH.to_owned(), set(&["get"])),
            (SERVER_MANAGEMENT_PATH.to_owned(), set(&["get", "put"])),
            (SERVER_NETWORK_CREATE_PATH.to_owned(), set(&["post"])),
            (SERVER_NETWORK_PRUNE_PATH.to_owned(), set(&["post"])),
            (SERVER_NETWORK_REMOVE_PATH.to_owned(), set(&["post"])),
            (SERVER_PODS_PATH.to_owned(), set(&["post"])),
            (SERVER_POD_PATH.to_owned(), set(&["delete"])),
            (SERVER_POD_ACTIONS_PATH.to_owned(), set(&["post"])),
            (SERVER_REGISTRIES_PATH.to_owned(), set(&["get"])),
            (SERVER_REGISTRY_PATH.to_owned(), set(&["put", "delete"])),
            (SERVER_SECRETS_PATH.to_owned(), set(&["get"])),
            (SERVER_SECRET_PATH.to_owned(), set(&["put", "delete"])),
            (SERVER_SERVICES_PATH.to_owned(), set(&["get"])),
            (SERVER_SERVICE_ACTIONS_PATH.to_owned(), set(&["post"])),
            (SERVER_SERVICE_LOGS_PATH.to_owned(), set(&["get"])),
            (SERVER_STACKS_PATH.to_owned(), set(&["post"])),
            (SERVER_USAGE_PATH.to_owned(), set(&["get"])),
            (SERVER_VOLUME_CREATE_PATH.to_owned(), set(&["post"])),
            (SERVER_VOLUME_PRUNE_PATH.to_owned(), set(&["post"])),
            (SERVER_VOLUME_REMOVE_PATH.to_owned(), set(&["post"])),
            (SESSION_PATH.to_owned(), set(&["get", "post", "delete"])),
            (PASSKEY_SIGN_IN_PATH.to_owned(), set(&["post"])),
            (PASSKEY_CHALLENGE_PATH.to_owned(), set(&["post"])),
            (REAUTH_PATH.to_owned(), set(&["post"])),
            (PASSKEY_REAUTH_PATH.to_owned(), set(&["post"])),
            (USERS_PATH.to_owned(), set(&["get", "post"])),
            (USER_PATH.to_owned(), set(&["delete"])),
            (USER_PASSWORD_PATH.to_owned(), set(&["put"])),
            (USER_SECOND_FACTOR_PATH.to_owned(), set(&["delete"])),
            (USER_SESSIONS_PATH.to_owned(), set(&["delete"])),
            (VERSION_PATH.to_owned(), set(&["get"])),
        ]
    }

    #[test]
    fn document_lists_every_path_with_its_methods() {
        let document = document();

        let mut expected = paths_before_servers();
        expected.extend(paths_from_servers());
        assert_eq!(methods(&document), expected);
        let listed: Vec<String> = methods(&document)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        assert_eq!(listed, PATHS);
        for (path, item) in document["paths"].as_object().unwrap() {
            for (method, operation) in item.as_object().unwrap() {
                let responses = keys(&operation["responses"]);
                // A terminal answers by switching to a WebSocket.
                let success: &[&str] = if path == SERVER_CONTAINER_TERMINAL_PATH {
                    &["101"]
                } else {
                    &["200", "201", "202", "204"]
                };
                assert!(
                    success.iter().any(|status| responses.contains(*status)),
                    "{method} {path}"
                );
                assert!(responses.contains("default"), "{method} {path}");
            }
        }
        assert_eq!(
            keys(&document["paths"][HEALTH_PATH]["get"]["responses"]),
            set(&["200", "503", "default"])
        );
        assert_eq!(
            keys(&document["paths"][SESSION_PATH]["delete"]["responses"]),
            set(&["204", "401", "403", "default"])
        );
        let cookie = |path: &str, method: &str, status: &str| {
            document["paths"][path][method]["responses"][status]["headers"]["Set-Cookie"]["schema"]
                .clone()
        };
        for (path, method, status) in [
            (SESSION_PATH, "post", "200"),
            (SESSION_PATH, "delete", "204"),
            (SESSION_PATH, "delete", "401"),
            (REAUTH_PATH, "post", "200"),
        ] {
            assert_eq!(
                cookie(path, method, status),
                json!({"type": "string"}),
                "{method} {path} {status}"
            );
        }
        assert_eq!(cookie(SESSION_PATH, "get", "200"), Value::Null);
    }

    #[test]
    fn operations_that_need_a_session_say_so() {
        let document = document();
        let schemes = &document["components"]["securitySchemes"];
        assert_eq!(
            schemes["bearer"],
            json!({"type": "http", "scheme": "bearer"})
        );
        assert_eq!(
            schemes["cookie"],
            json!({"type": "apiKey", "in": "cookie", "name": "__Host-rakitra-session"})
        );
        let paths = &document["paths"];
        let either = json!([{"bearer": []}, {"cookie": []}]);
        let or_root = json!([{"bearer": []}, {"cookie": []}, {}]);

        let public = [
            (HEALTH_PATH, "get"),
            (VERSION_PATH, "get"),
            (SESSION_PATH, "post"),
            (PASSKEY_CHALLENGE_PATH, "post"),
            (PASSKEY_SIGN_IN_PATH, "post"),
            // Webhook receivers: the webhook's secret is the proof (ADR 0014).
            (GITHUB_HOOK_PATH, "post"),
            (GITLAB_HOOK_PATH, "post"),
            // The join: the one-time token is the proof (ADR 0026).
            (AGENT_JOIN_PATH, "post"),
        ];
        // Root on the socket may call these without a session (ADR 0009).
        let emergency = [
            (USERS_PATH, "get"),
            (USERS_PATH, "post"),
            (USER_PASSWORD_PATH, "put"),
            (USER_SECOND_FACTOR_PATH, "delete"),
            (USER_SESSIONS_PATH, "delete"),
            (PANEL_MODE_PATH, "put"),
            (PANEL_DOMAIN_PATH, "put"),
            (HOST_FIREWALL_PATH, "post"),
            (HOST_FIREWALL_CONFIRM_PATH, "post"),
            (HOST_HARDEN_PATH, "post"),
            (HOST_ACME_PATH, "get"),
            (HOST_ACME_PATH, "put"),
        ];
        let (mut signed, mut by_root) = (0, 0);

        for (path, item) in paths.as_object().unwrap() {
            for (method, operation) in item.as_object().unwrap() {
                let at = (path.as_str(), method.as_str());
                if public.contains(&at) {
                    assert!(operation.get("security").is_none(), "{method} {path}");
                } else if emergency.contains(&at) {
                    assert_eq!(operation["security"], or_root, "{method} {path}");
                    by_root += 1;
                } else {
                    assert_eq!(operation["security"], either, "{method} {path}");
                    signed += 1;
                }
            }
        }
        assert_eq!((signed, by_root), (136, 12));
    }

    #[test]
    fn a_path_with_an_id_documents_it() {
        let document = document();

        for (path, method) in [
            (ACCOUNT_SESSION_PATH, "delete"),
            (ACCOUNT_TOKEN_PATH, "delete"),
            (ACCOUNT_PASSKEY_PATH, "delete"),
            (USER_PATH, "delete"),
            (PROJECT_PATH, "get"),
            (PROJECT_PATH, "delete"),
            (PROJECT_ENVIRONMENTS_PATH, "get"),
            (PROJECT_ENVIRONMENTS_PATH, "post"),
            (ENVIRONMENT_PATH, "get"),
            (ENVIRONMENT_PATH, "delete"),
            (ENVIRONMENT_APPS_PATH, "get"),
            (ENVIRONMENT_APPS_PATH, "post"),
            (APP_PATH, "get"),
            (APP_PATH, "delete"),
            (APP_CONTAINER_PATH, "put"),
            (APP_CONNECTIONS_PATH, "get"),
            (APP_CONNECTIONS_PATH, "post"),
            (APP_CONNECTION_PATH, "delete"),
            (APP_STRICT_PATH, "put"),
            (PROJECT_GRANTS_PATH, "get"),
            (PROJECT_GRANTS_PATH, "put"),
            (PROJECT_GRANT_PATH, "delete"),
            (ENVIRONMENT_GRANTS_PATH, "get"),
            (ENVIRONMENT_GRANTS_PATH, "put"),
            (ENVIRONMENT_GRANT_PATH, "delete"),
            (APP_DOMAINS_PATH, "get"),
            (APP_DOMAINS_PATH, "post"),
            (DOMAIN_PATH, "get"),
            (DOMAIN_PATH, "delete"),
            (DOMAIN_RENEW_PATH, "post"),
            (APP_ENV_PATH, "get"),
            (APP_GIT_PATH, "get"),
            (APP_GIT_PATH, "put"),
            (APP_GIT_PATH, "delete"),
            (APP_GIT_TOKEN_PATH, "put"),
            (APP_GIT_TOKEN_PATH, "delete"),
            (APP_GIT_WEBHOOK_PATH, "post"),
            (APP_GIT_WEBHOOK_PATH, "delete"),
            (USER_PASSWORD_PATH, "put"),
            (USER_SECOND_FACTOR_PATH, "delete"),
            (USER_SESSIONS_PATH, "delete"),
        ] {
            let parameters = &document["paths"][path][method]["parameters"];
            assert_eq!(parameters[0]["name"], "id", "{method} {path}");
            assert_eq!(parameters[0]["in"], "path");
            assert_eq!(parameters[0]["required"], true);
            assert_eq!(parameters[0]["schema"]["type"], "string");
            // A connection is also named in the path.
            let two = [
                APP_CONNECTION_PATH,
                PROJECT_GRANT_PATH,
                ENVIRONMENT_GRANT_PATH,
            ];
            let count = if two.contains(&path) { 2 } else { 1 };
            assert_eq!(parameters.as_array().unwrap().len(), count);
        }
    }

    #[test]
    fn user_requests_and_answers_are_as_documented() {
        let new: NewUserRequest =
            serde_json::from_value(json!({"username": "dev", "password": "a long password"}))
                .unwrap();
        let users = Users {
            users: vec![UserInfo {
                id: "u".to_owned(),
                username: "dev".to_owned(),
                role: Role::Owner,
            }],
        };

        assert_eq!(
            (new.username.as_str(), new.password.expose().as_str()),
            ("dev", "a long password")
        );
        for refused in [
            json!({"username": "dev", "password": "p", "admin": true}),
            json!({"username": "dev"}),
            json!({"password": "p"}),
        ] {
            assert!(
                serde_json::from_value::<NewUserRequest>(refused.clone()).is_err(),
                "{refused}"
            );
        }
        assert_eq!(
            serde_json::to_value(&users).unwrap(),
            json!({"users": [{"id": "u", "username": "dev", "role": "owner"}]})
        );
        let (names, required) = properties("Users");
        assert_eq!((names.clone(), required), (set(&["users"]), names));
        let (names, required) = properties("NewUserRequest");
        assert_eq!(
            (names, required),
            (
                set(&["username", "password", "role"]),
                set(&["username", "password"])
            )
        );
        assert_eq!(new.role, None);
    }

    #[test]
    fn operations_that_take_a_body_name_its_schema() {
        let document = document();
        let body =
            |path: &str, method: &str| document["paths"][path][method]["requestBody"].clone();

        assert_eq!(
            body(SESSION_PATH, "post"),
            json!({
                "content": {"application/json": {"schema": {"$ref": "#/components/schemas/SignInRequest"}}},
                "required": true
            })
        );
        for (path, method, name) in [
            (REAUTH_PATH, "post", "ReauthRequest"),
            (PASSWORD_PATH, "put", "NewPasswordRequest"),
            (TOTP_PATH, "put", "TotpConfirmation"),
            (USERS_PATH, "post", "NewUserRequest"),
            (USER_PASSWORD_PATH, "put", "NewPasswordRequest"),
            (PROJECTS_PATH, "post", "NewProjectRequest"),
            (PROJECT_ENVIRONMENTS_PATH, "post", "NewEnvironmentRequest"),
            (ENVIRONMENT_APPS_PATH, "post", "NewAppRequest"),
            (APP_CONTAINER_PATH, "put", "ContainerOptionsRequest"),
            (SERVER_CONTAINERS_PATH, "post", "NewServerContainer"),
            (SERVER_PODS_PATH, "post", "NewServerPod"),
            (SERVER_STACKS_PATH, "post", "NewServerStack"),
            (SERVER_SERVICE_ACTIONS_PATH, "post", "ServiceActionRequest"),
            (SERVER_IMAGE_PULL_PATH, "post", "ServerImageRequest"),
            (SERVER_IMAGE_TAG_PATH, "post", "ServerImageTagRequest"),
            (SERVER_IMAGE_PUSH_PATH, "post", "ServerImageRequest"),
            (SERVER_IMAGE_REMOVE_PATH, "post", "ServerImageRequest"),
            (SERVER_IMAGE_BUILD_PATH, "post", "ServerImageBuildRequest"),
            (SERVER_REGISTRY_PATH, "put", "RegistryLoginRequest"),
            (SERVER_SECRET_PATH, "put", "ServerItemValueRequest"),
            (SERVER_CONFIG_PATH, "put", "ServerItemValueRequest"),
            (SERVER_VOLUME_CREATE_PATH, "post", "ServerVolumeRequest"),
            (SERVER_VOLUME_REMOVE_PATH, "post", "ServerVolumeRequest"),
            (SERVER_NETWORK_CREATE_PATH, "post", "ServerNetworkRequest"),
            (
                SERVER_NETWORK_REMOVE_PATH,
                "post",
                "ServerNetworkRemoveRequest",
            ),
            (APP_CONNECTIONS_PATH, "post", "NewConnectionRequest"),
            (APP_STRICT_PATH, "put", "StrictRequest"),
            (PROJECT_GRANTS_PATH, "put", "SetGrantRequest"),
            (ENVIRONMENT_GRANTS_PATH, "put", "SetGrantRequest"),
            (ACCOUNT_TOKENS_PATH, "post", "NewApiTokenRequest"),
            (ACCOUNT_PASSKEYS_PATH, "post", "NewPasskeyRequest"),
            (PASSKEY_SIGN_IN_PATH, "post", "PasskeySignInRequest"),
            (PASSKEY_REAUTH_PATH, "post", "PasskeyAssertion"),
            (APP_DOMAINS_PATH, "post", "NewDomainRequest"),
            (APP_ENV_VAR_PATH, "put", "EnvValueRequest"),
            (APP_GIT_PATH, "put", "GitSourceRequest"),
            (APP_GIT_TOKEN_PATH, "put", "GitTokenRequest"),
        ] {
            assert_eq!(
                body(path, method)["content"][JSON]["schema"]["$ref"],
                format!("#/components/schemas/{name}"),
                "{method} {path}"
            );
            assert_eq!(body(path, method)["required"], true, "{method} {path}");
        }
        for (path, method) in [
            (TOTP_PATH, "post"),
            (TOTP_PATH, "delete"),
            (RECOVERY_CODES_PATH, "post"),
            (ACCOUNT_SESSIONS_PATH, "get"),
        ] {
            assert_eq!(body(path, method), Value::Null, "{method} {path}");
        }
        for (path, method) in [
            (HEALTH_PATH, "get"),
            (SESSION_PATH, "get"),
            (SESSION_PATH, "delete"),
        ] {
            assert_eq!(body(path, method), Value::Null, "{method} {path}");
        }
    }

    fn session_info() -> SessionInfo {
        SessionInfo {
            id: "0b8f6e1c-9a9e-4f55-8d0e-0d6b7f7d7c11".to_owned(),
            user: UserInfo {
                id: "5f0c3b9e-2b1d-4c8a-9f5e-3a2b1c0d9e8f".to_owned(),
                username: "ops".to_owned(),
                role: Role::Owner,
            },
            created_at_unix_ms: 1,
            last_seen_at_unix_ms: 2,
            expires_at_unix_ms: 3,
            sudo_until_unix_ms: Some(4),
            source: "socket:uid=1000".to_owned(),
            user_agent: Some("curl/8".to_owned()),
        }
    }

    #[test]
    fn a_secret_is_plain_text_on_the_wire_and_hidden_in_debug() {
        let secret = Secret::new("hunter2".to_owned());

        assert_eq!(format!("{secret:?}"), "Secret(..)");
        assert_eq!(serde_json::to_value(&secret).unwrap(), json!("hunter2"));
        let back: Secret = serde_json::from_str(r#""hunter2""#).unwrap();
        assert_eq!(back.expose(), "hunter2");
        assert_eq!(schema("Secret")["type"], "string");
        assert_eq!(schema("Secret")["format"], "password");
        let request: SignInRequest = serde_json::from_value(
            json!({"username": "ops", "password": "hunter2", "transport": "bearer"}),
        )
        .unwrap();
        assert!(!format!("{request:?}").contains("hunter2"));
    }

    #[test]
    fn a_sign_in_request_reads_as_documented() {
        let request: SignInRequest = serde_json::from_value(json!({
            "username": "ops",
            "password": "pw",
            "second_factor": {"totp": "287082"},
            "transport": "cookie"
        }))
        .unwrap();

        assert_eq!(request.username, "ops");
        assert_eq!(request.password.expose(), "pw");
        assert!(
            matches!(request.second_factor, Some(SecondFactor::Totp(code)) if code.clone().expose() == "287082")
        );
        assert_eq!(request.transport, Transport::Cookie);
        let (names, required) = properties("SignInRequest");
        assert_eq!(
            names,
            set(&["username", "password", "second_factor", "transport"])
        );
        assert_eq!(required, set(&["username", "password", "transport"]));
        assert_eq!(enum_values("Transport"), ["bearer", "cookie"]);
        let recovery: ReauthRequest = serde_json::from_value(json!({
            "password": "pw",
            "second_factor": {"recovery_code": "abcd-efgh"}
        }))
        .unwrap();
        assert!(
            matches!(recovery.second_factor, Some(SecondFactor::RecoveryCode(code)) if code.clone().expose() == "abcd-efgh")
        );
        let (names, required) = properties("ReauthRequest");
        assert_eq!(names, set(&["password", "second_factor"]));
        assert_eq!(required, set(&["password"]));
    }

    #[test]
    fn requests_survive_a_round_trip_and_leave_out_what_is_missing() {
        let request = SignInRequest {
            username: "ops".to_owned(),
            password: Secret::new("pw".to_owned()),
            second_factor: None,
            transport: Transport::Bearer,
        };

        let value = serde_json::to_value(&request).unwrap();

        assert_eq!(
            value,
            json!({"username": "ops", "password": "pw", "transport": "bearer"})
        );
        let reauth = ReauthRequest {
            password: Secret::new("pw".to_owned()),
            second_factor: Some(SecondFactor::RecoveryCode(Secret::new("c".to_owned()))),
        };
        assert_eq!(
            serde_json::to_value(&reauth).unwrap(),
            json!({"password": "pw", "second_factor": {"recovery_code": "c"}})
        );
    }

    #[test]
    fn requests_refuse_anything_they_do_not_know() {
        let refused = |value: Value| serde_json::from_value::<SignInRequest>(value).is_err();
        let base = || json!({"username": "ops", "password": "pw", "transport": "bearer"});

        assert!(!refused(base()));
        for (field, value) in [
            ("role", json!("owner")),
            ("transport", json!("header")),
            ("transport", json!("Bearer")),
            ("second_factor", json!({"totp": "1", "recovery_code": "2"})),
            ("second_factor", json!({"sms": "1"})),
            ("second_factor", json!("287082")),
            ("username", json!(1)),
            ("password", Value::Null),
        ] {
            let mut value_with = base();
            value_with[field] = value.clone();
            assert!(refused(value_with), "{field}: {value}");
        }
        for missing in ["username", "password", "transport"] {
            let mut without = base();
            without.as_object_mut().unwrap().remove(missing);
            assert!(refused(without), "{missing}");
        }
        assert!(
            serde_json::from_value::<ReauthRequest>(
                json!({"password": "pw", "transport": "bearer"})
            )
            .is_err()
        );
        assert!(serde_json::from_value::<ReauthRequest>(json!({})).is_err());
    }

    #[test]
    fn answers_about_sessions_serialize_as_documented() {
        let signed = SignedIn {
            session: session_info(),
            token: Some(Secret::new("rks1_x".to_owned())),
            csrf_token: None,
        };
        let current = CurrentSession {
            session: SessionInfo {
                sudo_until_unix_ms: None,
                user_agent: None,
                ..session_info()
            },
            csrf_token: Some(Secret::new("rkc1_y".to_owned())),
        };

        let signed = serde_json::to_value(&signed).unwrap();
        let current = serde_json::to_value(&current).unwrap();

        assert_eq!(signed["token"], "rks1_x");
        assert_eq!(signed["csrf_token"], Value::Null);
        assert_eq!(
            signed["session"]["user"],
            json!({"id": "5f0c3b9e-2b1d-4c8a-9f5e-3a2b1c0d9e8f", "username": "ops", "role": "owner"})
        );
        assert_eq!(current["csrf_token"], "rkc1_y");
        assert_eq!(current["session"]["sudo_until_unix_ms"], Value::Null);
        assert_eq!(current["session"]["user_agent"], Value::Null);
        for (name, value) in [
            ("SignedIn", &signed),
            ("CurrentSession", &current),
            ("SessionInfo", &signed["session"]),
            ("UserInfo", &signed["session"]["user"]),
        ] {
            let (names, required) = properties(name);
            assert_eq!((names.clone(), required), (keys(value), names), "{name}");
        }
        assert_eq!(enum_values("Role"), ["owner", "member"]);
        let back: SessionInfo = serde_json::from_value(signed["session"].clone()).unwrap();
        assert_eq!(back, session_info());
        let later: UserInfo = serde_json::from_value(
            json!({"id": "1", "username": "a", "role": "auditor", "email": "x"}),
        )
        .unwrap();
        assert_eq!(later.role, Role::Unknown);
    }

    #[test]
    fn every_reference_points_at_a_schema() {
        let text = serde_json::to_string(&document()).unwrap();
        let schemas = keys(&document()["components"]["schemas"]);
        let referenced: BTreeSet<String> = text
            .split("\"$ref\":\"#/components/schemas/")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap().to_owned())
            .collect();

        assert_eq!(referenced, schemas);
    }

    #[test]
    fn document_header_names_the_api_and_its_licence() {
        let document = document();

        assert_eq!(document["openapi"], "3.1.0");
        assert_eq!(document["info"]["title"], "Rakitra API");
        assert_eq!(document["info"]["version"], API_VERSION.to_string());
        assert_eq!(document["info"]["license"]["identifier"], "AGPL-3.0-only");
    }

    #[test]
    fn account_answers_serialize_as_documented() {
        let sessions = Sessions {
            current: "a".to_owned(),
            sessions: vec![session_info()],
        };
        let enrollment = TotpEnrollment {
            otpauth_uri: Secret::new("otpauth://totp/x".to_owned()),
            expires_at_unix_ms: 5,
        };
        let codes = RecoveryCodes {
            codes: vec![Secret::new("AAAA-BBBB-CCCC-DDDD".to_owned())],
        };

        let sessions = serde_json::to_value(&sessions).unwrap();
        let enrollment = serde_json::to_value(&enrollment).unwrap();
        let codes = serde_json::to_value(&codes).unwrap();

        assert_eq!(sessions["current"], "a");
        assert_eq!(sessions["sessions"][0]["user"]["username"], "ops");
        assert_eq!(
            enrollment,
            json!({"otpauth_uri": "otpauth://totp/x", "expires_at_unix_ms": 5})
        );
        assert_eq!(codes, json!({"codes": ["AAAA-BBBB-CCCC-DDDD"]}));
        for (name, value) in [
            ("Sessions", &sessions),
            ("TotpEnrollment", &enrollment),
            ("RecoveryCodes", &codes),
        ] {
            let (names, required) = properties(name);
            assert_eq!((names.clone(), required), (keys(value), names), "{name}");
        }
        assert!(
            !format!(
                "{:?}",
                RecoveryCodes {
                    codes: vec![Secret::new("x".to_owned())]
                }
            )
            .contains('x')
        );
    }

    #[test]
    fn account_requests_take_exactly_their_fields() {
        let password: NewPasswordRequest =
            serde_json::from_value(json!({"password": "a long new password"})).unwrap();
        let code: TotpConfirmation = serde_json::from_value(json!({"code": "287082"})).unwrap();

        assert_eq!(password.password.expose(), "a long new password");
        assert_eq!(code.code.expose(), "287082");
        assert!(
            serde_json::from_value::<NewPasswordRequest>(json!({"password": "x", "old": "y"}))
                .is_err()
        );
        assert!(serde_json::from_value::<NewPasswordRequest>(json!({})).is_err());
        assert!(
            serde_json::from_value::<TotpConfirmation>(json!({"code": "1", "secret": "s"}))
                .is_err()
        );
        assert!(serde_json::from_value::<TotpConfirmation>(json!({"code": 287_082})).is_err());
        assert_eq!(
            serde_json::to_value(NewPasswordRequest {
                password: Secret::new("p".to_owned())
            })
            .unwrap(),
            json!({"password": "p"})
        );
        assert_eq!(
            serde_json::to_value(TotpConfirmation {
                code: Secret::new("1".to_owned())
            })
            .unwrap(),
            json!({"code": "1"})
        );
        assert_eq!(properties("NewPasswordRequest").1, set(&["password"]));
        assert_eq!(properties("TotpConfirmation").1, set(&["code"]));
    }

    #[test]
    fn committed_document_matches_the_code() {
        let committed = include_str!("../../../docs/api/openapi.json");
        let generated = openapi().to_pretty_json().unwrap() + "\n";

        assert!(
            committed == generated,
            "docs/api/openapi.json is out of date; run `cargo xtask openapi` and commit it"
        );
    }
}
