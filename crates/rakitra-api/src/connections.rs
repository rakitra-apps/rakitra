//! Connections between apps and the strict flag (ADR 0049).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{
    HttpMethod, Operation, ParameterBuilder, ParameterIn, PathItem, PathItemBuilder,
};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, Required, ResponseBuilder, Responses};

use super::workloads::CHANGE_FORBIDDEN;
use super::{
    NO_SESSION, SUDO, error, json_response, operation, signed_in, with_body, with_id, workloads,
};

/// `GET`: an app's strict flag and connections ([`AppNetworkInfo`]);
/// `POST`: add a connection ([`NewConnectionRequest`], answered with
/// [`ConnectionInfo`]). One to an address needs sudo mode.
pub const APP_CONNECTIONS_PATH: &str = "/v1/apps/{id}/connections";

/// `DELETE`: remove a connection.
pub const APP_CONNECTION_PATH: &str = "/v1/apps/{id}/connections/{name}";

/// `PUT`: turn strict mode on or off ([`StrictRequest`], answered with
/// [`AppNetworkInfo`]). Turning it off needs sudo mode.
pub const APP_STRICT_PATH: &str = "/v1/apps/{id}/strict";

/// A connection of an app. Exactly one of `app_id` and `address` is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConnectionInfo {
    /// Its name, unique in the app. The app reads where to connect from
    /// `RAKITRA_CONNECT_<NAME>`.
    pub name: String,
    /// Its fixed port, from 30000 to 30999.
    pub port: u16,
    /// The id of the app it reaches.
    pub app_id: Option<String>,
    /// The name of the app it reaches.
    pub app_name: Option<String>,
    /// The loopback or private `ip:port` it reaches.
    pub address: Option<String>,
    /// When it was made.
    pub created_at_unix_ms: i64,
}

/// The answer of `GET /v1/apps/{id}/connections`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppNetworkInfo {
    /// Whether the app reaches only the internet, DNS and what it declared.
    pub strict: bool,
    /// Its connections, by name.
    pub connections: Vec<ConnectionInfo>,
}

/// The body of `POST /v1/apps/{id}/connections`: a name and exactly one of
/// `app_id` and `address`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewConnectionRequest {
    /// The connection's name: lowercase letters, digits and hyphens, at
    /// most 32.
    pub name: String,
    /// The app to reach, on the same server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// A loopback or private `ip:port` to reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

/// The body of `PUT /v1/apps/{id}/strict`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StrictRequest {
    /// Whether strict mode is on.
    pub strict: bool,
}

pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    paths
        .path(APP_CONNECTIONS_PATH, connections_item())
        .path(APP_CONNECTION_PATH, connection_item())
        .path(APP_STRICT_PATH, strict_item())
}

const MISSING: &str = "No such app";
const APP_ID: &str = "The app's id";

fn connections_item() -> PathItem {
    let list = operation(
        "app_connections",
        "An app's strict flag and connections",
        workloads::read("The rules", "AppNetworkInfo").response("404", error(MISSING)),
    );
    let add = with_body(
        operation(
            "add_connection",
            "Adds a connection from the app to another app or to an address. \
             The app gets it at its next deployment. One to an address needs \
             sudo mode",
            Responses::builder()
                .response("201", json_response("Created", "ConnectionInfo"))
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response("404", error("No such app or target"))
                .response("409", error("name_taken or connection_limit_reached"))
                .response("422", error("name_invalid or connection_invalid")),
        ),
        "NewConnectionRequest",
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Get, with_id(signed_in(list), APP_ID))
        .operation(HttpMethod::Post, with_id(signed_in(add), APP_ID))
        .build()
}

fn connection_item() -> PathItem {
    let remove = operation(
        "delete_connection",
        "Removes a connection. It is closed at once",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("No such app or connection")),
    );
    PathItemBuilder::new()
        .operation(
            HttpMethod::Delete,
            with_name(with_id(signed_in(remove), APP_ID)),
        )
        .build()
}

fn strict_item() -> PathItem {
    let set = with_body(
        operation(
            "set_strict",
            "Turns strict mode on or off. Turning it off needs sudo mode",
            workloads::read("The rules", "AppNetworkInfo")
                .response("403", error(SUDO))
                .response("404", error(MISSING)),
        ),
        "StrictRequest",
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Put, with_id(signed_in(set), APP_ID))
        .build()
}

/// `operation`, also taking the connection's `name` in its path.
fn with_name(mut operation: Operation) -> Operation {
    operation.parameters.get_or_insert_with(Vec::new).push(
        ParameterBuilder::new()
            .name("name")
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .description(Some("The connection's name"))
            .schema(Some(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .min_length(Some(1))
                    .max_length(Some(32)),
            ))
            .build(),
    );
    operation
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn requests_refuse_unknown_fields_and_strict_must_be_named() {
        let new: NewConnectionRequest =
            serde_json::from_value(json!({"name": "db", "address": "127.0.0.1:5432"})).unwrap();
        assert_eq!(new.app_id, None);
        assert_eq!(new.address.as_deref(), Some("127.0.0.1:5432"));
        for body in [
            json!({"address": "127.0.0.1:5432"}),
            json!({"name": "db", "port": 1}),
        ] {
            assert!(serde_json::from_value::<NewConnectionRequest>(body).is_err());
        }
        for body in [
            json!({}),
            json!({"strict": 1}),
            json!({"strict": true, "x": 1}),
        ] {
            assert!(serde_json::from_value::<StrictRequest>(body).is_err());
        }
    }
}
