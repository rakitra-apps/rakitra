//! Domain types shared by every Rakitra crate.
//!
//! Values that come from outside (HTTP, IPC, the database, the command
//! line) are parsed into these types once, at the boundary, so the rest of
//! the code only ever sees values that are already valid.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

mod backup;
mod command;
mod compose;
mod connection;
mod database;
mod domain;
mod env;
pub mod failpoint;
mod git;
mod git_auth;
mod health;
mod host;
mod id;
mod log;
mod name;
mod path;
mod port;
mod resource;
mod runtime;
mod server_item;
mod server_management;
mod text;
mod webhook;

pub use backup::{
    AccessKeyId, BACKUP_INTERVAL_HOURS, BACKUP_KEEP, BackupBucket, BackupPrefix, BackupRegion,
    ParseBackupError, S3Endpoint,
};
pub use command::{CommandArg, MAX_COMMAND_ARG_LEN, ParseCommandArgError};
pub use compose::{
    MAX_MOUNTS, MAX_SERVICE_ARGS, MAX_SERVICE_VARS, MAX_SERVICES, Mount, MountPath,
    ParseMountPathError, ParsePlainValueError, ParseServiceNameError, ParseServiceVarNameError,
    ParseVolumeNameError, PlainValue, Service, ServiceName, ServiceVar, ServiceVarName, Services,
    ServicesError, VolumeName,
};
pub use connection::{
    ConnectionAddress, ConnectionPort, MAX_CONNECTIONS_PER_APP, ParseConnectionAddressError,
    ParseConnectionPortError,
};
pub use database::{
    DatabaseEngine, DatabasePort, DatabaseRuntime, PASSWORD_VARIABLE, ParseDatabaseError,
};
pub use domain::{DomainHost, ParseDomainHostError};
pub use env::{EnvVarName, ParseEnvVarNameError};
pub use git::{
    GitBranch, GitUrl, MAX_GIT_BRANCH_LEN, MAX_GIT_URL_LEN, ParseGitBranchError, ParseGitUrlError,
};
pub use git_auth::{
    DEFAULT_GIT_USERNAME, GitToken, GitUsername, MAX_GIT_TOKEN_LEN, MAX_GIT_USERNAME_LEN,
    ParseGitTokenError, ParseGitUsernameError,
};
pub use health::{HealthPath, ParseHealthPathError};
pub use host::{Hostname, ParseHostnameError, ParseWildcardError, WildcardHost};
pub use id::{
    ApiTokenId, AppId, AuditEventId, BackupId, CertificateId, DatabaseId, DeploymentId,
    DnsProviderId, DomainId, EnvironmentId, ParseIdError, PasskeyId, ProjectId, ReleaseId,
    RequestId, ServerId, SessionId, UserId,
};
pub use log::{LogCursor, LogLines, MAX_LOG_CURSOR_LEN, ParseLogCursorError, ParseLogLinesError};
pub use name::{
    AppName, ConnectionName, DatabaseName, EnvironmentName, ParseNameError, PasskeyName,
    ProjectName, ServerName, TokenName, Username,
};
pub use path::{ParseReleasePathError, ReleasePath};
pub use port::{AppPort, ParsePortError};
pub use resource::{CpuQuota, MemorySize, ParseCpuQuotaError, ParseMemorySizeError};
pub use runtime::{
    AppRuntime, Capability, Container, ContainerEngine, ContainerOptions, ContainerPort,
    ImageDigest, ImageRef, MAX_IMAGE_REF_LEN, ParseCapabilityError, ParseContainerEngineError,
    ParseContainerPortError, ParseImageDigestError, ParseImageRefError, ParsePinnedImageError,
    PinnedImage,
};
pub use server_item::{ParseServerItemError, ServerItem, ServerItemKind, ServerItemName};
pub use server_management::{
    DEFAULT_FULL_SECONDS, LEVEL_FILE, MAX_FULL_SECONDS, ManagementLevel, ManagementState,
    ParseManagementLevelError,
};
pub use webhook::{
    MAX_WEBHOOK_DELIVERY_LEN, ParseWebhookDeliveryError, ParseWebhookProviderError,
    WebhookDelivery, WebhookProvider,
};

// Failpoints are for tests. Test builds keep debug assertions on; a release
// build has them off and stops here.
#[cfg(all(feature = "failpoints", not(debug_assertions)))]
compile_error!("the `failpoints` feature is for tests only and must not be in a release build");
