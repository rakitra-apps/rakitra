//! Rakitra's own secrets and configs of a server (ADR 0052). They live in
//! main's database, sealed; a secret is never answered back.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{
    ErrorCode, ServerConfigValue, ServerItemList, ServerItemSummary, ServerItemValueRequest,
};
use rakitra_core::{ServerItem, ServerItemKind};
use rakitra_crypto::CryptoError;
use rakitra_db::DbError;
use secrecy::{ExposeSecret as _, SecretString};
use tracing::error;

use super::super::{App, answer, failure, path_segment};
use super::server;
use crate::access::{Peer, ops};

/// The answer to what the database said.
fn refused(cause: &DbError) -> Response {
    failure(match cause {
        DbError::NotFound { .. } => ErrorCode::NotFound,
        DbError::Full { .. } | DbError::InUse { .. } => ErrorCode::Conflict,
        DbError::Crypto(CryptoError::InvalidServerItem) => ErrorCode::BadRequest,
        other => {
            error!(error = %other, "reading or writing a secret or config failed");
            ErrorCode::Unavailable
        }
    })
}

/// The item `uri` names, on a server that exists.
async fn item_of(app: &App, uri: &Uri, kind: ServerItemKind) -> Result<ServerItem, ErrorCode> {
    let server = server(app, uri).await?;
    let name = path_segment(uri, 5).ok_or(ErrorCode::NotFound)?;
    Ok(ServerItem {
        server: server.id,
        kind,
        name,
    })
}

macro_rules! kind_handlers {
    ($kind:ident, $list:ident, $set:ident, $remove:ident) => {
        /// `GET`: the names, never the values.
        pub(crate) async fn $list(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            uri: Uri,
            method: Method,
            headers: HeaderMap,
        ) -> Response {
            let caller = caller!(app, peer, &method, &headers);
            let _permit = permit!(caller, app, ops::Read);
            list(&app, &uri, ServerItemKind::$kind).await
        }

        /// `PUT`: makes or replaces one.
        pub(crate) async fn $set(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            request: Request,
        ) -> Response {
            let caller = caller!(app, peer, request.method(), request.headers());
            let permit = permit!(caller, app, ops::ManageResources);
            let uri = request.uri().clone();
            let item = match item_of(&app, &uri, ServerItemKind::$kind).await {
                Ok(item) => item,
                Err(code) => return failure(code),
            };
            let new = body!(request, ServerItemValueRequest);
            let value = SecretString::from(new.value.expose());
            let database = &app.database;
            match database
                .set_server_item(permit.actor(), &app.keyring, &item, &value)
                .await
            {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(cause) => refused(&cause),
            }
        }

        /// `DELETE`: removes one.
        pub(crate) async fn $remove(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            uri: Uri,
            method: Method,
            headers: HeaderMap,
        ) -> Response {
            let caller = caller!(app, peer, &method, &headers);
            let permit = permit!(caller, app, ops::ManageResources);
            let item = match item_of(&app, &uri, ServerItemKind::$kind).await {
                Ok(item) => item,
                Err(code) => return failure(code),
            };
            match app.database.remove_server_item(permit.actor(), &item).await {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(cause) => refused(&cause),
            }
        }
    };
}

kind_handlers!(Secret, secrets, set_secret, remove_secret);
kind_handlers!(Config, configs, set_config, remove_config);

async fn list(app: &App, uri: &Uri, kind: ServerItemKind) -> Response {
    let server = match server(app, uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    match app.database.server_items(server.id, kind).await {
        Ok(records) => {
            let items = records
                .into_iter()
                .map(|record| ServerItemSummary {
                    name: record.name,
                    updated_at_unix_ms: record.updated_at_unix_ms,
                })
                .collect();
            answer(StatusCode::OK, &ServerItemList { items })
        }
        Err(cause) => refused(&cause),
    }
}

/// `GET /v1/servers/{id}/configs/{name}`. There is no such thing for a
/// secret.
pub(crate) async fn config(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let item = match item_of(&app, &uri, ServerItemKind::Config).await {
        Ok(item) => item,
        Err(code) => return failure(code),
    };
    match app.database.server_item(&app.keyring, &item).await {
        Ok(Some(value)) => {
            let found = ServerConfigValue {
                name: item.name.to_string(),
                value: value.expose_secret().to_owned(),
            };
            answer(StatusCode::OK, &found)
        }
        Ok(None) => failure(ErrorCode::NotFound),
        Err(cause) => refused(&cause),
    }
}
