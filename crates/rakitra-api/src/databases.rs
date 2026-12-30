//! Managed databases (ADR 0062): their types and their paths in the
//! document.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, Operation, PathItemBuilder};
use utoipa::openapi::{PathsBuilder, ResponseBuilder, Responses};

use super::workloads::CHANGE_FORBIDDEN;
use super::{
    NO_SESSION, error, json_response, operation, signed_in, with_body, with_id, workloads,
};

/// `GET`: every database the caller may see ([`Databases`]).
pub const DATABASES_PATH: &str = "/v1/databases";

/// `POST`: create a database in an environment
/// ([`NewDatabaseRequest`], answered with [`DatabaseInfo`]).
pub const ENVIRONMENT_DATABASES_PATH: &str = "/v1/environments/{id}/databases";

/// `GET`: one database ([`DatabaseInfo`]); `DELETE`: delete it with its
/// data, once no app is attached.
pub const DATABASE_PATH: &str = "/v1/databases/{id}";

/// `POST`: attach an app to a database ([`AttachDatabaseRequest`]).
pub const DATABASE_APPS_PATH: &str = "/v1/databases/{id}/apps";

/// `DELETE`: detach an app from a database.
pub const DATABASE_APP_PATH: &str = "/v1/databases/{id}/apps/{app_id}";

/// The env var an attached app reads the URL from, unless it names another.
pub const DEFAULT_DATABASE_ENV: &str = "DATABASE_URL";

/// A managed database. Its password is never part of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DatabaseInfo {
    /// Its id.
    pub id: String,
    /// The environment it belongs to.
    pub environment_id: String,
    /// Its name, unique in the installation.
    pub name: String,
    /// `postgres`, `mariadb`, `valkey` or `mongodb`.
    pub engine: String,
    /// `container` or `native`.
    pub runtime: String,
    /// The loopback port it listens on.
    pub port: u16,
    /// Its memory limit, in bytes.
    pub memory_bytes: u64,
    /// Whether it has started and apps may be attached.
    pub ready: bool,
    /// Whether the server is still working on it.
    pub busy: bool,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// The apps attached to it.
    pub apps: Vec<AttachedApp>,
}

/// An app attached to a database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AttachedApp {
    /// The app's id.
    pub app_id: String,
    /// The env var it reads the URL from.
    pub env_name: String,
}

/// The answer of `GET /v1/databases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Databases {
    /// The databases, by name.
    pub databases: Vec<DatabaseInfo>,
}

/// The body of `POST /v1/environments/{id}/databases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewDatabaseRequest {
    /// Its name: at most 26 characters.
    pub name: String,
    /// `postgres`, `mariadb`, `valkey` or `mongodb`.
    pub engine: String,
    /// Run PostgreSQL from the distribution's package instead of a
    /// container.
    #[serde(default)]
    pub native: bool,
    /// The memory limit, such as `256M`; a default of the engine when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

/// The body of `POST /v1/databases/{id}/apps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachDatabaseRequest {
    /// The app, of the database's environment.
    pub app_id: String,
    /// The env var to write; [`DEFAULT_DATABASE_ENV`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_name: Option<String>,
}

const MISSING: &str = "Nothing there, or no grant there";

pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let database = "The database's id";
    let list = operation(
        "databases",
        "The databases of the environments the caller may see, by name",
        workloads::read("The databases", "Databases"),
    );
    let create = with_body(
        change(
            "create_database",
            "Creates a database; it starts in the background and is ready later",
            Responses::builder()
                .response("202", json_response("The database", "DatabaseInfo"))
                .response("409", error("name_taken, or conflict: no port is free")),
        ),
        "NewDatabaseRequest",
    );
    let get = operation(
        "database",
        "One database",
        workloads::read("The database", "DatabaseInfo").response("404", error(MISSING)),
    );
    let delete = change(
        "delete_database",
        "Deletes a database and its data, once no app is attached",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("409", error("in_use, or conflict: it is still starting"))
            .response("503", error("unavailable: the server could not remove it")),
    );
    let attach = with_body(
        change(
            "attach_database",
            "Attaches an app: an env var with the URL and a connection, seen at \
             the next deployment",
            Responses::builder()
                .response("200", json_response("The database", "DatabaseInfo"))
                .response("409", error("name_taken, or conflict: not ready")),
        ),
        "AttachDatabaseRequest",
    );
    let detach = change(
        "detach_database",
        "Detaches an app and removes its env var and connection",
        Responses::builder().response(
            "204",
            ResponseBuilder::new().description("Detached").build(),
        ),
    );
    paths
        .path(
            DATABASES_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, signed_in(list))
                .build(),
        )
        .path(
            ENVIRONMENT_DATABASES_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, with_id(create, "The environment's id"))
                .build(),
        )
        .path(
            DATABASE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, with_id(signed_in(get), database))
                .operation(HttpMethod::Delete, with_id(delete, database))
                .build(),
        )
        .path(
            DATABASE_APPS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, with_id(attach, database))
                .build(),
        )
        .path(
            DATABASE_APP_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, with_id(detach, database))
                .build(),
        )
}

/// An operation that changes something, with the answers all of them share.
pub(super) fn change(
    id: &str,
    summary: &str,
    responses: utoipa::openapi::ResponsesBuilder,
) -> Operation {
    signed_in(operation(
        id,
        summary,
        responses
            .response("400", error("bad_request"))
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error(MISSING)),
    ))
}
