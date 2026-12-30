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
        expires_at_unix_ms: app
            .now()
            .saturating_add(i64::from(days).saturating_mul(DAY_MS)),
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
    use rakitra_core::{
        AppId, AppRuntime, DeploymentId, DomainId, EnvironmentId, ProjectId, ServerId,
    };
    use rakitra_db::{Actor, Database, DeploymentKind, NewApp, Role, ServerRole};
    use serde_json::json;

    use crate::api::session::tests::{bearer, fixture};
    use crate::api::tests::assert_error;
    use crate::login::tests::{PASSWORD, hash};
    use crate::server::tests::Answer;
    use rakitra_api::ErrorCode;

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

    /// An app with a domain and a deployment in each of two environments of
    /// `shop`: the environment, the app, the domain and the deployment.
    async fn two_environments(
        db: &Database,
        actor: &Actor,
        server: ServerId,
        shop: ProjectId,
    ) -> Vec<(EnvironmentId, AppId, DomainId, DeploymentId)> {
        let mut apps = Vec::new();
        for (environment, name) in [("staging", "web"), ("production", "shopfront")] {
            let environment = db
                .create_environment(actor, shop, &environment.parse().unwrap())
                .await
                .unwrap()
                .id;
            let new = NewApp {
                environment_id: environment,
                server_id: server,
                name: name.parse().unwrap(),
                memory: None,
                cpu: None,
                runtime: AppRuntime::Native,
            };
            let app = db.create_app(actor, &new).await.unwrap().id;
            let host = format!("{name}.example.com").parse().unwrap();
            let domain = db.add_domain(actor, app, &host).await.unwrap().id;
            let deployment = db
                .queue_deployment(actor, app, DeploymentKind::Upload, None)
                .await
                .unwrap()
                .id;
            apps.push((environment, app, domain, deployment));
        }
        apps
    }

    fn made_id(made: &Answer) -> String {
        made.json()["info"]["id"].as_str().unwrap().to_owned()
    }

    /// What a member of one environment of the project `shop` gets, signed
    /// in and by a token, and what an owner's token gets: on the things of
    /// that environment, on those of another, and on things that are not
    /// there.
    #[tokio::test]
    async fn a_grant_and_a_token_reach_what_is_in_their_scope_only() {
        let f = fixture().await;
        let owner = [bearer(&f.signed_in("bearer").await)];
        let db = &f.running.database;
        let actor = Actor::new("owner", "socket").unwrap();
        let server = db
            .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
            .await
            .unwrap()
            .id;
        let shop = db
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap()
            .id;
        let apps = two_environments(db, &actor, server, shop).await;
        db.create_user(&actor, &"mel".parse().unwrap(), Role::Member, &hash())
            .await
            .unwrap();
        let grants = format!("/v1/environments/{}/grants", apps[0].0);
        let grant = json!({"username": "mel", "role": "developer"});
        let granted = f.walk("PUT", &grants, &owner, Some(&grant)).await;
        assert_eq!(granted.status, 200, "{granted:?}");
        let listed = f.walk("GET", &grants, &owner, None).await;
        assert_eq!(listed.status, 200, "{listed:?}");
        let signed = f
            .sign_in(&json!({"username": "mel", "password": PASSWORD, "transport": "bearer"}))
            .await;
        let member = [bearer(&signed)];
        let new = json!({"name": "ci", "project_id": shop.to_string(), "access": "write"});
        // A failure after the write leaves the name taken, so the walk
        // uses a name of its own.
        let walked = json!({"name": "walked", "project_id": shop.to_string(), "access": "read"});
        f.walk("POST", ACCOUNT_TOKENS_PATH, &member, Some(&walked))
            .await;
        let made = f
            .send("POST", ACCOUNT_TOKENS_PATH, &member, Some(&new))
            .await;
        let token = [bearer(&made)];
        let made = f
            .send("POST", ACCOUNT_TOKENS_PATH, &owner, Some(&new))
            .await;
        let owners = [bearer(&made)];

        let reads = |(environment, app, domain, deployment): &(_, _, _, _)| {
            [
                format!("/v1/environments/{environment}/apps"),
                format!("/v1/apps/{app}"),
                format!("/v1/apps/{app}/domains"),
                format!("/v1/deployments/{deployment}"),
                format!("/v1/domains/{domain}"),
            ]
        };
        let (here, there) = (reads(&apps[0]), reads(&apps[1]));
        let gone = "00000000-0000-7000-8000-000000000000";
        let nowhere = [
            format!("/v1/environments/{gone}/apps"),
            format!("/v1/apps/{gone}"),
            format!("/v1/apps/{gone}/domains"),
            format!("/v1/deployments/{gone}"),
            format!("/v1/domains/{gone}"),
        ];
        // The member deletes the domain of its environment, so the tokens
        // that follow find it gone; only the owner's token reaches the
        // other environment.
        let all = [200, 200, 200, 200, 204];
        let deleted = [200, 200, 200, 200, 404];
        let none = [404; 5];
        for (auth, expected) in [
            (&member, [all, none, none]),
            (&token, [deleted, none, none]),
            (&owners, [deleted, all, none]),
        ] {
            for (paths, expected) in [&here, &there, &nowhere].into_iter().zip(expected) {
                let mut statuses = [0; 5];
                for (index, path) in paths.iter().enumerate() {
                    // A domain is only ever deleted.
                    let method = if index == 4 { "DELETE" } else { "GET" };
                    statuses[index] = f.walk(method, path, auth, None).await.status;
                }
                assert_eq!(statuses, expected, "{paths:?}");
            }
            for path in ["/v1/projects", "/v1/apps", "/v1/servers"] {
                assert_eq!(f.walk("GET", path, auth, None).await.status, 200, "{path}");
            }
        }
        let id = made_id(&made);
        let one = ACCOUNT_TOKEN_PATH.replace("{id}", &id);
        let listed = f.walk("GET", ACCOUNT_TOKENS_PATH, &owner, None).await;
        assert_eq!(listed.status, 200, "{listed:?}");
        assert_eq!(f.walk("DELETE", &one, &owner, None).await.status, 204);
        let removed = f
            .walk("DELETE", &format!("{grants}/mel"), &owner, None)
            .await;
        assert_eq!(removed.status, 204, "{removed:?}");
    }

    /// A token never does more than its member may, and a credential that is
    /// two at once, or an id that is not one, is turned away.
    #[tokio::test]
    async fn a_token_of_a_viewer_reads_and_changes_nothing() {
        let f = fixture().await;
        let owner = [bearer(&f.signed_in("bearer").await)];
        let db = &f.running.database;
        let actor = Actor::new("owner", "socket").unwrap();
        let server = db
            .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
            .await
            .unwrap()
            .id;
        let shop = db
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap()
            .id;
        let apps = two_environments(db, &actor, server, shop).await;
        db.create_user(&actor, &"mel".parse().unwrap(), Role::Member, &hash())
            .await
            .unwrap();
        let grants = format!("/v1/environments/{}/grants", apps[0].0);
        let grant = json!({"username": "mel", "role": "viewer"});
        let granted = f.send("PUT", &grants, &owner, Some(&grant)).await;
        assert_eq!(granted.status, 200, "{granted:?}");
        let signed = f
            .sign_in(&json!({"username": "mel", "password": PASSWORD, "transport": "bearer"}))
            .await;
        let member = [bearer(&signed)];
        let new = json!({"name": "ci", "project_id": shop.to_string(), "access": "write"});
        let made = f
            .send("POST", ACCOUNT_TOKENS_PATH, &member, Some(&new))
            .await;
        let token = bearer(&made);

        let domain = format!("/v1/domains/{}", apps[0].2);
        let app = format!("/v1/apps/{}", apps[0].1);
        let read = f
            .send("GET", &app, std::slice::from_ref(&token), None)
            .await;
        assert_eq!(read.status, 200, "{read:?}");
        let changed = f
            .send("DELETE", &domain, std::slice::from_ref(&token), None)
            .await;
        assert_error(&changed, ErrorCode::Forbidden);

        let both = [
            token,
            ("cookie", "__Host-rakitra-session=anything".to_owned()),
        ];
        let ambiguous = f.send("GET", &app, &both, None).await;
        assert!(ambiguous.status >= 400, "{ambiguous:?}");

        let unnamed = ACCOUNT_TOKEN_PATH.replace("{id}", "nothing");
        let gone = f.send("DELETE", &unnamed, &owner, None).await;
        assert_error(&gone, ErrorCode::NotFound);
        let unnamed = rakitra_api::ACCOUNT_PASSKEY_PATH.replace("{id}", "nothing");
        let gone = f.send("DELETE", &unnamed, &owner, None).await;
        assert_error(&gone, ErrorCode::NotFound);
    }
}
