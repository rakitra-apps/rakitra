//! What a server and an app use now, and what a build prints (ADR 0055).
//! The helper of the server concerned is asked; a worker's through its
//! agent. Each handler knows its caller and checks its permit before it
//! reads a path id or a query.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use rakitra_api::{AppUsageInfo, BuildLogChunk, ErrorCode, ServerUsage};
use rakitra_core::ServerId;
use rakitra_db::{DeploymentState, Server};
use rakitra_ipc::helper::{HelperRequest, HelperResponse};
use tracing::error;

use super::{App, answer, failure, server_management};
use crate::access::{Peer, Resource, ops};
use crate::deployments::{self, DeployError};
use crate::workloads::{self, WorkloadError};

/// The server `id`, which something that exists is on.
async fn placed(app: &App, id: ServerId) -> Result<Server, ErrorCode> {
    match app.database.server(id).await {
        Ok(Some(server)) => Ok(server),
        Ok(None) => Err(ErrorCode::NotFound),
        Err(cause) => {
            error!(error = %cause, "reading a server failed");
            Err(ErrorCode::Unavailable)
        }
    }
}

/// `GET /v1/servers/{id}/usage`.
pub(super) async fn server(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let server = match server_management::server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    match server_management::ask(&app, &server, HelperRequest::HostUsage).await {
        Ok(HelperResponse::HostUsage { host }) => {
            let [minute, five_minutes, quarter] = host.load_milli;
            answer(
                StatusCode::OK,
                &ServerUsage {
                    cpus: host.cpus,
                    load_1m_milli: minute,
                    load_5m_milli: five_minutes,
                    load_15m_milli: quarter,
                    memory_total_bytes: host.memory_total,
                    memory_available_bytes: host.memory_available,
                    disk_total_bytes: host.disk_total,
                    disk_free_bytes: host.disk_free,
                    uptime_secs: host.uptime_secs,
                },
            )
        }
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

/// `GET /v1/apps/{id}/usage`.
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
    let found = match workloads::app(&app.database, permit, id).await {
        Ok(found) => found,
        Err(WorkloadError::NotFound) => return failure(ErrorCode::NotFound),
        Err(error) => {
            error!(%error, "looking an app up for its use failed");
            return failure(ErrorCode::Internal);
        }
    };
    let server = match placed(&app, found.server_id).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let request = HelperRequest::AppUsage { app: found.name };
    match server_management::ask(&app, &server, request).await {
        Ok(HelperResponse::AppUsage { usage }) => answer(
            StatusCode::OK,
            &AppUsageInfo {
                measured: usage.is_some(),
                instances: usage.map_or(0, |usage| usage.instances),
                memory_bytes: usage.map_or(0, |usage| usage.memory_bytes),
                cpu_usec: usage.map_or(0, |usage| usage.cpu_usec),
                sampled_at_unix_ms: (app.clock)(),
            },
        ),
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

/// The offset a query asks for: nothing, or `offset` in plain digits.
fn offset(query: Option<&str>) -> Option<u64> {
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return Some(0);
    };
    let digits = query.strip_prefix("offset=")?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `GET /v1/deployments/{id}/build-log`.
pub(super) async fn build_log(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::Deployment(id));
    let Some(offset) = offset(uri.query()) else {
        return failure(ErrorCode::BadRequest);
    };
    // The state is read before the log, so a deployment that ends in between
    // is asked again, not cut short.
    let deployment = match deployments::deployment(&app.database, permit, id).await {
        Ok(found) => found,
        Err(DeployError::NotFound) => return failure(ErrorCode::NotFound),
        Err(error) => {
            error!(%error, "looking a deployment up for its build log failed");
            return failure(ErrorCode::Internal);
        }
    };
    let finished = matches!(
        deployment.state,
        DeploymentState::Live | DeploymentState::Failed
    );
    let found = match app.database.app(deployment.app_id).await {
        Ok(Some(found)) => found,
        Ok(None) => return failure(ErrorCode::NotFound),
        Err(cause) => {
            error!(error = %cause, "reading an app failed");
            return failure(ErrorCode::Unavailable);
        }
    };
    let server = match placed(&app, found.server_id).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let request = HelperRequest::ReadBuildLog {
        app: found.name,
        deployment: deployment.id,
        offset,
    };
    match server_management::ask(&app, &server, request).await {
        Ok(HelperResponse::BuildLog { text, next }) => answer(
            StatusCode::OK,
            &BuildLogChunk {
                text,
                next,
                finished,
            },
        ),
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::offset;

    #[test]
    fn an_offset_is_plain_digits_or_left_out() {
        assert_eq!(offset(None), Some(0));
        assert_eq!(offset(Some("")), Some(0));
        assert_eq!(offset(Some("offset=42")), Some(42));
        for bad in [
            "offset=",
            "offset=-1",
            "offset=+1",
            "offset=1&offset=2",
            "from=1",
            "offset=18446744073709551616",
        ] {
            assert_eq!(offset(Some(bad)), None, "{bad}");
        }
    }
}
