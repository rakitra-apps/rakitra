//! The volumes and networks of a server (ADR 0050). Every change is audited.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use rakitra_api::{
    ErrorCode, ServerNetworkRemoveRequest, ServerNetworkRequest, ServerVolumeRequest,
};
use rakitra_ipc::helper::{HelperRequest, IMAGE_ANSWER_TIMEOUT};
use rakitra_ipc::{Engine, ResourceName};

use super::super::{App, failure};
use super::images::{change, engine_of};
use super::{WORKER_TIMEOUT, engine_word, server};
use crate::access::{Peer, ops};

/// `POST` with a body naming one volume or network.
macro_rules! named_handler {
    ($(#[$doc:meta])* $name:ident, $body:ty, $record:literal, $request:expr) => {
        $(#[$doc])*
        pub(crate) async fn $name(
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
            let Some(engine) = engine_of(&uri) else {
                return failure(ErrorCode::NotFound);
            };
            let new = body!(request, $body);
            let Ok(name) = ResourceName::try_from(new.name.clone()) else {
                return failure(ErrorCode::BadRequest);
            };
            let what = format!("{} {name}", engine_word(engine));
            let make: fn(Engine, ResourceName, &$body) -> HelperRequest = $request;
            let asked = make(engine, name, &new);
            let what = ($record, what.as_str());
            change(&app, permit.actor(), &server, asked, WORKER_TIMEOUT, what).await
        }
    };
}

/// `POST` without a body, on all of one kind.
macro_rules! prune_handler {
    ($(#[$doc:meta])* $name:ident, $record:literal, $request:ident) => {
        $(#[$doc])*
        pub(crate) async fn $name(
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
            let asked = HelperRequest::$request { engine };
            let what = ($record, engine_word(engine));
            let actor = permit.actor();
            change(&app, actor, &server, asked, IMAGE_ANSWER_TIMEOUT, what).await
        }
    };
}

named_handler!(
    /// `POST /v1/servers/{id}/volumes/{engine}/create`.
    create_volume,
    ServerVolumeRequest,
    "server.volume.create",
    |engine, name, _| HelperRequest::CreateVolume { engine, name }
);
named_handler!(
    /// `POST /v1/servers/{id}/volumes/{engine}/remove`.
    remove_volume,
    ServerVolumeRequest,
    "server.volume.remove",
    |engine, name, _| HelperRequest::RemoveVolume { engine, name }
);
named_handler!(
    /// `POST /v1/servers/{id}/networks/{engine}/create`.
    create_network,
    ServerNetworkRequest,
    "server.network.create",
    |engine, name, new| HelperRequest::CreateNetwork {
        engine,
        name,
        internal: new.internal,
    }
);
named_handler!(
    /// `POST /v1/servers/{id}/networks/{engine}/remove`.
    remove_network,
    ServerNetworkRemoveRequest,
    "server.network.remove",
    |engine, name, _| HelperRequest::RemoveNetwork { engine, name }
);
prune_handler!(
    /// `POST /v1/servers/{id}/volumes/{engine}/prune`.
    prune_volumes,
    "server.volume.prune",
    PruneVolumes
);
prune_handler!(
    /// `POST /v1/servers/{id}/networks/{engine}/prune`.
    prune_networks,
    "server.network.prune",
    PruneNetworks
);
