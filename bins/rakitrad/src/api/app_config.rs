//! An app's domains and env vars (step 2.5e). Each handler knows its
//! caller and checks its permit before it reads a path segment or a body,
//! so a caller who may not ask learns nothing from the answer.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::header::ALLOW;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    DomainInfo, Domains, EnvValueRequest, EnvVarInfo, EnvVars, ErrorCode, NewDomainRequest,
};
use rakitra_db::{Domain, EnvVar};
use secrecy::SecretString;
use serde::Serialize;
use tracing::error;

use super::{App, Shown, answer, failure};
use crate::access::{Peer, ops};
use crate::app_config::{self, ConfigError};

/// The env var name in a `/v1/apps/{id}/env/{name}` path, as typed.
fn env_name(uri: &Uri) -> &str {
    uri.path().split('/').nth(5).unwrap_or_default()
}

/// `GET /v1/apps/{id}/domains`.
pub(super) async fn domains(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Read);
    let id = id!(&uri);
    let found = app_config::domains(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|found| Domains {
            domains: found.iter().map(domain_info).collect(),
        }),
    )
}

/// `POST /v1/apps/{id}/domains`.
pub(super) async fn add_domain(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Change);
    let id = id!(request.uri());
    let new = body!(request, NewDomainRequest);
    let added = app_config::add_domain(&app.database, permit, id, &new.host).await;
    respond(StatusCode::CREATED, added.map(|added| domain_info(&added)))
}

/// `GET /v1/domains/{id}`.
pub(super) async fn domain(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Read);
    let id = id!(&uri);
    let found = app_config::domain(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| domain_info(&found)))
}

/// `DELETE /v1/domains/{id}`.
pub(super) async fn remove_domain(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Change);
    let id = id!(&uri);
    gone(app_config::remove_domain(&app.database, permit, id).await)
}

/// `GET /v1/apps/{id}/env`.
pub(super) async fn env_vars(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Read);
    let id = id!(&uri);
    let found = app_config::env_vars(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|found| EnvVars {
            env_vars: found.iter().map(env_var_info).collect(),
        }),
    )
}

/// `PUT /v1/apps/{id}/env/{name}`.
pub(super) async fn set_env_var(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Change);
    let id = id!(request.uri());
    let name = env_name(request.uri()).to_owned();
    let new = body!(request, EnvValueRequest);
    let value = SecretString::from(new.value.expose());
    let set =
        app_config::set_env_var(&app.database, &app.keyring, permit, id, (&name, &value)).await;
    respond(StatusCode::OK, set.map(|set| env_var_info(&set)))
}

/// `GET /v1/apps/{id}/env/{name}`: the value, in sudo mode, audited.
pub(super) async fn reveal_env_var(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ViewSecret);
    // A HEAD would reveal, and audit, a value it never shows.
    if method == Method::HEAD {
        let mut refused = failure(ErrorCode::MethodNotAllowed);
        refused
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET, PUT, DELETE"));
        return refused;
    }
    let id = id!(&uri);
    let revealed =
        app_config::reveal_env_var(&app.database, &app.keyring, permit, id, env_name(&uri)).await;
    match revealed {
        Ok((name, value)) => answer(
            StatusCode::OK,
            &Revealed {
                name: name.as_str(),
                value: Shown::secret(&value),
            },
        ),
        Err(error) => refused(&error),
    }
}

/// `DELETE /v1/apps/{id}/env/{name}`.
pub(super) async fn delete_env_var(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::Change);
    let id = id!(&uri);
    gone(app_config::delete_env_var(&app.database, permit, id, env_name(&uri)).await)
}

/// [`rakitra_api::EnvValue`], serialized from where the value is kept,
/// without another `String` of it.
#[derive(Serialize)]
struct Revealed<'a> {
    name: &'a str,
    value: Shown<'a>,
}

/// `body` with `status`, or the answer to what went wrong.
fn respond<T: Serialize>(status: StatusCode, body: Result<T, ConfigError>) -> Response {
    match body {
        Ok(body) => answer(status, &body),
        Err(error) => refused(&error),
    }
}

/// `204` for something removed, or the answer to what went wrong.
fn gone(result: Result<(), ConfigError>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(&error),
    }
}

/// The answer to an operation that did not go through.
fn refused(error: &ConfigError) -> Response {
    failure(match error {
        ConfigError::DomainInvalid => ErrorCode::DomainInvalid,
        ConfigError::EnvNameInvalid => ErrorCode::EnvNameInvalid,
        ConfigError::EnvValueInvalid => ErrorCode::EnvValueInvalid,
        ConfigError::NotFound => ErrorCode::NotFound,
        ConfigError::DomainTaken => ErrorCode::DomainTaken,
        ConfigError::TooManyEnvVars => ErrorCode::TooManyEnvVars,
        ConfigError::SudoEnded => ErrorCode::ReauthRequired,
        ConfigError::Internal(cause) => {
            error!(
                error = format!("{cause:#}"),
                "a domain or env var operation failed"
            );
            ErrorCode::Internal
        }
    })
}

/// A domain, as the API shows it.
fn domain_info(domain: &Domain) -> DomainInfo {
    DomainInfo {
        id: domain.id.to_string(),
        app_id: domain.app_id.to_string(),
        host: domain.host.to_string(),
        created_at_unix_ms: domain.created_at_unix_ms,
    }
}

/// An env var, as the API shows it: never its value.
fn env_var_info(var: &EnvVar) -> EnvVarInfo {
    EnvVarInfo {
        name: var.name.to_string(),
        created_at_unix_ms: var.created_at_unix_ms,
        updated_at_unix_ms: var.updated_at_unix_ms,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{APP_DOMAINS_PATH, APP_ENV_PATH, APP_ENV_VAR_PATH, DOMAIN_PATH};
    use rakitra_core::{AppId, DomainId};
    use rakitra_db::{Actor, MAX_ENV_VARS_PER_APP, NewApp};
    use serde_json::json;

    use super::super::session::tests::{
        Fixture, MINUTE_MS, NOW, bearer, cookie, csrf_of, error_json, fixture, parts,
    };
    use super::super::tests::assert_error;
    use super::*;
    use crate::server::tests::Answer;

    fn at(path: &str, id: &str) -> String {
        path.replace("{id}", id)
    }

    fn var(app: &str, name: &str) -> String {
        at(APP_ENV_VAR_PATH, app).replace("{name}", name)
    }

    /// The app `web` (and, with `second`, `api`), straight in the database;
    /// their ids.
    async fn apps(f: &Fixture) -> (String, String) {
        let actor = Actor::new("owner", "socket").unwrap();
        let db = &f.app.database;
        crate::workloads::register_main(db).await.unwrap();
        let server = db.servers().await.unwrap()[0].id;
        let project = db
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = db
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for name in ["web", "api"] {
            let new = NewApp {
                environment_id: environment.id,
                server_id: server,
                name: name.parse().unwrap(),
                memory: None,
                cpu: None,
            };
            ids.push(db.create_app(&actor, &new).await.unwrap().id.to_string());
        }
        (ids[0].clone(), ids[1].clone())
    }

    async fn set(f: &Fixture, auth: &[(&str, String)], path: &str, value: &str) -> Answer {
        f.send("PUT", path, auth, Some(&json!({"value": value})))
            .await
    }

    #[tokio::test]
    async fn an_owner_adds_lists_and_removes_domains() {
        let f = fixture().await;
        let (web, api) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let add = |app: &str, host: &str| {
            let (path, auth) = (at(APP_DOMAINS_PATH, app), auth.clone());
            let body = json!({"host": host});
            let f = &f;
            async move { f.send("POST", &path, &auth, Some(&body)).await }
        };

        let exact = add(&web, "Shop.Example.com").await;
        let wildcard = add(&web, "*.example.com").await;
        let taken = add(&api, "shop.example.com").await;
        let invalid = add(&web, "not a host").await;
        let nowhere = add(&AppId::generate().to_string(), "a.example.com").await;
        let listed = f
            .send("GET", &at(APP_DOMAINS_PATH, &web), &auth, None)
            .await;
        let id = exact.json()["id"].as_str().unwrap().to_owned();
        let one = f.send("GET", &at(DOMAIN_PATH, &id), &auth, None).await;
        let removed = f.send("DELETE", &at(DOMAIN_PATH, &id), &auth, None).await;
        let again = f.send("DELETE", &at(DOMAIN_PATH, &id), &auth, None).await;

        assert_eq!(exact.status, 201, "{exact:?}");
        assert_eq!(exact.json()["host"], "shop.example.com");
        assert_eq!(exact.json()["app_id"], web.as_str());
        assert_eq!(wildcard.json()["host"], "*.example.com");
        assert_error(&taken, ErrorCode::DomainTaken);
        assert_error(&invalid, ErrorCode::DomainInvalid);
        assert_error(&nowhere, ErrorCode::NotFound);
        let body = listed.json();
        let hosts: Vec<&str> = body["domains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|domain| domain["host"].as_str().unwrap())
            .collect();
        // By the host under the wildcard: example.com sorts first.
        assert_eq!(hosts, ["*.example.com", "shop.example.com"]);
        assert_eq!(one.json(), exact.json());
        assert_eq!(removed.status, 204, "{removed:?}");
        assert_error(&again, ErrorCode::NotFound);
        for path in [
            at(DOMAIN_PATH, &DomainId::generate().to_string()),
            at(DOMAIN_PATH, "%FF"),
            at(APP_DOMAINS_PATH, "nope"),
        ] {
            assert_error(
                &f.send("GET", &path, &auth, None).await,
                ErrorCode::NotFound,
            );
        }
    }

    #[tokio::test]
    async fn an_owner_sets_lists_reveals_and_deletes_env_vars() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let first = set(&f, &auth, &var(&web, "TOKEN"), "old").await;
        let second = set(&f, &auth, &var(&web, "TOKEN"), "correct-horse").await;
        let listed = f.send("GET", &at(APP_ENV_PATH, &web), &auth, None).await;
        let shown = f.send("GET", &var(&web, "TOKEN"), &auth, None).await;
        let deleted = f.send("DELETE", &var(&web, "TOKEN"), &auth, None).await;
        let again = f.send("DELETE", &var(&web, "TOKEN"), &auth, None).await;
        let gone = f.send("GET", &var(&web, "TOKEN"), &auth, None).await;

        assert_eq!(first.status, 200, "{first:?}");
        assert_eq!(first.json()["name"], "TOKEN");
        assert_eq!(
            second.json()["created_at_unix_ms"],
            first.json()["created_at_unix_ms"]
        );
        assert_eq!(first.json().get("value"), None);
        assert_eq!(
            listed.json(),
            json!({"env_vars": [second.json()]}),
            "a listing never holds a value"
        );
        assert_eq!(shown.status, 200, "{shown:?}");
        assert_eq!(
            shown.json(),
            json!({"name": "TOKEN", "value": "correct-horse"})
        );
        assert_eq!(deleted.status, 204, "{deleted:?}");
        assert_error(&again, ErrorCode::NotFound);
        assert_error(&gone, ErrorCode::NotFound);
        let events = f.app.database.audit_events(0, 100).await.unwrap();
        let reveals: Vec<_> = events
            .iter()
            .filter(|event| event.action == "env.reveal")
            .map(|event| (event.actor.as_str(), event.target.as_deref()))
            .collect();
        assert_eq!(reveals, [("ops", Some("TOKEN (web)"))]);
    }

    #[tokio::test]
    async fn env_var_names_and_values_follow_the_rules() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let longest = "A".repeat(128);

        let answers = [
            (
                set(&f, &auth, &var(&web, "1ST"), "v").await,
                ErrorCode::EnvNameInvalid,
            ),
            (
                set(&f, &auth, &var(&web, "PORT"), "v").await,
                ErrorCode::EnvNameInvalid,
            ),
            (
                set(&f, &auth, &var(&web, "RAKITRA_APP"), "v").await,
                ErrorCode::EnvNameInvalid,
            ),
            (
                set(&f, &auth, &var(&web, &"A".repeat(129)), "v").await,
                ErrorCode::EnvNameInvalid,
            ),
            (
                set(&f, &auth, &var(&web, "NUL"), "a\0b").await,
                ErrorCode::EnvValueInvalid,
            ),
            (
                set(&f, &auth, &var(&AppId::generate().to_string(), "A"), "v").await,
                ErrorCode::NotFound,
            ),
            (
                f.send("GET", &var(&web, "not-a-name"), &auth, None).await,
                ErrorCode::NotFound,
            ),
            (
                f.send("DELETE", &var(&web, "not-a-name"), &auth, None)
                    .await,
                ErrorCode::NotFound,
            ),
            (
                f.send(
                    "GET",
                    &at(APP_ENV_PATH, &AppId::generate().to_string()),
                    &auth,
                    None,
                )
                .await,
                ErrorCode::NotFound,
            ),
            (
                f.send("PUT", &var(&web, "A"), &auth, Some(&json!({"value": 1})))
                    .await,
                ErrorCode::BadRequest,
            ),
        ];
        let long_name = set(&f, &auth, &var(&web, &longest), "v").await;
        let empty = set(&f, &auth, &var(&web, "EMPTY"), "").await;

        for (answer, code) in answers {
            assert_error(&answer, code);
        }
        assert_eq!(long_name.status, 200, "{long_name:?}");
        assert_eq!(empty.status, 200, "{empty:?}");
    }

    #[tokio::test]
    async fn an_app_holds_at_most_its_share_of_env_vars() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let actor = Actor::new("owner", "socket").unwrap();
        let app: AppId = web.parse().unwrap();
        for n in 0..MAX_ENV_VARS_PER_APP {
            f.app
                .database
                .set_env_var(
                    &actor,
                    &f.app.keyring,
                    app,
                    &format!("V{n}").parse().unwrap(),
                    &SecretString::from("v"),
                )
                .await
                .unwrap();
        }
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let full = set(&f, &auth, &var(&web, "ONE_MORE"), "v").await;
        let replaced = set(&f, &auth, &var(&web, "V0"), "w").await;

        assert_error(&full, ErrorCode::TooManyEnvVars);
        assert_eq!(replaced.status, 200, "{replaced:?}");
    }

    #[tokio::test]
    async fn revealing_needs_sudo_mode_and_changes_need_the_csrf_token() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("cookie").await;
        let auth = [cookie(&signed), csrf_of(&signed)];
        set(&f, &auth, &var(&web, "TOKEN"), "v").await;
        f.at(NOW + 11 * MINUTE_MS);

        let late = f.send("GET", &var(&web, "TOKEN"), &auth, None).await;
        let listed = f.send("GET", &at(APP_ENV_PATH, &web), &auth, None).await;
        let forged = set(&f, &[cookie(&signed)], &var(&web, "TOKEN"), "x").await;
        let changed = set(&f, &auth, &var(&web, "TOKEN"), "w").await;

        assert_error(&late, ErrorCode::ReauthRequired);
        assert_eq!(listed.status, 200, "{listed:?}");
        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_eq!(changed.status, 200, "{changed:?}");
        let events = f.app.database.audit_events(0, 100).await.unwrap();
        assert!(events.iter().all(|event| event.action != "env.reveal"));
    }

    #[tokio::test]
    async fn sudo_mode_that_ends_before_the_reveal_is_written_shows_nothing() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        set(&f, &auth, &var(&web, "TOKEN"), "v").await;
        let mut headers = HeaderMap::new();
        headers.insert(auth[0].0, auth[0].1.parse().unwrap());
        let caller = crate::access::Caller::of(
            &f.app.database,
            Peer::new(1000),
            &Method::GET,
            &headers,
            &f.app.clock,
        )
        .await
        .unwrap();
        let permit = caller.authorize::<ops::ViewSecret>(NOW).unwrap();
        f.at(NOW + 11 * MINUTE_MS);

        let late = app_config::reveal_env_var(
            &f.app.database,
            &f.app.keyring,
            permit,
            web.parse().unwrap(),
            "TOKEN",
        )
        .await;

        assert!(matches!(late, Err(ConfigError::SudoEnded)), "{late:?}");
    }

    #[tokio::test]
    async fn a_head_never_reveals_a_value() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        set(&f, &auth, &var(&web, "TOKEN"), "v").await;

        let head = f.send("HEAD", &var(&web, "TOKEN"), &auth, None).await;

        assert_eq!(head.status, 405, "{head:?}");
        assert_eq!(head.header("allow"), Some("GET, PUT, DELETE"));
        let anonymous = f.send("HEAD", &var(&web, "TOKEN"), &[], None).await;
        assert_eq!(anonymous.status, 401, "{anonymous:?}");
        let events = f.app.database.audit_events(0, 100).await.unwrap();
        assert!(events.iter().all(|event| event.action != "env.reveal"));
    }

    #[tokio::test]
    async fn a_value_too_long_to_store_is_refused_before_the_database() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let mut headers = HeaderMap::new();
        let (name, value) = bearer(&signed);
        headers.insert(name, value.parse().unwrap());
        let caller = crate::access::Caller::of(
            &f.app.database,
            Peer::new(1000),
            &Method::PUT,
            &headers,
            &f.app.clock,
        )
        .await
        .unwrap();
        let long = SecretString::from("v".repeat(rakitra_crypto::MAX_ENV_VALUE_LEN + 1));
        let longest = SecretString::from("v".repeat(rakitra_crypto::MAX_ENV_VALUE_LEN));
        let app: AppId = web.parse().unwrap();

        let refused = app_config::set_env_var(
            &f.app.database,
            &f.app.keyring,
            caller.authorize::<ops::Change>(NOW).unwrap(),
            app,
            ("LONG", &long),
        )
        .await;
        let stored = app_config::set_env_var(
            &f.app.database,
            &f.app.keyring,
            caller.authorize::<ops::Change>(NOW).unwrap(),
            app,
            ("LONGEST", &longest),
        )
        .await;

        assert!(
            matches!(refused, Err(ConfigError::EnvValueInvalid)),
            "{refused:?}"
        );
        assert!(stored.is_ok(), "{stored:?}");
    }

    #[test]
    fn the_env_var_limit_the_api_names_is_the_databases() {
        assert!(
            ErrorCode::TooManyEnvVars
                .message()
                .contains(&MAX_ENV_VARS_PER_APP.to_string())
        );
    }

    #[tokio::test]
    async fn every_endpoint_needs_a_session_even_for_root() {
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let root = || Extension(Peer::new(0));
        let state = || State(f.app.clone());

        let answers = [
            env_vars(
                state(),
                root(),
                at(APP_ENV_PATH, &web).parse().unwrap(),
                Method::GET,
                HeaderMap::new(),
            )
            .await,
            reveal_env_var(
                state(),
                root(),
                var(&web, "TOKEN").parse().unwrap(),
                Method::GET,
                HeaderMap::new(),
            )
            .await,
            domains(
                state(),
                root(),
                at(APP_DOMAINS_PATH, &web).parse().unwrap(),
                Method::GET,
                HeaderMap::new(),
            )
            .await,
        ];

        for answer in answers {
            let (status, _, body) = parts(answer).await;
            assert_eq!(status, 401);
            assert_eq!(body, error_json(ErrorCode::Unauthorized));
        }
    }

    #[tokio::test]
    async fn failures_inside_answer_what_the_caller_can_act_on() {
        for (error, code) in [
            (ConfigError::SudoEnded, ErrorCode::ReauthRequired),
            (
                ConfigError::Internal(anyhow::anyhow!("disk on fire")),
                ErrorCode::Internal,
            ),
        ] {
            let (status, _, body) = parts(refused(&error)).await;
            assert_eq!(status, code.status());
            assert_eq!(body, error_json(code));
        }
    }
}
