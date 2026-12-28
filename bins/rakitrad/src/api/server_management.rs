//! The server management level of a server and what is listed of its engines
//! (ADR 0048, ADR 0050). Main asks its own helper, and a worker's over the
//! channel.

use std::time::Duration;

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{
    ContainerActionName, ContainerActionRequest, ContainerInfo, ContainerLogEntry, ContainerLogs,
    ContainerUsageInfo, CreatedResource, ErrorCode, InventoryEntry, InventoryList, ManagementInfo,
    ManagementLevelName, ManagementRequest, NewContainerPort, NewServerContainer, NewServerPod,
};
use rakitra_core::{ManagementLevel, ServerId, ServerItem, ServerItemKind};
use rakitra_crypto::{WorkerPublicKey, item_context};
use rakitra_db::{Actor, ContainerItemsRecord, Server, ServerRole};
use rakitra_ipc::helper::{HelperFailure, HelperRequest, HelperResponse, IMAGE_ANSWER_TIMEOUT};
use rakitra_ipc::{
    ActionTarget, ContainerAction, ContainerDetail, ContainerItem, ContainerSpec, Engine, EnvPair,
    EnvValue, InventoryItem, InventorySource, ItemBytes, ItemData, MAX_CONTAINER_LOG_LINES,
    PodSpec, PortMapping, PortProtocol, ResourceKind, ResourceName, RestartChoice, VolumeMount,
};
use rakitra_runtime::RuntimeError;
use secrecy::ExposeSecret as _;
use tracing::error;

use super::{App, answer, failure};
use crate::access::{Peer, ops};

pub(super) mod images;
pub(super) mod items;
pub(super) mod kept;
pub(super) mod resources;
pub(super) mod services;
pub(super) mod stacks;
pub(super) mod terminal;

/// How many log lines are answered when the query does not say.
const DEFAULT_LOG_LINES: u32 = 100;

/// How long a worker is waited for: longer than the helper takes to list.
const WORKER_TIMEOUT: Duration = Duration::from_secs(150);

/// Asks the helper of `server`, on main or on a worker.
pub(super) async fn ask(
    app: &App,
    server: &Server,
    request: HelperRequest,
) -> Result<HelperResponse, ErrorCode> {
    ask_within(app, server, request, WORKER_TIMEOUT).await
}

/// How long after the helper's answer is due the request still has, to audit
/// and answer.
const ANSWER_MARGIN: Duration = Duration::from_secs(10);

/// [`ask`], waiting `timeout` for a worker.
async fn ask_within(
    app: &App,
    server: &Server,
    request: HelperRequest,
    timeout: Duration,
) -> Result<HelperResponse, ErrorCode> {
    // Pulling, building and stopping take longer than a request normally may.
    super::allow(timeout.saturating_add(ANSWER_MARGIN));
    let answer = match server.role {
        ServerRole::Worker => app
            .deploys
            .ask_worker(&server.name, request, timeout)
            .await
            .map_err(|cause| RuntimeError::Remote(cause.to_string())),
        _ => app.helper.ask(request).await,
    };
    match answer {
        Ok(HelperResponse::Failed { reason }) => Err(match reason {
            HelperFailure::LevelTooLow
            | HelperFailure::NotInstalled
            | HelperFailure::Protected
            | HelperFailure::ReachesHost
            | HelperFailure::InUse
            | HelperFailure::BuildFailed => ErrorCode::Conflict,
            HelperFailure::NotFound => ErrorCode::NotFound,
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
pub(super) async fn server(app: &App, uri: &Uri) -> Result<Server, ErrorCode> {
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
fn info(response: &HelperResponse) -> Result<ManagementInfo, ErrorCode> {
    match response {
        &HelperResponse::ServerManagement { level, full_until } => Ok(ManagementInfo {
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
        info(&ask(&app, &server, HelperRequest::ServerManagement).await?)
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
    let lowered = ask(&app, &server, request)
        .await
        .and_then(|response| info(&response));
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

/// The engine and name in the path of a container.
fn container_path(uri: &Uri) -> Option<(Engine, ResourceName)> {
    let engine = match uri.path().split('/').nth(5)? {
        "docker" => Engine::Docker,
        "podman" => Engine::Podman,
        _ => return None,
    };
    Some((engine, super::path_segment(uri, 6)?))
}

/// `?lines=`, 100 when there is no query; anything else is refused.
fn log_lines(query: Option<&str>) -> Option<u32> {
    let Some(query) = query else {
        return Some(DEFAULT_LOG_LINES);
    };
    let lines = query.strip_prefix("lines=")?.parse().ok()?;
    (1..=MAX_CONTAINER_LOG_LINES)
        .contains(&lines)
        .then_some(lines)
}

/// Asks about the container of the path, for the reads of one.
async fn about(
    app: &App,
    uri: &Uri,
    request: impl FnOnce(Engine, ResourceName) -> Result<HelperRequest, ErrorCode>,
) -> Result<HelperResponse, ErrorCode> {
    let server = server(app, uri).await?;
    let (engine, name) = container_path(uri).ok_or(ErrorCode::NotFound)?;
    ask(app, &server, request(engine, name)?).await
}

/// `GET /v1/servers/{id}/containers/{engine}/{name}`.
pub(super) async fn container(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let request = |engine, name| Ok(HelperRequest::InspectContainer { engine, name });
    match about(&app, &uri, request).await {
        Ok(HelperResponse::Inspected { container }) => {
            answer(StatusCode::OK, &container_info(*container))
        }
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

fn container_info(found: ContainerDetail) -> ContainerInfo {
    ContainerInfo {
        id: found.id,
        name: found.name,
        image: found.image,
        state: found.state,
        created: found.created,
        restart_policy: found.restart_policy,
        ports: found.ports,
        mounts: found.mounts,
        networks: found.networks,
        env_names: found.env_names,
        host_access: found.host_access,
        rakitra: found.rakitra,
    }
}

/// `GET .../containers/{engine}/{name}/usage`.
pub(super) async fn usage(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let request = |engine, name| Ok(HelperRequest::ContainerUsage { engine, name });
    match about(&app, &uri, request).await {
        Ok(HelperResponse::Usage { usage }) => answer(
            StatusCode::OK,
            &ContainerUsageInfo {
                cpu: usage.cpu,
                memory: usage.memory,
                memory_percent: usage.memory_percent,
                network: usage.network,
                disk: usage.disk,
                processes: usage.processes,
            },
        ),
        Ok(_) => failure(ErrorCode::Internal),
        Err(code) => failure(code),
    }
}

/// `GET .../containers/{engine}/{name}/logs`.
pub(super) async fn logs(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let _permit = permit!(caller, app, ops::Read);
    let request = |engine, name| {
        let lines = log_lines(uri.query()).ok_or(ErrorCode::BadRequest)?;
        Ok(HelperRequest::ContainerLogs {
            engine,
            name,
            lines,
        })
    };
    match about(&app, &uri, request).await {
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

/// The word of an action, for its audit record.
const fn verb(action: ContainerAction) -> &'static str {
    match action {
        ContainerAction::Start => "start",
        ContainerAction::Stop => "stop",
        ContainerAction::Restart => "restart",
        ContainerAction::Remove => "remove",
    }
}

fn port(found: &NewContainerPort) -> Option<PortMapping> {
    let address = match &found.address {
        Some(text) => Some(text.parse().ok()?),
        None => None,
    };
    let protocol = match found.protocol.as_deref() {
        None | Some("tcp") => PortProtocol::Tcp,
        Some("udp") => PortProtocol::Udp,
        Some(_) => return None,
    };
    Some(PortMapping {
        address,
        host: found.host.try_into().ok()?,
        container: found.container.try_into().ok()?,
        protocol,
    })
}

fn name_of(
    text: Option<String>,
) -> Result<Option<ResourceName>, <ResourceName as TryFrom<String>>::Error> {
    text.map(ResourceName::try_from).transpose()
}

/// The spec a request asks for, when it is one that can be made.
fn container_spec(new: NewServerContainer) -> Option<(Engine, ContainerSpec)> {
    let engine = match new.engine.as_str() {
        "docker" => Engine::Docker,
        "podman" => Engine::Podman,
        _ => return None,
    };
    let restart = match new.restart.as_deref() {
        None | Some("no") => RestartChoice::No,
        Some("on_failure") => RestartChoice::OnFailure,
        Some("unless_stopped") => RestartChoice::UnlessStopped,
        Some("always") => RestartChoice::Always,
        Some(_) => return None,
    };
    let env = new
        .env
        .into_iter()
        .map(|pair| {
            Some(EnvPair {
                name: pair.name.parse().ok()?,
                value: EnvValue::from(pair.value.expose()),
            })
        })
        .collect::<Option<_>>()?;
    let pod = name_of(new.pod).ok()?;
    if pod.is_some() && engine != Engine::Podman {
        return None;
    }
    let items = [
        (ServerItemKind::Secret, new.secrets),
        (ServerItemKind::Config, new.configs),
    ]
    .into_iter()
    .flat_map(|(kind, names)| names.into_iter().map(move |name| (kind, name)))
    .map(|(kind, name)| {
        Some(ContainerItem {
            kind,
            name: name.parse().ok()?,
        })
    })
    .collect::<Option<_>>()?;
    let spec = ContainerSpec {
        items,
        name: ResourceName::try_from(new.name).ok()?,
        image: new.image.parse().ok()?,
        args: new.args,
        env,
        ports: new.ports.iter().map(port).collect::<Option<_>>()?,
        volumes: new
            .volumes
            .into_iter()
            .map(|volume| VolumeMount {
                source: volume.source,
                target: volume.target,
                read_only: volume.read_only,
            })
            .collect(),
        network: name_of(new.network).ok()?,
        alias: None,
        pod,
        restart,
        memory_mib: new.memory_mib,
        privileged: new.privileged,
        capabilities: new.capabilities,
        host_network: new.host_network,
    };
    spec.check().ok()?;
    Some((engine, spec))
}

fn pod_spec(new: NewServerPod) -> Option<PodSpec> {
    let spec = PodSpec {
        name: ResourceName::try_from(new.name).ok()?,
        ports: new.ports.iter().map(port).collect::<Option<_>>()?,
        network: name_of(new.network).ok()?,
    };
    spec.check().ok()?;
    Some(spec)
}

/// The highest level a way in allows: the public panel never acts at `full`.
fn ceiling(on_panel: bool) -> ManagementLevel {
    if on_panel {
        ManagementLevel::Manage
    } else {
        ManagementLevel::Full
    }
}

fn engine_word(engine: Engine) -> &'static str {
    match engine {
        Engine::Docker => "docker",
        Engine::Podman => "podman",
    }
}

/// The requests that write the secrets and configs of `spec` before the
/// container is made, each value opened here and, for a worker, sealed again
/// to its key (ADR 0052, ADR 0029).
async fn item_writes(
    app: &App,
    server: &Server,
    engine: Engine,
    container: &ResourceName,
    items: &[ContainerItem],
) -> Result<Vec<HelperRequest>, ErrorCode> {
    let broken = |cause: &dyn std::fmt::Display| {
        error!(error = %cause, "preparing a secret or config failed");
        ErrorCode::Unavailable
    };
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let worker = match server.role {
        ServerRole::Worker => {
            let bytes = app
                .database
                .worker_box_key(server.id)
                .await
                .map_err(|cause| broken(&cause))?
                .ok_or(ErrorCode::Unavailable)?;
            Some(WorkerPublicKey::from_bytes(&bytes).map_err(|cause| broken(&cause))?)
        }
        _ => None,
    };
    let mut requests = Vec::with_capacity(items.len());
    for item in items {
        let stored = ServerItem {
            server: server.id,
            kind: item.kind,
            name: item.name.clone(),
        };
        let value = app
            .database
            .server_item(&app.keyring, &stored)
            .await
            .map_err(|cause| broken(&cause))?
            .ok_or(ErrorCode::NotFound)?;
        let data = match &worker {
            Some(key) => {
                let context =
                    item_context(container.as_str(), item.kind.as_str(), item.name.as_str());
                let sealed = key.seal(&value, &context).map_err(|cause| broken(&cause))?;
                ItemData::Sealed(ItemBytes::new(sealed).map_err(|cause| broken(&cause))?)
            }
            None => ItemData::Plain(
                ItemBytes::new(value.expose_secret().as_bytes().to_vec())
                    .map_err(|cause| broken(&cause))?,
            ),
        };
        requests.push(HelperRequest::WriteContainerItem {
            engine,
            container: container.clone(),
            item: item.clone(),
            data,
        });
    }
    Ok(requests)
}

/// What `spec` reads, to record once its container is made.
fn record_of(server: &Server, engine: Engine, spec: &ContainerSpec) -> ContainerItemsRecord {
    ContainerItemsRecord {
        server: server.id,
        engine: engine_word(engine).to_owned(),
        container: spec.name.as_str().to_owned(),
        container_id: String::new(),
        pod: spec.pod.as_ref().map(|pod| pod.as_str().to_owned()),
        items: spec
            .items
            .iter()
            .map(|item| (item.kind, item.name.clone()))
            .collect(),
        // Not `on_failure`: after a reboot nothing says whether it failed,
        // and a job that succeeded must not run again.
        restarts: matches!(
            spec.restart,
            RestartChoice::Always | RestartChoice::UnlessStopped
        ),
        stopped: false,
    }
}

/// Sends a create request and audits how it ended.
async fn create(
    app: &App,
    actor: &Actor,
    server: &Server,
    (before, request): (Vec<HelperRequest>, HelperRequest),
    (kind, engine, name): (&str, Engine, &ResourceName),
    kept: Option<ContainerItemsRecord>,
) -> Response {
    let mut failed = None;
    for first in before {
        match ask(app, server, first).await {
            Ok(HelperResponse::Done) => {}
            Ok(_) => failed = Some(ErrorCode::Internal),
            Err(code) => failed = Some(code),
        }
        if failed.is_some() {
            break;
        }
    }
    let made = match failed {
        Some(code) => Err(code),
        None => match ask_within(app, server, request, IMAGE_ANSWER_TIMEOUT).await {
            Ok(HelperResponse::Created { id }) => Ok(CreatedResource { id }),
            Ok(_) => Err(ErrorCode::Internal),
            Err(code) => Err(code),
        },
    };
    // Without the record its files are not put back after a reboot.
    if let (Ok(made), Some(mut record)) = (&made, kept) {
        record.container_id.clone_from(&made.id);
        if let Err(cause) = app.database.record_container_items(record).await {
            error!(error = %cause, "recording what a container uses failed");
        }
    }
    let outcome = match &made {
        Ok(_) => "done",
        Err(ErrorCode::Conflict | ErrorCode::NotFound) => "refused",
        Err(_) => "failed",
    };
    let engine = engine_word(engine);
    let target = format!("{} {engine} {name} {outcome}", server.name);
    let record = format!("server.{kind}.create");
    // The change is made already; a failed record is logged, not undone.
    if let Err(cause) = app
        .database
        .record_host_change(actor, &record, &target)
        .await
    {
        error!(error = %cause, "recording a creation failed");
    }
    match made {
        Ok(made) => answer(StatusCode::CREATED, &made),
        Err(code) => failure(code),
    }
}

/// `POST /v1/servers/{id}/containers`.
pub(super) async fn create_container(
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
    let new = body!(request, NewServerContainer);
    let Some((engine, spec)) = container_spec(new) else {
        return failure(ErrorCode::BadRequest);
    };
    let name = spec.name.clone();
    let kept = record_of(&server, engine, &spec);
    let before = match item_writes(&app, &server, engine, &name, &spec.items).await {
        Ok(before) => before,
        Err(code) => return failure(code),
    };
    let request = HelperRequest::CreateContainer {
        engine,
        spec: Box::new(spec),
        ceiling: ceiling(caller.on_panel_socket()),
    };
    let what = ("container", engine, &name);
    let actor = permit.actor();
    create(&app, actor, &server, (before, request), what, Some(kept)).await
}

/// `POST /v1/servers/{id}/pods`.
pub(super) async fn create_pod(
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
    let new = body!(request, NewServerPod);
    let Some(spec) = pod_spec(new) else {
        return failure(ErrorCode::BadRequest);
    };
    let name = spec.name.clone();
    let request = HelperRequest::CreatePod {
        spec: Box::new(spec),
        ceiling: ceiling(caller.on_panel_socket()),
    };
    let what = ("pod", Engine::Podman, &name);
    let actor = permit.actor();
    create(&app, actor, &server, (Vec::new(), request), what, None).await
}

/// Has the helper act on a container or a pod and records it, also when it
/// was refused or failed (ADR 0048).
async fn act(
    app: &App,
    actor: &Actor,
    server: &Server,
    on_panel: bool,
    (engine, target, name): (Engine, ActionTarget, ResourceName),
    action: ContainerAction,
) -> Response {
    let ceiling = ceiling(on_panel);
    let request = HelperRequest::ContainerAction {
        engine,
        target,
        name: name.clone(),
        action,
        ceiling,
    };
    let done = match kept::before_action(app, server, (engine, target, &name), action).await {
        Ok(records) => match ask(app, server, request).await {
            Ok(HelperResponse::Done) => {
                kept::after_action(app, &records, action).await;
                Ok(())
            }
            Ok(_) => Err(ErrorCode::Internal),
            Err(code) => Err(code),
        },
        Err(code) => Err(code),
    };
    let outcome = match done {
        Ok(()) => "done",
        Err(ErrorCode::Conflict | ErrorCode::NotFound) => "refused",
        Err(_) => "failed",
    };
    let kind = match target {
        ActionTarget::Container => "container",
        ActionTarget::Pod => "pod",
    };
    let engine = engine_word(engine);
    let target = format!("{} {engine} {name} {outcome}", server.name);
    let record = format!("server.{kind}.{}", verb(action));
    // The change is made already; a failed record is logged, not undone.
    if let Err(cause) = app
        .database
        .record_host_change(actor, &record, &target)
        .await
    {
        error!(error = %cause, "recording a container action failed");
    }
    match done {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(code) => failure(code),
    }
}

fn action_of(name: ContainerActionName) -> ContainerAction {
    match name {
        ContainerActionName::Start => ContainerAction::Start,
        ContainerActionName::Stop => ContainerAction::Stop,
        ContainerActionName::Restart => ContainerAction::Restart,
    }
}

/// The name of the pod in the path, which is Podman's.
fn pod_path(uri: &Uri) -> Option<(Engine, ActionTarget, ResourceName)> {
    let name = super::path_segment(uri, 5)?;
    Some((Engine::Podman, ActionTarget::Pod, name))
}

fn container_target(uri: &Uri) -> Option<(Engine, ActionTarget, ResourceName)> {
    let (engine, name) = container_path(uri)?;
    Some((engine, ActionTarget::Container, name))
}

/// `POST` on the actions of a container or a pod.
macro_rules! action_handler {
    ($(#[$doc:meta])* $name:ident, $target:ident) => {
        $(#[$doc])*
        pub(super) async fn $name(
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
            let Some(target) = $target(&uri) else {
                return failure(ErrorCode::NotFound);
            };
            let action = action_of(body!(request, ContainerActionRequest).action);
            let on_panel = caller.on_panel_socket();
            act(&app, permit.actor(), &server, on_panel, target, action).await
        }
    };
}

action_handler!(
    /// `POST /v1/servers/{id}/containers/{engine}/{name}/actions`.
    act_on_container,
    container_target
);
action_handler!(
    /// `POST /v1/servers/{id}/pods/{name}/actions`.
    act_on_pod,
    pod_path
);

/// `DELETE` of a container or a pod, which needs sudo mode.
macro_rules! remove_handler {
    ($(#[$doc:meta])* $name:ident, $target:ident) => {
        $(#[$doc])*
        pub(super) async fn $name(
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
            let Some(target) = $target(&uri) else {
                return failure(ErrorCode::NotFound);
            };
            let on_panel = caller.on_panel_socket();
            let action = ContainerAction::Remove;
            act(&app, permit.actor(), &server, on_panel, target, action).await
        }
    };
}

remove_handler!(
    /// `DELETE /v1/servers/{id}/containers/{engine}/{name}`.
    remove_container,
    container_target
);
remove_handler!(
    /// `DELETE /v1/servers/{id}/pods/{name}`.
    remove_pod,
    pod_path
);

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_container_path_names_an_engine_and_a_safe_name() {
        let path = |tail: &str| {
            container_path(&format!("/v1/servers/1/containers/{tail}").parse().unwrap())
        };
        assert_eq!(
            path("docker/web_1.a-b"),
            Some((Engine::Docker, "web_1.a-b".parse().unwrap()))
        );
        for bad in [
            "app/web",
            "docker/-rm",
            "podman/a%20b",
            "docker/..",
            "docker",
        ] {
            assert_eq!(path(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_public_panel_never_acts_at_full() {
        assert_eq!(ceiling(true), ManagementLevel::Manage);
        assert_eq!(ceiling(false), ManagementLevel::Full);
    }

    #[test]
    fn log_lines_are_bounded() {
        assert_eq!(log_lines(None), Some(100));
        assert_eq!(log_lines(Some("lines=500")), Some(500));
        for bad in ["", "lines=", "lines=0", "lines=501", "lines=1&x=1", "n=1"] {
            assert_eq!(log_lines(Some(bad)), None, "{bad}");
        }
    }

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

    #[test]
    fn a_spec_is_parsed_into_typed_names() {
        let new = |extra: &str| -> NewServerContainer {
            let body = format!(
                r#"{{"engine": "docker", "name": "web",
                    "image": "docker.io/library/nginx:1.27"{extra}}}"#
            );
            serde_json::from_str(&body).unwrap()
        };
        assert!(container_spec(new("")).is_some());
        for bad in [
            r#", "pod": "p""#,
            r#", "restart": "sometimes""#,
            r#", "network": "-x""#,
            r#", "env": [{"name": "1A", "value": ""}]"#,
            r#", "ports": [{"host": 0, "container": 80}]"#,
            r#", "ports": [{"host": 1, "container": 80, "protocol": "sctp"}]"#,
            r#", "ports": [{"host": 1, "container": 80, "address": "localhost"}]"#,
        ] {
            assert!(container_spec(new(bad)).is_none(), "{bad}");
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[path = "server_management/http_tests.rs"]
mod http_tests;
