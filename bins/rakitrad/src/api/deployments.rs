//! Deployments and releases (step 3.3, ADR 0011). Each handler knows its
//! caller and checks its permit before it reads a path id, a query or a
//! body.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use rakitra_api::{
    DEFAULT_DEPLOYMENT_LIMIT, DeploymentFailure as ApiFailure, DeploymentInfo,
    DeploymentKind as ApiKind, DeploymentState as ApiState, Deployments, ErrorCode, GZIP,
    MAX_DEPLOYMENT_LIMIT, NewDeploymentRequest, ProgramPlace, ReleaseInfo, Releases,
};
use rakitra_core::{AppId, DeploymentId};
use rakitra_db::{
    Deployment, DeploymentFailure, DeploymentKind, DeploymentState, Release, ReleaseRun,
    StartProgram,
};
use serde::Serialize;
use tracing::error;

use super::{App, answer, failure, has_type};
use crate::access::{Authorized, Peer, Resource, ops};
use crate::deploy::upload::{UPLOAD_LEASE, UploadError};
use crate::deployments::{self, DeployError};
use crate::server::Leases;

/// A page of deployments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Page {
    before: Option<DeploymentId>,
    limit: u16,
}

/// The page a query asks for: `before` (a deployment id) and `limit` (1 to
/// 100), each at most once, and nothing else. `None` for anything else.
fn page(query: Option<&str>) -> Option<Page> {
    let (mut before, mut limit) = (None, None);
    let pairs = query
        .filter(|query| !query.is_empty())
        .map(|query| query.split('&'));
    for pair in pairs.into_iter().flatten() {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "before" => &mut before,
            "limit" => &mut limit,
            _ => return None,
        };
        if slot.is_some() || value.is_empty() {
            return None;
        }
        *slot = Some(value);
    }
    let before = match before {
        None => None,
        Some(text) => Some(text.parse().ok()?),
    };
    let limit = match limit {
        None => DEFAULT_DEPLOYMENT_LIMIT,
        // Only plain digits: no sign, no space, no escape.
        Some(text) if text.bytes().all(|b| b.is_ascii_digit()) => text.parse().ok()?,
        Some(_) => return None,
    };
    (1..=MAX_DEPLOYMENT_LIMIT)
        .contains(&limit)
        .then_some(Page { before, limit })
}

/// `GET /v1/apps/{id}/deployments`.
pub(super) async fn deployments(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let Some(page) = page(uri.query()) else {
        return failure(ErrorCode::BadRequest);
    };
    let found = deployments::deployments(&app.database, permit, id, page.before, page.limit).await;
    respond(
        StatusCode::OK,
        found.map(|found| Deployments {
            deployments: found.iter().map(deployment_info).collect(),
        }),
    )
}

/// `POST /v1/apps/{id}/deployments`.
pub(super) async fn create(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let id = id!(request.uri());
    let permit = permit_on!(caller, app, ops::Change, Resource::App(id));
    if has_type(request.headers(), GZIP) {
        return upload(&app, permit, id, request).await;
    }
    let new = body!(request, NewDeploymentRequest);
    let queued = match new {
        NewDeploymentRequest::Rollback { release_id } => {
            deployments::rollback(&app.database, permit, id, &release_id).await
        }
        NewDeploymentRequest::Git {} => deployments::queue_git(&app.database, permit, id).await,
        NewDeploymentRequest::Image { image } => {
            deployments::queue_image(&app.database, permit, id, image.as_deref()).await
        }
    };
    if queued.is_ok() {
        app.deploys.wake();
    }
    respond(
        StatusCode::ACCEPTED,
        queued.map(|found| deployment_info(&found)),
    )
}

/// The upload half of `POST /v1/apps/{id}/deployments`: the body is the
/// archive. It is read only once the caller may deploy and an upload slot
/// is free; the request may then take as long as an upload does.
async fn upload(
    app: &App,
    permit: Authorized<'_, ops::Change>,
    id: AppId,
    request: Request,
) -> Response {
    let slot = match app.deploys.upload_slot() {
        Ok(slot) => slot,
        Err(refused) => return failure(upload_code(&refused)),
    };
    // The request guard always gives one.
    request
        .extensions()
        .get::<Leases>()
        .iter()
        .for_each(|leases| leases.extend(UPLOAD_LEASE));
    let queued = match deployments::queue_upload(&app.database, permit, id).await {
        Ok(queued) => queued,
        Err(error) => return respond::<DeploymentInfo>(StatusCode::ACCEPTED, Err(error)),
    };
    match slot.receive(queued.clone(), request.into_body()).await {
        Ok(()) => answer(StatusCode::ACCEPTED, &deployment_info(&queued)),
        Err(refused) => failure(upload_code(&refused)),
    }
}

/// The answer to an upload that did not go through. The deploy engine has
/// logged why.
fn upload_code(refused: &UploadError) -> ErrorCode {
    match refused {
        UploadError::TooLarge => ErrorCode::PayloadTooLarge,
        UploadError::Invalid(_) | UploadError::Rejected(_) => ErrorCode::ArchiveInvalid,
        UploadError::Internal(_) => ErrorCode::Internal,
        UploadError::Busy
        | UploadError::Stalled
        | UploadError::Gone
        | UploadError::Unprepared(_) => ErrorCode::Unavailable,
    }
}

/// `GET /v1/deployments/{id}`.
pub(super) async fn deployment(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::Deployment(id));
    let found = deployments::deployment(&app.database, permit, id).await;
    respond(StatusCode::OK, found.map(|found| deployment_info(&found)))
}

/// `GET /v1/apps/{id}/releases`.
pub(super) async fn releases(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = caller!(app, peer, &method, &headers);
    let id = id!(&uri);
    let permit = permit_on!(caller, app, ops::Read, Resource::App(id));
    let found = deployments::releases(&app.database, permit, id).await;
    respond(
        StatusCode::OK,
        found.map(|found| Releases {
            releases: found
                .iter()
                .map(|(release, live)| release_info(release, *live))
                .collect(),
        }),
    )
}

/// `body` with `status`, or the answer to what went wrong.
fn respond<T: Serialize>(status: StatusCode, body: Result<T, DeployError>) -> Response {
    match body {
        Ok(body) => answer(status, &body),
        Err(error) => failure(match error {
            DeployError::NotFound => ErrorCode::NotFound,
            DeployError::ReleaseNotFound => ErrorCode::ReleaseNotFound,
            DeployError::NeverLive => ErrorCode::Conflict,
            DeployError::QueueFull => ErrorCode::DeployQueueFull,
            DeployError::NoGitSource => ErrorCode::NoGitSource,
            DeployError::ContainerApp => ErrorCode::ContainerApp,
            DeployError::NotContainerApp => ErrorCode::NotContainerApp,
            DeployError::BuiltFromSource => ErrorCode::BuiltFromSource,
            DeployError::ImageInvalid => ErrorCode::ContainerImageInvalid,
            DeployError::Internal(cause) => {
                error!(
                    error = format!("{cause:#}"),
                    "a deployment operation failed"
                );
                ErrorCode::Internal
            }
        }),
    }
}

/// A deployment, as the API shows it.
fn deployment_info(deployment: &Deployment) -> DeploymentInfo {
    DeploymentInfo {
        id: deployment.id.to_string(),
        app_id: deployment.app_id.to_string(),
        release_id: deployment.release_id.map(|id| id.to_string()),
        kind: match deployment.kind {
            DeploymentKind::Rollback => ApiKind::Rollback,
            DeploymentKind::Upload => ApiKind::Upload,
            DeploymentKind::Git => ApiKind::Git,
            DeploymentKind::Image => ApiKind::Image,
        },
        state: match deployment.state {
            DeploymentState::Queued => ApiState::Queued,
            DeploymentState::Building => ApiState::Building,
            DeploymentState::Starting => ApiState::Starting,
            DeploymentState::Switching => ApiState::Switching,
            DeploymentState::Live => ApiState::Live,
            DeploymentState::Failed => ApiState::Failed,
        },
        failure: deployment.failure.map(|failure| match failure {
            DeploymentFailure::Interrupted => ApiFailure::Interrupted,
            DeploymentFailure::BuildFailed => ApiFailure::BuildFailed,
            DeploymentFailure::StartFailed => ApiFailure::StartFailed,
            DeploymentFailure::HelperFailed => ApiFailure::HelperFailed,
        }),
        actor: deployment.actor.clone(),
        created_at_unix_ms: deployment.created_at_unix_ms,
        finished_at_unix_ms: deployment.finished_at_unix_ms,
    }
}

/// A release, as the API shows it.
fn release_info(release: &Release, live: bool) -> ReleaseInfo {
    let (program_place, program, args) = match &release.run {
        ReleaseRun::Program(start) => {
            let args = start.args.iter().map(ToString::to_string).collect();
            match &start.program {
                StartProgram::Release(path) => (ProgramPlace::Release, path.to_string(), args),
                StartProgram::Toolchain(path) => (ProgramPlace::Toolchain, path.to_string(), args),
            }
        }
        ReleaseRun::Image(image) => (ProgramPlace::Image, image.to_string(), Vec::new()),
        // A Compose app: one "name=image" for each service.
        ReleaseRun::Services(services) => {
            let images = services
                .as_slice()
                .iter()
                .map(|service| format!("{}={}", service.name.as_str(), service.image))
                .collect();
            (ProgramPlace::Image, "compose".to_owned(), images)
        }
    };
    ReleaseInfo {
        id: release.id.to_string(),
        app_id: release.app_id.to_string(),
        program_place,
        program,
        args,
        live,
        created_at_unix_ms: release.created_at_unix_ms,
        live_at_unix_ms: release.live_at_unix_ms,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fmt::Write as _;
    use std::time::Duration;

    use rakitra_api::{APP_DEPLOYMENTS_PATH, APP_PATH, APP_RELEASES_PATH, DEPLOYMENT_PATH};
    use rakitra_core::{AppId, ReleaseId};
    use rakitra_db::{Actor, Database, DeploymentKind, NewApp, StartCommand, StartProgram};
    use serde_json::json;

    use super::super::session::tests::{Fixture, bearer, fixture, fixture_with};
    use super::super::tests::assert_error;
    use super::*;

    fn at(path: &str, id: &str) -> String {
        path.replace("{id}", id)
    }

    fn owner() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    /// The app `web`, straight in the database; its id.
    async fn web(db: &Database) -> AppId {
        crate::workloads::register_main(db).await.unwrap();
        let server = db.servers().await.unwrap()[0].id;
        let project = db
            .create_project(&owner(), &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = db
            .create_environment(&owner(), project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: server,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        db.create_app(&owner(), &new).await.unwrap().id
    }

    /// A release of `app` built and gone live through the database alone,
    /// or only built when `live` is false; its id.
    async fn release(db: &Database, app: AppId, live: bool) -> ReleaseId {
        let queued = db
            .queue_deployment(&owner(), app, DeploymentKind::Upload, None)
            .await
            .unwrap();
        db.take_queued_deployment(app).await.unwrap();
        let start = StartCommand {
            program: StartProgram::Release("bin/server".parse().unwrap()),
            args: vec!["--port=$PORT".parse().unwrap()],
        };
        let (_, release) = db
            .release_built(&owner(), queued.id, ReleaseId::generate(), &start, None)
            .await
            .unwrap();
        if live {
            db.open_next_instance(queued.id).await.unwrap();
            db.go_live(&owner(), queued.id).await.unwrap();
            db.finish_switch(queued.id).await.unwrap();
        }
        release.id
    }

    async fn rollback(
        f: &Fixture,
        auth: &[(&str, String)],
        app: &str,
        release: &str,
    ) -> crate::server::tests::Answer {
        let body = json!({"kind": "rollback", "release_id": release});
        f.send("POST", &at(APP_DEPLOYMENTS_PATH, app), auth, Some(&body))
            .await
    }

    /// A Git source for `app`, straight in the database.
    async fn set_git_source(db: &Database, app: AppId) {
        db.set_git_source(
            &owner(),
            app,
            &"https://example.com/shop/web.git".parse().unwrap(),
            &"main".parse().unwrap(),
        )
        .await
        .unwrap();
    }

    /// A Git deployment asked of the app `app`.
    async fn git(f: &Fixture, auth: &[(&str, String)], app: &str) -> crate::server::tests::Answer {
        let body = json!({"kind": "git"});
        f.send("POST", &at(APP_DEPLOYMENTS_PATH, app), auth, Some(&body))
            .await
    }

    /// `archive` sent as an upload to the app `app`.
    async fn upload(
        f: &Fixture,
        auth: &[(&str, String)],
        app: &str,
        archive: &[u8],
    ) -> crate::server::tests::Answer {
        let mut raw = format!(
            "POST {} HTTP/1.1\r\nHost: rakitra\r\nContent-Type: application/gzip\r\nContent-Length: {}\r\n",
            at(APP_DEPLOYMENTS_PATH, app),
            archive.len()
        );
        for (name, value) in auth {
            write!(raw, "{name}: {value}\r\n").unwrap();
        }
        raw.push_str("\r\n");
        let mut raw = raw.into_bytes();
        raw.extend_from_slice(archive);
        f.raw(&raw).await
    }

    #[tokio::test]
    async fn an_owner_uploads_an_archive_that_becomes_the_source() {
        rakitra_testkit::log::init();
        let f = fixture_with(true).await;
        let app = web(&f.app.database).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let queued = upload(&f, &auth, &app.to_string(), &crate::deploy::test_upload()).await;
        tokio::time::timeout(Duration::from_secs(5), f.woken.notified())
            .await
            .unwrap();

        assert_eq!(queued.status, 202, "{queued:?}");
        let body = queued.json();
        assert_eq!(body["kind"], "upload");
        assert_eq!(body["state"], "queued");
        assert_eq!(body["actor"], "ops");
        let id = body["id"].as_str().unwrap();
        let source = f
            .root
            .as_ref()
            .unwrap()
            .path()
            .join("apps/web/sources")
            .join(id);
        assert_eq!(
            std::fs::read(source.join("app/go.mod")).unwrap(),
            b"module web\n"
        );
        let one = f.send("GET", &at(DEPLOYMENT_PATH, id), &auth, None).await;
        assert_eq!(one.json()["state"], "queued");
    }

    #[tokio::test]
    async fn an_upload_that_is_no_archive_fails_its_deployment() {
        rakitra_testkit::log::init();
        let f = fixture_with(true).await;
        let app = web(&f.app.database).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let app = app.to_string();

        let refused = upload(&f, &auth, &app, b"not a gzip stream").await;
        let listed = f
            .send("GET", &at(APP_DEPLOYMENTS_PATH, &app), &auth, None)
            .await;

        assert_error(&refused, ErrorCode::ArchiveInvalid);
        let listed = listed.json();
        let deployments = listed["deployments"].as_array().unwrap();
        assert_eq!(deployments.len(), 1);
        assert_eq!(deployments[0]["kind"], "upload");
        assert_eq!(deployments[0]["state"], "failed");
        assert_eq!(deployments[0]["failure"], "build_failed");
        let sources = f.root.as_ref().unwrap().path().join("apps/web/sources");
        assert_eq!(std::fs::read_dir(sources).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn an_upload_needs_a_session_an_app_and_an_engine() {
        rakitra_testkit::log::init();
        let f = fixture_with(true).await;
        let app = web(&f.app.database).await.to_string();
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let archive = crate::deploy::test_upload();

        let anonymous = upload(&f, &[], &app, &archive).await;
        let nowhere = upload(&f, &auth, &AppId::generate().to_string(), &archive).await;
        let garbage = upload(&f, &auth, "web", &archive).await;
        drop(f);
        let detached = fixture().await;
        let app = web(&detached.app.database).await.to_string();
        let signed = detached.signed_in("bearer").await;
        let unready = upload(&detached, &[bearer(&signed)], &app, &archive).await;
        let listed = detached
            .send(
                "GET",
                &at(APP_DEPLOYMENTS_PATH, &app),
                &[bearer(&signed)],
                None,
            )
            .await;

        assert_error(&anonymous, ErrorCode::Unauthorized);
        assert_error(&nowhere, ErrorCode::NotFound);
        assert_error(&garbage, ErrorCode::NotFound);
        assert_error(&unready, ErrorCode::Unavailable);
        assert_eq!(listed.json()["deployments"], json!([]));
    }

    #[test]
    fn each_upload_refusal_has_its_answer() {
        rakitra_testkit::log::init();
        let cases = [
            (UploadError::Busy, ErrorCode::Unavailable),
            (UploadError::TooLarge, ErrorCode::PayloadTooLarge),
            (
                UploadError::Invalid(rakitra_build::ArchiveError::TooManyEntries { limit: 1 }),
                ErrorCode::ArchiveInvalid,
            ),
            (UploadError::Stalled, ErrorCode::Unavailable),
            (UploadError::Gone, ErrorCode::Unavailable),
            (
                UploadError::Unprepared(anyhow::anyhow!("helper")),
                ErrorCode::Unavailable,
            ),
            (
                UploadError::Internal(anyhow::anyhow!("disk")),
                ErrorCode::Internal,
            ),
        ];
        for (refused, code) in cases {
            assert_eq!(upload_code(&refused), code, "{refused}");
        }
    }

    #[tokio::test]
    async fn an_owner_rolls_back_and_reads_the_deployment() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        let first = release(db, app, true).await;
        let second = release(db, app, true).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let queued = rollback(&f, &auth, &app.to_string(), &first.to_string()).await;
        tokio::time::timeout(Duration::from_secs(5), f.woken.notified())
            .await
            .unwrap();
        let id = queued.json()["id"].as_str().unwrap().to_owned();
        let one = f.send("GET", &at(DEPLOYMENT_PATH, &id), &auth, None).await;
        let listed = f
            .send(
                "GET",
                &at(APP_DEPLOYMENTS_PATH, &app.to_string()),
                &auth,
                None,
            )
            .await;
        let releases = f
            .send("GET", &at(APP_RELEASES_PATH, &app.to_string()), &auth, None)
            .await;

        assert_eq!(queued.status, 202, "{queued:?}");
        let body = queued.json();
        assert_eq!(body["kind"], "rollback");
        assert_eq!(body["state"], "queued");
        assert_eq!(body["release_id"], first.to_string());
        assert_eq!(body["actor"], "ops");
        assert_eq!(body["failure"], serde_json::Value::Null);
        assert_eq!(one.json(), body);
        let listed = listed.json();
        let ids: Vec<&str> = listed["deployments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], id);
        let releases = releases.json();
        let kept = releases["releases"].as_array().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0]["id"], second.to_string());
        assert_eq!(kept[0]["live"], true);
        assert_eq!(kept[1]["live"], false);
        assert_eq!(kept[0]["program_place"], "release");
        assert_eq!(kept[0]["program"], "bin/server");
        assert_eq!(kept[0]["args"], json!(["--port=$PORT"]));
    }

    #[tokio::test]
    async fn a_rollback_needs_a_release_the_app_kept_live() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        let built = release(db, app, false).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let app = app.to_string();

        let never = rollback(&f, &auth, &app, &built.to_string()).await;
        let unknown = rollback(&f, &auth, &app, &ReleaseId::generate().to_string()).await;
        let garbage = rollback(&f, &auth, &app, "latest").await;
        let nowhere = rollback(
            &f,
            &auth,
            &AppId::generate().to_string(),
            &built.to_string(),
        )
        .await;
        let other_kind = f
            .send(
                "POST",
                &at(APP_DEPLOYMENTS_PATH, &app),
                &auth,
                Some(&json!({"kind": "upload"})),
            )
            .await;

        assert_error(&never, ErrorCode::Conflict);
        assert_error(&unknown, ErrorCode::ReleaseNotFound);
        assert_error(&garbage, ErrorCode::ReleaseNotFound);
        assert_error(&nowhere, ErrorCode::NotFound);
        assert_error(&other_kind, ErrorCode::BadRequest);
    }

    #[tokio::test]
    async fn a_git_deployment_is_queued_for_an_app_with_a_git_source() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let id = app.to_string();

        let without = git(&f, &auth, &id).await;
        let nowhere = git(&f, &auth, &AppId::generate().to_string()).await;
        set_git_source(db, app).await;
        let queued = git(&f, &auth, &id).await;
        tokio::time::timeout(Duration::from_secs(5), f.woken.notified())
            .await
            .unwrap();
        let extra = f
            .send(
                "POST",
                &at(APP_DEPLOYMENTS_PATH, &id),
                &auth,
                Some(&json!({"kind": "git", "branch": "dev"})),
            )
            .await;

        assert_error(&without, ErrorCode::NoGitSource);
        assert_error(&nowhere, ErrorCode::NotFound);
        assert_error(&extra, ErrorCode::BadRequest);
        assert_eq!(queued.status, 202, "{}", queued.body);
        let body = queued.json();
        assert_eq!(body["kind"], "git");
        assert_eq!(body["state"], "queued");
        assert_eq!(body["actor"], "ops");
        assert_eq!(body["app_id"], id);
        assert!(body["release_id"].is_null(), "{body}");
        let waiting = db.deployments(app, None, 10).await.unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].kind, DeploymentKind::Git);
    }

    #[tokio::test]
    async fn at_most_10_deployments_wait() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        let live = release(db, app, true).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        for _ in 0..10 {
            db.queue_deployment(&owner(), app, DeploymentKind::Rollback, Some(live))
                .await
                .unwrap();
        }

        let full = rollback(&f, &auth, &app.to_string(), &live.to_string()).await;

        assert_error(&full, ErrorCode::DeployQueueFull);
    }

    #[tokio::test]
    async fn pages_and_missing_things_are_answered() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        release(db, app, true).await;
        release(db, app, true).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let list = |query: &str| {
            let path = format!("{}{query}", at(APP_DEPLOYMENTS_PATH, &app.to_string()));
            let (f, auth) = (&f, auth.clone());
            async move { f.send("GET", &path, &auth, None).await }
        };

        let newest = list("?limit=1").await;
        let id = newest.json()["deployments"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let older = list(&format!("?before={id}&limit=100")).await;

        assert_eq!(newest.json()["deployments"].as_array().unwrap().len(), 1);
        assert_eq!(older.json()["deployments"].as_array().unwrap().len(), 1);
        assert_ne!(older.json()["deployments"][0]["id"], id.as_str());
        for bad in [
            "?limit=99999",
            "?limit=0",
            "?limit=101",
            "?limit=+1",
            "?before=x",
            "?limit=1&limit=2",
            "?x=1",
            "?limit",
            "?limit=",
        ] {
            assert_error(&list(bad).await, ErrorCode::BadRequest);
        }
        assert_eq!(list("?").await.status, 200);
        let nowhere = AppId::generate().to_string();
        for path in [
            at(APP_DEPLOYMENTS_PATH, &nowhere),
            at(APP_RELEASES_PATH, &nowhere),
            at(
                DEPLOYMENT_PATH,
                &rakitra_core::DeploymentId::generate().to_string(),
            ),
        ] {
            assert_error(
                &f.send("GET", &path, &auth, None).await,
                ErrorCode::NotFound,
            );
        }
    }

    #[tokio::test]
    async fn a_deleted_app_goes_to_the_deploy_engine() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let app = web(&f.app.database).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];

        let deleted = f
            .send("DELETE", &at(APP_PATH, &app.to_string()), &auth, None)
            .await;

        assert_eq!(deleted.status, 204, "{deleted:?}");
        tokio::time::timeout(Duration::from_secs(5), f.woken.notified())
            .await
            .unwrap();
        let waiting = f.app.database.app_cleanups().await.unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].name, "web".parse().unwrap());
    }

    #[test]
    fn a_page_takes_a_deployment_id_and_defaults_its_limit() {
        rakitra_testkit::log::init();
        assert_eq!(
            page(Some("before=0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f")),
            Some(Page {
                before: Some("0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f".parse().unwrap()),
                limit: DEFAULT_DEPLOYMENT_LIMIT,
            })
        );
        assert_eq!(page(None).map(|p| p.limit), Some(20));
    }

    #[tokio::test]
    async fn every_kind_state_and_failure_is_shown() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let engine = owner();
        set_git_source(db, app).await;
        // A git deployment failed while building, an upload while starting,
        // and one more of each kind of failure through the database.
        for (kind, failure) in [
            (
                DeploymentKind::Git,
                rakitra_db::DeploymentFailure::BuildFailed,
            ),
            (
                DeploymentKind::Upload,
                rakitra_db::DeploymentFailure::StartFailed,
            ),
            (
                DeploymentKind::Upload,
                rakitra_db::DeploymentFailure::HelperFailed,
            ),
            (
                DeploymentKind::Upload,
                rakitra_db::DeploymentFailure::Interrupted,
            ),
        ] {
            let queued = db.queue_deployment(&engine, app, kind, None).await.unwrap();
            db.take_queued_deployment(app).await.unwrap();
            db.fail_deployment(&engine, queued.id, failure)
                .await
                .unwrap();
        }
        let building = db
            .queue_deployment(&engine, app, DeploymentKind::Git, None)
            .await
            .unwrap();
        db.take_queued_deployment(app).await.unwrap();
        let start = StartCommand {
            program: StartProgram::Toolchain("node@22/bin/node".parse().unwrap()),
            args: Vec::new(),
        };
        db.release_built(&engine, building.id, ReleaseId::generate(), &start, None)
            .await
            .unwrap();

        let listed = f
            .send(
                "GET",
                &at(APP_DEPLOYMENTS_PATH, &app.to_string()),
                &auth,
                None,
            )
            .await
            .json();
        let releases = f
            .send("GET", &at(APP_RELEASES_PATH, &app.to_string()), &auth, None)
            .await
            .json();

        let shown: Vec<(String, String, String)> = listed["deployments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["kind"].as_str().unwrap().to_owned(),
                    d["state"].as_str().unwrap().to_owned(),
                    d["failure"].as_str().unwrap_or("-").to_owned(),
                )
            })
            .collect();
        let expected = [
            ("git", "starting", "-"),
            ("upload", "failed", "interrupted"),
            ("upload", "failed", "helper_failed"),
            ("upload", "failed", "start_failed"),
            ("git", "failed", "build_failed"),
        ];
        let expected: Vec<_> = expected
            .iter()
            .map(|(a, b, c)| ((*a).to_owned(), (*b).to_owned(), (*c).to_owned()))
            .collect();
        assert_eq!(shown, expected);
        assert_eq!(releases["releases"][0]["program_place"], "toolchain");
        assert_eq!(releases["releases"][0]["live"], false);
    }

    #[tokio::test]
    async fn queued_building_and_switching_deployments_are_shown_as_such() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let db = &f.app.database;
        let app = web(db).await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let queued = db
            .queue_deployment(&owner(), app, DeploymentKind::Upload, None)
            .await
            .unwrap();
        let path = at(DEPLOYMENT_PATH, &queued.id.to_string());
        let state = async || f.send("GET", &path, &auth, None).await.json()["state"].clone();

        assert_eq!(state().await, "queued");
        db.take_queued_deployment(app).await.unwrap();
        assert_eq!(state().await, "building");
        db.force_deployment_state(queued.id, rakitra_db::DeploymentState::Switching)
            .await
            .unwrap();
        assert_eq!(state().await, "switching");
    }
}
