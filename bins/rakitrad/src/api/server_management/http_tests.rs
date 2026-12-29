//! The server management API from end to end, with a helper that is a
//! socket answering what each test says.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rakitra_api::ErrorCode;
use rakitra_core::{AppId, DeploymentId, RequestId, ServerId, ServerItemKind};
use rakitra_db::{Actor, ContainerItemsRecord, DeploymentKind, ServerRole};
use rakitra_ipc::helper::{
    AppUsage, HelperFailure, HelperRequest, HelperResponse, HostUsage, helper_limits,
};
use rakitra_ipc::{
    ContainerDetail, ContainerLogLine, ContainerUsage, Envelope, InventoryItem, RegistryHost,
    TerminalData, UnitInfo, receive, send,
};
use rakitra_runtime::HelperClient;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};

use super::super::session::tests::{Fixture, NOW, bearer, fixture_shaped};
use super::super::tests::assert_error;
use super::kept::keep_containers;
use crate::server::tests::{Answer, own_uid, settings};

/// What the fake helper answers, or `None` to never answer.
type Script = Box<dyn Fn(&HelperRequest) -> Option<HelperResponse> + Send + Sync>;

struct Rig {
    f: Fixture,
    auth: [(&'static str, String); 1],
    /// The id of the main server.
    main: String,
    asked: Arc<Mutex<Vec<HelperRequest>>>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_one(
    mut stream: UnixStream,
    script: Arc<Script>,
    asked: Arc<Mutex<Vec<HelperRequest>>>,
) {
    let request: Envelope<HelperRequest> = receive(&mut stream, helper_limits()).await.unwrap();
    asked.lock().unwrap().push(request.body().clone());
    match script(request.body()) {
        Some(answer) => {
            let reply = Envelope::new(request.id(), answer);
            send(&mut stream, &reply, helper_limits()).await.unwrap();
        }
        None => std::future::pending().await,
    }
}

async fn rig_with(script: Script) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("helper.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let task = tokio::spawn({
        let (asked, script) = (Arc::clone(&asked), Arc::new(script));
        async move {
            let mut held = tokio::task::JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                held.spawn(serve_one(stream, Arc::clone(&script), Arc::clone(&asked)));
            }
        }
    });
    let client = HelperClient::expecting_uid(socket, own_uid());
    let f = fixture_shaped(false, settings(), |app| app.with_helper(client)).await;
    let auth = [bearer(&f.signed_in("bearer").await)];
    let actor = Actor::new("owner", "socket").unwrap();
    let name = "main".parse().unwrap();
    let database = &f.app.database;
    let main = database
        .add_server(&actor, &name, ServerRole::Main)
        .await
        .unwrap()
        .id
        .to_string();
    Rig {
        f,
        auth,
        main,
        asked,
        task,
        _dir: dir,
    }
}

/// A helper that answers every request with `answer`.
async fn rig(answer: HelperResponse) -> Rig {
    rig_with(Box::new(move |_| Some(answer.clone()))).await
}

impl Rig {
    async fn on(&self, server: &str, method: &str, tail: &str, body: Option<&Value>) -> Answer {
        let target = format!("/v1/servers/{server}/{tail}");
        self.f.send(method, &target, &self.auth, body).await
    }

    async fn call(&self, method: &str, tail: &str, body: Option<&Value>) -> Answer {
        self.on(&self.main, method, tail, body).await
    }

    async fn get(&self, tail: &str) -> Answer {
        self.call("GET", tail, None).await
    }

    fn asked(&self) -> Vec<HelperRequest> {
        self.asked.lock().unwrap().clone()
    }

    async fn worker(&self) -> (ServerId, String) {
        let actor = Actor::new("owner", "socket").unwrap();
        let name = "edge-1".parse().unwrap();
        let database = &self.f.app.database;
        let server = database
            .add_server(&actor, &name, ServerRole::Worker)
            .await
            .unwrap();
        (server.id, server.id.to_string())
    }

    /// `action target` of each audit record whose action starts with
    /// `prefix`.
    async fn audited(&self, prefix: &str) -> Vec<String> {
        let events = self.f.app.database.audit_events(0, 1000).await.unwrap();
        events
            .into_iter()
            .filter(|event| event.action.starts_with(prefix) && event.action != "server.add")
            .map(|event| format!("{} {}", event.action, event.target.unwrap_or_default()))
            .collect()
    }
}

fn failed(reason: HelperFailure) -> HelperResponse {
    HelperResponse::Failed { reason }
}

fn created(request: &HelperRequest) -> HelperResponse {
    match request {
        HelperRequest::CreateContainer { .. } | HelperRequest::CreatePod { .. } => {
            HelperResponse::Created {
                id: "abc123".to_owned(),
            }
        }
        _ => HelperResponse::Done,
    }
}

#[tokio::test]
async fn what_the_helper_refuses_is_told_apart_from_what_fails() {
    let script: Script = Box::new(|request| match request {
        HelperRequest::Inventory { offset, .. } => Some(failed(match offset {
            0 => HelperFailure::LevelTooLow,
            1 => HelperFailure::NotFound,
            2 => HelperFailure::InUse,
            _ => HelperFailure::CommandFailed,
        })),
        _ => Some(HelperResponse::Pong),
    });
    let rig = rig_with(script).await;
    let at = |offset: u32| format!("inventory?source=docker&kind=images&offset={offset}");

    for (offset, code) in [
        (0, ErrorCode::Conflict),
        (1, ErrorCode::NotFound),
        (2, ErrorCode::Conflict),
        (3, ErrorCode::Unavailable),
    ] {
        assert_error(&rig.get(&at(offset)).await, code);
    }
}

#[tokio::test]
async fn an_answer_to_another_question_is_an_internal_error() {
    let rig = rig(HelperResponse::Pong).await;
    for tail in [
        "management",
        "inventory?source=docker&kind=containers",
        "containers/docker/web",
        "containers/docker/web/usage",
        "containers/docker/web/logs",
        "services",
        "services/nginx/logs",
        "registries",
        "usage",
    ] {
        assert_error(&rig.get(tail).await, ErrorCode::Internal);
    }
    let restart = json!({"action": "restart"});
    let actions = "containers/docker/web/actions";
    let acted = rig.call("POST", actions, Some(&restart)).await;
    assert_error(&acted, ErrorCode::Internal);
    let served = rig
        .call("POST", "services/nginx/actions", Some(&restart))
        .await;
    assert_error(&served, ErrorCode::Internal);
    let pruned = rig.call("POST", "volumes/docker/prune", None).await;
    assert_error(&pruned, ErrorCode::Internal);
    let pod = json!({"name": "web"});
    let made = rig.call("POST", "pods", Some(&pod)).await;
    assert_error(&made, ErrorCode::Internal);
    assert_eq!(rig.audited("server.pod").await.len(), 1);
}

#[tokio::test]
async fn a_server_that_is_not_there_and_a_worker_that_is_away_are_told_apart() {
    let rig = rig(HelperResponse::Done).await;
    let (_, worker) = rig.worker().await;
    let unknown = ServerId::generate().to_string();
    let restart = json!({"action": "restart"});
    let volume = json!({"name": "data"});

    for (method, tail, body) in [
        ("GET", "management", None),
        ("GET", "services", None),
        ("GET", "registries", None),
        ("GET", "usage", None),
        ("GET", "secrets", None),
        ("GET", "configs/app", None),
        ("POST", "services/nginx/actions", Some(&restart)),
        ("POST", "containers/docker/web/actions", Some(&restart)),
        ("DELETE", "containers/docker/web", None),
        ("POST", "volumes/docker/create", Some(&volume)),
        ("POST", "volumes/docker/prune", None),
        ("POST", "images/docker/prune", None),
        ("PUT", "registries/ghcr.io", None),
        ("DELETE", "registries/ghcr.io", None),
    ] {
        let answer = rig.on(&unknown, method, tail, body).await;
        assert_error(&answer, ErrorCode::NotFound);
    }
    for tail in ["management", "usage", "registries"] {
        let answer = rig.on(&worker, "GET", tail, None).await;
        assert_error(&answer, ErrorCode::Unavailable);
    }
    assert!(rig.asked().is_empty(), "main's helper is not a worker's");
}

#[tokio::test]
async fn the_level_is_read_and_lowered() {
    let rig = rig(HelperResponse::ServerManagement {
        level: rakitra_core::ManagementLevel::Full,
        full_until: Some(100),
    })
    .await;
    let read = rig.get("management").await;
    let lower = json!({"level": "view"});
    let lowered = rig.call("PUT", "management", Some(&lower)).await;

    assert_eq!(read.status, 200, "{read:?}");
    assert_eq!(read.json()["level"], "full");
    assert_eq!(read.json()["full_until_unix_ms"], 100_000);
    assert_eq!(lowered.status, 200, "{lowered:?}");
    assert_eq!(
        rig.audited("server.management").await,
        ["server.management main view"]
    );
}

#[tokio::test]
async fn a_level_that_is_refused_is_on_record_too() {
    let rig = rig(failed(HelperFailure::LevelTooLow)).await;
    let body = json!({"level": "off"});
    let refused = rig.call("PUT", "management", Some(&body)).await;
    let (_, worker) = rig.worker().await;
    let away = rig.on(&worker, "PUT", "management", Some(&body)).await;

    assert_error(&refused, ErrorCode::Conflict);
    assert_error(&away, ErrorCode::Unavailable);
    assert_eq!(
        rig.audited("server.management").await,
        ["server.management.refused main off"]
    );
}

#[tokio::test]
async fn every_kind_of_the_inventory_is_listed() {
    let text = |word: &str| word.to_owned();
    let rig = rig(HelperResponse::Inventory {
        items: vec![
            InventoryItem::Container {
                id: text("1"),
                name: text("web"),
                image: text("nginx"),
                state: text("running"),
                status: text("Up"),
                ports: text("80/tcp"),
                rakitra: false,
            },
            InventoryItem::Pod {
                id: text("2"),
                name: text("pod"),
                status: text("Running"),
                containers: 2,
            },
            InventoryItem::Image {
                id: text("3"),
                name: text("nginx:1"),
                size: text("10MB"),
            },
            InventoryItem::Volume {
                name: text("data"),
                driver: text("local"),
                rakitra: true,
            },
            InventoryItem::Network {
                id: text("4"),
                name: text("front"),
                driver: text("bridge"),
                rakitra: false,
            },
            InventoryItem::DiskUse {
                kind: text("Images"),
                total: 2,
                active: 1,
                size: text("10MB"),
                reclaimable: text("5MB"),
            },
        ],
        next: Some(6),
    })
    .await;

    for query in [
        "source=docker&kind=containers",
        "source=podman&kind=pods",
        "source=podman&kind=volumes",
        "source=docker&kind=networks",
        "source=docker&kind=disk_use",
        "source=app&app=web&kind=images",
    ] {
        let found = rig.get(&format!("inventory?{query}")).await;
        assert_eq!(found.status, 200, "{query}: {found:?}");
        assert_eq!(found.json()["items"].as_array().unwrap().len(), 6);
        assert_eq!(found.json()["next"], 6);
    }
    assert_error(&rig.get("inventory").await, ErrorCode::BadRequest);
}

#[tokio::test]
async fn one_container_is_shown_with_its_use_and_logs() {
    let script: Script = Box::new(|request| {
        Some(match request {
            HelperRequest::InspectContainer { .. } => HelperResponse::Inspected {
                container: Box::new(ContainerDetail {
                    id: "1".to_owned(),
                    name: "web".to_owned(),
                    image: "nginx".to_owned(),
                    state: "running".to_owned(),
                    created: "today".to_owned(),
                    restart_policy: "no".to_owned(),
                    ports: vec![],
                    mounts: vec![],
                    networks: vec![],
                    env_names: vec!["A".to_owned()],
                    host_access: vec![],
                    rakitra: false,
                }),
            },
            HelperRequest::ContainerUsage { .. } => HelperResponse::Usage {
                usage: ContainerUsage {
                    cpu: "1%".to_owned(),
                    memory: "1MiB / 1GiB".to_owned(),
                    memory_percent: "0.1%".to_owned(),
                    network: "0B".to_owned(),
                    disk: "0B".to_owned(),
                    processes: "1".to_owned(),
                },
            },
            _ => HelperResponse::ContainerLog {
                lines: vec![ContainerLogLine {
                    time: 7,
                    message: "ready".to_owned(),
                }],
            },
        })
    });
    let rig = rig_with(script).await;

    let shown = rig.get("containers/docker/web").await;
    let used = rig.get("containers/podman/web/usage").await;
    let logged = rig.get("containers/docker/web/logs?lines=5").await;
    let served = rig.get("services/nginx/logs").await;
    let bad = rig.get("containers/docker/web/logs?lines=0").await;
    let bad_service = rig.get("services/nginx/logs?tail=1").await;
    let engine = rig.get("containers/app/web").await;
    let unit = rig.get("services/-x/logs").await;

    assert_eq!(shown.json()["env_names"][0], "A", "{shown:?}");
    assert_eq!(used.json()["processes"], "1", "{used:?}");
    assert_eq!(
        logged.json()["entries"][0]["message"],
        "ready",
        "{logged:?}"
    );
    assert_eq!(served.json()["entries"][0]["time_unix_us"], 7, "{served:?}");
    assert_error(&bad, ErrorCode::BadRequest);
    assert_error(&bad_service, ErrorCode::BadRequest);
    assert_error(&engine, ErrorCode::NotFound);
    assert_error(&unit, ErrorCode::NotFound);
}

#[tokio::test]
async fn actions_on_containers_and_pods_are_carried_out_and_recorded() {
    let script: Script = Box::new(|request| {
        Some(match request {
            HelperRequest::ContainerAction { name, .. } if name.as_str() == "gone" => {
                failed(HelperFailure::NotFound)
            }
            HelperRequest::ContainerAction { name, .. } if name.as_str() == "broken" => {
                failed(HelperFailure::Io)
            }
            _ => HelperResponse::Done,
        })
    });
    let rig = rig_with(script).await;
    let body = |action: &str| json!({ "action": action });

    for action in ["start", "stop", "restart"] {
        let tail = "containers/docker/web/actions";
        let done = rig.call("POST", tail, Some(&body(action))).await;
        assert_eq!(done.status, 204, "{done:?}");
    }
    let pod = rig
        .call("POST", "pods/front/actions", Some(&body("stop")))
        .await;
    let removed = rig.call("DELETE", "containers/docker/web", None).await;
    let removed_pod = rig.call("DELETE", "pods/front", None).await;
    let gone = rig.call("DELETE", "containers/docker/gone", None).await;
    let broken = rig.call("DELETE", "containers/docker/broken", None).await;
    let no_container = rig
        .call("POST", "containers/app/web/actions", Some(&body("stop")))
        .await;
    let no_pod = rig
        .call("POST", "pods/-x/actions", Some(&body("stop")))
        .await;
    let no_removal = rig.call("DELETE", "containers/app/web", None).await;
    let no_pod_removal = rig.call("DELETE", "pods/-x", None).await;

    assert_eq!(
        [pod.status, removed.status, removed_pod.status],
        [204, 204, 204]
    );
    assert_error(&gone, ErrorCode::NotFound);
    assert_error(&broken, ErrorCode::Unavailable);
    for answer in [no_container, no_pod, no_removal, no_pod_removal] {
        assert_error(&answer, ErrorCode::NotFound);
    }
    let records = rig.audited("server.").await;
    for expected in [
        "server.container.start main docker web done",
        "server.pod.stop main podman front done",
        "server.pod.remove main podman front done",
        "server.container.remove main docker gone refused",
        "server.container.remove main docker broken failed",
    ] {
        assert!(
            records.iter().any(|record| record == expected),
            "{records:?}"
        );
    }
}

#[tokio::test]
async fn containers_and_pods_are_created_from_what_is_asked() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    let container = json!({
        "engine": "podman",
        "name": "web",
        "image": "docker.io/library/nginx:1",
        "args": ["-g"],
        "env": [{"name": "A", "value": "1"}],
        "ports": [
            {"address": "127.0.0.1", "host": 8080, "container": 80},
            {"host": 5353, "container": 53, "protocol": "udp"},
        ],
        "volumes": [{"source": "data", "target": "/data", "read_only": true}],
        "restart": "unless_stopped",
    });
    let pod = json!({"name": "front", "ports": [{"host": 8081, "container": 80}]});

    let made = rig.call("POST", "containers", Some(&container)).await;
    let made_pod = rig.call("POST", "pods", Some(&pod)).await;

    assert_eq!(made.status, 201, "{made:?}");
    assert_eq!(made.json()["id"], "abc123");
    assert_eq!(made_pod.status, 201, "{made_pod:?}");
    assert_eq!(
        rig.audited("server.").await,
        [
            "server.container.create main podman web done",
            "server.pod.create main podman front done",
        ]
    );
}

#[tokio::test]
async fn a_container_or_pod_that_cannot_be_is_refused_before_the_helper() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    let container = |key: &str, value: Value| {
        let mut body = json!({
            "engine": "docker",
            "name": "web",
            "image": "docker.io/library/nginx:1",
        });
        body[key] = value;
        body
    };

    for bad in [
        container("engine", json!("lxc")),
        container("restart", json!("sometimes")),
        container("name", json!("-rm")),
        container("pod", json!("front")),
        container("env", json!([{"name": "a b", "value": "1"}])),
        container("ports", json!([{"host": 0, "container": 80}])),
        container(
            "ports",
            json!([{"host": 1, "container": 80, "protocol": "x"}]),
        ),
        container(
            "ports",
            json!([{"address": "x", "host": 1, "container": 80}]),
        ),
        container("secrets", json!(["a b"])),
        container("network", json!("-x")),
    ] {
        let answer = rig.call("POST", "containers", Some(&bad)).await;
        assert_eq!(answer.status, 400, "{bad}: {answer:?}");
    }
    let pod = json!({"name": "-x"});
    let refused = rig.call("POST", "pods", Some(&pod)).await;
    assert_error(&refused, ErrorCode::BadRequest);
    assert_eq!(rig.asked().len(), 0);
}

#[tokio::test]
async fn secrets_and_configs_are_kept_and_a_secret_is_never_answered() {
    let rig = rig(HelperResponse::Done).await;
    let value = json!({"value": "s3cret"});

    let set = rig.call("PUT", "secrets/token", Some(&value)).await;
    let config = rig.call("PUT", "configs/app", Some(&value)).await;
    let listed = rig.get("secrets").await;
    let configs = rig.get("configs").await;
    let shown = rig.get("configs/app").await;
    let no_secret = rig.get("secrets/token").await;
    let unknown = rig.get("configs/none").await;
    let removed = rig.call("DELETE", "secrets/token", None).await;
    let again = rig.call("DELETE", "secrets/token", None).await;
    let removed_config = rig.call("DELETE", "configs/app", None).await;
    let bad = rig.call("PUT", "secrets/-x", Some(&value)).await;
    let bad_removal = rig.call("DELETE", "configs/-x", None).await;

    assert_eq!([set.status, config.status], [204, 204], "{set:?}");
    assert_eq!(listed.json()["items"][0]["name"], "token", "{listed:?}");
    assert!(!listed.json().to_string().contains("s3cret"));
    assert_eq!(configs.json()["items"][0]["name"], "app");
    assert_eq!(shown.json()["value"], "s3cret", "{shown:?}");
    assert_eq!(no_secret.status, 405, "{no_secret:?}");
    assert_error(&unknown, ErrorCode::NotFound);
    assert_eq!([removed.status, removed_config.status], [204, 204]);
    assert_error(&again, ErrorCode::NotFound);
    assert_error(&bad, ErrorCode::NotFound);
    assert_error(&bad_removal, ErrorCode::NotFound);
}

/// A container that reads a secret and a config and restarts.
fn reading() -> Value {
    json!({
        "engine": "docker",
        "name": "web",
        "image": "docker.io/library/nginx:1",
        "secrets": ["token"],
        "configs": ["app"],
        "restart": "always",
    })
}

async fn keep_items(rig: &Rig) {
    let value = json!({"value": "s3cret"});
    for tail in ["secrets/token", "configs/app"] {
        let set = rig.call("PUT", tail, Some(&value)).await;
        assert_eq!(set.status, 204, "{set:?}");
    }
}

/// Runs the loop that puts files back until `enough` of what was asked.
async fn keep_until(rig: &Rig, enough: impl Fn(&[HelperRequest]) -> bool) {
    let kept = tokio::spawn(keep_containers(rig.f.app.clone()));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !enough(&rig.asked()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    kept.abort();
}

fn writes(asked: &[HelperRequest]) -> usize {
    asked
        .iter()
        .filter(|request| matches!(request, HelperRequest::WriteContainerItem { .. }))
        .count()
}

#[tokio::test]
async fn the_files_of_a_container_are_written_again_when_they_are_needed() {
    let script: Script = Box::new(|request| match request {
        HelperRequest::ContainerItems { .. } => Some(HelperResponse::ItemsPresent { all: false }),
        other => Some(created(other)),
    });
    let rig = rig_with(script).await;
    keep_items(&rig).await;

    let made = rig.call("POST", "containers", Some(&reading())).await;
    let after_create = writes(&rig.asked());
    let restart = json!({"action": "restart"});
    let actions = "containers/docker/web/actions";
    // The other engine's container of the same name uses nothing of this.
    let other = "containers/podman/web/actions";
    rig.call("POST", other, Some(&restart)).await;
    let after_other = writes(&rig.asked());
    let restarted = rig.call("POST", actions, Some(&restart)).await;
    let after_restart = writes(&rig.asked());
    keep_until(&rig, |asked| {
        asked.iter().any(|request| {
            matches!(request, HelperRequest::ContainerAction { action, .. }
                if *action == rakitra_ipc::ContainerAction::Start)
        })
    })
    .await;

    assert_eq!(made.status, 201, "{made:?}");
    assert_eq!(restarted.status, 204, "{restarted:?}");
    assert_eq!((after_create, after_other, after_restart), (2, 2, 4));
    assert_eq!(writes(&rig.asked()), 6);
    let stop = json!({"action": "stop"});
    let stopped = rig.call("POST", actions, Some(&stop)).await;
    let records = rig.f.app.database.container_items().await.unwrap();
    assert_eq!(stopped.status, 204);
    assert!(records[0].stopped);
    let removed = rig.call("DELETE", "containers/docker/web", None).await;
    let records = rig.f.app.database.container_items().await.unwrap();
    assert_eq!(removed.status, 204);
    assert_eq!(records.len(), 0);
}

#[tokio::test]
async fn only_a_container_meant_to_run_is_started_after_a_reboot() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    keep_items(&rig).await;

    for (name, restart) in [
        ("never", "no"),
        ("job", "on_failure"),
        ("always", "always"),
        ("service", "unless_stopped"),
    ] {
        let mut body = reading();
        body["name"] = json!(name);
        body["restart"] = json!(restart);
        let made = rig.call("POST", "containers", Some(&body)).await;
        assert_eq!(made.status, 201, "{made:?}");
    }

    let records = rig.f.app.database.container_items().await.unwrap();
    let mut started: Vec<&str> = records
        .iter()
        .filter(|record| record.restarts)
        .map(|record| record.container.as_str())
        .collect();
    started.sort_unstable();
    assert_eq!(started, ["always", "service"]);
}

#[tokio::test]
async fn the_record_of_a_container_that_is_gone_is_forgotten() {
    let script: Script = Box::new(|request| match request {
        HelperRequest::ContainerItems { .. } => Some(failed(HelperFailure::NotFound)),
        other => Some(created(other)),
    });
    let rig = rig_with(script).await;
    keep_items(&rig).await;
    let made = rig.call("POST", "containers", Some(&reading())).await;

    let kept = tokio::spawn(keep_containers(rig.f.app.clone()));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !rig
            .f
            .app
            .database
            .container_items()
            .await
            .unwrap()
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    kept.abort();

    assert_eq!(made.status, 201, "{made:?}");
    assert_eq!(writes(&rig.asked()), 2);
}

#[tokio::test]
async fn a_secret_that_does_not_exist_stops_the_creation() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    let made = rig.call("POST", "containers", Some(&reading())).await;
    assert_error(&made, ErrorCode::NotFound);
    assert_eq!(rig.asked().len(), 0);
}

#[tokio::test]
async fn a_worker_is_sent_its_secrets_sealed_to_its_key() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    let (id, worker) = rig.worker().await;
    let value = json!({"value": "s3cret"});
    for tail in ["secrets/token", "configs/app"] {
        let set = rig.on(&worker, "PUT", tail, Some(&value)).await;
        assert_eq!(set.status, 204, "{set:?}");
    }
    let without_key = rig
        .on(&worker, "POST", "containers", Some(&reading()))
        .await;
    let actor = Actor::new("owner", "socket").unwrap();
    let database = &rig.f.app.database;
    database
        .set_join_token(&actor, id, [1; 32], NOW)
        .await
        .unwrap();
    let key = rakitra_crypto::WorkerSecretKey::generate()
        .unwrap()
        .public()
        .unwrap();
    database
        .redeem_join_token(&actor, [1; 32], &"0".repeat(32), NOW, *key.as_bytes())
        .await
        .unwrap();
    let with_key = rig
        .on(&worker, "POST", "containers", Some(&reading()))
        .await;

    assert_error(&without_key, ErrorCode::Unavailable);
    assert_error(&with_key, ErrorCode::Unavailable);
}

fn compose(text: &str) -> Value {
    json!({"engine": "docker", "name": "shop", "compose": text})
}

const SHOP: &str = "services:
  web:
    image: docker.io/library/nginx:1
    ports: [\"8080:80\"]
    volumes: [\"data:/data\"]
    restart: always
    environment:
      A: \"1\"
  db:
    image: docker.io/library/postgres:17
    command: [\"-p\", \"5432\"]
    secrets: [token]
volumes:
  data:
secrets:
  token:
    external: true
";

#[tokio::test]
async fn a_stack_is_made_as_one_network_and_its_containers() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    keep_items(&rig).await;

    let made = rig.call("POST", "stacks", Some(&compose(SHOP))).await;

    assert_eq!(made.status, 201, "{made:?}");
    assert_eq!(made.json()["network"], "shop");
    assert_eq!(made.json()["containers"].as_array().unwrap().len(), 2);
    assert!(matches!(
        rig.asked().first(),
        Some(HelperRequest::CreateNetwork { .. })
    ));
    assert_eq!(rig.audited("server.stack").await.len(), 1);
}

#[tokio::test]
async fn a_stack_that_cannot_be_made_whole_is_taken_back() {
    let script: Script = Box::new(|request| match request {
        HelperRequest::CreateContainer { spec, .. } if spec.name.as_str() == "shop-db" => {
            Some(failed(HelperFailure::ReachesHost))
        }
        HelperRequest::RemoveNetwork { .. } => Some(failed(HelperFailure::Io)),
        HelperRequest::ContainerAction { .. } => Some(HelperResponse::Pong),
        other => Some(created(other)),
    });
    let rig = rig_with(script).await;
    keep_items(&rig).await;

    let made = rig.call("POST", "stacks", Some(&compose(SHOP))).await;

    assert_error(&made, ErrorCode::Conflict);
    let taken: Vec<_> = rig
        .asked()
        .into_iter()
        .filter(|request| {
            matches!(
                request,
                HelperRequest::ContainerAction { .. } | HelperRequest::RemoveNetwork { .. }
            )
        })
        .collect();
    assert_eq!(taken.len(), 3, "stop, remove, network: {taken:?}");
}

#[tokio::test]
async fn a_stack_that_cannot_be_is_refused() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    let one = "services:\n  web:\n    image: docker.io/library/nginx:1\n";

    for (engine, name, text) in [
        ("docker", "rakitra-x", one),
        ("docker", "a b", one),
        ("lxc", "shop", one),
        ("docker", "shop", "services: 1"),
        ("docker", "shop", "services: {}"),
    ] {
        let body = json!({"engine": engine, "name": name, "compose": text});
        let answer = rig.call("POST", "stacks", Some(&body)).await;
        assert_eq!(answer.status, 400, "{name} {text}: {answer:?}");
    }
    assert_eq!(rig.asked().len(), 0);
}

#[tokio::test]
async fn services_are_listed_and_controlled() {
    let script: Script = Box::new(|request| {
        Some(match request {
            HelperRequest::ListServices { .. } => HelperResponse::Services {
                services: vec![UnitInfo {
                    name: "nginx".to_owned(),
                    state: "active".to_owned(),
                    boot: "enabled".to_owned(),
                    protected: false,
                }],
                next: None,
            },
            _ => HelperResponse::Done,
        })
    });
    let rig = rig_with(script).await;

    let listed = rig.get("services?offset=0").await;
    let bad = rig.get("services?from=1").await;
    for action in ["start", "stop", "restart", "enable", "disable"] {
        let body = json!({ "action": action });
        let done = rig
            .call("POST", "services/nginx/actions", Some(&body))
            .await;
        assert_eq!(done.status, 204, "{done:?}");
    }
    let body = json!({"action": "stop"});
    let no_unit = rig.call("POST", "services/-x/actions", Some(&body)).await;

    assert_eq!(listed.json()["services"][0]["name"], "nginx", "{listed:?}");
    assert_error(&bad, ErrorCode::BadRequest);
    assert_error(&no_unit, ErrorCode::NotFound);
    assert_eq!(rig.audited("server.service").await.len(), 5);
}

#[tokio::test]
async fn images_volumes_networks_and_registries_are_changed_and_recorded() {
    let rig = rig(HelperResponse::Done).await;
    let image = json!({"image": "docker.io/library/nginx:1"});
    let tag = json!({
        "source": "docker.io/library/nginx:1",
        "target": "ghcr.io/acme/web:2",
    });
    let build = json!({
        "url": "https://example.com/app.git",
        "branch": "main",
        "tag": "ghcr.io/acme/web:2",
    });
    let name = json!({"name": "data"});
    let network = json!({"name": "front", "internal": true});
    let login = json!({"username": "ci", "password": "s3cret"});

    for (method, tail, body) in [
        ("POST", "images/docker/pull", Some(&image)),
        ("POST", "images/podman/push", Some(&image)),
        ("POST", "images/docker/remove", Some(&image)),
        ("POST", "images/docker/tag", Some(&tag)),
        ("POST", "images/docker/build", Some(&build)),
        ("POST", "images/docker/prune", None),
        ("POST", "volumes/docker/create", Some(&name)),
        ("POST", "volumes/docker/remove", Some(&name)),
        ("POST", "volumes/podman/prune", None),
        ("POST", "networks/docker/create", Some(&network)),
        ("POST", "networks/docker/remove", Some(&name)),
        ("POST", "networks/docker/prune", None),
        ("PUT", "registries/ghcr.io", Some(&login)),
        ("DELETE", "registries/ghcr.io", None),
    ] {
        let done = rig.call(method, tail, body).await;
        assert_eq!(done.status, 204, "{method} {tail}: {done:?}");
    }
    let records = rig.audited("server.").await;
    assert_eq!(records.len(), 14, "{records:?}");
    assert!(!records.concat().contains("s3cret"));
}

#[tokio::test]
async fn a_change_of_an_engine_that_cannot_be_is_refused() {
    let rig = rig(HelperResponse::Done).await;
    let image = json!({"image": "a b"});
    let tag = json!({"source": "a b", "target": "a b"});
    let build = json!({"url": "file:///etc", "tag": "a"});
    let name = json!({"name": "-x"});
    let good = json!({"name": "data"});
    let login = json!({"username": "a b\n", "password": ""});

    for (tail, body) in [
        ("images/docker/pull", &image),
        ("images/docker/tag", &tag),
        ("images/docker/build", &build),
        ("volumes/docker/create", &name),
    ] {
        let answer = rig.call("POST", tail, Some(body)).await;
        assert_error(&answer, ErrorCode::BadRequest);
    }
    let login = rig.call("PUT", "registries/ghcr.io", Some(&login)).await;
    assert_error(&login, ErrorCode::BadRequest);
    for (method, tail, body) in [
        ("POST", "images/lxc/pull", Some(&image)),
        ("POST", "images/lxc/prune", None),
        ("POST", "volumes/lxc/create", Some(&good)),
        ("POST", "volumes/lxc/prune", None),
        ("PUT", "registries/a%20b", None),
        ("DELETE", "registries/a%20b", None),
    ] {
        let answer = rig.call(method, tail, body).await;
        assert_error(&answer, ErrorCode::NotFound);
    }
    assert_eq!(rig.asked().len(), 0);
}

#[tokio::test]
async fn a_change_that_is_refused_or_fails_is_recorded_so() {
    let script: Script = Box::new(|request| {
        Some(failed(match request {
            HelperRequest::PruneVolumes { .. } => HelperFailure::InUse,
            _ => HelperFailure::TimedOut,
        }))
    });
    let rig = rig_with(script).await;
    let refused = rig.call("POST", "volumes/docker/prune", None).await;
    let broken = rig.call("POST", "networks/docker/prune", None).await;
    let body = json!({"action": "stop"});
    let service = rig
        .call("POST", "services/nginx/actions", Some(&body))
        .await;

    assert_error(&refused, ErrorCode::Conflict);
    assert_error(&broken, ErrorCode::Unavailable);
    assert_error(&service, ErrorCode::Unavailable);
    assert_eq!(
        rig.audited("server.").await,
        [
            "server.volume.prune main docker refused",
            "server.network.prune main docker failed",
            "server.service.stop main nginx failed",
        ]
    );
}

#[tokio::test]
async fn the_use_of_a_server_is_read() {
    let rig = rig(HelperResponse::HostUsage {
        host: HostUsage {
            cpus: 2,
            load_milli: [1, 2, 3],
            memory_total: 100,
            memory_available: 50,
            disk_total: 10,
            disk_free: 5,
            uptime_secs: 9,
        },
    })
    .await;
    let used = rig.get("usage").await;
    assert_eq!(used.status, 200, "{used:?}");
    assert_eq!(used.json()["load_15m_milli"], 3);
}

/// A project, an environment and the app `web` on the main server, made
/// over the API; the app's id and a deployment of it.
async fn web(rig: &Rig) -> (String, String) {
    let made = async |path: &str, body: Value| {
        let answer = rig.f.send("POST", path, &rig.auth, Some(&body)).await;
        assert_eq!(answer.status, 201, "{answer:?}");
        answer.json()["id"].as_str().unwrap().to_owned()
    };
    let project = made("/v1/projects", json!({"name": "shop"})).await;
    let path = format!("/v1/projects/{project}/environments");
    let environment = made(&path, json!({"name": "production"})).await;
    let path = format!("/v1/environments/{environment}/apps");
    let app = made(&path, json!({"name": "web"})).await;
    let actor = Actor::new("owner", "socket").unwrap();
    let deployment = rig
        .f
        .app
        .database
        .queue_deployment(&actor, app.parse().unwrap(), DeploymentKind::Upload, None)
        .await
        .unwrap()
        .id
        .to_string();
    (app, deployment)
}

impl Rig {
    async fn read(&self, path: &str) -> Answer {
        self.f.send("GET", path, &self.auth, None).await
    }
}

fn measured(request: &HelperRequest) -> HelperResponse {
    match request {
        HelperRequest::AppUsage { .. } => HelperResponse::AppUsage {
            usage: Some(AppUsage {
                instances: 2,
                memory_bytes: 300,
                cpu_usec: 400,
            }),
        },
        HelperRequest::ReadBuildLog { offset, .. } => HelperResponse::BuildLog {
            text: "built".to_owned(),
            next: offset.saturating_add(5),
        },
        _ => HelperResponse::Pong,
    }
}

#[tokio::test]
async fn the_use_of_an_app_and_what_its_build_prints_are_read() {
    let rig = rig_with(Box::new(|request| Some(measured(request)))).await;
    let (app, deployment) = web(&rig).await;

    let used = rig.read(&format!("/v1/apps/{app}/usage")).await;
    let path = format!("/v1/deployments/{deployment}/build-log");
    let log = rig.read(&format!("{path}?offset=7")).await;
    let bad = rig.read(&format!("{path}?offset=x")).await;

    assert_eq!(used.status, 200, "{used:?}");
    assert_eq!(used.json()["memory_bytes"], 300);
    assert_eq!(used.json()["measured"], true);
    assert_eq!(log.status, 200, "{log:?}");
    assert_eq!(log.json()["next"], 12);
    assert_eq!(log.json()["finished"], false);
    assert_error(&bad, ErrorCode::BadRequest);
}

#[tokio::test]
async fn the_use_of_what_does_not_exist_or_cannot_be_asked_is_refused() {
    // One rig at a time: a fixture holds the tests' turn while it lives.
    for (answer, code) in [
        (HelperResponse::Pong, ErrorCode::Internal),
        (failed(HelperFailure::CommandFailed), ErrorCode::Unavailable),
    ] {
        let rig = rig(answer).await;
        let (app, deployment) = web(&rig).await;

        for path in [
            format!("/v1/apps/{app}/usage"),
            format!("/v1/deployments/{deployment}/build-log"),
        ] {
            assert_error(&rig.read(&path).await, code);
        }
        for path in [
            format!("/v1/apps/{}/usage", AppId::generate()),
            format!("/v1/deployments/{}/build-log", DeploymentId::generate()),
            format!("/v1/servers/{}/usage", ServerId::generate()),
        ] {
            assert_error(&rig.read(&path).await, ErrorCode::NotFound);
        }
    }
}

#[tokio::test]
async fn a_database_call_that_fails_never_reports_a_use() {
    let rig = rig_with(Box::new(|request| Some(measured(request)))).await;
    let (app, deployment) = web(&rig).await;

    for path in [
        format!("/v1/apps/{app}/usage"),
        format!("/v1/deployments/{deployment}/build-log"),
    ] {
        let mut walked = false;
        for n in 0..40 {
            rig.f.app.database.fail_call(n);

            let answer = rig.read(&path).await;

            if rig.f.app.database.calls_made() <= n {
                assert_eq!(answer.status, 200, "{n}: {answer:?}");
                walked = true;
                break;
            }
            assert_ne!(answer.status, 200, "{n}: {answer:?}");
        }
        assert!(walked, "{path}");
    }
}

/// Opens the terminal of `web` and returns the stream after the answer's
/// head.
async fn open_terminal(rig: &Rig) -> (u16, UnixStream) {
    let mut stream = UnixStream::connect(&rig.f.running.path).await.unwrap();
    let head = format!(
        "GET /v1/servers/{}/containers/docker/web/terminal?rows=24&cols=80 HTTP/1.1\r\n\
         Host: rakitra\r\n{}: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        rig.main, rig.auth[0].0, rig.auth[0].1
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") {
        answer.push(stream.read_u8().await.unwrap());
    }
    let status = std::str::from_utf8(&answer[9..12])
        .unwrap()
        .parse()
        .unwrap();
    (status, stream)
}

/// The opcode and payload of the server's next frame.
async fn frame(stream: &mut UnixStream) -> (u8, Vec<u8>) {
    let read = async {
        let opcode = stream.read_u8().await.unwrap() & 0x0f;
        let len = usize::from(stream.read_u8().await.unwrap());
        assert!(len < 126, "a short frame");
        let mut payload = vec![0; len];
        stream.read_exact(&mut payload).await.unwrap();
        (opcode, payload)
    };
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .unwrap()
}

/// Sends a short frame masked with zeros, which leaves the payload as is.
async fn typed(stream: &mut UnixStream, opcode: u8, payload: &[u8]) {
    let len = u8::try_from(payload.len()).unwrap();
    let mut raw = vec![0x80 | opcode, 0x80 | len, 0, 0, 0, 0];
    raw.extend_from_slice(payload);
    stream.write_all(&raw).await.unwrap();
}

fn output(bytes: &[u8], closed: bool) -> HelperResponse {
    HelperResponse::TerminalOutput {
        data: TerminalData::new(bytes.to_vec()).unwrap(),
        closed,
    }
}

#[tokio::test]
async fn a_terminal_carries_what_is_printed_until_it_ends() {
    let session = RequestId::generate();
    let script: Script = Box::new(move |request| {
        Some(match request {
            HelperRequest::OpenTerminal { .. } => HelperResponse::Terminal { session },
            HelperRequest::ReadTerminal { .. } => output(b"hello", true),
            _ => HelperResponse::Done,
        })
    });
    let rig = rig_with(script).await;

    let (status, mut stream) = open_terminal(&rig).await;
    let printed = frame(&mut stream).await;
    let (opcode, close) = frame(&mut stream).await;

    assert_eq!(status, 101);
    assert_eq!(printed, (2, b"hello".to_vec()));
    assert_eq!((opcode, &close[2..]), (8, &b"the terminal ended"[..]));
    assert!(matches!(
        rig.asked().last(),
        Some(HelperRequest::CloseTerminal { .. })
    ));
    assert_eq!(
        rig.audited("server.container.terminal").await,
        ["server.container.terminal main docker web done"]
    );
}

#[tokio::test]
async fn what_is_typed_and_the_new_size_reach_the_terminal() {
    let session = RequestId::generate();
    let script: Script = Box::new(move |request| match request {
        HelperRequest::OpenTerminal { .. } => Some(HelperResponse::Terminal { session }),
        // Nothing is ever printed.
        HelperRequest::ReadTerminal { .. } => None,
        _ => Some(HelperResponse::Done),
    });
    let rig = rig_with(script).await;
    let (_, mut stream) = open_terminal(&rig).await;

    typed(&mut stream, 2, b"ls\n").await;
    typed(&mut stream, 1, br#"{"rows":30,"cols":100}"#).await;
    let written = |asked: &[HelperRequest]| {
        asked
            .iter()
            .filter(|request| matches!(request, HelperRequest::WriteTerminal { .. }))
            .count()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while written(&rig.asked()) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    typed(&mut stream, 1, b"nonsense").await;
    let (opcode, close) = frame(&mut stream).await;

    assert_eq!((opcode, &close[2..]), (8, &b"closed by the client"[..]));
}

#[tokio::test]
async fn a_terminal_says_why_it_ended() {
    for (answer, said) in [
        (
            failed(HelperFailure::LevelTooLow),
            "the server no longer allows this terminal",
        ),
        (failed(HelperFailure::NotFound), "the terminal ended"),
        (failed(HelperFailure::Io), "the server cannot be reached"),
        (HelperResponse::Pong, "the terminal failed"),
    ] {
        let session = RequestId::generate();
        let script: Script = Box::new(move |request| {
            Some(match request {
                HelperRequest::OpenTerminal { .. } => HelperResponse::Terminal { session },
                HelperRequest::ReadTerminal { .. } => answer.clone(),
                _ => failed(HelperFailure::NotFound),
            })
        });
        let rig = rig_with(script).await;
        let (_, mut stream) = open_terminal(&rig).await;
        let (_, close) = frame(&mut stream).await;
        assert_eq!(&close[2..], said.as_bytes());
    }
}

#[tokio::test]
async fn a_terminal_that_cannot_be_opened_is_refused_and_recorded() {
    let rig = rig(failed(HelperFailure::LevelTooLow)).await;
    let (refused, _) = open_terminal(&rig).await;
    let plain = rig.get("containers/docker/web/terminal").await;
    let engine = rig.get("containers/app/web/terminal").await;

    assert_eq!(refused, 409);
    assert_error(&plain, ErrorCode::BadRequest);
    assert_error(&engine, ErrorCode::NotFound);
    assert_eq!(
        rig.audited("server.container.terminal").await,
        ["server.container.terminal main docker web refused"]
    );
}

#[tokio::test]
async fn a_registry_list_names_each_login() {
    let rig = rig(HelperResponse::Registries {
        registries: vec![RegistryHost::try_from("ghcr.io".to_owned()).unwrap()],
    })
    .await;
    let found = rig.get("registries").await;
    assert_eq!(found.json()["registries"], json!(["ghcr.io"]), "{found:?}");
}

/// Every restart policy, a UDP port on one address and an alias.
const POLICIES: &str = "services:
  a:
    image: docker.io/library/nginx:1
    ports: [\"127.0.0.1:53:53/udp\"]
    restart: on-failure
    configs: [app]
  b:
    image: docker.io/library/nginx:1
    restart: unless-stopped
  c:
    image: docker.io/library/nginx:1
    restart: \"no\"
configs:
  app:
    external: true
";

#[tokio::test]
async fn a_stack_keeps_each_services_policy_ports_and_alias() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    keep_items(&rig).await;

    let made = rig.call("POST", "stacks", Some(&compose(POLICIES))).await;

    assert_eq!(made.status, 201, "{made:?}");
    let aliases: Vec<_> = rig
        .asked()
        .into_iter()
        .filter_map(|request| match request {
            HelperRequest::CreateContainer { spec, .. } => {
                Some(spec.alias.unwrap().as_str().to_owned())
            }
            _ => None,
        })
        .collect();
    assert_eq!(aliases, ["a", "b", "c"]);
}

#[tokio::test]
async fn an_answer_to_another_question_stops_a_stack() {
    for step in ["network", "item", "container"] {
        let script: Script = Box::new(move |request| {
            let wrong = match request {
                HelperRequest::CreateNetwork { .. } => step == "network",
                HelperRequest::WriteContainerItem { .. } => step == "item",
                HelperRequest::CreateContainer { .. } => step == "container",
                _ => false,
            };
            Some(if wrong {
                HelperResponse::Pong
            } else {
                created(request)
            })
        });
        let rig = rig_with(script).await;
        keep_items(&rig).await;

        let made = rig.call("POST", "stacks", Some(&compose(SHOP))).await;

        assert_error(&made, ErrorCode::Internal);
        let records = rig.audited("server.stack").await;
        assert!(records[0].ends_with("failed"), "{records:?}");
    }
}

#[tokio::test]
async fn a_database_call_that_fails_never_leaves_a_stack_half_answered() {
    for broken in [false, true] {
        let script: Script = Box::new(move |request| match request {
            HelperRequest::CreateContainer { spec, .. }
                if broken && spec.name.as_str() == "shop-db" =>
            {
                Some(failed(HelperFailure::Io))
            }
            other => Some(created(other)),
        });
        let rig = rig_with(script).await;
        keep_items(&rig).await;

        let mut walked = false;
        for n in 0..60 {
            rig.f.app.database.fail_call(n);

            let made = rig.call("POST", "stacks", Some(&compose(SHOP))).await;

            assert!(made.status == 201 || made.status >= 400, "{n}: {made:?}");
            if rig.f.app.database.calls_made() <= n {
                assert_eq!(made.status == 201, !broken, "{n}: {made:?}");
                walked = true;
                break;
            }
        }
        assert!(walked);
    }
}

#[tokio::test]
async fn a_database_call_that_fails_during_an_action_is_told_or_logged() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    keep_items(&rig).await;

    for action in ["restart", "stop", "remove"] {
        let mut walked = false;
        for n in 0..40 {
            let made = rig.call("POST", "containers", Some(&reading())).await;
            assert_eq!(made.status, 201, "{n}: {made:?}");
            rig.f.app.database.fail_call(n);

            let body = json!({"action": action});
            let done = if action == "remove" {
                rig.call("DELETE", "containers/docker/web", None).await
            } else {
                rig.call("POST", "containers/docker/web/actions", Some(&body))
                    .await
            };

            assert!(done.status == 204 || done.status >= 400, "{n}: {done:?}");
            if rig.f.app.database.calls_made() <= n {
                assert_eq!(done.status, 204, "{n}: {done:?}");
                walked = true;
                break;
            }
        }
        assert!(walked, "{action}");
        rig.f.app.database.fail_call(u64::MAX);
    }
}

fn kept_record(server: &str, engine: &str, container: &str) -> ContainerItemsRecord {
    ContainerItemsRecord {
        server: server.parse().unwrap(),
        engine: engine.to_owned(),
        container: container.to_owned(),
        container_id: "0123456789abcdef".to_owned(),
        pod: Some("group".to_owned()),
        items: vec![(ServerItemKind::Secret, "token".parse().unwrap())],
        restarts: true,
        stopped: false,
    }
}

/// Runs one pass of the loop that puts files back. The containers are taken
/// by name, so asking for the files of `zz` ends the pass over the others.
async fn one_pass(rig: &Rig) {
    let before = rig.asked().len();
    keep_until(rig, |asked| {
        asked.iter().skip(before).any(|request| {
            matches!(request, HelperRequest::ContainerItems { container, .. }
                if container.as_str() == "zz")
        })
    })
    .await;
}

#[tokio::test]
async fn what_the_keeper_is_told_decides_what_it_does() {
    for (present, write, start, stopped, expected) in [
        ("all", "done", "done", false, (0, 0)),
        ("pong", "done", "done", false, (0, 0)),
        ("broken", "done", "done", false, (0, 0)),
        ("gone", "pong", "done", false, (1, 0)),
        ("gone", "done", "done", true, (1, 0)),
        ("gone", "done", "done", false, (1, 1)),
        ("gone", "done", "failed", false, (1, 1)),
        // A container that does not restart by itself is not started.
        ("gone", "done", "never", false, (1, 0)),
    ] {
        let script: Script = Box::new(move |request| {
            Some(match request {
                HelperRequest::ContainerItems { container, .. } => match present {
                    _ if container.as_str() == "zz" => HelperResponse::ItemsPresent { all: true },
                    "all" => HelperResponse::ItemsPresent { all: true },
                    "pong" => HelperResponse::Pong,
                    "broken" => failed(HelperFailure::Io),
                    _ => HelperResponse::ItemsPresent { all: false },
                },
                HelperRequest::WriteContainerItem { .. } if write == "pong" => HelperResponse::Pong,
                HelperRequest::ContainerAction { .. } if start == "failed" => {
                    failed(HelperFailure::Io)
                }
                other => created(other),
            })
        });
        let rig = rig_with(script).await;
        keep_items(&rig).await;
        for name in ["web", "zz"] {
            let record = ContainerItemsRecord {
                stopped,
                restarts: start != "never",
                ..kept_record(&rig.main, "docker", name)
            };
            rig.f
                .app
                .database
                .record_container_items(record)
                .await
                .unwrap();
            if stopped {
                rig.f
                    .app
                    .database
                    .set_container_stopped(rig.main.parse().unwrap(), "docker", name, true)
                    .await
                    .unwrap();
            }
        }

        one_pass(&rig).await;

        let asked = rig.asked();
        let started = asked
            .iter()
            .filter(|request| matches!(request, HelperRequest::ContainerAction { .. }))
            .count();
        assert_eq!(
            (writes(&asked), started),
            expected,
            "{present} {write} {start}"
        );
    }
}

#[tokio::test]
async fn a_record_the_keeper_cannot_read_is_passed_over() {
    let script: Script = Box::new(|_| Some(HelperResponse::ItemsPresent { all: true }));
    let rig = rig_with(script).await;
    let database = &rig.f.app.database;
    let strange = [
        kept_record(&rig.main, "lxc", "a"),
        kept_record(&rig.main, "docker", "-b"),
        kept_record(&ServerId::generate().to_string(), "docker", "c"),
        kept_record(&rig.main, "podman", "zz"),
    ];
    for record in strange {
        // A row the database itself refuses cannot reach the keeper.
        let _ = database.record_container_items(record).await;
    }

    one_pass(&rig).await;

    assert_eq!(rig.asked().len(), 1);
}

#[tokio::test]
async fn an_action_on_a_pod_writes_the_files_of_its_containers() {
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    keep_items(&rig).await;
    // The pod of the same name under Docker is another pod.
    for (engine, name) in [("podman", "web"), ("docker", "other")] {
        let record = kept_record(&rig.main, engine, name);
        rig.f
            .app
            .database
            .record_container_items(record)
            .await
            .unwrap();
    }

    let body = json!({"action": "start"});
    let started = rig.call("POST", "pods/group/actions", Some(&body)).await;

    assert_eq!(started.status, 204, "{started:?}");
    assert_eq!(writes(&rig.asked()), 1);
}

#[tokio::test]
async fn a_database_call_that_fails_leaves_the_keeper_running() {
    let script: Script = Box::new(|request| match request {
        HelperRequest::ContainerItems { container, .. } => Some(HelperResponse::ItemsPresent {
            all: container.as_str() == "zz",
        }),
        other => Some(created(other)),
    });
    let rig = rig_with(script).await;
    keep_items(&rig).await;
    for name in ["web", "zz"] {
        let record = kept_record(&rig.main, "docker", name);
        rig.f
            .app
            .database
            .record_container_items(record)
            .await
            .unwrap();
    }

    // Call 0 reads the records; without them the pass asks for nothing.
    for n in 1..30 {
        let before = rig.asked().len();
        rig.f.app.database.fail_call(n);

        keep_until(&rig, |asked| {
            rig.f.app.database.calls_made() > n
                || asked.iter().skip(before).any(|request| {
                    matches!(request, HelperRequest::ContainerItems { container, .. }
                        if container.as_str() == "zz")
                })
        })
        .await;

        if rig.f.app.database.calls_made() <= n {
            break;
        }
    }
    let asked = rig.asked().len();
    rig.f.app.database.fail_call(0);
    let kept = tokio::spawn(keep_containers(rig.f.app.clone()));
    while rig.f.app.database.calls_made() == 0 {
        tokio::task::yield_now().await;
    }
    kept.abort();

    assert_eq!(rig.asked().len(), asked);
}

/// Sends a frame of at most 64 KiB, masked with zeros.
async fn typed_long(stream: &mut UnixStream, payload: &[u8]) {
    let len = u16::try_from(payload.len()).unwrap().to_be_bytes();
    let mut raw = vec![0x82, 0x80 | 0x7e, len[0], len[1], 0, 0, 0, 0];
    raw.extend_from_slice(payload);
    // The server may close before it has read it all.
    let _ = stream.write_all(&raw).await;
}

/// Waits for the fake helper to be asked to close the terminal.
async fn closed_terminal(rig: &Rig) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !rig
            .asked()
            .iter()
            .any(|request| matches!(request, HelperRequest::CloseTerminal { .. }))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

/// A helper whose terminal reads as `read` says and takes no writes.
fn deaf(read: Option<HelperResponse>) -> Script {
    let session = RequestId::generate();
    Box::new(move |request| match request {
        HelperRequest::OpenTerminal { .. } => Some(HelperResponse::Terminal { session }),
        HelperRequest::ReadTerminal { .. } => read.clone(),
        HelperRequest::WriteTerminal { .. } => Some(failed(HelperFailure::Io)),
        _ => Some(HelperResponse::Done),
    })
}

#[tokio::test]
async fn a_terminal_that_takes_no_writes_ends() {
    for size in [1, 100, 60_000] {
        let rig = rig_with(deaf(None)).await;
        let (_, mut stream) = open_terminal(&rig).await;

        if size > 125 {
            typed_long(&mut stream, &vec![b'a'; size]).await;
        } else {
            typed(&mut stream, 2, &vec![b'a'; size]).await;
        }
        let (opcode, close) = frame(&mut stream).await;

        assert_eq!(
            (opcode, &close[2..]),
            (8, &b"the terminal ended"[..]),
            "{size}"
        );
    }
}

#[tokio::test]
async fn a_terminal_whose_client_left_is_closed() {
    // Nothing is printed, then something is printed all the time.
    for read in [None, Some(output(&[b'a'; 4096], false))] {
        let rig = rig_with(deaf(read)).await;
        let (_, stream) = open_terminal(&rig).await;

        drop(stream);

        closed_terminal(&rig).await;
    }
}

#[tokio::test]
async fn output_without_bytes_sends_no_message() {
    let rig = rig_with(deaf(Some(output(b"", true)))).await;

    let (_, mut stream) = open_terminal(&rig).await;
    let (opcode, close) = frame(&mut stream).await;

    assert_eq!((opcode, &close[2..]), (8, &b"the terminal ended"[..]));
}

#[tokio::test]
async fn an_answer_that_is_no_session_opens_nothing() {
    let rig = rig(HelperResponse::Pong).await;

    let (status, _) = open_terminal(&rig).await;

    assert_eq!(status, 500);
    assert_eq!(
        rig.audited("server.container.terminal").await,
        ["server.container.terminal main docker web failed"]
    );
}

#[tokio::test]
async fn a_database_call_that_fails_ends_or_refuses_a_terminal() {
    let rig = rig_with(deaf(Some(output(b"", true)))).await;

    let mut walked = false;
    for n in 0..30 {
        rig.f.app.database.fail_call(n);

        let (status, mut stream) = open_terminal(&rig).await;
        let said = match status {
            101 => Some(frame(&mut stream).await.1),
            _ => None,
        };

        if rig.f.app.database.calls_made() <= n {
            assert_eq!(&said.unwrap()[2..], b"the terminal ended", "{n}");
            walked = true;
            break;
        }
        assert!(status == 101 || status >= 400, "{n}: {status}");
    }
    assert!(walked);
}

#[tokio::test]
async fn every_level_is_read_and_set_by_its_name() {
    use rakitra_core::ManagementLevel as Level;

    for (level, name) in [
        (Level::Off, "off"),
        (Level::View, "view"),
        (Level::Manage, "manage"),
        (Level::Full, "full"),
    ] {
        let rig = rig(HelperResponse::ServerManagement {
            level,
            full_until: None,
        })
        .await;
        let read = rig.get("management").await;
        let body = json!({"level": name});
        let set = rig.call("PUT", "management", Some(&body)).await;

        assert_eq!(read.json()["level"], name, "{read:?}");
        assert!(set.status == 200 || set.status >= 400, "{name}: {set:?}");
    }
}

#[tokio::test]
async fn a_pod_or_image_that_does_not_fit_is_refused() {
    let rig = rig(HelperResponse::Done).await;
    let image = "docker.io/library/nginx:1";

    for (tail, body) in [
        (
            "containers",
            json!({"engine": "docker", "name": "web", "image": image, "pod": "group"}),
        ),
        (
            "containers",
            json!({"engine": "docker", "name": "web", "image": "-x"}),
        ),
        ("pods", json!({"name": "p", "network": "-x"})),
        (
            "pods",
            json!({"name": "p", "ports": [{"host": 0, "container": 0}]}),
        ),
    ] {
        let answer = rig.call("POST", tail, Some(&body)).await;
        assert_eq!(answer.status, 400, "{body}: {answer:?}");
    }
    assert_eq!(rig.asked().len(), 0);

    // Podman is the engine that has pods.
    drop(rig);
    let rig = rig_with(Box::new(|request| Some(created(request)))).await;
    let body = json!({"engine": "podman", "name": "web", "image": image, "pod": "group"});
    let answer = rig.call("POST", "containers", Some(&body)).await;
    assert!(answer.status < 300, "{answer:?}");
}

#[tokio::test]
async fn a_database_call_that_fails_never_leaves_a_change_half_answered() {
    let script: Script = Box::new(|request| {
        Some(match request {
            HelperRequest::LowerServerManagement { .. } => HelperResponse::ServerManagement {
                level: rakitra_core::ManagementLevel::View,
                full_until: None,
            },
            other => created(other),
        })
    });
    let rig = rig_with(script).await;
    keep_items(&rig).await;
    let level = json!({"level": "view"});
    let container = reading();
    let pod = json!({"name": "group"});

    for (method, tail, body) in [
        ("PUT", "management", &level),
        ("POST", "containers", &container),
        ("POST", "pods", &pod),
    ] {
        let mut walked = false;
        for n in 0..40 {
            rig.f.app.database.fail_call(n);

            let answer = rig.call(method, tail, Some(body)).await;

            assert!(
                answer.status < 300 || answer.status >= 400,
                "{n}: {answer:?}"
            );
            if rig.f.app.database.calls_made() <= n {
                assert!(answer.status < 300, "{tail} {n}: {answer:?}");
                walked = true;
                break;
            }
        }
        assert!(walked, "{tail}");
        rig.f.app.database.fail_call(u64::MAX);
    }
}

#[tokio::test]
async fn an_answer_to_another_question_creates_nothing() {
    for step in ["item", "container"] {
        let script: Script = Box::new(move |request| {
            let wrong = match request {
                HelperRequest::WriteContainerItem { .. } => step == "item",
                HelperRequest::CreateContainer { .. } | HelperRequest::CreatePod { .. } => true,
                _ => false,
            };
            Some(if wrong {
                HelperResponse::Pong
            } else {
                created(request)
            })
        });
        let rig = rig_with(script).await;
        keep_items(&rig).await;

        let container = rig.call("POST", "containers", Some(&reading())).await;
        let pod = rig
            .call("POST", "pods", Some(&json!({"name": "group"})))
            .await;

        assert_error(&container, ErrorCode::Internal);
        assert_error(&pod, ErrorCode::Internal);
    }
}

#[tokio::test]
async fn a_change_that_cannot_be_recorded_is_still_answered() {
    let rig = rig(HelperResponse::Done).await;
    let restart = json!({"action": "restart"});
    let image = json!({"image": "docker.io/library/nginx:1"});

    for (tail, body) in [
        ("services/nginx/actions", &restart),
        ("images/docker/remove", &image),
    ] {
        // Every call in turn, until the request needs none that fails.
        let database = &rig.f.app.database;
        for n in 0.. {
            database.fail_call(n);
            let answer = rig.call("POST", tail, Some(body)).await;
            let needed = database.calls_made();
            database.fail_call(u64::MAX);
            if needed <= n {
                assert!(answer.status < 300, "{tail}: {answer:?}");
                break;
            }
        }
    }
}
