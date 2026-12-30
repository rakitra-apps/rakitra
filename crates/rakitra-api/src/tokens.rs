//! A user's own API tokens (ADR 0059).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};
use utoipa::openapi::{PathsBuilder, ResponseBuilder, Responses};

use super::{
    CSRF, NO_SESSION, SUDO, Secret, error, json_response, operation, signed_in, with_body, with_id,
};

/// `GET`: the caller's own tokens ([`ApiTokens`]). `POST`: make one
/// ([`NewApiTokenRequest`], answered with [`CreatedApiToken`]), in sudo
/// mode. A token takes neither.
pub const ACCOUNT_TOKENS_PATH: &str = "/v1/account/tokens";

/// `DELETE`: delete one of the caller's own tokens.
pub const ACCOUNT_TOKEN_PATH: &str = "/v1/account/tokens/{id}";

/// What a token may do in its project, never more than its user may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TokenAccess {
    /// Read, as a viewer.
    Read,
    /// Also create, change and deploy, as a developer.
    Write,
}

/// One API token, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiTokenInfo {
    /// Its id.
    pub id: String,
    /// What its user calls it.
    pub name: String,
    /// The one project it may act in.
    pub project_id: String,
    /// What it may do there.
    pub access: TokenAccess,
    /// When it was made, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it stops working, in Unix milliseconds.
    pub expires_at_unix_ms: i64,
    /// When it was last used, to the minute, or `null` when never.
    #[schema(required = true)]
    pub last_used_at_unix_ms: Option<i64>,
}

/// The answer of `GET /v1/account/tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiTokens {
    /// The tokens, by name.
    pub tokens: Vec<ApiTokenInfo>,
}

/// The body of `POST /v1/account/tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewApiTokenRequest {
    /// 1 to 63 lowercase letters, digits and single hyphens, unique among
    /// the caller's tokens.
    pub name: String,
    /// The one project it may act in.
    pub project_id: String,
    /// What it may do there.
    pub access: TokenAccess,
    /// Days until it stops working, 1 to 365; 90 when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_days: Option<u16>,
}

/// A token just made.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreatedApiToken {
    /// The token, to send as `Authorization: Bearer`. Shown this once.
    pub token: Secret,
    /// What was made.
    pub info: ApiTokenInfo,
}

pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let list = signed_in(operation(
        "own_tokens",
        "The caller's own API tokens",
        Responses::builder()
            .response("200", json_response("The tokens", "ApiTokens"))
            .response("401", error(NO_SESSION))
            .response("403", error("forbidden: an API token lists no tokens")),
    ));
    let create = signed_in(with_body(
        operation(
            "create_token",
            "Makes an API token for one project, in sudo mode",
            Responses::builder()
                .response("201", json_response("The token", "CreatedApiToken"))
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response("404", error("No such project, or no grant there"))
                .response(
                    "409",
                    error("conflict: the name is taken, or too many tokens"),
                ),
        ),
        "NewApiTokenRequest",
    ));
    let remove = signed_in(operation(
        "delete_token",
        "Deletes one of the caller's own API tokens",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CSRF))
            .response("404", error("No such token of the caller's")),
    ));
    paths
        .path(
            ACCOUNT_TOKENS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, list)
                .operation(HttpMethod::Post, create)
                .build(),
        )
        .path(
            ACCOUNT_TOKEN_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, with_id(remove, "The token's id"))
                .build(),
        )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_token_request_takes_a_known_access_and_nothing_else() {
        let body: NewApiTokenRequest =
            serde_json::from_value(json!({"name": "ci", "project_id": "p", "access": "write"}))
                .unwrap();
        assert_eq!(
            (body.access, body.expires_in_days),
            (TokenAccess::Write, None)
        );
        for body in [
            json!({"name": "ci", "project_id": "p"}),
            json!({"name": "ci", "project_id": "p", "access": "admin"}),
            json!({"name": "ci", "project_id": "p", "access": "read", "x": 1}),
            json!({"name": "ci", "project_id": "p", "access": "read", "expires_in_days": -1}),
        ] {
            assert!(serde_json::from_value::<NewApiTokenRequest>(body).is_err());
        }
    }
}
