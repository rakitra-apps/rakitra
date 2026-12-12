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

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::header::HeaderBuilder;
use utoipa::openapi::path::{HttpMethod, Operation, OperationBuilder, PathItem, PathItemBuilder};
use utoipa::openapi::request_body::RequestBodyBuilder;
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::security::{
    ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityRequirement, SecurityScheme,
};
use utoipa::openapi::{
    ContentBuilder, InfoBuilder, LicenseBuilder, OpenApi, PathsBuilder, Ref, Required,
    ResponseBuilder, Responses, ResponsesBuilder,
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

/// Every path of the API, in the order of the `OpenAPI` document: sorted.
pub const PATHS: &[&str] = &[HEALTH_PATH, SESSION_PATH, REAUTH_PATH, VERSION_PATH];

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
    /// For an account with TOTP, as when signing in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_factor: Option<SecondFactor>,
}

/// The second factor of a sign-in: one of the two.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecondFactor {
    /// A code from the authenticator app.
    Totp(Secret),
    /// One of the account's recovery codes; each works once.
    RecoveryCode(Secret),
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

/// Why a request failed. Each code has one HTTP status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// The body is not what the endpoint takes, or the session is sent in
    /// more than one way (400).
    BadRequest,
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
    /// No such path (404).
    NotFound,
    /// The path exists but not for this method (405).
    MethodNotAllowed,
    /// The body is larger than the endpoint takes, or the endpoint takes
    /// none (413).
    PayloadTooLarge,
    /// The body is not sent as `application/json` (415).
    UnsupportedMediaType,
    /// Too many tries: wait the seconds `Retry-After` gives (429).
    TooManyRequests,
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
    pub const ALL: [Self; 14] = [
        Self::BadRequest,
        Self::Unauthorized,
        Self::SignInFailed,
        Self::SecondFactorRequired,
        Self::CsrfFailed,
        Self::Forbidden,
        Self::ReauthRequired,
        Self::NotFound,
        Self::MethodNotAllowed,
        Self::PayloadTooLarge,
        Self::UnsupportedMediaType,
        Self::TooManyRequests,
        Self::Internal,
        Self::Unavailable,
    ];

    /// The HTTP status that goes with the code.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::Unauthorized | Self::SignInFailed | Self::SecondFactorRequired => 401,
            Self::CsrfFailed | Self::Forbidden | Self::ReauthRequired => 403,
            Self::NotFound => 404,
            Self::MethodNotAllowed => 405,
            Self::PayloadTooLarge => 413,
            Self::UnsupportedMediaType => 415,
            Self::TooManyRequests => 429,
            Self::Internal | Self::Unknown => 500,
            Self::Unavailable => 503,
        }
    }

    /// The code as it appears in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::Unauthorized => "unauthorized",
            Self::SignInFailed => "sign_in_failed",
            Self::SecondFactorRequired => "second_factor_required",
            Self::CsrfFailed => "csrf_failed",
            Self::Forbidden => "forbidden",
            Self::ReauthRequired => "reauth_required",
            Self::NotFound => "not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::TooManyRequests => "too_many_requests",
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
            Self::Unauthorized => "sign in first",
            Self::SignInFailed => "the username, password or code is wrong",
            Self::SecondFactorRequired => "a TOTP code or a recovery code is needed",
            Self::CsrfFailed => "the CSRF token is missing or wrong",
            Self::Forbidden => "this is not allowed",
            Self::ReauthRequired => "re-authenticate first; this needs a recent sign-in",
            Self::NotFound => "there is no such path in this API",
            Self::MethodNotAllowed => "this path does not accept that method",
            Self::PayloadTooLarge => "the request body is too large for this endpoint",
            Self::UnsupportedMediaType => "send the body as application/json",
            Self::TooManyRequests => "too many tries; wait as Retry-After says",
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
    Secret,
    SignInRequest,
    ReauthRequest,
    SecondFactor,
    Transport,
    SignedIn,
    CurrentSession,
    SessionInfo,
    UserInfo,
    Role,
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
    document.paths = PathsBuilder::new()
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
            REAUTH_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, reauth())
                .build(),
        )
        .build();
    document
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

/// `operation`, taking a JSON body of the schema `name`. Such an operation
/// also answers 413 and 415, which are left to `default`.
fn with_body(mut operation: Operation, name: &str) -> Operation {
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
                (
                    400,
                    "bad_request",
                    "the request is not what this endpoint takes"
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
                (404, "not_found", "there is no such path in this API"),
                (
                    405,
                    "method_not_allowed",
                    "this path does not accept that method"
                ),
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
                    429,
                    "too_many_requests",
                    "too many tries; wait as Retry-After says"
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

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn document_lists_every_path_with_its_methods() {
        let document = document();

        assert_eq!(
            methods(&document),
            [
                (HEALTH_PATH.to_owned(), set(&["get"])),
                (SESSION_PATH.to_owned(), set(&["get", "post", "delete"])),
                (REAUTH_PATH.to_owned(), set(&["post"])),
                (VERSION_PATH.to_owned(), set(&["get"])),
            ]
        );
        let listed: Vec<String> = methods(&document)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        assert_eq!(listed, PATHS);
        for (path, item) in document["paths"].as_object().unwrap() {
            for (method, operation) in item.as_object().unwrap() {
                let responses = keys(&operation["responses"]);
                assert!(
                    responses.contains("200") || responses.contains("204"),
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

        for (path, method) in [
            (SESSION_PATH, "get"),
            (SESSION_PATH, "delete"),
            (REAUTH_PATH, "post"),
        ] {
            assert_eq!(paths[path][method]["security"], either, "{method} {path}");
        }
        for (path, method) in [
            (HEALTH_PATH, "get"),
            (VERSION_PATH, "get"),
            (SESSION_PATH, "post"),
        ] {
            assert!(
                paths[path][method].get("security").is_none(),
                "{method} {path}"
            );
        }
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
        assert_eq!(
            body(REAUTH_PATH, "post")["content"][JSON]["schema"]["$ref"],
            "#/components/schemas/ReauthRequest"
        );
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
        assert_eq!(enum_values("Role"), ["owner"]);
        let back: SessionInfo = serde_json::from_value(signed["session"].clone()).unwrap();
        assert_eq!(back, session_info());
        let later: UserInfo = serde_json::from_value(
            json!({"id": "1", "username": "a", "role": "viewer", "email": "x"}),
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
    fn committed_document_matches_the_code() {
        let committed = include_str!("../../../docs/api/openapi.json");
        let generated = openapi().to_pretty_json().unwrap() + "\n";

        assert!(
            committed == generated,
            "docs/api/openapi.json is out of date; run `cargo xtask openapi` and commit it"
        );
    }
}
