//! Projects, environments, apps and servers (step 2.5d). Each handler
//! knows its caller and checks its permit before it reads a path id or a
//! body, so a caller who may not ask learns nothing from the answer.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    AppContainer, AppInfo, AppListing, AppListings, AppNetworkInfo, Apps, ConnectionInfo,
    ContainerOptionsRequest, EnvironmentInfo, Environments, ErrorCode, NewAppRequest,
    NewConnectionRequest, NewEnvironmentRequest, NewProjectRequest, NewServerRequest, ProjectInfo,
    Projects, ServerInfo, ServerRole, Servers, StrictRequest, WorkerInvite,
};
use rakitra_core::{AppName, ConnectionName};
use rakitra_db::{
    App as AppRow, AppConnection, AppListing as AppListingRow, AppNetwork, ConnectionTarget,
    Environment, NewTarget, Project, Server, Worker,
};
use serde::de::IntoDeserializer as _;
use serde::de::value::{Error as ValueError, StrDeserializer};
use serde::{Deserialize as _, Serialize};
use tracing::error;

use super::{App, answer, failure, path_segment};
use crate::access::{Peer, Resource, ops};
use crate::servers;
use crate::workloads::{self, TypedApp, WorkloadError};

/// `GET /v1/projects`.
pub(super) async fn projects(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let (permit, shown) = permit_listing!(caller, app);
    let found = workloads::projects(&app.database, permit).await;
    respond(
        StatusCode::OK,
        found.map(|found| Projects {
            projects: found
                .iter()
                .filter(|project| shown.project(project.id))
                .map(project_info)
                .collect(),
        }),
    )
}

/// `POST /v1/projects`.
pub(super) async fn create_project(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Change);
    let new = body!(request, NewProjectRequest);
    let made = workloads::create_project(&app.database, permit, &new.name).await;
    respond(StatusCode::CREATED, made.map(|found| project_info(&found)))
}

/// `GET /v1/projects/{id}`.
pub(super) async fn project(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::ProjectView(id));
    let found = workloads::project(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| project_info(&found)))
}

/// `DELETE /v1/projects/{id}`.
pub(super) async fn delete_project(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::DeleteProject, Resource::Project(id));
    gone(workloads::delete_project(&app.database, permit, id).await)
}

/// `GET /v1/projects/{id}/environments`.
pub(super) async fn environments(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::ProjectView(id));
    let shown = permit_listing!(caller, app).1;
    let found = workloads::environments(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|found| Environments {
            environments: found
                .iter()
                .filter(|found| shown.environment(found.project_id, found.id))
                .map(environment_info)
                .collect(),
        }),
    )
}

/// `POST /v1/projects/{id}/environments`.
pub(super) async fn create_environment(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let project = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Administer, Resource::Project(project));
    let new = body!(request, NewEnvironmentRequest);
    let made = workloads::create_environment(&app.database, permit, project, &new.name).await;
    respond(
        StatusCode::CREATED,
        made.map(|found| environment_info(&found)),
    )
}

/// `GET /v1/environments/{id}`.
pub(super) async fn environment(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::Environment(id));
    let found = workloads::environment(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| environment_info(&found)))
}

/// `DELETE /v1/environments/{id}`.
pub(super) async fn delete_environment(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Administer, Resource::Environment(id));
    gone(workloads::delete_environment(&app.database, permit, id).await)
}

/// `GET /v1/environments/{id}/apps`.
pub(super) async fn apps(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::Environment(id));
    let found = workloads::apps(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|found| Apps {
            apps: found.iter().map(app_info).collect(),
        }),
    )
}

/// `POST /v1/environments/{id}/apps`.
pub(super) async fn create_app(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let environment = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::Environment(environment));
    let new = body!(request, NewAppRequest);
    let typed = TypedApp {
        name: &new.name,
        server: new.server_id.as_deref(),
        memory: new.memory.as_deref(),
        cpu: new.cpu.as_deref(),
        container: new
            .container
            .as_ref()
            .map(|container| workloads::TypedContainer {
                image: container.image.as_deref(),
                compose: container.compose,
                port: container.port,
                engine: container.engine.as_deref(),
            }),
    };
    let made = workloads::create_app(&app.database, permit, environment, typed).await;
    respond(StatusCode::CREATED, made.map(|found| app_info(&found)))
}

/// `GET /v1/apps`.
pub(super) async fn app_listings(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let (permit, shown) = permit_listing!(caller, app);
    let name = match name_query(uri.query()) {
        Ok(name) => name,
        Err(code) => return failure(code),
    };
    let found = workloads::app_listings(&app.database, permit, name.as_ref()).await;
    respond(
        StatusCode::OK,
        found.map(|found| AppListings {
            apps: found
                .iter()
                .filter(|listed| shown.environment(listed.project_id, listed.app.environment_id))
                .map(app_listing)
                .collect(),
        }),
    )
}

/// The app name `query` asks for: `None` for none (no query, or a bare
/// `?`) and the name for `name=<app name>`.
///
/// # Errors
///
/// [`ErrorCode::BadRequest`] for anything else, an escape or a repeated
/// `name` included.
fn name_query(query: Option<&str>) -> Result<Option<AppName>, ErrorCode> {
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return Ok(None);
    };
    // App names never need an escape, and `&` would start a second pair.
    query
        .strip_prefix("name=")
        .and_then(|value| value.parse().ok())
        .map(Some)
        .ok_or(ErrorCode::BadRequest)
}

/// `GET /v1/apps/{id}`.
pub(super) async fn app(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let found = workloads::app(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| app_info(&found)))
}

/// `PUT /v1/apps/{id}/container`.
pub(super) async fn set_container_options(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::RelaxContainer);
    let id = id!(request.uri());
    let new = body!(request, ContainerOptionsRequest);
    let changed = workloads::set_container_options(
        &app.database,
        permit,
        id,
        new.writable_root,
        &new.capabilities,
    )
    .await;
    respond(StatusCode::OK, changed.map(|found| app_info(&found)))
}

/// `GET /v1/apps/{id}/connections`.
pub(super) async fn app_connections(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let found = workloads::app_network(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| network_info(&found)))
}

/// `POST /v1/apps/{id}/connections`.
pub(super) async fn add_connection(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    let new = body!(request, NewConnectionRequest);
    let parsed =
        workloads::connection_request(&new.name, new.app_id.as_deref(), new.address.as_deref());
    let (name, target) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => return refused(&error),
    };
    let made = match target {
        NewTarget::App(target) => {
            let other = permit_on!(caller, app, ops::Change, Resource::App(target));
            let permit = permit.and(&other);
            workloads::connect_app(&app.database, permit, id, &name, target).await
        }
        NewTarget::Address(address) => {
            let permit = permit!(caller, app, ops::RelaxNetwork);
            workloads::connect_address(&app.database, permit, id, &name, address).await
        }
    };
    app.deploys.network_changed();
    respond(
        StatusCode::CREATED,
        made.map(|found| connection_info(&found)),
    )
}

/// `DELETE /v1/apps/{id}/connections/{name}`.
pub(super) async fn delete_connection(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    let Some(name) = path_segment::<ConnectionName>(&uri, 5) else {
        return failure(ErrorCode::NotFound);
    };
    let removed = workloads::disconnect(&app.database, permit, id, &name).await;
    app.deploys.network_changed();
    gone(removed)
}

/// `PUT /v1/apps/{id}/strict`.
pub(super) async fn set_strict(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    let new = body!(request, StrictRequest);
    let changed = if new.strict {
        workloads::restrict(&app.database, permit, id).await
    } else {
        let permit = permit!(caller, app, ops::RelaxNetwork);
        workloads::unrestrict(&app.database, permit, id).await
    };
    app.deploys.network_changed();
    respond(StatusCode::OK, changed.map(|found| network_info(&found)))
}

/// `DELETE /v1/apps/{id}`.
pub(super) async fn delete_app(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Administer, Resource::App(id));
    match workloads::delete_app(&app.database, permit, id).await {
        Ok(()) => {
            // The engine removes what ran on the server (app_cleanups).
            app.deploys.wake();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => refused(&error),
    }
}

/// `GET /v1/servers`.
pub(super) async fn servers(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    // Every user may list the servers, to place an app: a member is told
    // their id, name and role only.
    let (permit, shown) = permit_listing!(caller, app);
    let found = workloads::servers(&app.database, permit).await;
    let workers = match app.database.workers().await {
        Ok(workers) => workers,
        Err(cause) => return refused(&WorkloadError::from(cause)),
    };
    respond(
        StatusCode::OK,
        found.map(|found| Servers {
            servers: found
                .iter()
                .map(|server| {
                    if !shown.is_all() {
                        return ServerInfo {
                            created_at_unix_ms: 0,
                            ..server_info(server)
                        };
                    }
                    workers
                        .iter()
                        .find(|worker| worker.server.id == server.id)
                        .map_or_else(|| server_info(server), worker_info)
                })
                .collect(),
        }),
    )
}

/// `POST /v1/servers`.
pub(super) async fn add_server(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ManageServers);
    let new = body!(request, NewServerRequest);
    let made = servers::add_worker(&app.database, &app.keyring, permit, &new.name, app.now()).await;
    respond(
        StatusCode::CREATED,
        made.map(|invite| WorkerInvite {
            server: worker_info(&Worker {
                server: invite.server,
                certificate_not_after_unix_ms: None,
                token_expires_unix_ms: Some(invite.expires_unix_ms),
            }),
            token: invite.token.expose().to_owned(),
            token_expires_at_unix_ms: invite.expires_unix_ms,
        }),
    )
}

/// `DELETE /v1/servers/{id}`.
pub(super) async fn remove_server(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageServers);
    let id = id!(&uri);
    gone(servers::remove_server(&app.database, permit, id).await)
}

/// `body` with `status`, or the answer to what went wrong.
fn respond<T: Serialize>(status: StatusCode, body: Result<T, WorkloadError>) -> Response {
    match body {
        Ok(body) => answer(status, &body),
        Err(error) => refused(&error),
    }
}

/// `204` for something deleted, or the answer to what went wrong.
fn gone(result: Result<(), WorkloadError>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(&error),
    }
}

/// The answer to an operation that did not go through.
fn refused(error: &WorkloadError) -> Response {
    failure(match error {
        WorkloadError::NameInvalid => ErrorCode::NameInvalid,
        WorkloadError::MemoryInvalid => ErrorCode::MemoryInvalid,
        WorkloadError::CpuInvalid => ErrorCode::CpuInvalid,
        WorkloadError::ImageInvalid => ErrorCode::ContainerImageInvalid,
        WorkloadError::PortInvalid => ErrorCode::ContainerPortInvalid,
        WorkloadError::EngineUnsupported => ErrorCode::ContainerEngineUnsupported,
        WorkloadError::CapabilityInvalid => ErrorCode::ContainerCapabilityInvalid,
        WorkloadError::NotContainerApp => ErrorCode::NotContainerApp,
        WorkloadError::ConnectionInvalid => ErrorCode::ConnectionInvalid,
        WorkloadError::ConnectionLimit => ErrorCode::ConnectionLimitReached,
        WorkloadError::NotFound => ErrorCode::NotFound,
        WorkloadError::NameTaken => ErrorCode::NameTaken,
        WorkloadError::InUse => ErrorCode::InUse,
        WorkloadError::SudoEnded => ErrorCode::ReauthRequired,
        WorkloadError::Internal(cause) => {
            error!(
                error = format!("{cause:#}"),
                "a project, app or server operation failed"
            );
            ErrorCode::Internal
        }
    })
}

/// A project, as the API shows it.
fn project_info(project: &Project) -> ProjectInfo {
    ProjectInfo {
        id: project.id.to_string(),
        name: project.name.to_string(),
        created_at_unix_ms: project.created_at_unix_ms,
    }
}

/// An environment, as the API shows it.
fn environment_info(environment: &Environment) -> EnvironmentInfo {
    EnvironmentInfo {
        id: environment.id.to_string(),
        project_id: environment.project_id.to_string(),
        name: environment.name.to_string(),
        created_at_unix_ms: environment.created_at_unix_ms,
    }
}

/// A connection, as the API shows it.
fn connection_info(connection: &AppConnection) -> ConnectionInfo {
    let (app, address) = match &connection.target {
        ConnectionTarget::App { id, name } => (Some((id, name)), None),
        ConnectionTarget::Address(address) => (None, Some(address.to_string())),
    };
    ConnectionInfo {
        name: connection.name.to_string(),
        port: connection.port.get(),
        app_id: app.map(|(id, _)| id.to_string()),
        app_name: app.map(|(_, name)| name.to_string()),
        address,
        created_at_unix_ms: connection.created_at_unix_ms,
    }
}

/// An app's network rules, as the API shows them.
fn network_info(network: &AppNetwork) -> AppNetworkInfo {
    AppNetworkInfo {
        strict: network.strict,
        connections: network.connections.iter().map(connection_info).collect(),
    }
}

/// An app, as the API shows it.
fn app_info(app: &AppRow) -> AppInfo {
    AppInfo {
        id: app.id.to_string(),
        environment_id: app.environment_id.to_string(),
        server_id: app.server_id.to_string(),
        name: app.name.to_string(),
        memory: app.memory.map(|memory| memory.to_string()),
        cpu: app.cpu.map(|cpu| cpu.to_string()),
        runtime: app.runtime.name().to_owned(),
        container: app.runtime.container().map(|container| AppContainer {
            image: container
                .image
                .as_ref()
                .map(|image| image.as_str().to_owned()),
            compose: container.compose,
            port: container.port.get(),
            writable_root: container.options.writable_root,
            capabilities: container
                .options
                .capabilities
                .iter()
                .map(|capability| capability.as_str().to_owned())
                .collect(),
        }),
        created_at_unix_ms: app.created_at_unix_ms,
    }
}

/// An app and where it lives, as the API lists it.
fn app_listing(listing: &AppListingRow) -> AppListing {
    AppListing {
        id: listing.app.id.to_string(),
        name: listing.app.name.to_string(),
        project_id: listing.project_id.to_string(),
        project_name: listing.project_name.to_string(),
        environment_id: listing.app.environment_id.to_string(),
        environment_name: listing.environment_name.to_string(),
        runtime: listing.app.runtime.name().to_owned(),
    }
}

/// A server's role, as the API names it. A role the API does not know
/// becomes [`ServerRole::Unknown`], which never serializes: the answer
/// fails rather than call it something else.
fn role(role: rakitra_db::ServerRole) -> ServerRole {
    let name: StrDeserializer<'_, ValueError> = role.as_str().into_deserializer();
    ServerRole::deserialize(name).unwrap_or(ServerRole::Unknown)
}

/// A server, as the API shows it.
pub(super) fn server_info(server: &Server) -> ServerInfo {
    ServerInfo {
        id: server.id.to_string(),
        name: server.name.to_string(),
        role: role(server.role),
        created_at_unix_ms: server.created_at_unix_ms,
        certificate_expires_at_unix_ms: None,
        token_expires_at_unix_ms: None,
    }
}

/// A worker, with how far its joining got.
fn worker_info(worker: &Worker) -> ServerInfo {
    ServerInfo {
        certificate_expires_at_unix_ms: worker.certificate_not_after_unix_ms,
        token_expires_at_unix_ms: worker.token_expires_unix_ms,
        ..server_info(&worker.server)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{
        APP_CONNECTION_PATH, APP_CONNECTIONS_PATH, APP_CONTAINER_PATH, APP_DEPLOYMENTS_PATH,
        APP_GIT_PATH, APP_PATH, APP_STRICT_PATH, APPS_PATH, ENVIRONMENT_APPS_PATH,
        ENVIRONMENT_PATH, PROJECT_ENVIRONMENTS_PATH, PROJECT_PATH, PROJECTS_PATH, SERVERS_PATH,
    };
    use rakitra_core::{AppId, EnvironmentId, ProjectId, ServerId};
    use rakitra_db::Actor;
    use serde_json::{Value, json};

    use super::super::session::tests::{
        Fixture, MINUTE_MS, NOW, bearer, cookie, csrf_of, error_json, fixture, parts,
    };
    use super::super::tests::assert_error;
    use super::*;
    use crate::server::tests::Answer;

    fn at(path: &str, id: &str) -> String {
        path.replace("{id}", id)
    }

    fn id_of(answer: &Answer) -> String {
        answer.json()["id"].as_str().unwrap().to_owned()
    }

    /// The names in a listing under `key`.
    fn names(answer: &Answer, key: &str) -> Vec<String> {
        answer.json()[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// A project `shop` with an environment `production`, by `auth`; their
    /// ids.
    async fn shop(f: &Fixture, auth: &[(&str, String)]) -> (String, String) {
        let project = f
            .send("POST", PROJECTS_PATH, auth, Some(&json!({"name": "shop"})))
            .await;
        assert_eq!(project.status, 201, "{project:?}");
        let project = id_of(&project);
        let environment = f
            .send(
                "POST",
                &at(PROJECT_ENVIRONMENTS_PATH, &project),
                auth,
                Some(&json!({"name": "production"})),
            )
            .await;
        assert_eq!(environment.status, 201, "{environment:?}");
        (project, id_of(&environment))
    }

    async fn create_app(
        f: &Fixture,
        auth: &[(&str, String)],
        environment: &str,
        body: &Value,
    ) -> Answer {
        f.send(
            "POST",
            &at(ENVIRONMENT_APPS_PATH, environment),
            auth,
            Some(body),
        )
        .await
    }

    #[tokio::test]
    async fn an_owner_builds_and_tears_down_a_project() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        assert!(workloads::register_main(&f.app.database).await.unwrap());
        assert!(!workloads::register_main(&f.app.database).await.unwrap());
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let (project, environment) = shop(&f, &auth).await;
        let made = create_app(
            &f,
            &auth,
            &environment,
            &json!({"name": "web", "memory": "512M", "cpu": "50%"}),
        )
        .await;
        let app = id_of(&made);
        let projects = f.send("GET", PROJECTS_PATH, &auth, None).await;
        let one = f
            .send("GET", &at(PROJECT_PATH, &project), &auth, None)
            .await;
        let environments = f
            .send("GET", &at(PROJECT_ENVIRONMENTS_PATH, &project), &auth, None)
            .await;
        let env_one = f
            .send("GET", &at(ENVIRONMENT_PATH, &environment), &auth, None)
            .await;
        let apps = f
            .send("GET", &at(ENVIRONMENT_APPS_PATH, &environment), &auth, None)
            .await;
        let app_one = f.send("GET", &at(APP_PATH, &app), &auth, None).await;
        let servers = f.send("GET", SERVERS_PATH, &auth, None).await;

        assert_eq!(made.status, 201, "{made:?}");
        let main = &servers.json()["servers"][0];
        assert_eq!(main["name"], "main");
        assert_eq!(main["role"], "main");
        assert_eq!(made.json()["server_id"], main["id"]);
        assert_eq!(made.json()["environment_id"], environment.as_str());
        assert_eq!(made.json()["memory"], "512M");
        assert_eq!(made.json()["cpu"], "50%");
        assert_eq!(names(&projects, "projects"), ["shop"]);
        assert_eq!(one.json()["name"], "shop");
        assert_eq!(names(&environments, "environments"), ["production"]);
        assert_eq!(env_one.json()["project_id"], project.as_str());
        assert_eq!(names(&apps, "apps"), ["web"]);
        assert_eq!(app_one.json(), made.json());

        let deleted = [
            f.send("DELETE", &at(APP_PATH, &app), &auth, None).await,
            f.send("DELETE", &at(ENVIRONMENT_PATH, &environment), &auth, None)
                .await,
            f.send("DELETE", &at(PROJECT_PATH, &project), &auth, None)
                .await,
        ];
        for answer in deleted {
            assert_eq!(answer.status, 204, "{answer:?}");
        }
        let after = f.send("GET", PROJECTS_PATH, &auth, None).await;
        assert_eq!(names(&after, "projects"), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_container_app_is_made_with_its_image_and_takes_no_source() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        workloads::register_main(&f.app.database).await.unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let (_, production) = shop(&f, &auth).await;
        let container = json!({"image": "docker.io/library/nginx:1.27", "port": 80});

        let made = create_app(
            &f,
            &auth,
            &production,
            &json!({"name": "web", "container": container.clone()}),
        )
        .await;

        assert_eq!(made.status, 201, "{made:?}");
        assert_eq!(made.json()["runtime"], "podman");
        assert_eq!(made.json()["container"]["image"], container["image"]);
        assert_eq!(made.json()["container"]["port"], container["port"]);
        assert_eq!(made.json()["container"]["writable_root"], false);
        assert_eq!(made.json()["container"]["capabilities"], json!([]));
        let app = id_of(&made);
        let one = f.send("GET", &at(APP_PATH, &app), &auth, None).await;
        assert_eq!(one.json(), made.json());

        let git = f
            .send(
                "PUT",
                &at(APP_GIT_PATH, &app),
                &auth,
                Some(&json!({"url": "https://github.com/me/web", "branch": "main"})),
            )
            .await;
        assert_error(&git, ErrorCode::ContainerApp);
        let deploy = f
            .send(
                "POST",
                &at(APP_DEPLOYMENTS_PATH, &app),
                &auth,
                Some(&json!({"kind": "git"})),
            )
            .await;
        assert_error(&deploy, ErrorCode::ContainerApp);
        let images = [
            (json!({"kind": "image", "image": "nginx:1.27"}), 422),
            (json!({"kind": "image", "image": "ghcr.io/me/web:2"}), 202),
            (json!({"kind": "image"}), 202),
        ];
        for (body, status) in images {
            let answer = f
                .send("POST", &at(APP_DEPLOYMENTS_PATH, &app), &auth, Some(&body))
                .await;
            assert_eq!(answer.status, status, "{body}: {answer:?}");
        }
        let kept = f.send("GET", &at(APP_PATH, &app), &auth, None).await;
        assert_eq!(kept.json()["container"]["image"], "ghcr.io/me/web:2");
    }

    #[tokio::test]
    async fn the_options_of_a_container_app_are_changed_and_those_of_a_native_one_are_not() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        workloads::register_main(&f.app.database).await.unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let (_, production) = shop(&f, &auth).await;
        let container = json!({"image": "docker.io/library/nginx:1.27", "port": 80});
        let web = json!({"name": "web", "container": container});
        let made = create_app(&f, &auth, &production, &web).await;
        let app = id_of(&made);
        let native = create_app(&f, &auth, &production, &json!({"name": "plain"})).await;
        let options_of = |id: &str| at(APP_CONTAINER_PATH, id);
        let relaxed = json!({
            "writable_root": true,
            "capabilities": ["SETUID", "CHOWN", "SETUID"],
        });
        let changed = f
            .send("PUT", &options_of(&app), &auth, Some(&relaxed))
            .await;
        assert_eq!(changed.status, 200, "{changed:?}");
        assert_eq!(changed.json()["container"]["writable_root"], true);
        assert_eq!(
            changed.json()["container"]["capabilities"],
            json!(["CHOWN", "SETUID"])
        );
        for name in ["SYS_ADMIN", "chown", ""] {
            let body = json!({"capabilities": [name]});
            let refused = f.send("PUT", &options_of(&app), &auth, Some(&body)).await;
            assert_error(&refused, ErrorCode::ContainerCapabilityInvalid);
        }
        let restored = f
            .send("PUT", &options_of(&app), &auth, Some(&json!({})))
            .await;
        assert_eq!(restored.json()["container"]["writable_root"], false);
        assert_eq!(restored.json()["container"]["capabilities"], json!([]));
        let refused = f
            .send("PUT", &options_of(&id_of(&native)), &auth, Some(&relaxed))
            .await;
        assert_error(&refused, ErrorCode::NotContainerApp);
        let refused = f
            .send(
                "POST",
                &at(APP_DEPLOYMENTS_PATH, &id_of(&native)),
                &auth,
                Some(&json!({"kind": "image"})),
            )
            .await;
        assert_error(&refused, ErrorCode::NotContainerApp);
    }

    #[tokio::test]
    async fn a_container_app_that_cannot_be_made_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        workloads::register_main(&f.app.database).await.unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let (_, production) = shop(&f, &auth).await;
        let relaxed = json!({
            "writable_root": true,
            "capabilities": ["SETUID", "CHOWN", "SETUID"],
        });
        let options_of = |id: &str| at(APP_CONTAINER_PATH, id);

        let cases = [
            ("nginx:1.27", 80, ErrorCode::ContainerImageInvalid),
            ("", 80, ErrorCode::ContainerImageInvalid),
            (
                "docker.io/library/nginx",
                0,
                ErrorCode::ContainerPortInvalid,
            ),
        ];
        for (image, port, code) in cases {
            let body = json!({"name": "api", "container": {"image": image, "port": port}});
            let answer = create_app(&f, &auth, &production, &body).await;
            assert_error(&answer, code);
        }
        // A Compose file names its own images.
        let both = json!({"name": "api", "container": {
            "compose": true, "image": "docker.io/library/nginx", "port": 80
        }});
        let answer = create_app(&f, &auth, &production, &both).await;
        assert_error(&answer, ErrorCode::ContainerImageInvalid);
        for refused in [
            json!({"image": "docker.io/library/nginx", "port": 80, "engine": "lxc"}),
            json!({"image": "docker.io/library/nginx", "port": 80, "engine": ""}),
            json!({"compose": true, "port": 80, "engine": "docker"}),
        ] {
            let body = json!({"name": "api", "container": refused});
            let answer = create_app(&f, &auth, &production, &body).await;
            assert_error(&answer, ErrorCode::ContainerEngineUnsupported);
        }
        let docker = json!({"name": "api", "container": {
            "image": "docker.io/library/nginx", "port": 80, "engine": "docker"
        }});
        let made = create_app(&f, &auth, &production, &docker).await;
        assert_eq!(made.status, 201, "{made:?}");
        assert_eq!(made.json()["runtime"], "docker");
        let docker = options_of(&id_of(&made));
        let refused = f.send("PUT", &docker, &auth, Some(&relaxed)).await;
        assert_error(&refused, ErrorCode::ContainerEngineUnsupported);
        let kept = f.send("PUT", &docker, &auth, Some(&json!({}))).await;
        assert_eq!(kept.status, 200, "{kept:?}");
    }

    #[tokio::test]
    async fn every_app_is_listed_with_where_it_lives() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        workloads::register_main(&f.app.database).await.unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let empty = f.send("GET", APPS_PATH, &auth, None).await;
        let (project, production) = shop(&f, &auth).await;
        let staging = f
            .send(
                "POST",
                &at(PROJECT_ENVIRONMENTS_PATH, &project),
                &auth,
                Some(&json!({"name": "staging"})),
            )
            .await;
        let staging = id_of(&staging);
        let web = create_app(&f, &auth, &production, &json!({"name": "web"})).await;
        let api = create_app(&f, &auth, &staging, &json!({"name": "api"})).await;

        let all = f.send("GET", APPS_PATH, &auth, None).await;
        let bare = f.send("GET", &format!("{APPS_PATH}?"), &auth, None).await;
        let one = f
            .send("GET", &format!("{APPS_PATH}?name=web"), &auth, None)
            .await;
        let none = f
            .send("GET", &format!("{APPS_PATH}?name=nope"), &auth, None)
            .await;

        assert_eq!(empty.status, 200, "{empty:?}");
        assert_eq!(empty.json(), json!({"apps": []}));
        assert_eq!(names(&all, "apps"), ["api", "web"]);
        assert_eq!(bare.json(), all.json());
        assert_eq!(
            one.json(),
            json!({"apps": [{
                "id": id_of(&web),
                "name": "web",
                "project_id": project,
                "project_name": "shop",
                "environment_id": production,
                "environment_name": "production",
                "runtime": "native",
            }]})
        );
        assert_eq!(all.json()["apps"][0]["id"], id_of(&api).as_str());
        assert_eq!(all.json()["apps"][0]["environment_id"], staging.as_str());
        assert_eq!(all.json()["apps"][0]["environment_name"], "staging");
        assert_eq!(none.status, 200, "{none:?}");
        assert_eq!(none.json(), json!({"apps": []}));
    }

    #[tokio::test]
    async fn the_app_listing_takes_only_a_valid_name() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let too_long = format!("name={}", "a".repeat(30));

        for query in [
            "name=",
            "name=Web",
            "name=web&name=web",
            "name=web&x=1",
            "name=%77eb",
            "x=web",
            "name",
            "&",
            too_long.as_str(),
        ] {
            let answer = f
                .send("GET", &format!("{APPS_PATH}?{query}"), &auth, None)
                .await;
            assert_error(&answer, ErrorCode::BadRequest);
        }
        let longest = format!("name={}", "a".repeat(29));
        let answer = f
            .send("GET", &format!("{APPS_PATH}?{longest}"), &auth, None)
            .await;
        assert_eq!(answer.status, 200, "{answer:?}");
    }

    #[tokio::test]
    async fn an_app_without_limits_runs_on_the_server_named() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let actor = Actor::new("owner", "socket").unwrap();
        let worker = f
            .app
            .database
            .add_server(
                &actor,
                &"edge".parse().unwrap(),
                rakitra_db::ServerRole::Worker,
            )
            .await
            .unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let (_, environment) = shop(&f, &auth).await;

        let nowhere = create_app(&f, &auth, &environment, &json!({"name": "web"})).await;
        let made = create_app(
            &f,
            &auth,
            &environment,
            &json!({"name": "web", "server_id": worker.id.to_string()}),
        )
        .await;
        let servers = f.send("GET", SERVERS_PATH, &auth, None).await;

        // Without a main server, an app has nowhere to run by default.
        assert_error(&nowhere, ErrorCode::NotFound);
        assert_eq!(made.status, 201, "{made:?}");
        assert_eq!(made.json()["server_id"], worker.id.to_string());
        assert_eq!(made.json()["memory"], Value::Null);
        assert_eq!(made.json()["cpu"], Value::Null);
        assert_eq!(servers.json()["servers"][0]["role"], "worker");
    }

    #[tokio::test]
    async fn names_and_limits_follow_the_rules() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        workloads::register_main(&f.app.database).await.unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let (project, environment) = shop(&f, &auth).await;
        let named = |name: &str| json!({"name": name});

        let bad_project = f
            .send("POST", PROJECTS_PATH, &auth, Some(&named("Shop")))
            .await;
        let taken_project = f
            .send("POST", PROJECTS_PATH, &auth, Some(&named("shop")))
            .await;
        let longest = "a".repeat(63);
        let long_project = f
            .send("POST", PROJECTS_PATH, &auth, Some(&named(&longest)))
            .await;
        let environments = at(PROJECT_ENVIRONMENTS_PATH, &project);
        let bad_environment = f
            .send("POST", &environments, &auth, Some(&named("prod-")))
            .await;
        let taken_environment = f
            .send("POST", &environments, &auth, Some(&named("production")))
            .await;
        let app_at = |body: Value| {
            let environment = environment.clone();
            let auth = auth.clone();
            let f = &f;
            async move { create_app(f, &auth, &environment, &body).await }
        };
        let too_long = app_at(named(&"a".repeat(30))).await;
        let longest_app = app_at(named(&"a".repeat(29))).await;
        let taken_app = app_at(named(&"a".repeat(29))).await;
        let no_unit = app_at(json!({"name": "web", "memory": "512"})).await;
        let too_small = app_at(json!({"name": "web", "memory": "15M"})).await;
        let no_cpu = app_at(json!({"name": "web", "cpu": "0%"})).await;
        let bare_cpu = app_at(json!({"name": "web", "cpu": "50"})).await;
        let bad_server = app_at(json!({"name": "web", "server_id": "nope"})).await;
        let no_server =
            app_at(json!({"name": "web", "server_id": ServerId::generate().to_string()})).await;
        let unknown_field = app_at(json!({"name": "web", "replicas": 2})).await;

        assert_error(&bad_project, ErrorCode::NameInvalid);
        assert_error(&taken_project, ErrorCode::NameTaken);
        assert_eq!(long_project.status, 201, "{long_project:?}");
        assert_error(&bad_environment, ErrorCode::NameInvalid);
        assert_error(&taken_environment, ErrorCode::NameTaken);
        assert_error(&too_long, ErrorCode::NameInvalid);
        assert_eq!(longest_app.status, 201, "{longest_app:?}");
        assert_error(&taken_app, ErrorCode::NameTaken);
        assert_error(&no_unit, ErrorCode::MemoryInvalid);
        assert_error(&too_small, ErrorCode::MemoryInvalid);
        assert_error(&no_cpu, ErrorCode::CpuInvalid);
        assert_error(&bare_cpu, ErrorCode::CpuInvalid);
        assert_error(&bad_server, ErrorCode::NotFound);
        assert_error(&no_server, ErrorCode::NotFound);
        assert_error(&unknown_field, ErrorCode::BadRequest);
    }

    #[tokio::test]
    async fn what_still_holds_something_stays() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        workloads::register_main(&f.app.database).await.unwrap();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let (project, environment) = shop(&f, &auth).await;
        let app = id_of(&create_app(&f, &auth, &environment, &json!({"name": "web"})).await);
        let actor = Actor::new("owner", "socket").unwrap();
        f.app
            .database
            .add_domain(
                &actor,
                app.parse::<AppId>().unwrap(),
                &"shop.example.com".parse().unwrap(),
            )
            .await
            .unwrap();

        let answers = [
            f.send("DELETE", &at(PROJECT_PATH, &project), &auth, None)
                .await,
            f.send("DELETE", &at(ENVIRONMENT_PATH, &environment), &auth, None)
                .await,
            f.send("DELETE", &at(APP_PATH, &app), &auth, None).await,
        ];

        for answer in answers {
            assert_error(&answer, ErrorCode::InUse);
        }
    }

    #[tokio::test]
    async fn what_does_not_exist_is_not_found() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let project = ProjectId::generate().to_string();
        let environment = EnvironmentId::generate().to_string();
        let app = AppId::generate().to_string();
        let named = json!({"name": "web"});

        let answers = [
            f.send("GET", &at(PROJECT_PATH, &project), &auth, None)
                .await,
            f.send("DELETE", &at(PROJECT_PATH, &project), &auth, None)
                .await,
            f.send("GET", &at(PROJECT_ENVIRONMENTS_PATH, &project), &auth, None)
                .await,
            f.send(
                "POST",
                &at(PROJECT_ENVIRONMENTS_PATH, &project),
                &auth,
                Some(&named),
            )
            .await,
            f.send("GET", &at(ENVIRONMENT_PATH, &environment), &auth, None)
                .await,
            f.send("DELETE", &at(ENVIRONMENT_PATH, &environment), &auth, None)
                .await,
            f.send("GET", &at(ENVIRONMENT_APPS_PATH, &environment), &auth, None)
                .await,
            f.send("GET", &at(APP_PATH, &app), &auth, None).await,
            f.send("DELETE", &at(APP_PATH, &app), &auth, None).await,
            // Ids that do not parse, percent escapes included.
            f.send("GET", &at(PROJECT_PATH, "%FF"), &auth, None).await,
            f.send("GET", &at(ENVIRONMENT_PATH, "nope"), &auth, None)
                .await,
            f.send("GET", &at(APP_PATH, &project), &auth, None).await,
            f.send(
                "POST",
                &at(ENVIRONMENT_APPS_PATH, "nope"),
                &auth,
                Some(&named),
            )
            .await,
        ];

        for answer in answers {
            assert_error(&answer, ErrorCode::NotFound);
        }
    }

    #[tokio::test]
    async fn deleting_a_project_needs_sudo_mode_and_changes_need_the_csrf_token() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("cookie").await;
        let auth = [cookie(&signed), csrf_of(&signed)];
        let (project, _) = shop(&f, &auth).await;
        let empty = f
            .send(
                "POST",
                PROJECTS_PATH,
                &auth,
                Some(&json!({"name": "empty"})),
            )
            .await;
        let empty = id_of(&empty);
        f.at(NOW + 11 * MINUTE_MS);

        let forged = f
            .send(
                "POST",
                PROJECTS_PATH,
                &[cookie(&signed)],
                Some(&json!({"name": "blog"})),
            )
            .await;
        let late = f
            .send("DELETE", &at(PROJECT_PATH, &empty), &auth, None)
            .await;
        let changed = f
            .send("POST", PROJECTS_PATH, &auth, Some(&json!({"name": "blog"})))
            .await;
        let read = f
            .send("GET", &at(PROJECT_PATH, &project), &auth, None)
            .await;

        assert_error(&forged, ErrorCode::CsrfFailed);
        assert_error(&late, ErrorCode::ReauthRequired);
        assert_eq!(changed.status, 201, "{changed:?}");
        assert_eq!(read.status, 200, "{read:?}");
    }

    #[tokio::test]
    async fn sudo_mode_that_ends_before_the_delete_is_written_keeps_the_project() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let made = f
            .send("POST", PROJECTS_PATH, &auth, Some(&json!({"name": "shop"})))
            .await;
        let id: ProjectId = id_of(&made).parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(auth[0].0, auth[0].1.parse().unwrap());
        let caller = crate::access::Caller::of(
            &f.app.database,
            Peer::new(1000),
            &Method::DELETE,
            &headers,
            &f.app.clock,
        )
        .await
        .unwrap();
        let permit = caller.authorize::<ops::DeleteProject>(NOW).unwrap();
        f.at(NOW + 11 * MINUTE_MS);

        let late = workloads::delete_project(&f.app.database, permit, id).await;

        assert!(matches!(late, Err(WorkloadError::SudoEnded)), "{late:?}");
        assert!(f.app.database.project(id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn every_endpoint_needs_a_session_even_for_root() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let state = || State(f.app.clone());
        let root = || Extension(Peer::new(0));
        let nobody = HeaderMap::new();

        let anonymous = f.send("GET", PROJECTS_PATH, &[], None).await;
        let as_root = [
            projects(state(), root(), Method::GET, nobody.clone()).await,
            servers(state(), root(), Method::GET, nobody.clone()).await,
            delete_project(
                state(),
                root(),
                at(PROJECT_PATH, &ProjectId::generate().to_string())
                    .parse()
                    .unwrap(),
                Method::DELETE,
                nobody.clone(),
            )
            .await,
        ];

        assert_error(&anonymous, ErrorCode::Unauthorized);
        for answer in as_root {
            let (status, _, body) = parts(answer).await;
            assert_eq!(status, 401);
            assert_eq!(body, error_json(ErrorCode::Unauthorized));
        }
    }

    /// The apps `web` and `api` on the main server, made by an owner in
    /// sudo mode; the fixture, its bearer header and their ids.
    async fn two_apps(engine: bool) -> (Fixture, [(&'static str, String); 1], String, String) {
        let f = crate::api::session::tests::fixture_with(engine).await;
        workloads::register_main(&f.app.database).await.unwrap();
        let auth = [bearer(&f.signed_in("bearer").await)];
        let (_, environment) = shop(&f, &auth).await;
        let web = id_of(&create_app(&f, &auth, &environment, &json!({"name": "web"})).await);
        let api = id_of(&create_app(&f, &auth, &environment, &json!({"name": "api"})).await);
        (f, auth, web, api)
    }

    #[tokio::test]
    async fn an_app_is_connected_restricted_and_let_go_again() {
        rakitra_testkit::log::init();
        // An engine, when there is one, is told to apply what changed.
        for engine in [true, false] {
            let (f, auth, web, api) = two_apps(engine).await;
            let connections = at(APP_CONNECTIONS_PATH, &web);
            let strict = at(APP_STRICT_PATH, &web);
            let db = APP_CONNECTION_PATH
                .replace("{id}", &web)
                .replace("{name}", "db");

            let to_app = json!({"name": "api", "app_id": api});
            let made = f.send("POST", &connections, &auth, Some(&to_app)).await;
            let to_address = json!({"name": "db", "address": "127.0.0.1:5432"});
            let outside = f.send("POST", &connections, &auth, Some(&to_address)).await;
            let on = json!({"strict": true});
            let restricted = f.send("PUT", &strict, &auth, Some(&on)).await;
            let off = json!({"strict": false});
            let relaxed = f.send("PUT", &strict, &auth, Some(&off)).await;
            let listed = f.send("GET", &connections, &auth, None).await;
            let removed = f.send("DELETE", &db, &auth, None).await;
            let again = f.send("DELETE", &db, &auth, None).await;

            assert_eq!(made.status, 201, "{made:?}");
            assert_eq!(outside.status, 201, "{outside:?}");
            assert_eq!(restricted.status, 200, "{restricted:?}");
            assert_eq!(restricted.json()["strict"], true);
            assert_eq!(relaxed.json()["strict"], false);
            assert_eq!(names(&listed, "connections"), ["api", "db"]);
            assert_eq!(removed.status, 204, "{removed:?}");
            assert_error(&again, ErrorCode::NotFound);
        }
    }

    #[tokio::test]
    async fn a_connection_that_makes_no_sense_is_refused() {
        rakitra_testkit::log::init();
        let (f, auth, web, api) = two_apps(false).await;
        let connections = at(APP_CONNECTIONS_PATH, &web);

        let invalid = ErrorCode::ConnectionInvalid;
        for (body, code) in [
            (json!({"name": "api"}), invalid),
            (
                json!({"name": "api", "app_id": api, "address": "127.0.0.1:1"}),
                invalid,
            ),
            (
                json!({"name": "Not A Name", "app_id": api}),
                ErrorCode::NameInvalid,
            ),
            (json!({"name": "out", "address": "203.0.113.7:80"}), invalid),
        ] {
            let answer = f.send("POST", &connections, &auth, Some(&body)).await;
            assert_error(&answer, code);
        }
        let path = APP_CONNECTION_PATH
            .replace("{id}", &web)
            .replace("{name}", "No%20Name");
        let unnamed = f.send("DELETE", &path, &auth, None).await;
        assert_error(&unnamed, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn failures_inside_answer_what_the_caller_can_act_on() {
        rakitra_testkit::log::init();
        for (error, code) in [
            (WorkloadError::SudoEnded, ErrorCode::ReauthRequired),
            (
                WorkloadError::Internal(anyhow::anyhow!("disk on fire")),
                ErrorCode::Internal,
            ),
        ] {
            let (status, _, body) = parts(refused(&error)).await;
            assert_eq!(status, code.status());
            assert_eq!(body, error_json(code));
        }
    }
}
