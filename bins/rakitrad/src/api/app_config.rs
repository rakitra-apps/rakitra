//! An app's domains and env vars (step 2.5e), and its Git source (step
//! 3.5c) with a private repository's token (step 3.5d) and its webhook
//! (step 3.6b). Each handler
//! knows its
//! caller and checks its permit before it reads a path segment or a body,
//! so a caller who may not ask learns nothing from the answer.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::header::ALLOW;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    CertificateInfo, CertificateState, DomainInfo, Domains, EnvValueRequest, EnvVarInfo, EnvVars,
    ErrorCode, GitSourceInfo, GitSourceRequest, GitTokenRequest, NewDomainRequest, PanelDomain,
    PanelDomainRequest,
};
use rakitra_core::{AppId, DomainHost};
use rakitra_db::{Domain, DomainCertificate, EnvVar, GitSource};
use secrecy::SecretString;
use serde::Serialize;
use tracing::error;

use super::{App, Shown, answer, failure, throttled};
use crate::access::{Caller, Peer, Resource, ops};
use crate::acme_scheduler::RENEW_BEFORE_MS;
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
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let found = app_config::domains(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|found| Domains {
            domains: found
                .iter()
                .map(|(domain, certificate)| {
                    domain_info(domain, certificate.as_ref(), app.now(), app.acme.ordering())
                })
                .collect(),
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
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    let new = body!(request, NewDomainRequest);
    let added = match may_claim(&app, &caller, id, &new.host).await {
        Ok(()) => {
            app_config::add_domain(
                &app.database,
                permit,
                id,
                &new.host,
                new.redirect_to.as_deref(),
            )
            .await
        }
        Err(error) => Err(error),
    };
    if added.is_ok() {
        app.routes.notify();
    }
    // A domain just added has no certificate yet.
    respond(
        StatusCode::CREATED,
        added.map(|added| domain_info(&added, None, app.now(), app.acme.ordering())),
    )
}

/// Refuses a name under the wildcard of an app the caller may not change.
/// The proxy prefers an exact domain to a wildcard, so adding one there takes
/// that app's visitors (ADR 0058). The answer is the one for a taken domain,
/// which tells nothing about the other app. A name that does not parse passes,
/// for [`app_config::add_domain`] to refuse.
async fn may_claim(app: &App, caller: &Caller, id: AppId, typed: &str) -> Result<(), ConfigError> {
    let Ok(host) = typed.parse::<DomainHost>() else {
        return Ok(());
    };
    let Some((_, base)) = host.hostname().as_str().split_once('.') else {
        return Ok(());
    };
    if host.is_wildcard() {
        return Ok(());
    }
    let holder = app.database.wildcard_domain(base).await?;
    let Some(holder) = holder.and_then(|domain| domain.app_id) else {
        return Ok(());
    };
    if holder == id {
        return Ok(());
    }
    caller
        .authorize_on::<ops::Change>(&app.database, Resource::App(holder), app.now())
        .await
        .map(drop)
        .map_err(|_| ConfigError::DomainTaken)
}

/// `GET /v1/panel/domain`.
pub(super) async fn panel_domain(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Read);
    let found = app_config::panel_domain(&app.database, permit).await;
    respond(
        StatusCode::OK,
        found.map(|(domain, certificate)| panel_domain_info(&domain, certificate.as_ref(), &app)),
    )
}

/// `PUT /v1/panel/domain`.
pub(super) async fn set_panel_domain(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::SetPanelDomain);
    let new = body!(request, PanelDomainRequest);
    let set = app_config::set_panel_domain(&app.database, permit, &new.host).await;
    if set.is_ok() {
        app.routes.notify();
    }
    let certificate = match &set {
        Ok(domain) => app
            .database
            .domain_certificate(domain.id)
            .await
            .ok()
            .flatten(),
        Err(_) => None,
    };
    respond(
        StatusCode::OK,
        set.map(|domain| panel_domain_info(&domain, certificate.as_ref(), &app)),
    )
}

/// The panel's domain as the API shows it.
fn panel_domain_info(
    domain: &Domain,
    certificate: Option<&DomainCertificate>,
    app: &App,
) -> PanelDomain {
    PanelDomain {
        host: domain.host.to_string(),
        certificate: certificate_info(false, certificate, app.now(), app.acme.ordering()),
    }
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
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::Domain(id));
    let found = app_config::domain(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|(found, certificate)| {
            domain_info(&found, certificate.as_ref(), app.now(), app.acme.ordering())
        }),
    )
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
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::Domain(id));
    let removed = app_config::remove_domain(&app.database, permit, id).await;
    if removed.is_ok() {
        app.routes.notify();
    }
    gone(removed)
}

/// `POST /v1/domains/{id}/renew`: orders a certificate for the domain at
/// the scheduler's next look, which this wakes.
pub(super) async fn renew_domain(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::Domain(id));
    let now = app.now();
    let checked = app_config::renewable(
        &app.database,
        &permit,
        id,
        app.acme.ordering(),
        now,
        RENEW_BEFORE_MS,
    )
    .await;
    let (domain, mut certificate) = match checked {
        Ok(found) => found,
        Err(error) => return refused(&error),
    };
    // Only a request that could be served uses up the domain's turn.
    if let Err(secs) = app.renewals.claim(id, now) {
        return throttled(secs);
    }
    if let Err(error) = app_config::end_the_wait(&app.database, permit, id, now).await {
        return refused(&error);
    }
    app.routes.notify();
    if let Some(attempt) = certificate
        .as_mut()
        .and_then(|shown| shown.attempt.as_mut())
    {
        attempt.next_attempt_unix_ms = attempt.next_attempt_unix_ms.min(now);
    }
    answer(
        StatusCode::ACCEPTED,
        &domain_info(&domain, certificate.as_ref(), now, app.acme.ordering()),
    )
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
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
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
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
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
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::ViewSecret, Resource::App(id));
    // A HEAD would reveal, and audit, a value it never shows.
    if method == Method::HEAD {
        let mut refused = failure(ErrorCode::MethodNotAllowed);
        refused
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET, PUT, DELETE"));
        return refused;
    }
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
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    gone(app_config::delete_env_var(&app.database, permit, id, env_name(&uri)).await)
}

/// `GET /v1/apps/{id}/git`.
pub(super) async fn git_source(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let found = app_config::git_source(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| git_source_info(&found)))
}

/// `PUT /v1/apps/{id}/git`.
pub(super) async fn set_git_source(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    let new = body!(request, GitSourceRequest);
    let set = app_config::set_git_source(&app.database, permit, id, (&new.url, &new.branch)).await;
    respond(StatusCode::OK, set.map(|set| git_source_info(&set)))
}

/// `DELETE /v1/apps/{id}/git`.
pub(super) async fn delete_git_source(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    gone(app_config::delete_git_source(&app.database, permit, id).await)
}

/// `PUT /v1/apps/{id}/git/token`. The answer never holds the token.
pub(super) async fn set_git_token(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    let GitTokenRequest {
        url,
        token,
        username,
    } = body!(request, GitTokenRequest);
    let token = SecretString::from(token.expose());
    let set = app_config::set_git_token(
        &app.database,
        &app.keyring,
        permit,
        id,
        (&url, &token, username.as_deref()),
    )
    .await;
    gone(set)
}

/// `DELETE /v1/apps/{id}/git/token`.
pub(super) async fn delete_git_token(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    gone(app_config::delete_git_token(&app.database, permit, id).await)
}

/// `POST /v1/apps/{id}/git/webhook`: the new secret, shown this once.
pub(super) async fn create_git_webhook(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    // The secret would outlive the token.
    if let Err(why) = caller.not_a_token() {
        return super::denied(why);
    }
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    match app_config::create_git_webhook(&app.database, &app.keyring, permit, id).await {
        Ok(secret) => answer(
            StatusCode::CREATED,
            &WebhookShown {
                secret: Shown::secret(&secret.text()),
            },
        ),
        Err(error) => refused(&error),
    }
}

/// `DELETE /v1/apps/{id}/git/webhook`.
pub(super) async fn delete_git_webhook(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    gone(app_config::delete_git_webhook(&app.database, permit, id).await)
}

/// [`rakitra_api::GitWebhookSecret`], serialized from where the secret is
/// kept, without another `String` of it.
#[derive(Serialize)]
struct WebhookShown<'a> {
    secret: Shown<'a>,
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

/// `204` for something set or removed with nothing to show, or the
/// answer to what went wrong.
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
        ConfigError::RedirectInvalid => ErrorCode::RedirectInvalid,
        ConfigError::EnvNameInvalid => ErrorCode::EnvNameInvalid,
        ConfigError::EnvValueInvalid => ErrorCode::EnvValueInvalid,
        ConfigError::GitSourceInvalid => ErrorCode::GitSourceInvalid,
        ConfigError::GitTokenInvalid => ErrorCode::GitTokenInvalid,
        ConfigError::NotFound => ErrorCode::NotFound,
        ConfigError::ContainerApp => ErrorCode::ContainerApp,
        ConfigError::NoGitSource => ErrorCode::NoGitSource,
        ConfigError::GitSourceChanged => ErrorCode::GitSourceChanged,
        ConfigError::DomainTaken => ErrorCode::DomainTaken,
        ConfigError::TooManyDomains => ErrorCode::DomainLimitReached,
        ConfigError::DomainRedirectTarget => ErrorCode::DomainRedirectTarget,
        ConfigError::CertificateNotDue => ErrorCode::CertificateNotDue,
        ConfigError::CertificateNotOrderable => ErrorCode::CertificateNotOrderable,
        ConfigError::TooManyEnvVars => ErrorCode::TooManyEnvVars,
        ConfigError::EnvTooLarge => ErrorCode::EnvTooLarge,
        ConfigError::PanelIsPublic => ErrorCode::PanelIsPublic,
        ConfigError::SudoEnded => ErrorCode::ReauthRequired,
        ConfigError::Internal(cause) => {
            error!(
                error = format!("{cause:#}"),
                "a domain, env var or Git source operation failed"
            );
            ErrorCode::Internal
        }
    })
}

/// A domain, as the API shows it.
fn domain_info(
    domain: &Domain,
    certificate: Option<&DomainCertificate>,
    now_unix_ms: i64,
    ordering: bool,
) -> DomainInfo {
    DomainInfo {
        id: domain.id.to_string(),
        // The panel's own domain never gets here: it has no app.
        app_id: domain.app_id.map_or_else(String::new, |id| id.to_string()),
        host: domain.host.to_string(),
        redirect_to: domain.redirect_to.as_ref().map(ToString::to_string),
        created_at_unix_ms: domain.created_at_unix_ms,
        certificate: certificate_info(
            domain.host.is_wildcard(),
            certificate,
            now_unix_ms,
            ordering,
        ),
    }
}

/// Where a domain's certificate stands at `now_unix_ms`. `ordering` says
/// whether this server orders certificates.
fn certificate_info(
    wildcard: bool,
    certificate: Option<&DomainCertificate>,
    now_unix_ms: i64,
    ordering: bool,
) -> CertificateInfo {
    let not_after = certificate.and_then(|shown| shown.not_after_unix_ms);
    let state = match not_after {
        Some(end) if end <= now_unix_ms => CertificateState::Expired,
        Some(end) if end <= now_unix_ms.saturating_add(RENEW_BEFORE_MS) => {
            CertificateState::Expiring
        }
        Some(_) => CertificateState::Valid,
        None if wildcard => CertificateState::NeedsDns01,
        None if !ordering => CertificateState::Disabled,
        None => CertificateState::None,
    };
    // A server that does not order never retries, so an old failure is not shown.
    let attempt = certificate
        .and_then(|shown| shown.attempt.as_ref())
        .filter(|_| ordering);
    CertificateInfo {
        state,
        not_after_unix_ms: not_after,
        failures: attempt.map_or(0, |attempt| attempt.failures),
        next_attempt_unix_ms: attempt.map(|attempt| attempt.next_attempt_unix_ms),
        last_error: attempt.map(|attempt| attempt.last_error.clone()),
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

/// An app's Git source, as the API shows it.
fn git_source_info(source: &GitSource) -> GitSourceInfo {
    GitSourceInfo {
        url: source.url.to_string(),
        branch: source.branch.to_string(),
        has_token: source.token_username.is_some(),
        username: source
            .token_username
            .as_ref()
            .map(|username| username.as_str().to_owned()),
        has_webhook: source.has_webhook,
        created_at_unix_ms: source.created_at_unix_ms,
        updated_at_unix_ms: source.updated_at_unix_ms,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{
        APP_DOMAINS_PATH, APP_ENV_PATH, APP_ENV_VAR_PATH, APP_GIT_PATH, APP_GIT_TOKEN_PATH,
        APP_GIT_WEBHOOK_PATH, DOMAIN_PATH, DOMAIN_RENEW_PATH, PANEL_DOMAIN_PATH,
    };
    use rakitra_core::{AppId, DomainId};
    use rakitra_db::{Actor, MAX_ENV_BYTES_PER_APP, MAX_ENV_VARS_PER_APP, NewApp, env_bytes};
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
                runtime: rakitra_core::AppRuntime::Native,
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
        rakitra_testkit::log::init();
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
    async fn the_panel_domain_is_not_reached_through_the_app_domain_paths() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _api) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let panel = f
            .app
            .database
            .set_panel_domain(
                &Actor::new("owner", "socket").unwrap(),
                &"panel.example.com".parse().unwrap(),
            )
            .await
            .unwrap();
        let path = at(DOMAIN_PATH, &panel.id.to_string());

        let one = f.send("GET", &path, &auth, None).await;
        let removed = f.send("DELETE", &path, &auth, None).await;
        let listed = f
            .send("GET", &at(APP_DOMAINS_PATH, &web), &auth, None)
            .await;

        assert_error(&one, ErrorCode::NotFound);
        assert_error(&removed, ErrorCode::NotFound);
        assert_eq!(listed.json()["domains"], json!([]));
        assert!(f.app.database.panel_domain().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn an_owner_sets_and_shows_the_panel_domain_while_the_panel_is_private() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _api) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let set = |host: &str| {
            let (auth, body, f) = (auth.clone(), json!({"host": host}), &f);
            async move { f.send("PUT", PANEL_DOMAIN_PATH, &auth, Some(&body)).await }
        };
        let none = f.send("GET", PANEL_DOMAIN_PATH, &auth, None).await;
        f.send(
            "POST",
            &at(APP_DOMAINS_PATH, &web),
            &auth,
            Some(&json!({"host": "shop.example.com"})),
        )
        .await;

        let first = set("Panel.Example.com").await;
        let again = set("panel.example.com").await;
        let wildcard = set("*.example.com").await;
        let invalid = set("not a host").await;
        let taken = set("shop.example.com").await;
        let shown = f.send("GET", PANEL_DOMAIN_PATH, &auth, None).await;
        let key = crate::panel::MODE_KEY.parse().unwrap();
        f.app.database.set_setting(&key, "public").await.unwrap();
        let public = set("other.example.com").await;
        let still = f.send("GET", PANEL_DOMAIN_PATH, &auth, None).await;

        assert_error(&none, ErrorCode::NotFound);
        assert_eq!(first.status, 200, "{first:?}");
        assert_eq!(first.json()["host"], "panel.example.com");
        assert_eq!(first.json()["certificate"]["state"], "disabled");
        assert_eq!(again.json(), first.json());
        assert_error(&wildcard, ErrorCode::DomainInvalid);
        assert_error(&invalid, ErrorCode::DomainInvalid);
        assert_error(&taken, ErrorCode::DomainTaken);
        assert_eq!(shown.json()["host"], "panel.example.com");
        assert_error(&public, ErrorCode::PanelIsPublic);
        assert_eq!(still.json()["host"], "panel.example.com");
    }

    const AT: i64 = 1_000 * 86_400_000;
    const DAY: i64 = 86_400_000;

    fn stored(not_after: Option<i64>, failed: Option<(u32, i64, &str)>) -> DomainCertificate {
        DomainCertificate {
            domain_id: DomainId::generate(),
            not_after_unix_ms: not_after,
            attempt: failed.map(|(failures, next, error)| rakitra_db::CertificateAttempt {
                failures,
                next_attempt_unix_ms: next,
                last_error: error.to_owned(),
            }),
        }
    }

    #[test]
    fn a_certificate_is_valid_expiring_or_expired_by_its_end() {
        rakitra_testkit::log::init();
        let at = |end: i64| certificate_info(false, Some(&stored(Some(end), None)), AT, true).state;

        assert_eq!(at(AT - DAY), CertificateState::Expired);
        assert_eq!(at(AT), CertificateState::Expired, "ending now is over");
        assert_eq!(at(AT + 1), CertificateState::Expiring);
        assert_eq!(at(AT + 30 * DAY), CertificateState::Expiring);
        assert_eq!(at(AT + 30 * DAY + 1), CertificateState::Valid);
    }

    #[test]
    fn a_domain_without_a_certificate_says_why_it_has_none() {
        rakitra_testkit::log::init();
        let state = |wildcard, ordering| certificate_info(wildcard, None, AT, ordering).state;

        assert_eq!(state(false, true), CertificateState::None);
        assert_eq!(state(false, false), CertificateState::Disabled);
        assert_eq!(state(true, true), CertificateState::NeedsDns01);
        assert_eq!(state(true, false), CertificateState::NeedsDns01);
    }

    #[test]
    fn a_certificate_set_by_hand_on_a_wildcard_shows_its_dates() {
        rakitra_testkit::log::init();
        let info = certificate_info(true, Some(&stored(Some(AT + 90 * DAY), None)), AT, false);

        assert_eq!(info.state, CertificateState::Valid);
        assert_eq!(info.not_after_unix_ms, Some(AT + 90 * DAY));
    }

    #[test]
    fn failed_orders_show_how_many_when_next_and_why() {
        rakitra_testkit::log::init();
        let failed = stored(Some(AT + DAY), Some((4, AT + 7, "the CA said no")));

        let info = certificate_info(false, Some(&failed), AT, true);
        let clean = certificate_info(false, Some(&stored(None, None)), AT, true);

        assert_eq!(info.failures, 4);
        assert_eq!(info.next_attempt_unix_ms, Some(AT + 7));
        assert_eq!(info.last_error.as_deref(), Some("the CA said no"));
        assert_eq!(info.state, CertificateState::Expiring);
        assert_eq!(clean.failures, 0);
        assert_eq!(clean.next_attempt_unix_ms, None);
        assert_eq!(clean.last_error, None);
    }

    #[test]
    fn a_server_that_does_not_order_hides_old_failures() {
        rakitra_testkit::log::init();
        let failed = stored(None, Some((3, AT, "rate limited")));

        let info = certificate_info(false, Some(&failed), AT, false);

        assert_eq!(info.state, CertificateState::Disabled);
        assert_eq!(info.failures, 0);
        assert_eq!(info.next_attempt_unix_ms, None);
        assert_eq!(info.last_error, None);
    }

    #[tokio::test]
    async fn a_server_that_orders_shows_none_and_the_failures_of_its_orders() {
        rakitra_testkit::log::init();
        let f = super::super::session::tests::fixture_shaped(
            false,
            crate::server::tests::settings(),
            |app| app.with_ordering(true),
        )
        .await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let added = f
            .send(
                "POST",
                &at(APP_DOMAINS_PATH, &web),
                &auth,
                Some(&json!({"host": "shop.example.com"})),
            )
            .await;
        assert_eq!(
            added.json()["certificate"],
            json!({"state": "none", "failures": 0})
        );
        let id: DomainId = added.json()["id"].as_str().unwrap().parse().unwrap();
        f.app
            .database
            .record_certificate_failure(id, 2, f.app.now() + 5, "refused")
            .await
            .unwrap();

        let one = f
            .send("GET", &at(DOMAIN_PATH, &id.to_string()), &auth, None)
            .await;

        assert_eq!(one.json()["certificate"]["state"], "none");
        assert_eq!(one.json()["certificate"]["failures"], 2);
        assert_eq!(one.json()["certificate"]["last_error"], "refused");
    }

    /// A fixture whose server orders certificates, with the app `web`
    /// and a signed-in caller.
    async fn ordering_fixture() -> (Fixture, String, [(&'static str, String); 1]) {
        let f = super::super::session::tests::fixture_shaped(
            false,
            crate::server::tests::settings(),
            |app| app.with_ordering(true),
        )
        .await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        (f, web, auth)
    }

    async fn add_host(
        f: &Fixture,
        web: &str,
        auth: &[(&'static str, String)],
        host: &str,
    ) -> String {
        let added = f
            .send(
                "POST",
                &at(APP_DOMAINS_PATH, web),
                auth,
                Some(&json!({"host": host})),
            )
            .await;
        added.json()["id"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn a_renewal_asks_for_an_order_now_once_per_ten_minutes() {
        rakitra_testkit::log::init();
        let (f, web, auth) = ordering_fixture().await;
        let id = add_host(&f, &web, &auth, "shop.example.com").await;
        let domain: DomainId = id.parse().unwrap();
        let now = f.app.now();
        f.app
            .database
            .record_certificate_failure(domain, 3, now + 3_600_000, "rate limited")
            .await
            .unwrap();
        let mut routes = f.app.routes.subscribe();
        routes.mark_unchanged();
        let path = at(DOMAIN_RENEW_PATH, &id);

        let first = f.send("POST", &path, &auth, None).await;
        let woken = routes.has_changed().unwrap();
        let kept = f
            .app
            .database
            .certificate_attempt(domain)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((kept.failures, kept.next_attempt_unix_ms), (3, now));
        let second = f.send("POST", &path, &auth, None).await;
        f.at(now + 599_000);
        let still = f.send("POST", &path, &auth, None).await;
        f.at(now + 600_000);
        let later = f.send("POST", &path, &auth, None).await;

        assert_eq!(first.status, 202, "{first:?}");
        assert_eq!(first.json()["certificate"]["failures"], 3);
        assert_eq!(first.json()["certificate"]["next_attempt_unix_ms"], now);
        assert_eq!(first.json()["certificate"]["last_error"], "rate limited");
        assert!(woken, "the scheduler is woken");
        assert_error(&second, ErrorCode::TooManyRequests);
        assert_eq!(second.header("retry-after"), Some("600"));
        assert_eq!(still.header("retry-after"), Some("1"));
        assert_eq!(later.status, 202, "{later:?}");
        let audited = f.app.database.audit_events(0, 1000).await.unwrap();
        let renewals = audited.iter().filter(|e| e.action == "domain.renew");
        assert_eq!(renewals.count(), 2, "only accepted renewals are audited");
    }

    #[tokio::test]
    async fn a_renewal_shows_a_try_that_is_already_due_as_it_is() {
        rakitra_testkit::log::init();
        let (f, web, auth) = ordering_fixture().await;
        let id = add_host(&f, &web, &auth, "shop.example.com").await;
        let domain: DomainId = id.parse().unwrap();
        let due = f.app.now() - 5;
        f.app
            .database
            .record_certificate_failure(domain, 2, due, "refused")
            .await
            .unwrap();

        let sent = f
            .send("POST", &at(DOMAIN_RENEW_PATH, &id), &auth, None)
            .await;

        assert_eq!(sent.status, 202, "{sent:?}");
        assert_eq!(sent.json()["certificate"]["next_attempt_unix_ms"], due);
    }

    #[tokio::test]
    async fn a_renewal_without_failures_is_accepted_and_changes_nothing() {
        rakitra_testkit::log::init();
        let (f, web, auth) = ordering_fixture().await;
        let id = add_host(&f, &web, &auth, "shop.example.com").await;

        let answer = f
            .send("POST", &at(DOMAIN_RENEW_PATH, &id), &auth, None)
            .await;

        assert_eq!(answer.status, 202, "{answer:?}");
        assert_eq!(
            answer.json()["certificate"],
            json!({"state": "none", "failures": 0})
        );
        let attempt = f
            .app
            .database
            .certificate_attempt(id.parse().unwrap())
            .await;
        assert_eq!(attempt.unwrap(), None);
    }

    #[tokio::test]
    async fn a_certificate_that_is_not_due_a_wildcard_or_no_ordering_is_refused() {
        rakitra_testkit::log::init();
        let (f, web, auth) = ordering_fixture().await;
        let served = add_host(&f, &web, &auth, "served.example.com").await;
        let expiring = add_host(&f, &web, &auth, "expiring.example.com").await;
        let wildcard = add_host(&f, &web, &auth, "*.example.com").await;
        let now = f.app.now();
        let actor = Actor::new("owner", "socket").unwrap();
        for (id, ends) in [(&served, now + 31 * DAY), (&expiring, now + 30 * DAY)] {
            let new = rakitra_db::NewCertificate {
                id: rakitra_core::CertificateId::generate(),
                chain: "chain".to_owned(),
                key: zeroize::Zeroizing::new("key".to_owned()),
                not_before_unix_ms: now - DAY,
                not_after_unix_ms: ends,
            };
            f.app
                .database
                .set_certificate(&actor, &f.app.keyring, id.parse().unwrap(), &new)
                .await
                .unwrap();
        }
        let renew = |id: &str| {
            let (path, auth) = (at(DOMAIN_RENEW_PATH, id), auth.clone());
            let f = &f;
            async move { f.send("POST", &path, &auth, None).await }
        };

        let not_due = renew(&served).await;
        let not_due_again = renew(&served).await;
        let due = renew(&expiring).await;
        let no_dns = renew(&wildcard).await;
        let unknown = renew(&DomainId::generate().to_string()).await;

        assert_error(&not_due, ErrorCode::CertificateNotDue);
        assert_error(&not_due_again, ErrorCode::CertificateNotDue);
        assert_eq!(due.status, 202, "{due:?}");
        assert_error(&no_dns, ErrorCode::CertificateNotOrderable);
        assert_error(&unknown, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn a_database_that_fails_at_any_step_does_not_accept_the_renewal() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..40 {
            let (f, web, auth) = ordering_fixture().await;
            let id = add_host(&f, &web, &auth, "shop.example.com").await;
            f.app.database.fail_call(n);

            let answer = f
                .send("POST", &at(DOMAIN_RENEW_PATH, &id), &auth, None)
                .await;

            if f.app.database.calls_made() <= n {
                assert_eq!(answer.status, 202, "{n}: {answer:?}");
                walked = true;
                break;
            }
            assert_ne!(
                answer.status, 202,
                "call {n} failed and the renewal did not"
            );
        }
        assert!(walked);
    }

    #[tokio::test]
    async fn a_server_that_does_not_order_refuses_a_renewal() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let id = add_host(&f, &web, &auth, "shop.example.com").await;

        let answer = f
            .send("POST", &at(DOMAIN_RENEW_PATH, &id), &auth, None)
            .await;

        assert_error(&answer, ErrorCode::CertificateNotOrderable);
    }

    #[tokio::test]
    async fn a_renewal_needs_a_session() {
        rakitra_testkit::log::init();
        let (f, web, auth) = ordering_fixture().await;
        let id = add_host(&f, &web, &auth, "shop.example.com").await;

        let answer = f.send("POST", &at(DOMAIN_RENEW_PATH, &id), &[], None).await;

        assert_error(&answer, ErrorCode::Unauthorized);
    }

    #[tokio::test]
    async fn a_domain_shows_its_certificate_in_the_list_and_on_its_own() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let add = |host: &'static str| {
            let (path, auth) = (at(APP_DOMAINS_PATH, &web), auth.clone());
            let f = &f;
            async move {
                f.send("POST", &path, &auth, Some(&json!({"host": host})))
                    .await
            }
        };
        let bare = add("bare.example.com").await;
        let served = add("served.example.com").await;
        let failing = add("failing.example.com").await;
        let wildcard = add("*.example.com").await;
        assert_eq!(
            bare.json()["certificate"],
            json!({"state": "disabled", "failures": 0})
        );
        assert_eq!(wildcard.json()["certificate"]["state"], "needs_dns01");
        let served_id: DomainId = served.json()["id"].as_str().unwrap().parse().unwrap();
        let failing_id: DomainId = failing.json()["id"].as_str().unwrap().parse().unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let now = f.app.now();
        let new = rakitra_db::NewCertificate {
            id: rakitra_core::CertificateId::generate(),
            chain: "chain".to_owned(),
            key: zeroize::Zeroizing::new("key".to_owned()),
            not_before_unix_ms: now - DAY,
            not_after_unix_ms: now + 90 * DAY,
        };
        f.app
            .database
            .set_certificate(&actor, &f.app.keyring, served_id, &new)
            .await
            .unwrap();
        f.app
            .database
            .record_certificate_failure(failing_id, 2, now + 5, "refused")
            .await
            .unwrap();

        let listed = f
            .send("GET", &at(APP_DOMAINS_PATH, &web), &auth, None)
            .await;
        let one = f
            .send("GET", &at(DOMAIN_PATH, &served_id.to_string()), &auth, None)
            .await;

        let by_host = |host: &str| {
            listed.json()["domains"]
                .as_array()
                .unwrap()
                .iter()
                .find(|domain| domain["host"] == host)
                .unwrap()["certificate"]
                .clone()
        };
        assert_eq!(by_host("served.example.com")["state"], "valid");
        assert_eq!(
            by_host("served.example.com")["not_after_unix_ms"],
            now + 90 * DAY
        );
        assert_eq!(
            by_host("failing.example.com"),
            json!({"state": "disabled", "failures": 0}),
            "this server does not order, so it never retries"
        );
        assert_eq!(one.json()["certificate"], by_host("served.example.com"));
    }

    #[tokio::test]
    async fn an_owner_redirects_a_domain_to_another_of_the_app() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, api) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let add = |app: &str, body: serde_json::Value| {
            let (path, auth) = (at(APP_DOMAINS_PATH, app), auth.clone());
            let f = &f;
            async move { f.send("POST", &path, &auth, Some(&body)).await }
        };
        let redirect = |host: &str, to: &str| json!({"host": host, "redirect_to": to});

        let target = add(&web, json!({"host": "example.com"})).await;
        add(&api, json!({"host": "api.test"})).await;
        add(&web, json!({"host": "*.example.org"})).await;
        let www = add(&web, redirect("www.example.com", "Example.com")).await;
        let mut refused = Vec::new();
        for to in [
            "",
            "not a host",
            "*.example.org",
            "a.example.org",
            "api.test",
            "unknown.test",
            "www.example.com",
            "new.example.com",
        ] {
            refused.push((to, add(&web, redirect("new.example.com", to)).await));
        }
        let path = |answer: &Answer| at(DOMAIN_PATH, answer.json()["id"].as_str().unwrap());
        let one = f.send("GET", &path(&www), &auth, None).await;
        let in_use = f.send("DELETE", &path(&target), &auth, None).await;
        let gone = f.send("DELETE", &path(&www), &auth, None).await;
        let free = f.send("DELETE", &path(&target), &auth, None).await;

        assert!(target.json().get("redirect_to").is_none(), "{target:?}");
        assert_eq!(www.status, 201, "{www:?}");
        assert_eq!(www.json()["redirect_to"], "example.com");
        assert_eq!(one.json(), www.json());
        for (to, answer) in refused {
            assert_eq!(
                answer.json()["error"]["code"],
                "redirect_invalid",
                "{to}: {answer:?}"
            );
            assert_error(&answer, ErrorCode::RedirectInvalid);
        }
        assert_error(&in_use, ErrorCode::DomainRedirectTarget);
        assert_eq!((gone.status, free.status), (204, 204));
    }

    #[tokio::test]
    async fn a_domain_added_or_removed_tells_the_route_table_and_a_refusal_does_not() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, api) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let mut routes = f.app.routes.subscribe();
        let add = |app: &str, host: &str| {
            let (path, auth) = (at(APP_DOMAINS_PATH, app), auth.clone());
            let body = json!({"host": host});
            let f = &f;
            async move { f.send("POST", &path, &auth, Some(&body)).await }
        };

        let added = add(&web, "shop.example.com").await;
        let after_add = routes.has_changed().unwrap();
        routes.mark_unchanged();
        add(&api, "shop.example.com").await;
        add(&web, "not a host").await;
        let id = added.json()["id"].as_str().unwrap().to_owned();
        let unknown = at(DOMAIN_PATH, &DomainId::generate().to_string());
        f.send("DELETE", &unknown, &auth, None).await;
        let after_refusals = routes.has_changed().unwrap();
        f.send("DELETE", &at(DOMAIN_PATH, &id), &auth, None).await;
        let after_remove = routes.has_changed().unwrap();

        assert!(after_add);
        assert!(!after_refusals);
        assert!(after_remove);
    }

    #[tokio::test]
    async fn a_domain_past_the_server_s_limit_is_refused_and_not_routed() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let db = &f.app.database;
        let actor = Actor::new("owner", "socket").unwrap();
        let app: AppId = web.parse().unwrap();
        for n in 0..rakitra_db::MAX_DOMAINS {
            let host = format!("h{n}.test").parse().unwrap();
            db.add_domain(&actor, app, &host).await.unwrap();
        }
        let mut routes = f.app.routes.subscribe();
        routes.mark_unchanged();

        let over = f
            .send(
                "POST",
                &at(APP_DOMAINS_PATH, &web),
                &auth,
                Some(&json!({"host": "over.test"})),
            )
            .await;

        assert_error(&over, ErrorCode::DomainLimitReached);
        assert!(!routes.has_changed().unwrap());
    }

    #[tokio::test]
    async fn an_owner_sets_reads_and_deletes_a_git_source() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, api) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let put = |app: &str, url: &str, branch: &str| {
            let (path, auth) = (at(APP_GIT_PATH, app), auth.clone());
            let body = json!({"url": url, "branch": branch});
            let f = &f;
            async move { f.send("PUT", &path, &auth, Some(&body)).await }
        };
        let path = at(APP_GIT_PATH, &web);

        let none = f.send("GET", &path, &auth, None).await;
        let first = put(&web, "https://github.com/shop/web.git", "main").await;
        let second = put(&web, "https://git.example.com:8443/shop/web", "release/2").await;
        let read = f.send("GET", &path, &auth, None).await;
        let other = f.send("GET", &at(APP_GIT_PATH, &api), &auth, None).await;
        let deleted = f.send("DELETE", &path, &auth, None).await;
        let again = f.send("DELETE", &path, &auth, None).await;
        let gone = f.send("GET", &path, &auth, None).await;

        assert_error(&none, ErrorCode::NotFound);
        assert_eq!(first.status, 200, "{first:?}");
        assert_eq!(first.json()["url"], "https://github.com/shop/web.git");
        assert_eq!(second.json()["branch"], "release/2");
        assert_eq!(
            second.json()["created_at_unix_ms"],
            first.json()["created_at_unix_ms"]
        );
        assert_eq!(read.json(), second.json());
        assert_eq!(read.json()["url"], "https://git.example.com:8443/shop/web");
        assert_error(&other, ErrorCode::NotFound);
        assert_eq!(deleted.status, 204, "{deleted:?}");
        assert_error(&again, ErrorCode::NotFound);
        assert_error(&gone, ErrorCode::NotFound);
        let events = f.app.database.audit_events(0, 100).await.unwrap();
        let changes: Vec<_> = events
            .iter()
            .filter(|event| event.action.starts_with("git_source."))
            .map(|event| event.action.as_str())
            .collect();
        assert_eq!(
            changes,
            ["git_source.set", "git_source.set", "git_source.delete"]
        );
    }

    #[tokio::test]
    async fn a_git_source_follows_the_rules_and_never_holds_a_token() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let path = at(APP_GIT_PATH, &web);
        let put = |body: serde_json::Value| {
            let (path, auth) = (path.clone(), auth.clone());
            let f = &f;
            async move { f.send("PUT", &path, &auth, Some(&body)).await }
        };
        let longest = format!("https://a.b/{}", "c".repeat(500));

        for (url, branch) in [
            ("http://github.com/shop/web", "main"),
            ("https://user:ghp_secret@github.com/shop/web", "main"),
            ("https://github.com/shop/web?token=x", "main"),
            ("https://localhost/shop/web", "main"),
            ("https://github.com/", "main"),
            ("https://github.com/shop/../web", "main"),
            (&format!("{longest}c"), "main"),
            ("https://github.com/shop/web", ""),
            ("https://github.com/shop/web", "-main"),
            ("https://github.com/shop/web", "a..b"),
            ("https://github.com/shop/web", &"b".repeat(256)),
        ] {
            let answer = put(json!({"url": url, "branch": branch})).await;
            assert_error(&answer, ErrorCode::GitSourceInvalid);
            assert!(!answer.body.contains("ghp_secret"), "{answer:?}");
        }
        assert_error(
            &put(json!({"url": "https://a.b/c", "branch": "main", "token": "t"})).await,
            ErrorCode::BadRequest,
        );
        let nowhere = at(APP_GIT_PATH, &AppId::generate().to_string());
        assert_error(
            &f.send(
                "PUT",
                &nowhere,
                &auth,
                Some(&json!({"url": "https://a.b/c", "branch": "main"})),
            )
            .await,
            ErrorCode::NotFound,
        );
        let edges = put(json!({"url": longest, "branch": "b".repeat(255)})).await;
        assert_eq!(edges.status, 200, "{edges:?}");
        let shortest = put(json!({"url": "https://a.b/c", "branch": "x"})).await;
        assert_eq!(shortest.status, 200, "{shortest:?}");
    }

    /// The app `web` with a Git source, the bearer auth of a signed-in
    /// owner, and the path of the app's token.
    async fn private_source(f: &Fixture) -> (String, [(&'static str, String); 1], String) {
        let (web, _) = apps(f).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let body = json!({"url": "https://github.com/shop/web.git", "branch": "main"});
        let set = f
            .send("PUT", &at(APP_GIT_PATH, &web), &auth, Some(&body))
            .await;
        assert_eq!(set.status, 200, "{set:?}");
        let path = at(APP_GIT_TOKEN_PATH, &web);
        (web, auth, path)
    }

    #[tokio::test]
    async fn an_owner_sets_and_deletes_a_git_token_that_is_never_shown() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, auth, path) = private_source(&f).await;
        let source = at(APP_GIT_PATH, &web);
        let token = |token: &str, username: Option<&str>| {
            let mut body = json!({"url": "https://github.com/shop/web.git", "token": token});
            if let Some(username) = username {
                body["username"] = json!(username);
            }
            let (path, auth) = (path.clone(), auth.clone());
            let f = &f;
            async move { f.send("PUT", &path, &auth, Some(&body)).await }
        };

        let without = f.send("GET", &source, &auth, None).await;
        let first = token("ghp_first", None).await;
        let with = f.send("GET", &source, &auth, None).await;
        let second = token("ghp_s3cret", Some("bot")).await;
        let renamed = f.send("GET", &source, &auth, None).await;
        let fetched = f
            .app
            .database
            .git_fetch(&f.app.keyring, web.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        let deleted = f.send("DELETE", &path, &auth, None).await;
        let again = f.send("DELETE", &path, &auth, None).await;
        let after = f.send("GET", &source, &auth, None).await;

        assert_eq!(
            (&without.json()["has_token"], &without.json()["username"]),
            (&json!(false), &json!(null))
        );
        assert_eq!((first.status, first.body.as_str()), (204, ""), "{first:?}");
        assert_eq!(
            (&with.json()["has_token"], &with.json()["username"]),
            (&json!(true), &json!("x-access-token"))
        );
        assert_eq!(second.status, 204, "{second:?}");
        assert_eq!(renamed.json()["username"], "bot");
        assert_eq!(renamed.json()["url"], "https://github.com/shop/web.git");
        let auth_sent = fetched.1.unwrap();
        assert_eq!(
            (auth_sent.username.as_str(), auth_sent.token.expose_secret()),
            ("bot", "ghp_s3cret")
        );
        for answer in [&without, &first, &with, &second, &renamed, &after] {
            assert!(!answer.body.contains("ghp_"), "{answer:?}");
        }
        assert_eq!(deleted.status, 204, "{deleted:?}");
        assert_error(&again, ErrorCode::NotFound);
        assert_eq!(
            (&after.json()["has_token"], &after.json()["username"]),
            (&json!(false), &json!(null))
        );
        let events = f.app.database.audit_events(0, 100).await.unwrap();
        assert!(!format!("{events:?}").contains("ghp_"));
        let changes: Vec<_> = events
            .iter()
            .filter(|event| event.action.starts_with("git_source.token"))
            .map(|event| (event.action.as_str(), event.target.as_deref()))
            .collect();
        let target = format!("web ({web})");
        let target = Some(target.as_str());
        assert_eq!(
            changes,
            [
                ("git_source.token_set", target),
                ("git_source.token_set", target),
                ("git_source.token_delete", target),
            ]
        );
    }

    #[tokio::test]
    async fn a_git_token_follows_the_rules_and_is_never_repeated() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, auth, path) = private_source(&f).await;
        let put = |body: serde_json::Value| {
            let (path, auth) = (path.clone(), auth.clone());
            let f = &f;
            async move { f.send("PUT", &path, &auth, Some(&body)).await }
        };
        let url = "https://github.com/shop/web.git";
        let longest = "t".repeat(1024);

        for (token, username) in [
            ("", None),
            ("ghp s3cret", None),
            ("ghp_s3cret\n", Some("a\nb")),
            ("ghp_s3crét", None),
            (&format!("{longest}t"), None),
            ("ghp_s3cret", Some("")),
            ("ghp_s3cret", Some("bot:ghp_s3cret")),
            ("ghp_s3cret", Some(&"u".repeat(65))),
        ] {
            let mut body = json!({"url": url, "token": token});
            if let Some(username) = username {
                body["username"] = json!(username);
            }
            let answer = put(body).await;
            assert_error(&answer, ErrorCode::GitTokenInvalid);
            assert!(!answer.body.contains("s3cr"), "{answer:?}");
        }
        for refused in [
            "http://github.com/shop/web.git",
            "https://user:ghp_s3cret@a.b/c",
            "",
        ] {
            let answer = put(json!({"url": refused, "token": "ghp_s3cret"})).await;
            assert_error(&answer, ErrorCode::GitSourceInvalid);
            assert!(!answer.body.contains("s3cr"), "{answer:?}");
        }
        for refused in [
            json!({"url": url}),
            json!({"token": "t"}),
            json!({"url": url, "token": "t", "branch": "main"}),
        ] {
            assert_error(&put(refused).await, ErrorCode::BadRequest);
        }
        let moved = put(json!({"url": "https://gitlab.com/shop/web.git", "token": "t"})).await;
        let other_port =
            put(json!({"url": "https://github.com:8443/shop/web.git", "token": "t"})).await;
        let same_origin =
            put(json!({"url": "https://github.com:443/shop/api", "token": "t"})).await;
        let edges = put(json!({"url": url, "token": longest, "username": "u".repeat(64)})).await;
        let shortest = put(json!({"url": url, "token": "!", "username": "a"})).await;
        let nowhere = at(APP_GIT_TOKEN_PATH, &AppId::generate().to_string());
        let unknown = f
            .send(
                "PUT",
                &nowhere,
                &auth,
                Some(&json!({"url": url, "token": "t"})),
            )
            .await;
        let unknown_delete = f.send("DELETE", &nowhere, &auth, None).await;
        f.send("DELETE", &at(APP_GIT_PATH, &web), &auth, None).await;
        let sourceless = put(json!({"url": url, "token": "t"})).await;

        assert_error(&moved, ErrorCode::GitSourceChanged);
        assert_error(&other_port, ErrorCode::GitSourceChanged);
        assert_eq!(same_origin.status, 204, "{same_origin:?}");
        assert_eq!(edges.status, 204, "{edges:?}");
        assert_eq!(shortest.status, 204, "{shortest:?}");
        assert_error(&unknown, ErrorCode::NotFound);
        assert_error(&unknown_delete, ErrorCode::NotFound);
        assert_error(&sourceless, ErrorCode::NoGitSource);
    }

    #[tokio::test]
    async fn moving_the_git_source_to_another_server_drops_its_token() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, auth, path) = private_source(&f).await;
        let source = at(APP_GIT_PATH, &web);
        let token = json!({"url": "https://github.com/shop/web.git", "token": "t"});
        let move_to = |url: &'static str| {
            let (source, auth) = (source.clone(), auth.clone());
            let f = &f;
            async move {
                let body = json!({"url": url, "branch": "main"});
                f.send("PUT", &source, &auth, Some(&body)).await.json()
            }
        };

        f.send("PUT", &path, &auth, Some(&token)).await;
        let same_host = move_to("https://github.com/shop/other.git").await;
        let other_host = move_to("https://gitlab.com/shop/web.git").await;

        assert_eq!(same_host["has_token"], true);
        assert_eq!(other_host["has_token"], false);
        assert_eq!(other_host["username"], json!(null));
    }

    #[tokio::test]
    async fn an_owner_creates_and_deletes_a_webhook_whose_secret_is_shown_once() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, auth, _) = private_source(&f).await;
        let source = at(APP_GIT_PATH, &web);
        let path = at(APP_GIT_WEBHOOK_PATH, &web);
        let stored = || async {
            f.app
                .database
                .git_webhook(&f.app.keyring, web.parse().unwrap())
                .await
                .unwrap()
        };

        let without = f.send("GET", &source, &auth, None).await;
        let first = f.send("POST", &path, &auth, None).await;
        let with = f.send("GET", &source, &auth, None).await;
        let second = f.send("POST", &path, &auth, None).await;
        let (branch, kept) = stored().await.unwrap();
        let deleted = f.send("DELETE", &path, &auth, None).await;
        let again = f.send("DELETE", &path, &auth, None).await;
        let after = f.send("GET", &source, &auth, None).await;

        assert_eq!(without.json()["has_webhook"], false);
        assert_eq!(with.json()["has_webhook"], true);
        assert_eq!(after.json()["has_webhook"], false);
        let secrets: Vec<String> = [&first, &second]
            .iter()
            .map(|answer| {
                assert_eq!(answer.status, 201, "{answer:?}");
                let body = answer.json();
                assert_eq!(body.as_object().unwrap().len(), 1, "{answer:?}");
                body["secret"].as_str().unwrap().to_owned()
            })
            .collect();
        for secret in &secrets {
            let hex = secret.strip_prefix("rkh1_").unwrap();
            assert_eq!(hex.len(), 64, "{secret}");
            assert!(
                hex.bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                "{secret}"
            );
        }
        assert_ne!(secrets[0], secrets[1]);
        assert_eq!(branch.as_str(), "main");
        assert!(kept.verify_gitlab(secrets[1].as_bytes()));
        assert!(!kept.verify_gitlab(secrets[0].as_bytes()));
        assert_eq!((deleted.status, deleted.body.as_str()), (204, ""));
        assert_error(&again, ErrorCode::NotFound);
        assert!(stored().await.is_none());
        let events = f.app.database.audit_events(0, 100).await.unwrap();
        for secret in &secrets {
            assert!(!format!("{events:?}").contains(&secret[5..]));
            for answer in [&without, &with, &after, &deleted] {
                assert!(!answer.body.contains(&secret[5..]), "{answer:?}");
            }
        }
        let changes: Vec<_> = events
            .iter()
            .filter(|event| event.action.starts_with("git_source.webhook"))
            .map(|event| (event.action.as_str(), event.target.as_deref()))
            .collect();
        let target = format!("web ({web})");
        let target = Some(target.as_str());
        assert_eq!(
            changes,
            [
                ("git_source.webhook_set", target),
                ("git_source.webhook_set", target),
                ("git_source.webhook_delete", target),
            ]
        );
    }

    #[tokio::test]
    async fn a_webhook_needs_an_app_with_a_git_source() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, api) = apps(&f).await;
        let auth = [bearer(&f.signed_in("bearer").await)];
        let body = json!({"url": "https://github.com/shop/web.git", "branch": "main"});
        f.send("PUT", &at(APP_GIT_PATH, &web), &auth, Some(&body))
            .await;
        let nowhere = at(APP_GIT_WEBHOOK_PATH, &AppId::generate().to_string());
        let path = at(APP_GIT_WEBHOOK_PATH, &web);

        let sourceless = f
            .send("POST", &at(APP_GIT_WEBHOOK_PATH, &api), &auth, None)
            .await;
        let unknown = f.send("POST", &nowhere, &auth, None).await;
        let unknown_delete = f.send("DELETE", &nowhere, &auth, None).await;
        let malformed = f
            .send("POST", "/v1/apps/not-an-id/git/webhook", &auth, None)
            .await;
        let never_set = f.send("DELETE", &path, &auth, None).await;
        let created = f.send("POST", &path, &auth, None).await;
        let moved = f
            .send(
                "PUT",
                &at(APP_GIT_PATH, &web),
                &auth,
                Some(&json!({"url": "https://github.com/shop/other.git", "branch": "main"})),
            )
            .await;
        let rebranched_back = {
            f.send("POST", &path, &auth, None).await;
            f.send(
                "PUT",
                &at(APP_GIT_PATH, &web),
                &auth,
                Some(&json!({"url": "https://github.com/shop/other.git", "branch": "next"})),
            )
            .await
        };
        f.send("DELETE", &at(APP_GIT_PATH, &web), &auth, None).await;
        let gone = f.send("POST", &path, &auth, None).await;

        assert_error(&sourceless, ErrorCode::NoGitSource);
        assert_error(&unknown, ErrorCode::NotFound);
        assert_error(&unknown_delete, ErrorCode::NotFound);
        assert_error(&malformed, ErrorCode::NotFound);
        assert_error(&never_set, ErrorCode::NotFound);
        assert_eq!(created.status, 201, "{created:?}");
        assert_eq!(moved.json()["has_webhook"], false, "{moved:?}");
        assert_eq!(rebranched_back.json()["has_webhook"], true);
        assert_error(&gone, ErrorCode::NoGitSource);
    }

    #[tokio::test]
    async fn an_owner_sets_lists_reveals_and_deletes_env_vars() {
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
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
        rakitra_testkit::log::init();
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

    #[tokio::test]
    async fn an_app_holds_at_most_1_mib_of_env_vars() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let (web, _) = apps(&f).await;
        let actor = Actor::new("owner", "socket").unwrap();
        let app: AppId = web.parse().unwrap();
        // 16 values that, with 3-byte names, take exactly 1 MiB.
        let len = MAX_ENV_BYTES_PER_APP / 16 - env_bytes(3, 0);
        for n in 0..16 {
            f.app
                .database
                .set_env_var(
                    &actor,
                    &f.app.keyring,
                    app,
                    &format!("V{n:02}").parse().unwrap(),
                    &SecretString::from("v".repeat(len)),
                )
                .await
                .unwrap();
        }
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let one_more = set(&f, &auth, &var(&web, "X"), "").await;
        let shrunk = set(&f, &auth, &var(&web, "V00"), "w").await;

        assert_error(&one_more, ErrorCode::EnvTooLarge);
        assert_eq!(shrunk.status, 200, "{shrunk:?}");
    }

    #[test]
    fn the_env_var_limit_the_api_names_is_the_databases() {
        rakitra_testkit::log::init();
        assert!(
            ErrorCode::TooManyEnvVars
                .message()
                .contains(&MAX_ENV_VARS_PER_APP.to_string())
        );
    }

    #[tokio::test]
    async fn every_endpoint_needs_a_session_even_for_root() {
        rakitra_testkit::log::init();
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
            delete_git_token(
                state(),
                root(),
                at(APP_GIT_TOKEN_PATH, &web).parse().unwrap(),
                Method::DELETE,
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
        rakitra_testkit::log::init();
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
