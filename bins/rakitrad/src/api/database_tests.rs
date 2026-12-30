//! Databases and backups from end to end (ADR 0062, ADR 0063): the API, the
//! work it starts, a helper that is a socket, and a storage over plain TCP.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rakitra_api::ErrorCode;
use rakitra_core::{
    AppId, AppRuntime, BackupId, DatabaseEngine, DatabaseId, DatabaseRuntime, EnvironmentId,
};
use rakitra_db::{Actor, BackupSubject, NewApp, NewDatabase, ServerRole};
use rakitra_ipc::helper::{HelperFailure, HelperRequest, HelperResponse, helper_limits};
use rakitra_ipc::{Envelope, receive, send};
use rakitra_runtime::HelperClient;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::task::JoinSet;

use super::session::tests::{Fixture, NOW, bearer, fixture_shaped};
use super::tests::assert_error;
use crate::backups::{Backups, Spool};
use crate::databases::DatabaseHost;
use crate::server::tests::{Answer, own_uid, settings};

const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// The longest a test waits for work the API started.
const WAIT: Duration = Duration::from_secs(20);

/// What the helper and the storage are told to do, and what they saw.
#[derive(Default)]
struct World {
    /// Helper requests that fail, by the start of their debug text.
    failing: Vec<(&'static str, HelperFailure)>,
    asked: Vec<HelperRequest>,
    /// What the helper was last given to restore.
    restored: Option<Vec<u8>>,
    /// Objects of the storage by their path.
    objects: HashMap<String, Vec<u8>>,
    /// The status the storage answers a method with instead of doing it.
    refusing: Vec<(&'static str, u16)>,
    /// The methods the storage was asked with.
    methods: Vec<String>,
}

type Shared = Arc<Mutex<World>>;

fn answer_to(world: &Shared, dumps: &Path, spool: &Path, asked: &HelperRequest) -> HelperResponse {
    let mut world = world.lock().unwrap();
    world.asked.push(asked.clone());
    let text = format!("{asked:?}");
    if let Some((_, reason)) = world
        .failing
        .iter()
        .find(|(start, _)| text.starts_with(start))
    {
        return HelperResponse::Failed { reason: *reason };
    }
    match asked {
        HelperRequest::PullImage { .. } => HelperResponse::Image {
            digest: DIGEST.parse().unwrap(),
        },
        HelperRequest::DumpDatabase { name, .. } => {
            std::fs::write(dumps.join(format!("{name}.dump")), b"the rows").unwrap();
            HelperResponse::Done
        }
        HelperRequest::RestoreDatabase { name, .. } => {
            world.restored = std::fs::read(spool.join(format!("{name}.restore"))).ok();
            HelperResponse::Done
        }
        _ => HelperResponse::Done,
    }
}

async fn helper_once(mut stream: UnixStream, world: Shared, dumps: PathBuf, spool: PathBuf) {
    let request: Envelope<HelperRequest> = receive(&mut stream, helper_limits()).await.unwrap();
    let answer = answer_to(&world, &dumps, &spool, request.body());
    let reply = Envelope::new(request.id(), answer);
    send(&mut stream, &reply, helper_limits()).await.unwrap();
}

/// Reads one request and answers it as a storage of `world` would.
async fn storage_once(mut stream: tokio::net::TcpStream, world: Shared) {
    let mut read = Vec::new();
    let (head_end, length) = loop {
        let mut chunk = [0; 4096];
        let got = stream.read(&mut chunk).await.unwrap();
        assert!(got > 0, "the request ended early");
        read.extend_from_slice(&chunk[..got]);
        if let Some(at) = read.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&read[..at]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |value| value.parse().unwrap());
            break (at.saturating_add(4), length);
        }
    };
    while read.len() < head_end.saturating_add(length) {
        let mut chunk = [0; 4096];
        let got = stream.read(&mut chunk).await.unwrap();
        assert!(got > 0, "the body ended early");
        read.extend_from_slice(&chunk[..got]);
    }
    let line = String::from_utf8_lossy(&read[..head_end]).into_owned();
    let mut words = line.split(' ');
    let method = words.next().unwrap().to_owned();
    let path = words.next().unwrap().to_owned();
    let (status, body) = {
        let mut world = world.lock().unwrap();
        world.methods.push(method.clone());
        let refused = world
            .refusing
            .iter()
            .find(|(refused, _)| *refused == method)
            .map(|(_, status)| *status);
        match (refused, method.as_str()) {
            (Some(status), _) => (status, Vec::new()),
            (None, "PUT") => {
                world.objects.insert(path, read[head_end..].to_vec());
                (200, Vec::new())
            }
            (None, "GET") => world
                .objects
                .get(&path)
                .map_or((404, Vec::new()), |object| (200, object.clone())),
            _ => {
                world.objects.remove(&path);
                (204, Vec::new())
            }
        }
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
}

struct Rig {
    f: Fixture,
    auth: [(&'static str, String); 1],
    world: Shared,
    port: u16,
    environment: EnvironmentId,
    app: AppId,
    _tasks: JoinSet<()>,
    _dir: tempfile::TempDir,
}

/// A server with a helper, a place for backups, an environment with the app
/// `web`, and a storage that is not set yet.
async fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("backup-spool");
    let dumps = dir.path().join("dumps");
    std::fs::create_dir(&spool).unwrap();
    std::fs::create_dir(&dumps).unwrap();
    let world = Shared::default();
    let mut tasks = JoinSet::new();

    let socket = dir.path().join("helper.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    tasks.spawn({
        let (world, dumps, spool) = (Arc::clone(&world), dumps.clone(), spool.clone());
        async move {
            let mut held = JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (world, dumps, spool) = (Arc::clone(&world), dumps.clone(), spool.clone());
                held.spawn(helper_once(stream, world, dumps, spool));
            }
        }
    });
    let storage = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = storage.local_addr().unwrap().port();
    tasks.spawn({
        let world = Arc::clone(&world);
        async move {
            let mut held = JoinSet::new();
            loop {
                let (stream, _) = storage.accept().await.unwrap();
                held.spawn(storage_once(stream, Arc::clone(&world)));
            }
        }
    });

    let client = HelperClient::expecting_uid(socket, own_uid());
    let place = Spool::at(&spool, &dumps);
    let data = dir.path().to_owned();
    let f = fixture_shaped(false, settings(), move |app| {
        app.with_helper(client)
            .with_backups(place)
            .with_databases(DatabaseHost::installed(&data))
    })
    .await;
    let auth = [bearer(&f.signed_in("bearer").await)];
    let actor = Actor::new("owner", "socket").unwrap();
    let database = &f.running.database;
    let server = database
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = database
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = database
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap()
        .id;
    let new = NewApp {
        environment_id: environment,
        server_id: server.id,
        name: "web".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: AppRuntime::Native,
    };
    let app = database.create_app(&actor, &new).await.unwrap().id;
    Rig {
        f,
        auth,
        world,
        port,
        environment,
        app,
        _tasks: tasks,
        _dir: dir,
    }
}

impl Rig {
    async fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Answer {
        self.f.send(method, path, &self.auth, body).await
    }

    async fn ok(&self, method: &str, path: &str, body: Option<&Value>) -> Value {
        let answer = self.send(method, path, body).await;
        assert!(
            (200..300).contains(&answer.status),
            "{method} {path}: {answer:?}"
        );
        if answer.status == 204 {
            Value::Null
        } else {
            answer.json()
        }
    }

    async fn refused(&self, method: &str, path: &str, body: Option<&Value>, code: ErrorCode) {
        let answer = self.send(method, path, body).await;
        assert_error(&answer, code);
    }

    /// Asks `path` until `done` holds of the answer.
    async fn until(&self, path: &str, done: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                let found = self.ok("GET", path, None).await;
                if done(&found) {
                    return found;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{path} never came to what was waited for"))
    }

    fn storage_request(&self) -> Value {
        json!({
            "endpoint": format!("https://127.0.0.1:{}", self.port),
            "region": "auto",
            "bucket": "backups",
            "access_key_id": "AKIAEXAMPLE",
            "secret_access_key": "secret",
        })
    }

    async fn set_storage(&self) {
        let request = self.storage_request();
        self.ok("PUT", "/v1/backup-storage", Some(&request)).await;
    }

    async fn create(&self, body: &Value) -> String {
        let path = format!("/v1/environments/{}/databases", self.environment);
        let made = self.ok("POST", &path, Some(body)).await;
        made["id"].as_str().unwrap().to_owned()
    }

    /// A database that started, or did not.
    async fn settled(&self, body: &Value) -> (String, Value) {
        let id = self.create(body).await;
        let found = self
            .until(&format!("/v1/databases/{id}"), |found| {
                found["busy"] == false
            })
            .await;
        (id, found)
    }

    async fn ready(&self, name: &str) -> String {
        let (id, found) = self
            .settled(&json!({"name": name, "engine": "postgres"}))
            .await;
        assert_eq!(found["ready"], true, "{found}");
        id
    }

    /// Starts a backup at `path` and waits for how it went.
    async fn back_up(&self, path: &str) -> Value {
        let started = self.ok("POST", path, None).await;
        let id = started["id"].clone();
        let all = self
            .until("/v1/backups", |all| {
                record(all, &id).is_some_and(|found| found["state"] != "running")
            })
            .await;
        record(&all, &id).unwrap().clone()
    }

    async fn restore(&self, database: &str, backup: &Value) -> Value {
        let path = format!("/v1/databases/{database}/restore");
        let body = json!({"backup_id": backup["id"]});
        self.ok("POST", &path, Some(&body)).await;
        let found = self
            .until(&format!("/v1/databases/{database}/backups"), |found| {
                found["restore"]["state"] != "running"
            })
            .await;
        found["restore"].clone()
    }

    fn fail(&self, start: &'static str, reason: HelperFailure) {
        self.world.lock().unwrap().failing.push((start, reason));
    }

    fn refuse(&self, method: &'static str, status: u16) {
        self.world.lock().unwrap().refusing.push((method, status));
    }

    fn mend(&self) {
        let mut world = self.world.lock().unwrap();
        world.failing.clear();
        world.refusing.clear();
    }

    fn asked_of_storage(&self, method: &str) -> usize {
        let world = self.world.lock().unwrap();
        world
            .methods
            .iter()
            .filter(|asked| *asked == method)
            .count()
    }

    fn objects(&self) -> usize {
        self.world.lock().unwrap().objects.len()
    }

    fn asked(&self, start: &str) -> bool {
        self.world
            .lock()
            .unwrap()
            .asked
            .iter()
            .any(|asked| format!("{asked:?}").starts_with(start))
    }
}

fn record<'a>(all: &'a Value, id: &Value) -> Option<&'a Value> {
    all["backups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["id"] == *id)
}

#[tokio::test]
async fn a_database_is_made_attached_backed_up_restored_and_removed() {
    let r = rig().await;
    r.set_storage().await;
    let id = r.ready("main").await;
    let database = format!("/v1/databases/{id}");
    let apps = format!("{database}/apps");
    let backups = format!("{database}/backups");

    let listed = r.ok("GET", "/v1/databases", None).await;
    assert_eq!(listed["databases"][0]["id"], json!(id));
    let body = json!({"app_id": r.app.to_string()});
    let attached = r.ok("POST", &apps, Some(&body)).await;
    assert_eq!(attached["apps"][0]["env_name"], "DATABASE_URL");
    r.refused("POST", &apps, Some(&body), ErrorCode::NameTaken)
        .await;
    r.refused("DELETE", &database, None, ErrorCode::InUse).await;
    r.ok("DELETE", &format!("{apps}/{}", r.app), None).await;

    let made = r.back_up(&backups).await;
    assert_eq!(made["state"], "stored", "{made}");
    assert_eq!(r.objects(), 1);
    let restored = r.restore(&id, &made).await;
    assert_eq!(restored["state"], "done", "{restored}");
    assert_eq!(
        r.world.lock().unwrap().restored.as_deref(),
        Some(&b"the rows"[..])
    );

    let schedule = format!("{database}/backup-schedule");
    let keep_one = json!({"interval_hours": 24, "keep": 1});
    r.ok("PUT", &schedule, Some(&keep_one)).await;
    let second = r.back_up(&backups).await;
    assert_eq!(second["state"], "stored", "{second}");
    r.until(&backups, |found| {
        found["backups"].as_array().unwrap().len() == 1
    })
    .await;
    assert_eq!(r.objects(), 1);
    r.ok("DELETE", &schedule, None).await;

    r.ok("DELETE", &database, None).await;
    assert!(r.asked("RemoveDatabaseUnit"));
    assert!(r.asked("DeleteAppUser"));
    r.refused("GET", &database, None, ErrorCode::NotFound).await;
}

#[tokio::test]
async fn a_native_postgresql_is_made_and_dropped_by_the_helper() {
    let r = rig().await;

    let (id, found) = r
        .settled(&json!({"name": "main", "engine": "postgres", "native": true, "memory": "384M"}))
        .await;

    assert_eq!(found["ready"], true, "{found}");
    assert_eq!(found["runtime"], "native");
    assert!(r.asked("CreateNativeDatabase"));
    r.ok("DELETE", &format!("/v1/databases/{id}"), None).await;
    assert!(r.asked("DropNativeDatabase"));
    assert!(!r.asked("DeleteAppUser"));
}

#[tokio::test]
async fn a_database_that_fails_at_any_call_is_answered_in_the_error_format() {
    let r = rig().await;
    let walk = async |method: &str, path: &str, body: Option<&Value>| {
        let answer = r.f.walk(method, path, &r.auth, body).await;
        assert!(answer.status < 500, "{method} {path}: {answer:?}");
    };
    walk("PUT", "/v1/backup-storage", Some(&r.storage_request())).await;
    walk("GET", "/v1/backup-storage", None).await;
    let id = r.ready("main").await;
    let database = format!("/v1/databases/{id}");
    let apps = format!("{database}/apps");
    let backups = format!("{database}/backups");
    let schedule = format!("{database}/backup-schedule");
    let app = json!({"app_id": r.app.to_string()});
    walk("GET", "/v1/databases", None).await;
    walk("GET", &database, None).await;
    walk("POST", &apps, Some(&app)).await;
    walk("DELETE", &format!("{apps}/{}", r.app), None).await;
    let keep = json!({"interval_hours": 24, "keep": 1});
    walk("PUT", &schedule, Some(&keep)).await;
    walk("GET", &backups, None).await;
    r.back_up(&backups).await;
    walk("GET", "/v1/backups", None).await;
    walk("PUT", "/v1/backup-schedule", Some(&keep)).await;
    walk("DELETE", "/v1/backup-schedule", None).await;
    walk("POST", "/v1/backups", None).await;
    walk("DELETE", &schedule, None).await;
    walk("DELETE", &database, None).await;
    walk("DELETE", "/v1/backup-storage", None).await;
}

#[tokio::test]
async fn a_restore_that_was_recorded_runs_even_if_reading_it_back_fails() {
    let r = rig().await;
    r.set_storage().await;
    let id = r.ready("main").await;
    let database = format!("/v1/databases/{id}");
    let made = r.back_up(&format!("{database}/backups")).await;
    let body = json!({"backup_id": made["id"]});
    let restore = format!("{database}/restore");

    for n in 0.. {
        r.f.running.database.fail_call(n);
        let answer = r.send("POST", &restore, Some(&body)).await;
        r.f.running.database.fail_call(u64::MAX);
        // Never an error for a restore that was recorded.
        if answer.status != 202 {
            let found = r.ok("GET", &format!("{database}/backups"), None).await;
            assert_eq!(found["restore"], Value::Null, "call {n}: {found}");
        }
        // Whether the failure came before the restore was recorded or
        // after, none is left running.
        r.until(&format!("{database}/backups"), |found| {
            found["restore"]["state"] != "running"
        })
        .await;
        if answer.status == 202 {
            break;
        }
    }
}

#[tokio::test]
async fn a_valkey_database_gets_its_password_and_becomes_ready() {
    let r = rig().await;

    let (id, found) = r
        .settled(&json!({"name": "cache", "engine": "valkey"}))
        .await;

    assert_eq!(found["ready"], true, "{found}");
    r.ok("DELETE", &format!("/v1/databases/{id}"), None).await;
}

#[tokio::test]
async fn a_database_that_does_not_start_is_reported_and_can_be_deleted() {
    let r = rig().await;
    r.set_storage().await;
    r.fail("PullImage", HelperFailure::CommandFailed);

    let (id, found) = r
        .settled(&json!({"name": "main", "engine": "valkey"}))
        .await;

    assert_eq!(found["ready"], false, "{found}");
    let database = format!("/v1/databases/{id}");
    r.refused(
        "POST",
        &format!("{database}/backups"),
        None,
        ErrorCode::Conflict,
    )
    .await;
    let body = json!({"app_id": r.app.to_string()});
    r.refused(
        "POST",
        &format!("{database}/apps"),
        Some(&body),
        ErrorCode::BadRequest,
    )
    .await;
    r.fail("RemoveDatabaseUnit", HelperFailure::NotInstalled);
    r.ok("DELETE", &database, None).await;
}

#[tokio::test]
async fn a_database_the_server_cannot_remove_is_kept() {
    let r = rig().await;
    let id = r.ready("main").await;
    let database = format!("/v1/databases/{id}");
    r.fail("RemoveDatabaseUnit", HelperFailure::NotInstalled);

    r.refused("DELETE", &database, None, ErrorCode::Unavailable)
        .await;

    r.mend();
    r.ok("DELETE", &database, None).await;
}

#[tokio::test]
async fn what_is_wrong_about_a_database_is_refused() {
    let r = rig().await;
    let create = format!("/v1/environments/{}/databases", r.environment);
    for (body, code) in [
        (
            json!({"name": "Main", "engine": "postgres"}),
            ErrorCode::BadRequest,
        ),
        (
            json!({"name": "main", "engine": "oracle"}),
            ErrorCode::BadRequest,
        ),
        (
            json!({"name": "main", "engine": "postgres", "memory": "lots"}),
            ErrorCode::MemoryInvalid,
        ),
        (
            json!({"name": "main", "engine": "valkey", "native": true}),
            ErrorCode::BadRequest,
        ),
    ] {
        r.refused("POST", &create, Some(&body), code).await;
    }
    let id = r.ready("main").await;
    let again = json!({"name": "main", "engine": "postgres"});
    r.refused("POST", &create, Some(&again), ErrorCode::NameTaken)
        .await;

    let unknown = format!("/v1/databases/{}", DatabaseId::generate());
    r.refused("GET", &unknown, None, ErrorCode::NotFound).await;
    r.refused("DELETE", &unknown, None, ErrorCode::NotFound)
        .await;
    r.refused(
        "GET",
        &format!("{unknown}/backups"),
        None,
        ErrorCode::NotFound,
    )
    .await;

    let apps = format!("/v1/databases/{id}/apps");
    let bad_app = json!({"app_id": "web"});
    r.refused("POST", &apps, Some(&bad_app), ErrorCode::BadRequest)
        .await;
    let bad_name = json!({"app_id": r.app.to_string(), "env_name": "1"});
    r.refused("POST", &apps, Some(&bad_name), ErrorCode::BadRequest)
        .await;
    let no_app = json!({"app_id": AppId::generate().to_string()});
    r.refused("POST", &apps, Some(&no_app), ErrorCode::NotFound)
        .await;
    r.refused("DELETE", &format!("{apps}/web"), None, ErrorCode::NotFound)
        .await;
    r.refused(
        "DELETE",
        &format!("{apps}/{}", r.app),
        None,
        ErrorCode::NotFound,
    )
    .await;
}

#[tokio::test]
async fn a_storage_is_set_shown_without_its_secret_and_removed() {
    let r = rig().await;
    let path = "/v1/backup-storage";

    assert_eq!(r.ok("GET", path, None).await, json!({}));
    for (field, value) in [
        ("endpoint", "http://storage.example.com"),
        ("bucket", "No Bucket"),
        ("secret_access_key", ""),
    ] {
        let mut request = r.storage_request();
        request[field] = json!(value);
        r.refused("PUT", path, Some(&request), ErrorCode::BadRequest)
            .await;
    }
    let mut long = r.storage_request();
    long["secret_access_key"] = json!("s".repeat(257));
    r.refused("PUT", path, Some(&long), ErrorCode::BadRequest)
        .await;

    r.set_storage().await;
    let shown = r.ok("GET", path, None).await;
    assert_eq!(shown["storage"]["bucket"], "backups");
    assert!(!shown.to_string().contains("secret"), "{shown}");
    r.ok("DELETE", path, None).await;
    assert_eq!(r.ok("GET", path, None).await, json!({}));
    r.refused("DELETE", path, None, ErrorCode::NotFound).await;
}

#[tokio::test]
async fn rakitras_own_database_is_backed_up_and_a_failed_backup_says_why() {
    let r = rig().await;
    r.refused("POST", "/v1/backups", None, ErrorCode::Conflict)
        .await;
    r.set_storage().await;

    let made = r.back_up("/v1/backups").await;
    assert_eq!(made["state"], "stored", "{made}");
    assert!(made["size_bytes"].as_u64().unwrap() > 0);

    r.refuse("PUT", 403);
    let failed = r.back_up("/v1/backups").await;
    assert_eq!(failed["state"], "failed", "{failed}");
    assert!(
        failed["error"].as_str().unwrap().contains("403"),
        "{failed}"
    );

    // A backup that never arrived is forgotten even if the storage refuses
    // to delete it; one that did arrive is kept until the storage agrees.
    r.refuse("DELETE", 403);
    let backups = r.f.app.backups();
    let storage = backups.storage().await.unwrap();
    let actor = Actor::new("owner", "socket").unwrap();
    for kept in r.f.running.database.backup_records().await.unwrap() {
        let stored = kept.size_bytes.is_some();
        let removed = backups.remove(&storage, &kept, &actor).await;
        assert_eq!(removed.is_err(), stored, "{removed:?}");
    }
    assert_eq!(
        r.f.running.database.backup_records().await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn a_database_backup_or_restore_that_fails_is_recorded() {
    let r = rig().await;
    r.set_storage().await;
    let id = r.ready("main").await;
    let backups = format!("/v1/databases/{id}/backups");
    let made = r.back_up(&backups).await;
    assert_eq!(made["state"], "stored", "{made}");

    r.fail("DumpDatabase", HelperFailure::CommandFailed);
    let failed = r.back_up(&backups).await;
    assert_eq!(failed["state"], "failed", "{failed}");
    r.mend();

    r.refuse("GET", 500);
    let restored = r.restore(&id, &made).await;
    assert_eq!(restored["state"], "failed", "{restored}");
    r.mend();

    r.fail("RestoreDatabase", HelperFailure::CommandFailed);
    let restored = r.restore(&id, &made).await;
    assert_eq!(restored["state"], "failed", "{restored}");
    r.mend();

    // Changed in storage: nothing of it reaches the database.
    for object in r.world.lock().unwrap().objects.values_mut() {
        let last = object.len() - 1;
        object[last] ^= 1;
    }
    r.world.lock().unwrap().restored = None;
    let restored = r.restore(&id, &made).await;
    assert_eq!(restored["state"], "failed", "{restored}");
    assert_eq!(r.world.lock().unwrap().restored, None);
}

#[tokio::test]
async fn a_restore_names_a_backup_that_is_there_and_may_take_anothers() {
    let r = rig().await;
    r.set_storage().await;
    let id = r.ready("main").await;
    let other = r.ready("spare").await;
    let made = r.back_up(&format!("/v1/databases/{id}/backups")).await;
    let path = format!("/v1/databases/{other}/restore");

    let bad = json!({"backup_id": "x"});
    r.refused("POST", &path, Some(&bad), ErrorCode::BadRequest)
        .await;
    let unknown = json!({"backup_id": "00000000-0000-7000-8000-000000000000"});
    r.refused("POST", &path, Some(&unknown), ErrorCode::NotFound)
        .await;
    let restored = r.restore(&other, &made).await;

    assert_eq!(restored["state"], "done", "{restored}");
}

#[tokio::test]
async fn what_a_schedule_asks_for_is_made_when_it_is_due() {
    let r = rig().await;
    r.ready("main").await;
    let schedule = json!({"interval_hours": 1, "keep": 1});
    r.ok("PUT", "/v1/backup-schedule", Some(&schedule)).await;
    let backups = r.f.app.backups();
    let records = async || r.f.running.database.backup_records().await.unwrap();
    let later = crate::now_unix_ms() + 2 * 60 * 60 * 1000;

    // Without a storage the schedule waits.
    backups.run_due(later).await.unwrap();
    assert_eq!(records().await, []);

    r.set_storage().await;
    backups.run_due(later).await.unwrap();
    let first = records().await;
    assert_eq!(first.len(), 1);
    backups.run_due(later + 2 * 60 * 60 * 1000).await.unwrap();
    let second = records().await;
    assert_eq!(second.len(), 1);
    assert_ne!(first[0].id, second[0].id);
    assert_eq!(r.objects(), 1);
}

#[tokio::test]
async fn a_backup_a_stop_cut_short_is_failed_at_the_next_start() {
    let r = rig().await;
    r.set_storage().await;
    let database = r.f.running.database.clone();
    let actor = Actor::new("owner", "socket").unwrap();
    database
        .start_backup(&actor, rakitra_db::BackupSubject::Rakitra)
        .await
        .unwrap();

    let kept = tokio::spawn(r.f.app.backups().keep(Arc::new(crate::now_unix_ms)));
    let failed = tokio::time::timeout(WAIT, async {
        while database.backup_records().await.unwrap()[0].state.as_str() != "failed" {}
    })
    .await;
    kept.abort();
    failed.unwrap();
}

/// Starts a backup of `subject` and makes it as `backups` would; returns the
/// error it was recorded with, or `null`.
async fn made_with(r: &Rig, backups: Backups, subject: BackupSubject) -> Value {
    let actor = Actor::new("owner", "socket").unwrap();
    let database = &r.f.running.database;
    let record = database.start_backup(&actor, subject).await.unwrap();
    let id = json!(record.id.to_string());
    backups.carry_out(record).await;
    let all = r.ok("GET", "/v1/backups", None).await;
    self::record(&all, &id).unwrap()["error"].clone()
}

#[track_caller]
fn says(error: &Value, part: &str) {
    assert!(error.as_str().is_some_and(|e| e.contains(part)), "{error}");
}

#[tokio::test]
async fn a_backup_that_cannot_be_made_is_recorded_with_the_reason() {
    let r = rig().await;
    let server = r.f.app.backups();
    let own = BackupSubject::Rakitra;
    r.set_storage().await;
    let id: DatabaseId = r.ready("main").await.parse().unwrap();
    let main = BackupSubject::Database(id);
    let nowhere = Backups {
        spool: Spool::default(),
        ..server.clone()
    };
    says(&made_with(&r, nowhere, own).await, "no place");

    let held = server.databases.hold(id).unwrap();
    says(&made_with(&r, server.clone(), main).await, "is working on");
    drop(held);

    r.refuse("PUT", 500);
    says(&made_with(&r, server.clone(), main).await, "uploading");
    r.mend();
    r.fail("DumpDatabase", HelperFailure::CommandFailed);
    assert!(made_with(&r, server.clone(), main).await.is_string());
    r.mend();
    r.fail("RemoveDatabaseDump", HelperFailure::CommandFailed);
    assert!(made_with(&r, server.clone(), main).await.is_string());
    r.mend();

    r.fail("PullImage", HelperFailure::CommandFailed);
    let (never, _) = r
        .settled(&json!({"name": "cache", "engine": "valkey"}))
        .await;
    let never = BackupSubject::Database(never.parse().unwrap());
    says(&made_with(&r, server.clone(), never).await, "never started");

    server.spool.close();
    says(&made_with(&r, server, own).await, "have stopped");
}

#[tokio::test]
async fn a_restore_that_cannot_be_done_is_recorded_with_the_reason() {
    let r = rig().await;
    r.set_storage().await;
    let id: DatabaseId = r.ready("main").await.parse().unwrap();
    let path = format!("/v1/databases/{id}/backups");
    let made = r.back_up(&path).await;
    let server = r.f.app.backups();
    let database = r.f.running.database.clone();
    let actor = Actor::new("owner", "socket").unwrap();
    let restored = async |backups: Backups, part: &str| {
        let record: BackupId = made["id"].as_str().unwrap().parse().unwrap();
        let record = database.backup_record(record).await.unwrap().unwrap();
        let into = database.managed_database(id).await.unwrap().unwrap();
        let held = backups.databases.hold(id).unwrap();
        database.start_restore(&actor, id, record.id).await.unwrap();
        backups.restore(into, record, held).await;
        let found = r.ok("GET", &path, None).await;
        says(&found["restore"]["error"], part);
    };

    let nowhere = Backups {
        spool: Spool::default(),
        ..server.clone()
    };
    restored(nowhere, "no place").await;
    r.refuse("GET", 500);
    restored(server.clone(), "downloading").await;
    r.mend();
    r.fail("RestoreDatabase", HelperFailure::CommandFailed);
    assert!(made["id"].is_string());
    restored(server.clone(), "").await;
    r.mend();
    for object in r.world.lock().unwrap().objects.values_mut() {
        object.truncate(object.len() / 2);
    }
    restored(server.clone(), "not a backup file").await;
    server.spool.close();
    restored(server, "have stopped").await;
}

#[tokio::test]
async fn an_old_backup_that_cannot_be_removed_is_kept_for_the_next_time() {
    let r = rig().await;
    r.set_storage().await;
    let keep = json!({"interval_hours": 24, "keep": 1});
    r.ok("PUT", "/v1/backup-schedule", Some(&keep)).await;
    r.back_up("/v1/backups").await;
    r.refuse("DELETE", 500);

    r.back_up("/v1/backups").await;
    // The second backup is recorded before the first is removed.
    r.until("/v1/backups", |_| r.asked_of_storage("DELETE") > 0)
        .await;

    let all = r.ok("GET", "/v1/backups", None).await;
    assert_eq!(all["backups"].as_array().unwrap().len(), 2, "{all}");
}

#[tokio::test]
async fn schedules_wait_for_a_storage_and_pass_over_what_is_being_backed_up() {
    let r = rig().await;
    let backups = r.f.app.backups();
    let keep = json!({"interval_hours": 1, "keep": 1});
    r.ok("PUT", "/v1/backup-schedule", Some(&keep)).await;
    let count = async || {
        let all = r.ok("GET", "/v1/backups", None).await;
        all["backups"].as_array().unwrap().len()
    };

    backups.run_due(i64::MAX / 2).await.unwrap();
    assert_eq!(count().await, 0);

    r.set_storage().await;
    let actor = Actor::new("owner", "socket").unwrap();
    let database = &r.f.running.database;
    database
        .start_backup(&actor, BackupSubject::Rakitra)
        .await
        .unwrap();
    backups.run_due(i64::MAX / 2).await.unwrap();
    assert_eq!(count().await, 1);

    // Every call it makes may fail, and it goes on or says so.
    for n in 0.. {
        database.fail_call(n);
        let outcome = backups.run_due(i64::MAX / 2).await;
        let reached = database.calls_made() > n;
        database.fail_call(u64::MAX);
        if !reached {
            outcome.unwrap();
            break;
        }
    }
}

#[tokio::test]
async fn following_schedules_goes_on_after_the_database_fails() {
    let r = rig().await;
    let database = r.f.running.database.clone();
    // Only the schedule follower waits from here on.
    tokio::time::pause();
    // The first two calls fail what a stop cut short, the third is the
    // first look at the schedules.
    for n in 0..3 {
        database.fail_call(n);
        let clock: rakitra_db::Clock = Arc::new(|| NOW);
        let kept = tokio::spawn(r.f.app.backups().keep(clock));
        // Long enough for a look that goes well after the failed call.
        while database.calls_made() < 6 {
            tokio::time::advance(Duration::from_secs(61)).await;
            tokio::task::yield_now().await;
        }
        kept.abort();
        database.fail_call(u64::MAX);
    }
}

#[tokio::test]
async fn a_database_the_server_is_working_on_takes_nothing_else() {
    let r = rig().await;
    r.set_storage().await;
    let id = r.ready("main").await;
    let database = format!("/v1/databases/{id}");
    let made = r.back_up(&format!("{database}/backups")).await;
    let apps = format!("{database}/apps");
    let app = json!({"app_id": r.app.to_string()});
    r.ok("POST", &apps, Some(&app)).await;
    let held = r.f.app.backups().databases.hold(id.parse().unwrap());

    r.refused("DELETE", &database, None, ErrorCode::Conflict)
        .await;
    r.refused("POST", &apps, Some(&app), ErrorCode::Conflict)
        .await;
    let restore = json!({"backup_id": made["id"]});
    r.refused(
        "POST",
        &format!("{database}/restore"),
        Some(&restore),
        ErrorCode::InUse,
    )
    .await;
    drop(held);
}

#[tokio::test]
async fn a_backup_or_restore_that_cannot_be_recorded_is_left_to_the_next_start() {
    let r = rig().await;
    r.set_storage().await;
    let id: DatabaseId = r.ready("main").await.parse().unwrap();
    let made = r.back_up(&format!("/v1/databases/{id}/backups")).await;
    let made: BackupId = made["id"].as_str().unwrap().parse().unwrap();
    let server = r.f.app.backups();
    let database = &r.f.running.database;
    let actor = Actor::new("owner", "socket").unwrap();

    for n in 0.. {
        let record = database
            .start_backup(&actor, BackupSubject::Database(id))
            .await
            .unwrap();
        database.fail_call(n);
        server.clone().carry_out(record).await;
        let reached = database.calls_made() > n;
        database.fail_call(u64::MAX);
        database.fail_running_backups().await.unwrap();
        if !reached {
            break;
        }
    }

    for n in 0.. {
        let record = database.backup_record(made).await.unwrap().unwrap();
        let into = database.managed_database(id).await.unwrap().unwrap();
        let held = server.databases.hold(id).unwrap();
        database.start_restore(&actor, id, made).await.unwrap();
        database.fail_call(n);
        server.clone().restore(into, record, held).await;
        let reached = database.calls_made() > n;
        database.fail_call(u64::MAX);
        database.fail_running_restores().await.unwrap();
        if !reached {
            break;
        }
    }
}

#[tokio::test]
async fn a_server_that_cannot_make_databases_backs_none_up_and_restores_none() {
    let dir = tempfile::tempdir().unwrap();
    let client = HelperClient::expecting_uid(dir.path().join("helper.sock"), own_uid());
    let place = Spool::at(dir.path(), dir.path());
    let f = fixture_shaped(false, settings(), move |app| {
        app.with_helper(client).with_backups(place)
    })
    .await;
    let auth = [bearer(&f.signed_in("bearer").await)];
    let actor = Actor::new("owner", "socket").unwrap();
    let database = &f.running.database;
    let server = database
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = database
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = database
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let new = NewDatabase {
        environment_id: environment.id,
        server_id: server.id,
        name: "main".parse().unwrap(),
        engine: DatabaseEngine::Postgres,
        runtime: DatabaseRuntime::Container,
        memory: "256M".parse().unwrap(),
    };
    let id = database
        .create_database(&actor, &f.keyring, &new)
        .await
        .unwrap()
        .id;

    let body = json!({"backup_id": id.to_string()});
    for (path, body) in [("backups", None), ("restore", Some(&body))] {
        let path = format!("/v1/databases/{id}/{path}");
        let answer = f.send("POST", &path, &auth, body).await;
        assert_error(&answer, ErrorCode::Unavailable);
    }
    let path = format!("/v1/environments/{}/databases", environment.id);
    let body = json!({"name": "other", "engine": "postgres"});
    let answer = f.send("POST", &path, &auth, Some(&body)).await;
    assert_error(&answer, ErrorCode::Unavailable);
}

#[tokio::test]
async fn a_database_that_never_started_takes_no_restore() {
    let r = rig().await;
    r.set_storage().await;
    r.fail("PullImage", HelperFailure::CommandFailed);
    let (id, _) = r
        .settled(&json!({"name": "cache", "engine": "valkey"}))
        .await;

    let actor = Actor::new("owner", "socket").unwrap();
    let database = &r.f.running.database;
    let subject = BackupSubject::Database(id.parse().unwrap());
    let backup = database.start_backup(&actor, subject).await.unwrap();

    let body = json!({"backup_id": backup.id.to_string()});
    r.refused(
        "POST",
        &format!("/v1/databases/{id}/restore"),
        Some(&body),
        ErrorCode::Conflict,
    )
    .await;
}
