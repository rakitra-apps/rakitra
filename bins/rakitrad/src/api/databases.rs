//! Managed databases (ADR 0062). Reading takes a viewer of the database's
//! environment, creating and attaching a developer, deleting an admin.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    AttachDatabaseRequest, AttachedApp, DEFAULT_DATABASE_ENV, DatabaseInfo, Databases, ErrorCode,
    NewDatabaseRequest,
};
use rakitra_core::{
    AppId, DatabaseEngine, DatabaseId, DatabaseName, DatabaseRuntime, EnvVarName, MemorySize,
};
use rakitra_db::{DbError, ManagedDatabase, NewDatabase, ServerRole};
use tracing::error;

use super::{App, answer, failure, path_segment};
use crate::access::{Peer, Resource, ops};
use crate::databases;

/// The database a `/v1/databases/{id}…` path names, or, returned from the
/// handler, the answer for one that is not there. Only the permit that
/// follows says whether the caller may know of it.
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

/// `GET /v1/databases`.
pub(super) async fn list(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let (_permit, shown) = permit_listing!(caller, app);
    let found = match app.database.managed_databases().await {
        Ok(found) => found,
        Err(cause) => return refused(&cause),
    };
    let mut databases = Vec::with_capacity(found.len());
    for record in found {
        if !shown.is_all() {
            match app.database.environment(record.environment_id).await {
                Ok(Some(environment))
                    if shown.environment(environment.project_id, environment.id) => {}
                Ok(_) => continue,
                Err(cause) => return refused(&cause),
            }
        }
        match info(&app, record).await {
            Ok(shown) => databases.push(shown),
            Err(cause) => return refused(&cause),
        }
    }
    answer(StatusCode::OK, &Databases { databases })
}

/// `GET /v1/databases/{id}`.
pub(super) async fn get(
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
    shown(&app, StatusCode::OK, record).await
}

/// `POST /v1/environments/{id}/databases`.
pub(super) async fn create(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let environment_id = id!(request.uri());
    let on = Resource::Environment(environment_id);
    let permit = permit_on!(caller, app, ops::Change, on);
    let new = body!(request, NewDatabaseRequest);
    let (Ok(name), Ok(engine)) = (
        new.name.parse::<DatabaseName>(),
        new.engine.parse::<DatabaseEngine>(),
    ) else {
        return failure(ErrorCode::BadRequest);
    };
    let memory = new
        .memory
        .as_deref()
        .unwrap_or(databases::default_memory(engine));
    let Ok(memory) = memory.parse::<MemorySize>() else {
        return failure(ErrorCode::MemoryInvalid);
    };
    let server_id = match app.database.servers().await {
        Ok(servers) => servers
            .into_iter()
            .find(|server| server.role == ServerRole::Main),
        Err(cause) => return refused(&cause),
    };
    let Some(server_id) = server_id.map(|server| server.id) else {
        return failure(ErrorCode::Unavailable);
    };
    if !app.databases.can_provision() {
        return failure(ErrorCode::Unavailable);
    }
    let runtime = if new.native {
        DatabaseRuntime::Native
    } else {
        DatabaseRuntime::Container
    };
    let new = NewDatabase {
        environment_id,
        server_id,
        name,
        engine,
        runtime,
        memory,
    };
    // Held before the record can be read: one that is neither ready nor
    // held is shown as failed.
    let id = DatabaseId::generate();
    let Some(held) = app.databases.hold(id) else {
        return failure(ErrorCode::Internal);
    };
    let made = app
        .database
        .create_database_as(id, permit.actor(), &app.keyring, &new)
        .await;
    let record = match made {
        Ok(record) => record,
        Err(cause) => return refused(&cause),
    };
    tokio::spawn(databases::provision(
        app.databases.clone(),
        app.helper.clone(),
        app.database.clone(),
        Arc::clone(&app.keyring),
        record.clone(),
        held,
    ));
    shown(&app, StatusCode::ACCEPTED, record).await
}

/// `DELETE /v1/databases/{id}`.
pub(super) async fn delete(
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
    let Some(_held) = app.databases.hold(record.id) else {
        return failure(ErrorCode::Conflict);
    };
    // Checked before anything on the server is touched; nothing can attach
    // while the database is held.
    match app.database.database_apps(record.id).await {
        Ok(apps) if apps.is_empty() => {}
        Ok(_) => return failure(ErrorCode::InUse),
        Err(cause) => return refused(&cause),
    }
    if let Err(cause) = databases::remove(&app.helper, &record).await {
        error!(
            database = %record.name,
            error = format!("{cause:#}"),
            "removing a database from the server failed"
        );
        return failure(ErrorCode::Unavailable);
    }
    match app
        .database
        .delete_database(permit.actor(), record.id)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(cause) => refused(&cause),
    }
}

/// `POST /v1/databases/{id}/apps`.
pub(super) async fn attach(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let record = found!(caller, app, request.uri());
    let on = Resource::Environment(record.environment_id);
    let permit = permit_on!(caller, app, ops::Change, on);
    let new = body!(request, AttachDatabaseRequest);
    let env_name = new.env_name.as_deref().unwrap_or(DEFAULT_DATABASE_ENV);
    let (Ok(app_id), Ok(env_name)) = (new.app_id.parse::<AppId>(), env_name.parse::<EnvVarName>())
    else {
        return failure(ErrorCode::BadRequest);
    };
    let other = permit_on!(caller, app, ops::Change, Resource::App(app_id));
    let permit = permit.and(&other);
    let Some(held) = app.databases.hold(record.id) else {
        return failure(ErrorCode::Conflict);
    };
    let attached = app
        .database
        .attach_database(
            permit.actor(),
            Arc::clone(&app.keyring),
            record.id,
            app_id,
            &env_name,
        )
        .await;
    drop(held);
    if let Err(cause) = attached {
        return refused(&cause);
    }
    app.deploys.network_changed();
    shown(&app, StatusCode::OK, record).await
}

/// `DELETE /v1/databases/{id}/apps/{app_id}`.
pub(super) async fn detach(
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
    let Some(app_id) = path_segment::<AppId>(&uri, 5) else {
        return failure(ErrorCode::NotFound);
    };
    let other = permit_on!(caller, app, ops::Change, Resource::App(app_id));
    let permit = permit.and(&other);
    let detached = app
        .database
        .detach_database(permit.actor(), record.id, app_id)
        .await;
    if let Err(cause) = detached {
        return refused(&cause);
    }
    app.deploys.network_changed();
    StatusCode::NO_CONTENT.into_response()
}

/// `record` as the API shows it, with `status`.
async fn shown(app: &App, status: StatusCode, record: ManagedDatabase) -> Response {
    match info(app, record).await {
        Ok(shown) => answer(status, &shown),
        Err(cause) => refused(&cause),
    }
}

async fn info(app: &App, record: ManagedDatabase) -> Result<DatabaseInfo, DbError> {
    // Asked before the record is read again: work marks a database ready
    // before it lets it go, so an idle one is never shown with what it was
    // before that work ended.
    let busy = app.databases.is_busy(record.id);
    let record = app
        .database
        .managed_database(record.id)
        .await?
        .unwrap_or(record);
    let apps = app.database.database_apps(record.id).await?;
    Ok(DatabaseInfo {
        id: record.id.to_string(),
        environment_id: record.environment_id.to_string(),
        name: record.name.to_string(),
        engine: record.engine.as_str().to_owned(),
        runtime: record.runtime.as_str().to_owned(),
        port: record.loopback_port(),
        memory_bytes: record.memory.bytes(),
        ready: record.ready,
        busy,
        created_at_unix_ms: record.created_at_unix_ms,
        apps: apps
            .into_iter()
            .map(|attached| AttachedApp {
                app_id: attached.app_id.to_string(),
                env_name: attached.env_name.as_str().to_owned(),
            })
            .collect(),
    })
}

/// The answer to what the database refused.
fn refused(cause: &DbError) -> Response {
    failure(match cause {
        DbError::NotFound { .. } => ErrorCode::NotFound,
        DbError::Invalid { .. } => ErrorCode::BadRequest,
        DbError::Duplicate { .. } => ErrorCode::NameTaken,
        DbError::InUse { .. } => ErrorCode::InUse,
        DbError::Full { .. } | DbError::TooLarge { .. } => ErrorCode::Conflict,
        DbError::SudoEnded => ErrorCode::ReauthRequired,
        cause => {
            error!(error = %cause, "a database operation failed");
            ErrorCode::Internal
        }
    })
}
