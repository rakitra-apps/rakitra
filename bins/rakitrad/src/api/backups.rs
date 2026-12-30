//! Backups (ADR 0063). The storage is the owner's. Reading a database's
//! backups takes a viewer of its environment, making one a developer, and
//! the schedule, which removes old backups, an admin.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    BackupInfo, BackupScheduleInfo, BackupStorage, BackupStorageInfo, Backups, DatabaseBackups,
    ErrorCode, OwnBackupSchedule, RestoreInfo, RestoreRequest, SetBackupStorageRequest,
};
use rakitra_core::{BackupId, DatabaseId, S3Endpoint};
use rakitra_db::{
    Backup, BackupSchedule, BackupSubject, BackupTarget, DbError, Restore, RestoreState,
};
use secrecy::SecretString;
use tracing::error;

use super::{App, answer, failure};
use crate::access::{Peer, Resource, ops};

/// The longest secret key of a storage, in bytes.
const MAX_SECRET_LEN: usize = 256;

/// The database a `/v1/databases/{id}/…` path names, or, returned from the
/// handler, the answer for one that is not there.
macro_rules! found {
    ($caller:expr, $app:expr, $uri:expr) => {{
        if let Err(why) = $caller.not_bare_root() {
            return $crate::api::denied(why);
        }
        let id: DatabaseId = id!($uri);
        match $app.database.managed_database(id).await {
            Ok(Some(found)) => found,
            Ok(None) => return failure(ErrorCode::NotFound),
            Err(cause) => return refused(&cause),
        }
    }};
}

/// `GET /v1/backup-storage`.
pub(super) async fn storage(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    match app.database.backup_target().await {
        Ok(target) => answer(
            StatusCode::OK,
            &BackupStorage {
                storage: target.map(|target| BackupStorageInfo {
                    endpoint: target.endpoint.to_string(),
                    region: target.region.as_str().to_owned(),
                    bucket: target.bucket.as_str().to_owned(),
                    prefix: target.prefix.as_str().to_owned(),
                    access_key_id: target.access_key.as_str().to_owned(),
                }),
            },
        ),
        Err(cause) => refused(&cause),
    }
}

/// `PUT /v1/backup-storage`.
pub(super) async fn set_storage(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ManageServers);
    let new = body!(request, SetBackupStorageRequest);
    let secret = SecretString::from(new.secret_access_key.expose());
    let (Ok(endpoint), Ok(region), Ok(bucket), Ok(prefix), Ok(access_key)) = (
        new.endpoint.parse::<S3Endpoint>(),
        new.region.parse(),
        new.bucket.parse(),
        new.prefix.parse(),
        new.access_key_id.parse(),
    ) else {
        return failure(ErrorCode::BadRequest);
    };
    if !(1..=MAX_SECRET_LEN).contains(&secrecy::ExposeSecret::expose_secret(&secret).len()) {
        return failure(ErrorCode::BadRequest);
    }
    let target = BackupTarget {
        endpoint,
        region,
        bucket,
        prefix,
        access_key,
    };
    match app
        .database
        .set_backup_target(permit.actor(), &app.keyring, &target, &secret)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(cause) => refused(&cause),
    }
}

/// `DELETE /v1/backup-storage`.
pub(super) async fn remove_storage(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageServers);
    match app.database.remove_backup_target(permit.actor()).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(cause) => refused(&cause),
    }
}

/// `GET /v1/backups`.
pub(super) async fn all(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    match app.database.backup_records().await {
        Ok(records) => answer(
            StatusCode::OK,
            &Backups {
                backups: records.into_iter().map(info).collect(),
            },
        ),
        Err(cause) => refused(&cause),
    }
}

/// `POST /v1/backups`: Rakitra's own database.
pub(super) async fn start_own(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageServers);
    if !app.backups.can_back_up() {
        return failure(ErrorCode::Unavailable);
    }
    match app.database.backup_target().await {
        Ok(Some(_)) => {}
        Ok(None) => return failure(ErrorCode::Conflict),
        Err(cause) => return refused(&cause),
    }
    let started = app
        .database
        .start_backup(permit.actor(), BackupSubject::Rakitra)
        .await;
    match started {
        Ok(backup) => {
            let backups = app.backups();
            let carried = backup.clone();
            tokio::spawn(async move { backups.carry_out(carried).await });
            answer(StatusCode::ACCEPTED, &info(backup))
        }
        Err(cause) => refused(&cause),
    }
}

/// `GET /v1/backup-schedule`.
pub(super) async fn own_schedule(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    match app.database.backup_schedule(BackupSubject::Rakitra).await {
        Ok(schedule) => answer(
            StatusCode::OK,
            &OwnBackupSchedule {
                schedule: schedule.map(schedule_info),
            },
        ),
        Err(cause) => refused(&cause),
    }
}

/// `PUT /v1/backup-schedule`.
pub(super) async fn set_own_schedule(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ManageServers);
    let new = body!(request, BackupScheduleInfo);
    let schedule = BackupSchedule {
        interval_hours: new.interval_hours,
        keep: new.keep,
    };
    schedule_as(&app, permit.actor(), BackupSubject::Rakitra, Some(schedule)).await
}

/// `DELETE /v1/backup-schedule`.
pub(super) async fn remove_own_schedule(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageServers);
    schedule_as(&app, permit.actor(), BackupSubject::Rakitra, None).await
}

/// `schedule` as the API shows it.
const fn schedule_info(schedule: BackupSchedule) -> BackupScheduleInfo {
    BackupScheduleInfo {
        interval_hours: schedule.interval_hours,
        keep: schedule.keep,
    }
}

/// `GET /v1/databases/{id}/backups`.
pub(super) async fn list(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let record = found!(caller, app, &uri);
    let on = Resource::Environment(record.environment_id);
    let _permit = permit_on!(caller, app, ops::Read, on);
    let subject = BackupSubject::Database(record.id);
    let found = async {
        Ok::<_, DbError>((
            app.database.backup_schedule(subject).await?,
            app.database.backups_of(subject).await?,
            app.database.restore_of(record.id).await?,
        ))
    };
    match found.await {
        Ok((schedule, records, restore)) => answer(
            StatusCode::OK,
            &DatabaseBackups {
                schedule: schedule.map(schedule_info),
                backups: records.into_iter().map(info).collect(),
                restore: restore.map(restore_info),
            },
        ),
        Err(cause) => refused(&cause),
    }
}

/// `POST /v1/databases/{id}/backups`.
pub(super) async fn start(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let record = found!(caller, app, &uri);
    let on = Resource::Environment(record.environment_id);
    let permit = permit_on!(caller, app, ops::Change, on);
    if !app.backups.can_back_up() || !app.databases.can_provision() {
        return failure(ErrorCode::Unavailable);
    }
    match app.database.backup_target().await {
        Ok(Some(_)) if record.ready => {}
        Ok(_) => return failure(ErrorCode::Conflict),
        Err(cause) => return refused(&cause),
    }
    let started = app
        .database
        .start_backup(permit.actor(), BackupSubject::Database(record.id))
        .await;
    match started {
        Ok(backup) => {
            let backups = app.backups();
            let carried = backup.clone();
            tokio::spawn(async move { backups.carry_out(carried).await });
            answer(StatusCode::ACCEPTED, &info(backup))
        }
        Err(cause) => refused(&cause),
    }
}

/// `POST /v1/databases/{id}/restore`.
pub(super) async fn restore(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let record = found!(caller, app, request.uri());
    let on = Resource::Environment(record.environment_id);
    let permit = permit_on!(caller, app, ops::RestoreDatabase, on);
    if !app.backups.can_back_up() || !app.databases.can_provision() {
        return failure(ErrorCode::Unavailable);
    }
    let new = body!(request, RestoreRequest);
    let Ok(backup) = new.backup_id.parse::<BackupId>() else {
        return failure(ErrorCode::BadRequest);
    };
    let backup = match app.database.backup_record(backup).await {
        Ok(Some(backup)) => backup,
        Ok(None) => return failure(ErrorCode::NotFound),
        Err(cause) => return refused(&cause),
    };
    // Another database's backup may hold what this environment's members
    // may not read, so only who manages the server moves it here.
    if backup.database_id != Some(record.id) {
        let _owner = permit!(caller, app, ops::ManageServers);
    }
    match app.database.backup_target().await {
        Ok(Some(_)) if record.ready => {}
        Ok(_) => return failure(ErrorCode::Conflict),
        Err(cause) => return refused(&cause),
    }
    let Some(held) = app.databases.hold(record.id) else {
        return failure(ErrorCode::InUse);
    };
    let started = async {
        let backup = app
            .database
            .start_restore(permit.actor(), record.id, backup.id)
            .await?;
        Ok::<_, DbError>(backup)
    };
    let backup = match started.await {
        Ok(backup) => backup,
        Err(cause) => return refused(&cause),
    };
    // Once the restore is recorded it has to run, whatever reading it back
    // gives: nothing else would end it before the next start.
    let running = RestoreInfo {
        backup_id: backup.id.to_string(),
        state: RestoreState::Running.as_str().to_owned(),
        error: None,
        started_at_unix_ms: crate::now_unix_ms(),
        finished_at_unix_ms: None,
    };
    // An error here would say that nothing happens while the database is
    // being replaced, so what was just recorded is answered instead.
    let info = match app.database.restore_of(record.id).await {
        Ok(Some(restore)) => restore_info(restore),
        unread => {
            error!(?unread, "a restore that started could not be read back");
            running
        }
    };
    let backups = app.backups();
    tokio::spawn(async move { backups.restore(record, backup, held).await });
    answer(StatusCode::ACCEPTED, &info)
}

/// `PUT /v1/databases/{id}/backup-schedule`.
pub(super) async fn set_schedule(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let record = found!(caller, app, request.uri());
    let on = Resource::Environment(record.environment_id);
    let permit = permit_on!(caller, app, ops::Administer, on);
    let new = body!(request, BackupScheduleInfo);
    let schedule = BackupSchedule {
        interval_hours: new.interval_hours,
        keep: new.keep,
    };
    let subject = BackupSubject::Database(record.id);
    schedule_as(&app, permit.actor(), subject, Some(schedule)).await
}

/// `DELETE /v1/databases/{id}/backup-schedule`.
pub(super) async fn remove_schedule(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let record = found!(caller, app, &uri);
    let on = Resource::Environment(record.environment_id);
    let permit = permit_on!(caller, app, ops::Administer, on);
    let subject = BackupSubject::Database(record.id);
    schedule_as(&app, permit.actor(), subject, None).await
}

async fn schedule_as(
    app: &App,
    actor: &rakitra_db::Actor,
    subject: BackupSubject,
    schedule: Option<BackupSchedule>,
) -> Response {
    match app
        .database
        .set_backup_schedule(actor, subject, schedule)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(cause) => refused(&cause),
    }
}

/// `record` as the API shows it: without its name in storage.
fn info(record: Backup) -> BackupInfo {
    BackupInfo {
        id: record.id.to_string(),
        database_id: record.database_id.map(|id| id.to_string()),
        name: record.name,
        engine: record.engine.map(|engine| engine.as_str().to_owned()),
        state: record.state.as_str().to_owned(),
        size_bytes: record.size_bytes,
        error: record.error,
        created_at_unix_ms: record.created_at_unix_ms,
        finished_at_unix_ms: record.finished_at_unix_ms,
    }
}

/// `restore` as the API shows it.
fn restore_info(restore: Restore) -> RestoreInfo {
    RestoreInfo {
        backup_id: restore.backup_id.to_string(),
        state: restore.state.as_str().to_owned(),
        error: restore.error,
        started_at_unix_ms: restore.started_at_unix_ms,
        finished_at_unix_ms: restore.finished_at_unix_ms,
    }
}

/// The answer to what the database refused.
fn refused(cause: &DbError) -> Response {
    failure(match cause {
        DbError::NotFound { .. } => ErrorCode::NotFound,
        DbError::Invalid { .. } => ErrorCode::BadRequest,
        DbError::InUse { .. } => ErrorCode::InUse,
        DbError::SudoEnded => ErrorCode::ReauthRequired,
        cause => {
            error!(error = %cause, "a backup operation failed");
            ErrorCode::Internal
        }
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{BACKUP_SCHEDULE_PATH, BACKUPS_PATH};
    use serde_json::json;

    use super::super::session::tests::{bearer, fixture};
    use super::super::tests::assert_error;
    use super::*;

    #[tokio::test]
    async fn the_schedule_of_rakitras_own_database_is_set_read_and_removed() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let auth = [bearer(&f.signed_in("bearer").await)];
        let read = async || {
            f.send("GET", BACKUP_SCHEDULE_PATH, &auth, None)
                .await
                .json()
        };

        assert_eq!(read().await, json!({}));
        let schedule = json!({"interval_hours": 24, "keep": 7});
        let set = f
            .send("PUT", BACKUP_SCHEDULE_PATH, &auth, Some(&schedule))
            .await;
        assert_eq!(set.status, 204, "{set:?}");
        assert_eq!(read().await, json!({"schedule": schedule}));

        let refused = json!({"interval_hours": 0, "keep": 7});
        let set = f
            .send("PUT", BACKUP_SCHEDULE_PATH, &auth, Some(&refused))
            .await;
        assert_eq!(set.status, 400, "{set:?}");

        let removed = f.send("DELETE", BACKUP_SCHEDULE_PATH, &auth, None).await;
        assert_eq!(removed.status, 204, "{removed:?}");
        assert_eq!(read().await, json!({}));
    }

    #[tokio::test]
    async fn a_server_with_nowhere_to_put_a_backup_together_makes_none() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let auth = [bearer(&f.signed_in("bearer").await)];

        let started = f.send("POST", BACKUPS_PATH, &auth, None).await;

        assert_error(&started, ErrorCode::Unavailable);
    }
}
