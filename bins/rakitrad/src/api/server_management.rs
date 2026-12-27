//! The server management level of a server and what is listed of its engines
//! (ADR 0048, ADR 0050). Main asks its own helper, and a worker's over the
//! channel.

use std::time::Duration;

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use rakitra_api::{
    ErrorCode, InventoryEntry, InventoryList, ManagementInfo, ManagementLevelName,
    ManagementRequest,
};
use rakitra_core::{ManagementLevel, ServerId};
use rakitra_db::{Server, ServerRole};
use rakitra_ipc::helper::{HelperFailure, HelperRequest, HelperResponse};
use rakitra_ipc::{InventoryItem, InventorySource, ResourceKind};
use rakitra_runtime::RuntimeError;
use tracing::error;

use super::{App, answer, failure};
use crate::access::{Peer, ops};

/// How long a worker is waited for: longer than the helper takes to list.
const WORKER_TIMEOUT: Duration = Duration::from_secs(150);

/// Asks the helper of `server`, on main or on a worker.
async fn ask(
    app: &App,
    server: &Server,
    request: HelperRequest,
) -> Result<HelperResponse, ErrorCode> {
    let answer = match server.role {
        ServerRole::Worker => app
            .deploys
            .ask_worker(&server.name, request, WORKER_TIMEOUT)
            .await
            .map_err(|cause| RuntimeError::Remote(cause.to_string())),
        _ => app.helper.ask(request).await,
    };
    match answer {
        Ok(HelperResponse::Failed { reason }) => Err(match reason {
            HelperFailure::LevelTooLow | HelperFailure::NotInstalled => ErrorCode::Conflict,
            other => {
                error!(reason = ?other, "a server management request failed");
                ErrorCode::Unavailable
            }
        }),
        Ok(response) => Ok(response),
        Err(cause) => {
            error!(
                error = format!("{cause:#}"),
                "a server management request failed"
            );
            Err(ErrorCode::Unavailable)
        }
    }
}

/// The server named by the path, or the error to answer with.
async fn server(app: &App, uri: &Uri) -> Result<Server, ErrorCode> {
    let id: ServerId = super::path_segment(uri, 3).ok_or(ErrorCode::NotFound)?;
    match app.database.server(id).await {
        Ok(Some(server)) => Ok(server),
        Ok(None) => Err(ErrorCode::NotFound),
        Err(cause) => {
            error!(error = %cause, "reading a server failed");
            Err(ErrorCode::Unavailable)
        }
    }
}

fn level_name(level: ManagementLevel) -> ManagementLevelName {
    match level {
        ManagementLevel::Off => ManagementLevelName::Off,
        ManagementLevel::View => ManagementLevelName::View,
        ManagementLevel::Manage => ManagementLevelName::Manage,
        ManagementLevel::Full => ManagementLevelName::Full,
    }
}

fn level_of(name: ManagementLevelName) -> ManagementLevel {
    match name {
        ManagementLevelName::Off => ManagementLevel::Off,
        ManagementLevelName::View => ManagementLevel::View,
        ManagementLevelName::Manage => ManagementLevel::Manage,
        ManagementLevelName::Full => ManagementLevel::Full,
    }
}

/// The helper's level as the API writes it.
fn info(response: HelperResponse) -> Result<ManagementInfo, ErrorCode> {
    match response {
        HelperResponse::ServerManagement { level, full_until } => Ok(ManagementInfo {
            level: level_name(level),
            full_until_unix_ms: full_until
                .and_then(|seconds| i64::try_from(seconds).ok())
                .and_then(|seconds| seconds.checked_mul(1000)),
        }),
        _ => Err(ErrorCode::Internal),
    }
}

/// `GET /v1/servers/{id}/management`.
pub(super) async fn level(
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
        info(ask(&app, &server, HelperRequest::ServerManagement).await?)
    };
    match found.await {
        Ok(found) => answer(StatusCode::OK, &found),
        Err(code) => failure(code),
    }
}

/// `PUT /v1/servers/{id}/management`.
pub(super) async fn lower(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Change);
    let uri = request.uri().clone();
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let level = level_of(body!(request, ManagementRequest).level);
    let request = HelperRequest::LowerServerManagement { level };
    let lowered = ask(&app, &server, request).await.and_then(info);
    let action = match &lowered {
        Ok(_) => "server.management",
        // A refused change is audited too (ADR 0048).
        Err(ErrorCode::Conflict) => "server.management.refused",
        Err(code) => return failure(*code),
    };
    let target = format!("{} {level}", server.name);
    // The change is made already; a failed record is logged, not undone.
    if let Err(cause) = app
        .database
        .record_host_change(permit.actor(), action, &target)
        .await
    {
        error!(error = %cause, "recording a level change failed");
    }
    match lowered {
        Ok(lowered) => answer(StatusCode::OK, &lowered),
        Err(code) => failure(code),
    }
}

/// What the query of the inventory asks for.
#[derive(Debug, PartialEq, Eq)]
struct InventoryQuery {
    source: InventorySource,
    kind: ResourceKind,
    offset: u32,
}

/// `source`, `kind`, and optionally `app` and `offset`, each once and
/// nothing else; `app` with `source=app` only. No value needs an escape.
fn inventory_query(query: Option<&str>) -> Option<InventoryQuery> {
    let (mut source, mut app, mut kind, mut offset) = (None, None, None, None);
    for pair in query?.split('&') {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "source" => &mut source,
            "app" => &mut app,
            "kind" => &mut kind,
            "offset" => &mut offset,
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(value);
    }
    let source = match (source?, app) {
        ("docker", None) => InventorySource::Docker,
        ("podman", None) => InventorySource::Podman,
        ("app", Some(app)) => InventorySource::App {
            app: app.parse().ok()?,
        },
        _ => return None,
    };
    let kind = match kind? {
        "containers" => ResourceKind::Containers,
        "pods" => ResourceKind::Pods,
        "images" => ResourceKind::Images,
        "volumes" => ResourceKind::Volumes,
        "networks" => ResourceKind::Networks,
        "disk_use" => ResourceKind::DiskUse,
        _ => return None,
    };
    let offset = match offset {
        None => 0,
        Some(text) => text.parse().ok()?,
    };
    Some(InventoryQuery {
        source,
        kind,
        offset,
    })
}

fn entry(item: InventoryItem) -> InventoryEntry {
    match item {
        InventoryItem::Container {
            id,
            name,
            image,
            state,
            status,
            ports,
            rakitra,
        } => InventoryEntry::Container {
            id,
            name,
            image,
            state,
            status,
            ports,
            rakitra,
        },
        InventoryItem::Pod {
            id,
            name,
            status,
            containers,
        } => InventoryEntry::Pod {
            id,
            name,
            status,
            containers,
        },
        InventoryItem::Image { id, name, size } => InventoryEntry::Image { id, name, size },
        InventoryItem::Volume {
            name,
            driver,
            rakitra,
        } => InventoryEntry::Volume {
            name,
            driver,
            rakitra,
        },
        InventoryItem::Network {
            id,
            name,
            driver,
            rakitra,
        } => InventoryEntry::Network {
            id,
            name,
            driver,
            rakitra,
        },
        InventoryItem::DiskUse {
            kind,
            total,
            active,
            size,
            reclaimable,
        } => InventoryEntry::DiskUse {
            kind,
            total,
            active,
            size,
            reclaimable,
        },
    }
}

/// `GET /v1/servers/{id}/inventory`.
pub(super) async fn inventory(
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
        let query = inventory_query(uri.query()).ok_or(ErrorCode::BadRequest)?;
        let request = HelperRequest::Inventory {
            source: query.source,
            kind: query.kind,
            offset: query.offset,
        };
        match ask(&app, &server, request).await? {
            HelperResponse::Inventory { items, next } => Ok(InventoryList {
                items: items.into_iter().map(entry).collect(),
                next,
            }),
            _ => Err(ErrorCode::Internal),
        }
    };
    match found.await {
        Ok(found) => answer(StatusCode::OK, &found),
        Err(code) => failure(code),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_query_names_a_source_and_a_kind() {
        let docker = inventory_query(Some("source=docker&kind=containers")).unwrap();
        assert_eq!(docker.source, InventorySource::Docker);
        assert_eq!(docker.kind, ResourceKind::Containers);
        assert_eq!(docker.offset, 0);
        let of_app = inventory_query(Some("kind=disk_use&source=app&app=web&offset=100")).unwrap();
        assert_eq!(
            of_app.source,
            InventorySource::App {
                app: "web".parse().unwrap()
            }
        );
        assert_eq!(of_app.offset, 100);
    }

    #[test]
    fn any_other_query_is_refused() {
        for bad in [
            "",
            "source=docker",
            "kind=images",
            "source=docker&kind=images&x=1",
            "source=docker&kind=images&kind=images",
            "source=docker&app=web&kind=images",
            "source=app&kind=images",
            "source=app&app=../etc&kind=images",
            "source=Docker&kind=images",
            "source=docker&kind=secrets",
            "source=docker&kind=images&offset=-1",
            "source=docker&kind=images&offset=4294967296",
            "source=docker&kind=images&offset=",
        ] {
            assert_eq!(inventory_query(Some(bad)), None, "{bad}");
        }
        assert_eq!(inventory_query(None), None);
    }
}
