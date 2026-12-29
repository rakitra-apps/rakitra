//! The native services of a server (ADR 0053). The helper asks the `full`
//! level of everything here, which the public panel never has.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{
    ContainerLogEntry, ContainerLogs, ErrorCode, ServiceActionName, ServiceActionRequest,
    ServiceEntry, ServiceList,
};
use rakitra_db::Actor;
use rakitra_ipc::helper::{HelperRequest, HelperResponse, IMAGE_ANSWER_TIMEOUT};
use rakitra_ipc::{UnitAction, UnitName};
use tracing::error;

use super::{App, answer, ask, ask_within, ceiling, failure, log_lines, server};
use crate::access::{Peer, ops};

/// `?offset=`, 0 when there is no query; anything else is refused.
fn offset(query: Option<&str>) -> Option<u32> {
    match query {
        None => Some(0),
        Some(query) => query.strip_prefix("offset=")?.parse().ok(),
    }
}

/// The name of the service in the path.
fn unit(uri: &Uri) -> Option<UnitName> {
    super::super::path_segment(uri, 5)
}

/// `GET /v1/servers/{id}/services`.
pub(in crate::api) async fn list_services(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let Some(offset) = offset(uri.query()) else {
        return failure(ErrorCode::BadRequest);
    };
    let request = HelperRequest::ListServices {
        offset,
        ceiling: ceiling(caller.on_panel_socket()),
    };
    match ask(&app, &server, request).await {
        Ok(HelperResponse::Services { services, next }) => {
            let services = services
                .into_iter()
                .map(|service| ServiceEntry {
                    name: service.name,
                    state: service.state,
                    boot: service.boot,
                    protected: service.protected,
                })
                .collect();
            answer(StatusCode::OK, &ServiceList { services, next })
        }
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

/// `GET /v1/servers/{id}/services/{name}/logs`.
pub(in crate::api) async fn service_logs(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let Some(name) = unit(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    let Some(lines) = log_lines(uri.query()) else {
        return failure(ErrorCode::BadRequest);
    };
    let request = HelperRequest::ServiceLogs {
        name,
        lines,
        ceiling: ceiling(caller.on_panel_socket()),
    };
    match ask(&app, &server, request).await {
        Ok(HelperResponse::ContainerLog { lines }) => {
            let entries = lines
                .into_iter()
                .map(|line| ContainerLogEntry {
                    time_unix_us: line.time,
                    message: line.message,
                })
                .collect();
            answer(StatusCode::OK, &ContainerLogs { entries })
        }
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

/// The action and its word for the audit log.
fn action_of(name: ServiceActionName) -> (UnitAction, &'static str) {
    match name {
        ServiceActionName::Start => (UnitAction::Start, "server.service.start"),
        ServiceActionName::Stop => (UnitAction::Stop, "server.service.stop"),
        ServiceActionName::Restart => (UnitAction::Restart, "server.service.restart"),
        ServiceActionName::Enable => (UnitAction::Enable, "server.service.enable"),
        ServiceActionName::Disable => (UnitAction::Disable, "server.service.disable"),
    }
}

async fn record(app: &App, actor: &Actor, action: &'static str, target: &str) {
    if let Err(cause) = app.database.record_host_change(actor, action, target).await {
        error!(error = %cause, "recording a change of a service failed");
    }
}

/// `POST /v1/servers/{id}/services/{name}/actions`, which needs sudo mode.
pub(in crate::api) async fn act_on_service(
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
    let Some(name) = unit(&uri) else {
        return failure(ErrorCode::NotFound);
    };
    let (action, word) = action_of(body!(request, ServiceActionRequest).action);
    let request = HelperRequest::ControlService {
        name: name.clone(),
        action,
        ceiling: ceiling(caller.on_panel_socket()),
    };
    let done = ask_within(&app, &server, request, IMAGE_ANSWER_TIMEOUT).await;
    let outcome = match &done {
        Ok(HelperResponse::Done) => "done",
        Err(ErrorCode::Conflict | ErrorCode::NotFound) => "refused",
        _ => "failed",
    };
    let target = format!("{} {name} {outcome}", server.name);
    record(&app, permit.actor(), word, &target).await;
    match done {
        Ok(HelperResponse::Done) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn only_an_offset_is_a_query_and_only_a_safe_name_a_path() {
        assert_eq!(offset(None), Some(0));
        assert_eq!(offset(Some("offset=100")), Some(100));
        assert_eq!(offset(Some("offset=-1")), None);
        assert_eq!(offset(Some("lines=1")), None);
        let path = |name: &str| {
            unit(
                &format!("/v1/servers/1/services/{name}/logs")
                    .parse()
                    .unwrap(),
            )
        };
        assert_eq!(path("getty@tty1"), Some("getty@tty1".parse().unwrap()));
        assert_eq!(path("-x"), None);
    }
}
