//! Types of rakitrad's HTTP API and the `OpenAPI` document that describes them
//! (ADR 0004).
//!
//! - Every path starts with the API version, `/v1`.
//! - Bodies are JSON. A failed request answers [`ErrorBody`], whose message
//!   is fixed per [`ErrorCode`] and never carries internal details.
//! - Response types do not reject unknown fields, so a client keeps working
//!   when a later `v1` server adds one. Request types (none yet) will.
//! - Enums in answers may gain values within `v1`. A client reads a value
//!   it does not know as `Unknown` and goes by the HTTP status; the server
//!   never sends `Unknown`, and the `OpenAPI` document does not list it.
//!
//! [`openapi`] builds the document: the schemas are derived from these
//! types, the paths are listed by hand. Tests check the schemas against what
//! the types serialize to, and `docs/api/openapi.json` against [`openapi`].

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, OperationBuilder, PathItem};
use utoipa::openapi::{
    ContentBuilder, InfoBuilder, LicenseBuilder, OpenApi, PathsBuilder, Ref, ResponseBuilder,
    Responses, ResponsesBuilder,
};

/// The major version of the API, the `1` in `/v1`.
pub const API_VERSION: u32 = 1;

/// `GET`: whether rakitrad is up and its database readable ([`Health`]).
pub const HEALTH_PATH: &str = "/v1/health";

/// `GET`: the versions this rakitrad speaks ([`VersionInfo`]).
pub const VERSION_PATH: &str = "/v1/version";

/// Every path of the API, each answering `GET` only.
pub const PATHS: &[&str] = &[HEALTH_PATH, VERSION_PATH];

/// The media type of every body.
pub const JSON: &str = "application/json";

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

/// Why a request failed. Each code has one HTTP status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// No such path (404).
    NotFound,
    /// The path exists but not for this method (405).
    MethodNotAllowed,
    /// The request carries a body, and no endpoint takes one (413).
    PayloadTooLarge,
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
    pub const ALL: [Self; 5] = [
        Self::NotFound,
        Self::MethodNotAllowed,
        Self::PayloadTooLarge,
        Self::Internal,
        Self::Unavailable,
    ];

    /// The HTTP status that goes with the code.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::MethodNotAllowed => 405,
            Self::PayloadTooLarge => 413,
            Self::Internal | Self::Unknown => 500,
            Self::Unavailable => 503,
        }
    }

    /// The code as it appears in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Internal => "internal",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }

    /// The fixed message for the code.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NotFound => "there is no such path in this API",
            Self::MethodNotAllowed => "this path does not accept that method",
            Self::PayloadTooLarge => "this API does not accept request bodies",
            Self::Internal => "rakitrad failed to answer; see its log",
            Self::Unavailable => "rakitrad cannot serve right now; see its log",
            Self::Unknown => "an error this client does not know; see the HTTP status",
        }
    }
}

/// The schemas of every type above.
#[derive(utoipa::OpenApi)]
#[openapi(components(schemas(
    Health,
    HealthStatus,
    VersionInfo,
    ErrorBody,
    ErrorDetail,
    ErrorCode
)))]
struct Schemas;

/// The `OpenAPI` document of the API.
#[must_use]
pub fn openapi() -> OpenApi {
    let mut document = <Schemas as utoipa::OpenApi>::openapi();
    document.info = InfoBuilder::new()
        .title("Rakitra API")
        .version(API_VERSION.to_string())
        .description(Some(
            "rakitrad's local API. Phase 0 serves it on the Unix socket \
             /run/rakitra/rakitrad/api.sock only, to root and to rakitrad's own user.",
        ))
        .license(Some(
            LicenseBuilder::new()
                .name("AGPL-3.0-only")
                .identifier(Some("AGPL-3.0-only"))
                .build(),
        ))
        .build();
    document.paths = PathsBuilder::new()
        .path(
            HEALTH_PATH,
            get(
                "health",
                "Whether rakitrad is serving and its database can be read",
                ok("rakitrad is healthy", "Health")
                    .response("503", error("The database cannot be read")),
            ),
        )
        .path(
            VERSION_PATH,
            get(
                "version",
                "The versions this rakitrad speaks",
                ok("The versions", "VersionInfo"),
            ),
        )
        .build();
    document
}

/// A `GET` operation whose other failures answer [`ErrorBody`].
fn get(id: &str, summary: &str, responses: ResponsesBuilder) -> PathItem {
    PathItem::new(
        HttpMethod::Get,
        OperationBuilder::new()
            .operation_id(Some(id))
            .summary(Some(summary))
            .responses(
                responses
                    .response("default", error("The request failed"))
                    .build(),
            ),
    )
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
    fn document() -> Value {
        serde_json::to_value(openapi()).unwrap()
    }

    fn schema(name: &str) -> Value {
        document()["components"]["schemas"][name].clone()
    }

    /// The property names of an object schema, and the required ones.
    fn properties(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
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
            json!({"error": {"code": "not_found", "message": "there is no such path in this API"}})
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

    #[test]
    fn error_codes_map_to_fixed_statuses_and_messages() {
        let table: Vec<(u16, &str, &str)> = ErrorCode::ALL
            .iter()
            .map(|code| (code.status(), code.as_str(), code.message()))
            .collect();

        assert_eq!(
            table,
            [
                (404, "not_found", "there is no such path in this API"),
                (
                    405,
                    "method_not_allowed",
                    "this path does not accept that method"
                ),
                (
                    413,
                    "payload_too_large",
                    "this API does not accept request bodies"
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
            serde_json::from_str(r#"{"error":{"code":"unauthorized","message":"log in"}}"#)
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
        assert!(!ErrorCode::ALL.contains(&ErrorCode::Unknown));
        assert!(!enum_values("ErrorCode").contains(&"unknown".to_owned()));
        assert!(!enum_values("HealthStatus").contains(&"unknown".to_owned()));
        assert_eq!(ErrorCode::Unknown.as_str(), "unknown");
        assert_eq!(
            ErrorCode::Unknown.message(),
            "an error this client does not know; see the HTTP status"
        );
    }

    #[test]
    fn document_lists_every_path_with_get_only() {
        let document = document();
        let paths = document["paths"].as_object().unwrap();

        assert_eq!(paths.keys().map(String::as_str).collect::<Vec<_>>(), PATHS);
        for (path, item) in paths {
            assert_eq!(keys(item), BTreeSet::from(["get".to_owned()]), "{path}");
            let responses = keys(&item["get"]["responses"]);
            assert!(responses.contains("200"), "{path}");
            assert!(responses.contains("default"), "{path}");
        }
        assert_eq!(
            keys(&paths[HEALTH_PATH]["get"]["responses"]),
            BTreeSet::from(["200", "503", "default"].map(str::to_owned))
        );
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
    fn committed_document_matches_the_code() {
        let committed = include_str!("../../../docs/api/openapi.json");
        let generated = openapi().to_pretty_json().unwrap() + "\n";

        assert!(
            committed == generated,
            "docs/api/openapi.json is out of date; run `cargo xtask openapi` and commit it"
        );
    }
}
