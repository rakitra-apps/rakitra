//! A user's own API tokens (ADR 0059). A token passes none of these: making
//! one takes a signed-in user in sudo mode, listing and deleting their
//! session.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{ApiTokenInfo, ApiTokens, ErrorCode, NewApiTokenRequest, TokenAccess};
use rakitra_auth::ApiToken;
use rakitra_core::{ApiTokenId, ProjectId, TokenName};
use rakitra_db::{ApiTokenRecord, DbError, NewApiToken};
use serde::Serialize;
use tracing::error;

use super::{App, Shown, answer, failure, path_segment};
use crate::access::{Peer, Resource, ops};

/// How long a token works when the request says nothing.
const DEFAULT_DAYS: u16 = 90;

/// The longest a token may work.
const MAX_DAYS: u16 = 365;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The answer that shows a new token.
#[derive(Serialize)]
struct Created<'a> {
    token: Shown<'a>,
    info: ApiTokenInfo,
}

/// `GET`: the caller's tokens.
pub(super) async fn list(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let (found, _) = match caller.session() {
        Ok(own) => own,
        Err(why) => return super::denied(why),
    };
    match app.database.api_tokens(found.session.user.id).await {
        Ok(tokens) => answer(
            StatusCode::OK,
            &ApiTokens {
                tokens: tokens.iter().filter_map(info).collect(),
            },
        ),
        Err(error) => refused(&error),
    }
}

/// `POST`: make a token.
pub(super) async fn create(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ChangeOwnCredentials);
    let user = match caller.session() {
        Ok((found, _)) => found.session.user.id,
        Err(why) => return super::denied(why),
    };
    let new = body!(request, NewApiTokenRequest);
    let days = new.expires_in_days.unwrap_or(DEFAULT_DAYS);
    let (Ok(name), Some(access), 1..=MAX_DAYS) =
        (new.name.parse::<TokenName>(), stored(new.access), days)
    else {
        return failure(ErrorCode::BadRequest);
    };
    let Ok(project) = new.project_id.parse::<ProjectId>() else {
        return failure(ErrorCode::NotFound);
    };
    // Only for a project the caller may see.
    let _seen = permit_on!(caller, app, ops::Read, Resource::ProjectView(project));
    let token = match ApiToken::generate() {
        Ok(token) => token,
        Err(cause) => {
            error!(error = %cause, "making a token failed");
            return failure(ErrorCode::Internal);
        }
    };
    let new = NewApiToken {
        user,
        project,
        name,
        access,
        hash: token.hash(),
        expires_at_unix_ms: app.now().saturating_add(i64::from(days) * DAY_MS),
    };
    match app.database.create_api_token(permit.actor(), new).await {
        Ok(made) => match info(&made) {
            Some(info) => answer(
                StatusCode::CREATED,
                &Created {
                    token: Shown::secret(&token.to_text()),
                    info,
                },
            ),
            None => failure(ErrorCode::Internal),
        },
        Err(error) => refused(&error),
    }
}

/// `DELETE`: delete one of the caller's tokens.
pub(super) async fn delete(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let (found, actor) = match caller.session() {
        Ok(own) => own,
        Err(why) => return super::denied(why),
    };
    // `/v1/account/tokens/{id}`.
    let Some(id) = path_segment::<ApiTokenId>(&uri, 4) else {
        return failure(ErrorCode::NotFound);
    };
    match app
        .database
        .delete_api_token(actor, found.session.user.id, id)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(&error),
    }
}

/// The stored access for one a request names.
fn stored(access: TokenAccess) -> Option<rakitra_db::TokenAccess> {
    match access {
        TokenAccess::Read => Some(rakitra_db::TokenAccess::Read),
        TokenAccess::Write => Some(rakitra_db::TokenAccess::Write),
        _ => None,
    }
}

/// A token, as the API shows it. `None` for an access this build cannot
/// name.
fn info(token: &ApiTokenRecord) -> Option<ApiTokenInfo> {
    let access = match token.access {
        rakitra_db::TokenAccess::Read => TokenAccess::Read,
        rakitra_db::TokenAccess::Write => TokenAccess::Write,
        _ => return None,
    };
    Some(ApiTokenInfo {
        id: token.id.to_string(),
        name: token.name.as_str().to_owned(),
        project_id: token.project.to_string(),
        access,
        created_at_unix_ms: token.created_at_unix_ms,
        expires_at_unix_ms: token.expires_at_unix_ms,
        last_used_at_unix_ms: token.last_used_at_unix_ms,
    })
}

/// The answer to a change to tokens that did not go through.
fn refused(error: &DbError) -> Response {
    failure(match error {
        DbError::NotFound { .. } => ErrorCode::NotFound,
        DbError::Duplicate { .. } | DbError::Full { .. } => ErrorCode::Conflict,
        DbError::SudoEnded => ErrorCode::ReauthRequired,
        cause => {
            error!(error = %cause, "a token operation failed");
            ErrorCode::Internal
        }
    })
}

#[cfg(test)]
mod tests {
    use rakitra_api::{ACCOUNT_TOKEN_PATH, ACCOUNT_TOKENS_PATH};
    use serde_json::json;

    use crate::api::session::tests::{bearer, fixture};

    #[tokio::test]
    async fn a_token_works_in_its_project_only_and_within_its_access() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let mut ids = Vec::new();
        for name in ["shop", "other"] {
            let made = f
                .send("POST", "/v1/projects", &auth, Some(&json!({"name": name})))
                .await;
            ids.push(made.json()["id"].as_str().unwrap().to_owned());
        }
        let new = |name: &str, access: &str| json!({"name": name, "project_id": ids[0], "access": access});

        let read = f
            .send(
                "POST",
                ACCOUNT_TOKENS_PATH,
                &auth,
                Some(&new("read", "read")),
            )
            .await;
        let write = f
            .send(
                "POST",
                ACCOUNT_TOKENS_PATH,
                &auth,
                Some(&new("write", "write")),
            )
            .await;
        let again = f
            .send(
                "POST",
                ACCOUNT_TOKENS_PATH,
                &auth,
                Some(&new("read", "read")),
            )
            .await;
        let reader = [bearer(&read)];
        let writer = [bearer(&write)];
        let own = format!("/v1/projects/{}/environments", ids[0]);
        let foreign = format!("/v1/projects/{}/environments", ids[1]);
        let prod = json!({"name": "prod"});

        let seen = f.send("GET", &own, &reader, None).await;
        let unseen = f.send("GET", &foreign, &reader, None).await;
        let not_written = f.send("POST", &own, &reader, Some(&prod)).await;
        // Making an environment takes an admin, which no token is.
        let not_admin = f.send("POST", &own, &writer, Some(&prod)).await;
        let no_project = f
            .send("POST", "/v1/projects", &writer, Some(&json!({"name": "x"})))
            .await;
        let no_tokens = f.send("GET", ACCOUNT_TOKENS_PATH, &writer, None).await;
        let listed = f.send("GET", ACCOUNT_TOKENS_PATH, &auth, None).await;
        let one = ACCOUNT_TOKEN_PATH.replace("{id}", read.json()["info"]["id"].as_str().unwrap());
        let deleted = f.send("DELETE", &one, &auth, None).await;
        let gone = f.send("GET", &own, &reader, None).await;

        assert_eq!([read.status, write.status, again.status], [201, 201, 409]);
        assert_eq!(
            [seen.status, unseen.status, not_written.status],
            [200, 404, 403]
        );
        assert_eq!(
            [not_admin.status, no_project.status, no_tokens.status],
            [403, 403, 403]
        );
        assert_eq!(listed.json()["tokens"].as_array().unwrap().len(), 2);
        assert_eq!((deleted.status, gone.status), (204, 401));
    }

    #[tokio::test]
    async fn a_token_request_out_of_bounds_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let project = "00000000-0000-7000-8000-000000000000";

        for (body, status) in [
            (
                json!({"name": "A", "project_id": project, "access": "read"}),
                400,
            ),
            (
                json!({"name": "ci", "project_id": project, "access": "read", "expires_in_days": 0}),
                400,
            ),
            (
                json!({"name": "ci", "project_id": project, "access": "read", "expires_in_days": 366}),
                400,
            ),
            (
                json!({"name": "ci", "project_id": "nope", "access": "read"}),
                404,
            ),
            (
                json!({"name": "ci", "project_id": project, "access": "read"}),
                404,
            ),
        ] {
            let got = f
                .send("POST", ACCOUNT_TOKENS_PATH, &auth, Some(&body))
                .await;

            assert_eq!(got.status, status, "{body}");
        }
    }
}
