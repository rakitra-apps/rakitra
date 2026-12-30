//! Backups (ADR 0063): their types and their paths in the document.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};
use utoipa::openapi::{PathsBuilder, ResponseBuilder, Responses};

use super::databases::change;
use super::{Secret, error, json_response, operation, signed_in, with_body, with_id, workloads};

/// `GET`: the storage backups go to ([`BackupStorage`]); `PUT`: set it
/// ([`SetBackupStorageRequest`]); `DELETE`: forget it.
pub const BACKUP_STORAGE_PATH: &str = "/v1/backup-storage";

/// `GET`: every backup, those of deleted databases included ([`Backups`]);
/// `POST`: make one of Rakitra's own database now (answered with
/// [`BackupInfo`]).
pub const BACKUPS_PATH: &str = "/v1/backups";

/// `GET`: the backups of a database ([`DatabaseBackups`]); `POST`: make one
/// now (answered with [`BackupInfo`]).
pub const DATABASE_BACKUPS_PATH: &str = "/v1/databases/{id}/backups";

/// `PUT`: back the database up on a schedule ([`BackupScheduleInfo`]);
/// `DELETE`: stop.
pub const DATABASE_BACKUP_SCHEDULE_PATH: &str = "/v1/databases/{id}/backup-schedule";

/// `GET`: the schedule of Rakitra's own database ([`OwnBackupSchedule`]);
/// `PUT`: set it ([`BackupScheduleInfo`]); `DELETE`: stop.
pub const BACKUP_SCHEDULE_PATH: &str = "/v1/backup-schedule";

/// The answer of `GET /v1/backup-schedule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OwnBackupSchedule {
    /// The schedule, absent when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<BackupScheduleInfo>,
}

/// `POST`: replace what a database holds with a backup
/// ([`RestoreRequest`], answered with [`RestoreInfo`]).
pub const DATABASE_RESTORE_PATH: &str = "/v1/databases/{id}/restore";

/// The body of [`DATABASE_RESTORE_PATH`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    /// The backup to restore.
    pub backup_id: String,
}

/// The last restore into a database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RestoreInfo {
    /// The backup.
    pub backup_id: String,
    /// `running`, `done` or `failed`.
    pub state: String,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When it started, in Unix milliseconds.
    pub started_at_unix_ms: i64,
    /// When it ended, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_unix_ms: Option<i64>,
}

/// The storage backups go to. Its secret key is never part of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BackupStorageInfo {
    /// Its HTTPS address.
    pub endpoint: String,
    /// The region requests are signed for.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// What object names start with; may be empty.
    pub prefix: String,
    /// The id of the key that signs requests.
    pub access_key_id: String,
}

/// The answer of `GET /v1/backup-storage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BackupStorage {
    /// The storage, absent when none is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<BackupStorageInfo>,
}

/// The body of `PUT /v1/backup-storage`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetBackupStorageRequest {
    /// `https://host` or `https://host:port`.
    pub endpoint: String,
    /// The region, for example `us-east-1` or `auto`.
    pub region: String,
    /// The bucket, which must exist.
    pub bucket: String,
    /// What object names start with; may be empty.
    #[serde(default)]
    pub prefix: String,
    /// The id of the key that signs requests.
    pub access_key_id: String,
    /// Its secret: 1 to 256 bytes. It is sealed and never shown again.
    pub secret_access_key: Secret,
}

/// A backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BackupInfo {
    /// Its id.
    pub id: String,
    /// The database it is of; absent for Rakitra's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_id: Option<String>,
    /// The database's name when it was made.
    pub name: String,
    /// The database's engine; absent for Rakitra's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// `running`, `stored` or `failed`.
    pub state: String,
    /// The size in storage, once stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When it started, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it ended, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_unix_ms: Option<i64>,
}

/// Backups, newest first, at most a thousand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Backups {
    /// The backups.
    pub backups: Vec<BackupInfo>,
}

/// How often a database is backed up and how many backups stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BackupScheduleInfo {
    /// The hours from one backup to the next, 1 to 720.
    pub interval_hours: u32,
    /// How many stored backups stay, 1 to 365.
    pub keep: u32,
}

/// The answer of `GET /v1/databases/{id}/backups`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DatabaseBackups {
    /// The schedule, absent when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<BackupScheduleInfo>,
    /// The backups, newest first.
    pub backups: Vec<BackupInfo>,
    /// The last restore into the database, absent when there was none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreInfo>,
}

pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let no_content = |description| {
        Responses::builder().response(
            "204",
            ResponseBuilder::new().description(description).build(),
        )
    };
    let storage = operation(
        "backup_storage",
        "The storage backups go to",
        workloads::read("The storage", "BackupStorage"),
    );
    let set_storage = with_body(
        change(
            "set_backup_storage",
            "Sets the storage backups go to",
            no_content("Set"),
        ),
        "SetBackupStorageRequest",
    );
    let remove_storage = change(
        "remove_backup_storage",
        "Forgets the storage; what is in it stays",
        no_content("Forgotten"),
    );
    let all = operation(
        "backups",
        "Every backup, those of deleted databases included",
        workloads::read("The backups", "Backups"),
    );
    let start_own = change(
        "back_up_rakitra",
        "Makes a backup of Rakitra's own database now; it runs in the background",
        Responses::builder()
            .response("202", json_response("The backup", "BackupInfo"))
            .response(
                "409",
                error("in_use: one is running, or conflict: no storage"),
            )
            .response("503", error("unavailable: this server makes no backups")),
    );
    let own = operation(
        "rakitra_backup_schedule",
        "The schedule of the backups of Rakitra's own database",
        workloads::read("The schedule", "OwnBackupSchedule"),
    );
    let set_own = with_body(
        change(
            "set_rakitra_backup_schedule",
            "Backs Rakitra's own database up on a schedule",
            no_content("Set"),
        ),
        "BackupScheduleInfo",
    );
    let remove_own = change(
        "remove_rakitra_backup_schedule",
        "Stops the scheduled backups of Rakitra's own database",
        no_content("Stopped"),
    );
    add_database_paths(paths)
        .path(
            BACKUP_SCHEDULE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, signed_in(own))
                .operation(HttpMethod::Put, set_own)
                .operation(HttpMethod::Delete, remove_own)
                .build(),
        )
        .path(
            BACKUP_STORAGE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, signed_in(storage))
                .operation(HttpMethod::Put, set_storage)
                .operation(HttpMethod::Delete, remove_storage)
                .build(),
        )
        .path(
            BACKUPS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, signed_in(all))
                .operation(HttpMethod::Post, start_own)
                .build(),
        )
}

/// The backups and the restore of one database.
fn add_database_paths(paths: PathsBuilder) -> PathsBuilder {
    let database = "The database's id";
    let no_content = |description| {
        Responses::builder().response(
            "204",
            ResponseBuilder::new().description(description).build(),
        )
    };
    let of_database = operation(
        "database_backups",
        "The backups of a database and its schedule",
        workloads::read("The backups", "DatabaseBackups"),
    );
    let start = change(
        "back_up_database",
        "Makes a backup now; it runs in the background",
        Responses::builder()
            .response("202", json_response("The backup", "BackupInfo"))
            .response(
                "409",
                error("in_use: one is running, or conflict: not ready or no storage"),
            )
            .response("503", error("unavailable: this server makes no backups")),
    );
    let schedule = with_body(
        change(
            "set_backup_schedule",
            "Backs a database up on a schedule",
            no_content("Set"),
        ),
        "BackupScheduleInfo",
    );
    let restore = with_body(
        change(
            "restore_database",
            "Replaces what a database holds with a backup; it runs in the background",
            Responses::builder()
                .response("202", json_response("The restore", "RestoreInfo"))
                .response(
                    "409",
                    error("in_use: the database is busy, or conflict: not ready or no storage"),
                )
                .response("503", error("unavailable: this server makes no restores")),
        ),
        "RestoreRequest",
    );
    let unschedule = change(
        "remove_backup_schedule",
        "Stops the scheduled backups of a database",
        no_content("Stopped"),
    );
    paths
        .path(
            DATABASE_BACKUPS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, with_id(signed_in(of_database), database))
                .operation(HttpMethod::Post, with_id(start, database))
                .build(),
        )
        .path(
            DATABASE_RESTORE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, with_id(restore, database))
                .build(),
        )
        .path(
            DATABASE_BACKUP_SCHEDULE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Put, with_id(schedule, database))
                .operation(HttpMethod::Delete, with_id(unschedule, database))
                .build(),
        )
}
