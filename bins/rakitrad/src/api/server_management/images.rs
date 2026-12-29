//! The images of a server and the registries it is logged in to (ADR 0050).
//! Every change is audited, also when it was refused or failed; a password is
//! never in the record or in a log.

use std::time::Duration;

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{
    ErrorCode, RegistryLoginRequest, ServerImageBuildRequest, ServerImageRequest,
    ServerImageTagRequest, ServerRegistries,
};
use rakitra_db::{Actor, Server};
use rakitra_ipc::helper::{
    BUILD_ANSWER_TIMEOUT, HelperRequest, HelperResponse, IMAGE_ANSWER_TIMEOUT,
};
use rakitra_ipc::{Engine, ImageSelector, RegistryHost, RegistryPassword, RegistryUser};
use tracing::error;

use super::super::{App, answer, failure};
use super::{WORKER_TIMEOUT, ask, ask_within, engine_word, server};
use crate::access::{Peer, ops};

/// The engine in `/v1/servers/{id}/images/{engine}/...`.
pub(super) fn engine_of(uri: &Uri) -> Option<Engine> {
    match uri.path().split('/').nth(5)? {
        "docker" => Some(Engine::Docker),
        "podman" => Some(Engine::Podman),
        _ => None,
    }
}

/// The host in `/v1/servers/{id}/registries/{host}`.
fn registry_of(uri: &Uri) -> Option<RegistryHost> {
    let host = uri.path().split('/').nth(5)?;
    RegistryHost::try_from(host.to_owned()).ok()
}

/// Has the helper make a change and records it. `what` names what changed.
pub(super) async fn change(
    app: &App,
    actor: &Actor,
    server: &Server,
    request: HelperRequest,
    timeout: Duration,
    (record, what): (&str, &str),
) -> Response {
    let done = match ask_within(app, server, request, timeout).await {
        Ok(HelperResponse::Done) => Ok(()),
        Ok(_) => Err(ErrorCode::Internal),
        Err(code) => Err(code),
    };
    let outcome = match done {
        Ok(()) => "done",
        Err(ErrorCode::Conflict | ErrorCode::NotFound) => "refused",
        Err(_) => "failed",
    };
    let target = format!("{} {what} {outcome}", server.name);
    // The change is made already; a failed record is logged, not undone.
    if let Err(cause) = app
        .database
        .record_host_change(actor, record, &target)
        .await
    {
        error!(error = %cause, "recording a resource change failed");
    }
    match done {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(code) => failure(code),
    }
}

/// `POST` on an engine's images, with a body. `$parse` turns the body into
/// the request and what the record names, or `None` for a bad body.
macro_rules! image_handler {
    (
        $(#[$doc:meta])*
        $name:ident, $operation:ident, $body:ty, $timeout:expr, $record:literal, $parse:ident
    ) => {
        $(#[$doc])*
        pub(crate) async fn $name(
            State(app): State<App>,
            Extension(peer): Extension<Peer>,
            request: Request,
        ) -> Response {
            let caller = caller!(app, peer, request.method(), request.headers());
            let permit = permit!(caller, app, ops::$operation);
            let uri = request.uri().clone();
            let server = match server(&app, &uri).await {
                Ok(server) => server,
                Err(code) => return failure(code),
            };
            let Some(engine) = engine_of(&uri) else {
                return failure(ErrorCode::NotFound);
            };
            let new = body!(request, $body);
            let Some((asked, name)) = $parse(engine, new) else {
                return failure(ErrorCode::BadRequest);
            };
            let what = format!("{} {name}", engine_word(engine));
            let what = ($record, what.as_str());
            change(&app, permit.actor(), &server, asked, $timeout, what).await
        }
    };
}

fn pull_request(engine: Engine, body: ServerImageRequest) -> Option<(HelperRequest, String)> {
    let image = body.image.parse().ok()?;
    Some((HelperRequest::PullServerImage { engine, image }, body.image))
}

fn tag_request(engine: Engine, body: ServerImageTagRequest) -> Option<(HelperRequest, String)> {
    let source = ImageSelector::try_from(body.source).ok()?;
    let target = body.target.parse().ok()?;
    let name = body.target;
    let request = HelperRequest::TagServerImage {
        engine,
        source,
        target,
    };
    Some((request, name))
}

fn push_request(engine: Engine, body: ServerImageRequest) -> Option<(HelperRequest, String)> {
    let image = body.image.parse().ok()?;
    Some((HelperRequest::PushServerImage { engine, image }, body.image))
}

fn remove_request(engine: Engine, body: ServerImageRequest) -> Option<(HelperRequest, String)> {
    let name = body.image.clone();
    let image = ImageSelector::try_from(body.image).ok()?;
    Some((HelperRequest::RemoveServerImage { engine, image }, name))
}

/// The record names the image that is made, not the URL.
fn build_request(engine: Engine, body: ServerImageBuildRequest) -> Option<(HelperRequest, String)> {
    let url = body.url.parse().ok()?;
    let branch = match body.branch {
        Some(branch) => Some(branch.parse().ok()?),
        None => None,
    };
    let tag = body.tag.parse().ok()?;
    let request = HelperRequest::BuildServerImage {
        engine,
        url,
        branch,
        tag,
    };
    Some((request, body.tag))
}

image_handler!(
    /// `POST /v1/servers/{id}/images/{engine}/pull`.
    pull,
    Change,
    ServerImageRequest,
    IMAGE_ANSWER_TIMEOUT,
    "server.image.pull",
    pull_request
);
image_handler!(
    /// `POST /v1/servers/{id}/images/{engine}/tag`. A new name decides what
    /// runs when a container is created from it, and so needs sudo mode.
    tag,
    ManageResources,
    ServerImageTagRequest,
    WORKER_TIMEOUT,
    "server.image.tag",
    tag_request
);
image_handler!(
    /// `POST /v1/servers/{id}/images/{engine}/push`, which sends the image
    /// away and so needs sudo mode.
    push,
    ManageResources,
    ServerImageRequest,
    IMAGE_ANSWER_TIMEOUT,
    "server.image.push",
    push_request
);
image_handler!(
    /// `POST /v1/servers/{id}/images/{engine}/remove`. The image is in the
    /// body since a reference has `/`.
    remove,
    ManageResources,
    ServerImageRequest,
    WORKER_TIMEOUT,
    "server.image.remove",
    remove_request
);
image_handler!(
    /// `POST /v1/servers/{id}/images/{engine}/build`.
    build,
    ManageResources,
    ServerImageBuildRequest,
    BUILD_ANSWER_TIMEOUT,
    "server.image.build",
    build_request
);

/// `POST /v1/servers/{id}/images/{engine}/prune`.
pub(crate) async fn prune(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageResources);
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let Some(engine) = engine_of(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    let request = HelperRequest::PruneServerImages { engine };
    let what = ("server.image.prune", engine_word(engine));
    let actor = permit.actor();
    change(&app, actor, &server, request, IMAGE_ANSWER_TIMEOUT, what).await
}

/// `GET /v1/servers/{id}/registries`.
pub(crate) async fn registries(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let found = async {
        let server = server(&app, &uri).await?;
        match ask(&app, &server, HelperRequest::Registries).await? {
            HelperResponse::Registries { registries } => Ok(ServerRegistries {
                registries: registries.into_iter().map(String::from).collect(),
            }),
            _ => Err(ErrorCode::Internal),
        }
    };
    match found.await {
        Ok(found) => answer(StatusCode::OK, &found),
        Err(code) => failure(code),
    }
}

/// `PUT /v1/servers/{id}/registries/{host}`.
pub(crate) async fn log_in(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ManageResources);
    let uri = request.uri().clone();
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let Some(registry) = registry_of(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    let new = body!(request, RegistryLoginRequest);
    let username = RegistryUser::try_from(new.username);
    let password = RegistryPassword::try_from(new.password.expose());
    let (Ok(username), Ok(password)) = (username, password) else {
        return failure(ErrorCode::BadRequest);
    };
    let host = registry.as_str().to_owned();
    let request = HelperRequest::RegistryLogin {
        registry,
        username,
        password,
    };
    let what = ("server.registry.login", host.as_str());
    let actor = permit.actor();
    change(&app, actor, &server, request, WORKER_TIMEOUT, what).await
}

/// `DELETE /v1/servers/{id}/registries/{host}`.
pub(crate) async fn log_out(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let permit = permit!(caller, app, ops::ManageResources);
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let Some(registry) = registry_of(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    let host = registry.as_str().to_owned();
    let request = HelperRequest::RegistryLogout { registry };
    let what = ("server.registry.logout", host.as_str());
    let actor = permit.actor();
    change(&app, actor, &server, request, WORKER_TIMEOUT, what).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn uri(text: &str) -> Uri {
        text.parse().unwrap()
    }

    #[test]
    fn the_engine_and_the_registry_are_read_from_the_path() {
        let docker = uri("/v1/servers/1/images/docker/pull");
        assert_eq!(engine_of(&docker), Some(Engine::Docker));
        assert_eq!(engine_of(&uri("/v1/servers/1/images/lxc/pull")), None);
        let host = registry_of(&uri("/v1/servers/1/registries/registry.example.com:5000"));
        assert_eq!(host.unwrap().as_str(), "registry.example.com:5000");
        assert!(registry_of(&uri("/v1/servers/1/registries/-x")).is_none());
    }

    #[test]
    fn a_short_name_or_an_option_is_not_an_image() {
        for bad in ["nginx", "--all", ""] {
            let body = ServerImageRequest { image: bad.into() };
            assert!(pull_request(Engine::Docker, body).is_none(), "{bad}");
            let body = ServerImageRequest { image: bad.into() };
            assert!(push_request(Engine::Docker, body).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_build_is_recorded_by_its_image_not_its_url() {
        let body = ServerImageBuildRequest {
            url: "https://example.com/a/b.git".into(),
            branch: Some("main".into()),
            tag: "registry.example.com/a/b:1".into(),
        };
        let (_, name) = build_request(Engine::Podman, body).unwrap();
        assert_eq!(name, "registry.example.com/a/b:1");
    }
}
