//! The grants of a project and of an environment (ADR 0058). Each handler
//! checks its permit on the scope before it reads a username or a body.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{ErrorCode, GrantInfo, GrantRole, Grants, SetGrantRequest};
use rakitra_db::{Grant, Scope};
use tracing::error;

use super::{App, answer, failure, path_segment};
use crate::access::{Peer, Resource, ops};
use crate::members::{self, MemberError};

/// Which kind of scope a `/v1/{projects,environments}/{id}/grants…` path
/// names, with its id.
macro_rules! scoped {
    ($uri:expr, $kind:ident) => {{
        let id = id!($uri);
        (Scope::$kind(id), Resource::$kind(id))
    }};
}

/// The handlers of one kind of scope.
macro_rules! grant_handlers {
    ($list:ident, $set:ident, $remove:ident, $kind:ident) => {
        /// `GET`: the grants.
        pub(super) async fn $list(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            uri: Uri,
            method: Method,
            headers: HeaderMap,
        ) -> Response {
            let caller = caller!(app, peer, &method, &headers);
            let (scope, resource) = scoped!(&uri, $kind);
            let permit = permit_on!(caller, app, ops::Administer, resource);
            match members::list(&app.database, permit, scope).await {
                Ok(found) => answer(
                    StatusCode::OK,
                    &Grants {
                        grants: found.iter().filter_map(info).collect(),
                    },
                ),
                Err(error) => refused(&error),
            }
        }

        /// `PUT`: give a member a role.
        pub(super) async fn $set(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            request: Request,
        ) -> Response {
            let caller = caller!(app, peer, request.method(), request.headers());
            let (scope, resource) = scoped!(request.uri(), $kind);
            let permit = permit_on!(caller, app, ops::ManageMembers, resource);
            let new = body!(request, SetGrantRequest);
            let Some(role) = stored(new.role) else {
                return failure(ErrorCode::BadRequest);
            };
            match members::set(&app.database, permit, scope, &new.username, role).await {
                Ok(made) => match info(&made) {
                    Some(made) => answer(StatusCode::OK, &made),
                    None => failure(ErrorCode::Internal),
                },
                Err(error) => refused(&error),
            }
        }

        /// `DELETE`: take a member's role back.
        pub(super) async fn $remove(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            uri: Uri,
            method: Method,
            headers: HeaderMap,
        ) -> Response {
            let caller = caller!(app, peer, &method, &headers);
            let (scope, resource) = scoped!(&uri, $kind);
            let permit = permit_on!(caller, app, ops::ManageMembers, resource);
            let Some(name) = path_segment::<String>(&uri, 5) else {
                return failure(ErrorCode::NotFound);
            };
            match members::remove(&app.database, permit, scope, &name).await {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(error) => refused(&error),
            }
        }
    };
}

grant_handlers!(
    project_grants,
    set_project_grant,
    remove_project_grant,
    Project
);
grant_handlers!(
    environment_grants,
    set_environment_grant,
    remove_environment_grant,
    Environment
);

/// The stored role for one a request names.
fn stored(role: GrantRole) -> Option<rakitra_db::GrantRole> {
    match role {
        GrantRole::Viewer => Some(rakitra_db::GrantRole::Viewer),
        GrantRole::Developer => Some(rakitra_db::GrantRole::Developer),
        GrantRole::Admin => Some(rakitra_db::GrantRole::Admin),
        _ => None,
    }
}

/// A grant, as the API shows it. `None` for a role this build cannot name.
fn info(grant: &Grant) -> Option<GrantInfo> {
    let role = match grant.role {
        rakitra_db::GrantRole::Viewer => GrantRole::Viewer,
        rakitra_db::GrantRole::Developer => GrantRole::Developer,
        rakitra_db::GrantRole::Admin => GrantRole::Admin,
        _ => return None,
    };
    Some(GrantInfo {
        username: grant.username.as_str().to_owned(),
        role,
        project_id: grant.project.to_string(),
        environment_id: grant.environment.map(|id| id.to_string()),
    })
}

/// The answer to a change to members that did not go through.
fn refused(error: &MemberError) -> Response {
    failure(match error {
        MemberError::NotFound => ErrorCode::NotFound,
        MemberError::Owner => ErrorCode::Conflict,
        MemberError::SudoEnded => ErrorCode::ReauthRequired,
        MemberError::Internal(cause) => {
            error!(error = %cause, "a member operation failed");
            ErrorCode::Internal
        }
    })
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use rakitra_api::{
        ENVIRONMENT_GRANTS_PATH, PROJECT_GRANT_PATH, PROJECT_GRANTS_PATH, USERS_PATH,
    };
    use serde_json::json;

    use crate::api::session::tests::{bearer, fixture};
    use crate::login::tests::PASSWORD;

    #[tokio::test]
    async fn a_role_is_given_replaced_listed_and_taken_back() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        for new in [
            json!({"username": "dev", "password": PASSWORD}),
            json!({"username": "boss", "password": PASSWORD, "role": "owner"}),
        ] {
            f.send("POST", USERS_PATH, &auth, Some(&new)).await;
        }
        let project = f
            .send(
                "POST",
                "/v1/projects",
                &auth,
                Some(&json!({"name": "shop"})),
            )
            .await;
        let id = project.json()["id"].as_str().unwrap().to_owned();
        let grants = PROJECT_GRANTS_PATH.replace("{id}", &id);
        let dev = PROJECT_GRANT_PATH
            .replace("{id}", &id)
            .replace("{username}", "dev");

        let give = |name: &str, role: &str| json!({"username": name, "role": role});
        let first = f
            .send("PUT", &grants, &auth, Some(&give("dev", "viewer")))
            .await;
        let second = f
            .send("PUT", &grants, &auth, Some(&give("dev", "admin")))
            .await;
        let listed = f.send("GET", &grants, &auth, None).await;
        let owner = f
            .send("PUT", &grants, &auth, Some(&give("boss", "viewer")))
            .await;
        let unknown = f
            .send("PUT", &grants, &auth, Some(&give("ghost", "viewer")))
            .await;
        let role = f
            .send("PUT", &grants, &auth, Some(&give("dev", "root")))
            .await;
        let removed = f.send("DELETE", &dev, &auth, None).await;
        let again = f.send("DELETE", &dev, &auth, None).await;
        let elsewhere = ENVIRONMENT_GRANTS_PATH.replace("{id}", &id);
        let wrong_scope = f.send("GET", &elsewhere, &auth, None).await;

        assert_eq!(first.status, StatusCode::OK.as_u16(), "{first:?}");
        assert_eq!(second.json()["role"], "admin");
        assert_eq!(second.json()["environment_id"], serde_json::Value::Null);
        let listed = listed.json();
        assert_eq!(listed["grants"].as_array().unwrap().len(), 1);
        assert_eq!(listed["grants"][0]["username"], "dev");
        assert_eq!(listed["grants"][0]["role"], "admin");
        assert_eq!(owner.status, 409, "{owner:?}");
        assert_eq!(unknown.status, 404, "{unknown:?}");
        assert_eq!(role.status, 400, "{role:?}");
        assert_eq!(removed.status, 204, "{removed:?}");
        assert_eq!(again.status, 404, "{again:?}");
        assert_eq!(wrong_scope.status, 404, "{wrong_scope:?}");
    }
}
