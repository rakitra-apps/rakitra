//! The receivers of Git webhooks (step 3.6c, ADR 0014):
//! `POST /v1/hooks/{id}/github` and `POST /v1/hooks/{id}/gitlab`. They
//! take no session and no CSRF token: the webhook's secret is the only
//! proof of where a delivery comes from.
//!
//! At most [`MAX_HOOK_READS`] bodies are read at once; a delivery past
//! them is answered `503` unread, since anyone can send one. The body is
//! read whole before anything is looked up, and an app that
//! is unknown or has no webhook is checked against a stand-in secret, so
//! the answer (`401` for all of them, and for a wrong signature) does not
//! tell them apart, and the signature check costs the same. Only a delivery that is signed
//! has its event, payload and id read. No answer or log line repeats a
//! header, the body or the secret.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{ErrorCode, JSON, MAX_HOOK_BODY_BYTES};
use rakitra_auth::WebhookSecret;
use rakitra_core::{AppId, WebhookProvider};
use rakitra_db::{Actor, DbError, MAX_QUEUED_DEPLOYMENTS, WebhookPush};
use secrecy::SecretBox;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

use super::{App, failure, has_type, path_segment, throttled};
use crate::access::Peer;
use crate::hooks;
use crate::throttle::Pending;

/// The audit actor of every webhook; its source names the Git host.
const ACTOR: &str = "webhook";

/// How many deliveries may be read at once. Anyone can send one, so this
/// bounds what they hold: 4 bodies of at most 1 MiB.
const MAX_HOOK_READS: usize = 4;

/// What the receivers share across deliveries.
#[derive(Debug)]
pub(crate) struct Receivers {
    /// The places for [`MAX_HOOK_READS`].
    reads: Semaphore,
    /// The places for joins (`super::servers::MAX_JOIN_READS`).
    pub(super) joins: Semaphore,
    /// The places each client holds of either.
    pub(super) reading: super::places::Places,
    /// The same for joins, counted apart from deliveries.
    pub(super) joining: super::places::Places,
    /// Whether a secret that does not open was logged: once is enough, as
    /// anyone who knows the app's id could otherwise fill the log. The
    /// start-up check counts every such secret.
    warned_sealed: AtomicBool,
    /// Whether a delivery turned away for want of a place was logged, once
    /// for the same reason.
    warned_busy: AtomicBool,
}

impl Default for Receivers {
    fn default() -> Self {
        Self {
            reads: Semaphore::new(MAX_HOOK_READS),
            joins: Semaphore::new(super::servers::MAX_JOIN_READS),
            reading: super::places::Places::default(),
            joining: super::places::Places::default(),
            warned_sealed: AtomicBool::new(false),
            warned_busy: AtomicBool::new(false),
        }
    }
}

/// `POST /v1/hooks/{id}/github`.
pub(super) async fn github(State(app): State<App>, request: Request) -> Response {
    receive(&app, WebhookProvider::Github, request).await
}

/// `POST /v1/hooks/{id}/gitlab`.
pub(super) async fn gitlab(State(app): State<App>, request: Request) -> Response {
    receive(&app, WebhookProvider::Gitlab, request).await
}

/// Through the panel, deliveries come from anywhere: a client that keeps
/// failing the signature is made to wait (ADR 0022). `None` for a delivery
/// on the local socket.
fn admit_client<'a>(app: &'a App, request: &Request) -> Result<Option<Pending<'a>>, Response> {
    let Some(client) = request
        .extensions()
        .get::<Peer>()
        .and_then(|peer| peer.client())
    else {
        return Ok(None);
    };
    app.hook_failures
        .admit(&client.to_string(), app.now())
        .map(Some)
        .map_err(|wait| throttled(wait.secs()))
}

/// Checks a delivery from `provider` and, when it is a push to the Git
/// source's branch, records it (ADR 0014, "Endpoint penerima").
async fn receive(app: &App, provider: WebhookProvider, request: Request) -> Response {
    let pending = match admit_client(app, &request) {
        Ok(pending) => pending,
        Err(refused) => return refused,
    };
    let Ok(place) = app.receivers.reads.try_acquire() else {
        if !app.receivers.warned_busy.swap(true, Ordering::Relaxed) {
            warn!(
                "a webhook delivery was turned away: {MAX_HOOK_READS} are being read \
                 (logged once until rakitrad restarts)"
            );
        }
        return failure(ErrorCode::Unavailable);
    };
    let client = request.extensions().get::<Peer>().and_then(|p| p.client());
    let own = client.map(|client| app.receivers.reading.take(client));
    if matches!(own, Some(None)) {
        return failure(ErrorCode::Unavailable);
    }
    let (parts, body) = request.into_parts();
    let read = axum::body::to_bytes(body, MAX_HOOK_BODY_BYTES).await;
    drop((place, own));
    let Ok(body) = read else {
        return failure(ErrorCode::PayloadTooLarge);
    };
    let id: Option<AppId> = path_segment(&parts.uri, 3);
    let found = match id {
        None => None,
        Some(id) => match app.database.git_webhook(&app.keyring, id).await {
            Ok(found) => found,
            Err(DbError::Crypto(_)) => {
                if !app.receivers.warned_sealed.swap(true, Ordering::Relaxed) {
                    warn!(
                        app = %id,
                        "a webhook delivery cannot be checked: the webhook's secret does not \
                         open; create the webhook again (logged once until rakitrad restarts)"
                    );
                }
                None
            }
            Err(cause) => {
                error!(error = %cause, "reading a webhook failed");
                return failure(ErrorCode::Internal);
            }
        },
    };
    let signature = hooks::single(&parts.headers, hooks::signature_header(provider))
        .map_or(&b""[..], HeaderValue::as_bytes);
    // Made for every delivery, so an unknown app costs the same work.
    let standin = WebhookSecret::new(SecretBox::new(Box::new([0; 32])));
    let secret = found.as_ref().map_or(&standin, |(_, secret)| secret);
    let signed = match provider {
        WebhookProvider::Github => secret.verify_github(&body, signature),
        WebhookProvider::Gitlab => secret.verify_gitlab(signature),
    };
    let (Some(id), Some((branch, _)), true) = (id, found, signed) else {
        if let Some(pending) = pending {
            pending.failed();
        }
        return failure(ErrorCode::Unauthorized);
    };
    // Before the event, so a hook set to send a form fails on its first
    // ping, not on its first push.
    if !has_type(&parts.headers, JSON) {
        return failure(ErrorCode::UnsupportedMediaType);
    }
    match hooks::is_push(provider, &parts.headers) {
        Ok(true) => {}
        Ok(false) => return StatusCode::NO_CONTENT.into_response(),
        Err(hooks::Malformed) => return failure(ErrorCode::BadRequest),
    }
    match hooks::pushes_to(&body, &branch) {
        Ok(true) => {}
        Ok(false) => return StatusCode::NO_CONTENT.into_response(),
        Err(hooks::Malformed) => return failure(ErrorCode::BadRequest),
    }
    let Ok(delivery) = hooks::delivery(provider, &parts.headers) else {
        return failure(ErrorCode::BadRequest);
    };
    let recorded = match Actor::new(ACTOR, provider.as_str()) {
        Ok(actor) => {
            app.database
                .record_webhook_push(&actor, id, provider, &delivery)
                .await
        }
        Err(cause) => Err(cause),
    };
    answer(app, recorded, id, provider)
}

/// The answer to a push once it was recorded, or failed to be.
fn answer(
    app: &App,
    recorded: Result<WebhookPush, DbError>,
    id: AppId,
    provider: WebhookProvider,
) -> Response {
    match recorded {
        Ok(push) => {
            if matches!(push, WebhookPush::Queued(_)) {
                app.deploys.wake();
            }
            info!(app = %id, %provider, outcome = outcome(&push), "a webhook push was taken");
            StatusCode::ACCEPTED.into_response()
        }
        // The webhook or the Git source went since the check.
        Err(DbError::NotFound { .. }) => failure(ErrorCode::Unauthorized),
        Err(DbError::Full { .. }) => {
            warn!(
                app = %id,
                %provider,
                max = MAX_QUEUED_DEPLOYMENTS,
                "a webhook push was turned away: the app's deploy queue is full"
            );
            failure(ErrorCode::Unavailable)
        }
        Err(cause) => {
            error!(error = %cause, "recording a webhook push failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// What a push did, for the log.
const fn outcome(push: &WebhookPush) -> &'static str {
    match push {
        WebhookPush::Duplicate => "duplicate",
        WebhookPush::Coalesced(_) => "coalesced",
        WebhookPush::Queued(_) => "queued",
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fmt::Write as _;
    use std::time::Duration;

    use rakitra_api::{GITHUB_HOOK_PATH, GITLAB_HOOK_PATH};
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::{Deployment, DeploymentKind, NewApp};

    use super::super::session::tests::{Fixture, fixture};
    use super::super::tests::assert_error;
    use super::*;
    use crate::server::tests::Answer;

    /// The text of the webhook secret every byte of which is 7.
    const SECRET: &str = "rkh1_0707070707070707070707070707070707070707070707070707070707070707";

    /// A push to `main`, and its signature under [`SECRET`].
    const PUSH: &str = r#"{"ref":"refs/heads/main","after":"0123456789abcdef0123456789abcdef01234567","deleted":false}"#;
    const PUSH_SIGNED: &str =
        "sha256=1f654e62220401c32d5183f0f9c30a395834a73103df057e4e2279a840e3f559";

    /// GitHub's ping, and its signature under [`SECRET`].
    const PING: &str = r#"{"zen":"Keep it logically awesome.","hook_id":1}"#;
    const PING_SIGNED: &str =
        "sha256=8e0556675d854bd71e5cb9a33ee713d1f97cee0801a871769a136c14d1bdaf20";

    fn owner() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    fn secret() -> WebhookSecret {
        WebhookSecret::new(SecretBox::new(Box::new([7; 32])))
    }

    /// The apps `web` (Git source on `main` with the webhook [`SECRET`]),
    /// `api` (Git source, no webhook) and `docs` (no Git source); their ids.
    async fn apps(f: &Fixture) -> [AppId; 3] {
        let db = &f.app.database;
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
        let mut ids = Vec::new();
        for name in ["web", "api", "docs"] {
            let new = NewApp {
                environment_id: environment.id,
                server_id: server,
                name: name.parse().unwrap(),
                memory: None,
                cpu: None,
                runtime: rakitra_core::AppRuntime::Native,
            };
            ids.push(db.create_app(&owner(), &new).await.unwrap().id);
        }
        for id in &ids[..2] {
            let url = "https://github.com/shop/web.git".parse().unwrap();
            db.set_git_source(&owner(), *id, &url, &"main".parse().unwrap())
                .await
                .unwrap();
        }
        db.set_git_webhook(&owner(), &f.keyring, ids[0], &secret())
            .await
            .unwrap();
        [ids[0], ids[1], ids[2]]
    }

    fn at(path: &str, id: &str) -> String {
        path.replace("{id}", id)
    }

    /// A `POST` to `target` with `headers` and `body`.
    fn post(target: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
        let mut raw = format!("POST {target} HTTP/1.1\r\nHost: rakitrad\r\n");
        for (name, value) in headers {
            write!(raw, "{name}: {value}\r\n").unwrap();
        }
        write!(raw, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        raw.into_bytes()
    }

    /// A GitHub push to `main`, signed, as delivery `delivery`.
    async fn github_push(f: &Fixture, app: AppId, delivery: &str) -> Answer {
        let headers = [
            ("Content-Type", "application/json"),
            ("X-GitHub-Event", "push"),
            ("X-GitHub-Delivery", delivery),
            ("X-Hub-Signature-256", PUSH_SIGNED),
        ];
        let target = at(GITHUB_HOOK_PATH, &app.to_string());
        f.raw(&post(&target, &headers, PUSH)).await
    }

    /// A GitLab delivery of `event` with `body` to `app`, with the token
    /// `token` and the headers `more`.
    async fn gitlab(
        f: &Fixture,
        app: &str,
        token: &str,
        event: &str,
        more: &[(&str, &str)],
        body: &str,
    ) -> Answer {
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("X-Gitlab-Event", event),
            ("X-Gitlab-Token", token),
        ];
        headers.extend_from_slice(more);
        f.raw(&post(&at(GITLAB_HOOK_PATH, app), &headers, body))
            .await
    }

    /// A GitLab push of `body` to `web`, as delivery `delivery`.
    async fn gitlab_push(f: &Fixture, app: AppId, delivery: &str, body: &str) -> Answer {
        let key = [("Idempotency-Key", delivery)];
        gitlab(f, &app.to_string(), SECRET, "Push Hook", &key, body).await
    }

    async fn deployments(f: &Fixture, app: AppId) -> Vec<Deployment> {
        f.app.database.deployments(app, None, 100).await.unwrap()
    }

    /// The audit events after the first `skip`, as (actor, action, source).
    async fn events_after(f: &Fixture, skip: usize) -> Vec<(String, String, String)> {
        let events = f.app.database.audit_events(0, 1000).await.unwrap();
        events
            .into_iter()
            .skip(skip)
            .map(|event| (event.actor, event.action, event.source))
            .collect()
    }

    async fn event_count(f: &Fixture) -> usize {
        f.app.database.audit_events(0, 1000).await.unwrap().len()
    }

    fn assert_empty(answer: &Answer, status: u16) {
        assert_eq!(answer.status, status, "{answer:?}");
        assert_eq!(answer.body, "", "{answer:?}");
        assert_eq!(answer.header("cache-control"), Some("no-store"));
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    }

    #[tokio::test]
    async fn a_signed_github_push_queues_one_git_deployment_without_a_session() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let before = event_count(&f).await;

        let first = github_push(&f, web, "72d3162e-cc78-11e3-81ab-4c9367dc0958").await;
        tokio::time::timeout(Duration::from_secs(5), f.woken.notified())
            .await
            .expect("a queued push wakes the deploy engine");
        let resent = github_push(&f, web, "72d3162e-cc78-11e3-81ab-4c9367dc0958").await;

        assert_empty(&first, 202);
        assert_empty(&resent, 202);
        let queued = deployments(&f, web).await;
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(queued[0].kind, DeploymentKind::Git);
        assert_eq!(queued[0].actor, "webhook");
        assert_eq!(
            events_after(&f, before).await,
            [(
                "webhook".to_owned(),
                "deployment.create".to_owned(),
                "github".to_owned()
            )],
            "a resent delivery writes nothing"
        );
    }

    #[tokio::test]
    async fn a_push_while_a_git_deployment_waits_joins_it() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let before = event_count(&f).await;

        let first = gitlab_push(&f, web, "key-1", PUSH).await;
        let second = gitlab_push(&f, web, "key-2", PUSH).await;
        let resent = gitlab_push(&f, web, "key-2", PUSH).await;

        for answer in [&first, &second, &resent] {
            assert_empty(answer, 202);
        }
        assert_eq!(deployments(&f, web).await.len(), 1);
        let source = |action: &str| ("webhook".to_owned(), action.to_owned(), "gitlab".to_owned());
        assert_eq!(
            events_after(&f, before).await,
            [source("deployment.create"), source("deployment.coalesce")]
        );
    }

    #[tokio::test]
    async fn gitlab_names_a_delivery_by_its_event_uuid_without_an_idempotency_key() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let uuid = [(
            "X-Gitlab-Event-UUID",
            "62af4fa1-8bd4-4f9b-9f0f-2c3f9d1d1a5e",
        )];
        let web_id = web.to_string();

        let first = gitlab(&f, &web_id, SECRET, "Push Hook", &uuid, PUSH).await;
        let before = event_count(&f).await;
        let resent = gitlab(&f, &web_id, SECRET, "Push Hook", &uuid, PUSH).await;

        assert_empty(&first, 202);
        assert_empty(&resent, 202);
        assert_eq!(event_count(&f).await, before, "the same delivery");
    }

    #[tokio::test]
    async fn every_delivery_that_is_not_signed_for_a_hooked_app_answers_the_same() {
        let f = fixture().await;
        let [web, api, docs] = apps(&f).await;
        // A webhook whose secret was sealed with a key rakitrad does not
        // hold: it cannot be checked until it is created again.
        let foreign = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[9; 32]).unwrap();
        let foreign = Keyring::new([foreign]).unwrap();
        f.app
            .database
            .set_git_webhook(&owner(), &foreign, api, &secret())
            .await
            .unwrap();
        let before = event_count(&f).await;
        let headers = |signature: &'static str| {
            vec![
                ("Content-Type", "application/json"),
                ("X-GitHub-Event", "push"),
                ("X-GitHub-Delivery", "d-1"),
                ("X-Hub-Signature-256", signature),
            ]
        };
        let github = |app: String, headers: Vec<(&'static str, &'static str)>| {
            let f = &f;
            async move {
                f.raw(&post(&at(GITHUB_HOOK_PATH, &app), &headers, PUSH))
                    .await
            }
        };
        let (web, api, docs) = (web.to_string(), api.to_string(), docs.to_string());
        let mut twice = headers(PUSH_SIGNED);
        twice.push(("X-Hub-Signature-256", PUSH_SIGNED));
        let unsigned: Vec<_> = headers(PUSH_SIGNED).into_iter().take(3).collect();
        let wrong = "sha256=0000000000000000000000000000000000000000000000000000000000000000";
        let upper = PUSH_SIGNED.to_ascii_uppercase().leak();

        let answers = [
            github(AppId::generate().to_string(), headers(PUSH_SIGNED)).await,
            github("not-an-id".to_owned(), headers(PUSH_SIGNED)).await,
            github(api.clone(), headers(PUSH_SIGNED)).await,
            github(docs.clone(), headers(PUSH_SIGNED)).await,
            github(web.clone(), headers(wrong)).await,
            github(web.clone(), headers(PING_SIGNED)).await,
            github(web.clone(), headers(upper)).await,
            github(web.clone(), twice).await,
            github(web.clone(), unsigned).await,
            gitlab(
                &f,
                &web,
                "rkh1_wrong",
                "Push Hook",
                &[("Idempotency-Key", "k")],
                PUSH,
            )
            .await,
            gitlab(
                &f,
                &web,
                PUSH_SIGNED,
                "Push Hook",
                &[("Idempotency-Key", "k")],
                PUSH,
            )
            .await,
            gitlab(
                &f,
                &docs,
                SECRET,
                "Push Hook",
                &[("Idempotency-Key", "k")],
                PUSH,
            )
            .await,
            gitlab(
                &f,
                &api,
                SECRET,
                "Push Hook",
                &[("Idempotency-Key", "k")],
                PUSH,
            )
            .await,
        ];

        for answer in &answers {
            assert_error(answer, ErrorCode::Unauthorized);
            assert_eq!(answer.body, answers[0].body);
        }
        assert_eq!(event_count(&f).await, before, "nothing is recorded");
        for app in [&web, &api, &docs] {
            assert_eq!(deployments(&f, app.parse().unwrap()).await.len(), 0);
        }
    }

    #[tokio::test]
    async fn a_secret_that_does_not_open_is_logged_once() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let foreign = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[9; 32]).unwrap();
        let foreign = Keyring::new([foreign]).unwrap();
        f.app
            .database
            .set_git_webhook(&owner(), &foreign, web, &secret())
            .await
            .unwrap();
        let log = rakitra_testkit::log::capture();
        let sealed = || log.text().matches("secret does not").count();

        let first = gitlab_push(&f, web, "k-1", PUSH).await;
        assert_eq!(sealed(), 1, "the first one is logged");
        let second = gitlab_push(&f, web, "k-2", PUSH).await;
        assert_eq!(sealed(), 1, "and only the first");

        assert_error(&first, ErrorCode::Unauthorized);
        assert_error(&second, ErrorCode::Unauthorized);
        assert!(!log.text().contains(SECRET), "no secret in the log");
    }

    #[tokio::test]
    async fn events_other_than_a_push_are_taken_and_do_nothing() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let ping = [
            ("Content-Type", "application/json"),
            ("X-GitHub-Event", "ping"),
            ("X-GitHub-Delivery", "d-ping"),
            ("X-Hub-Signature-256", PING_SIGNED),
        ];
        let target = at(GITHUB_HOOK_PATH, &web.to_string());
        let before = event_count(&f).await;

        let mut as_form = ping;
        as_form[0].1 = "application/x-www-form-urlencoded";
        let form_ping = f.raw(&post(&target, &as_form, PING)).await;
        let pinged = f.raw(&post(&target, &ping, PING)).await;
        let tag = gitlab(&f, &web.to_string(), SECRET, "Tag Push Hook", &[], PUSH).await;
        let merge = gitlab(&f, &web.to_string(), SECRET, "Merge Request Hook", &[], "x").await;

        for answer in [&pinged, &tag, &merge] {
            assert_empty(answer, 204);
        }
        assert_error(&form_ping, ErrorCode::UnsupportedMediaType);
        assert_eq!(event_count(&f).await, before);
        assert_eq!(deployments(&f, web).await.len(), 0);
    }

    #[tokio::test]
    async fn a_push_elsewhere_records_nothing_not_even_its_delivery() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let before = event_count(&f).await;

        let mut answers = Vec::new();
        for body in [
            r#"{"ref":"refs/heads/dev"}"#,
            r#"{"ref":"refs/tags/main"}"#,
            r#"{"ref":"refs/heads/main","deleted":true}"#,
            r#"{"ref":"refs/heads/main","after":"0000000000000000000000000000000000000000"}"#,
        ] {
            answers.push(gitlab_push(&f, web, "same", body).await);
        }

        for answer in &answers {
            assert_empty(answer, 204);
        }
        assert_eq!(event_count(&f).await, before);
        // The delivery id was not kept: the same id for the branch queues.
        assert_empty(&gitlab_push(&f, web, "same", PUSH).await, 202);
        assert_eq!(deployments(&f, web).await.len(), 1);
    }

    #[tokio::test]
    async fn a_signed_delivery_that_is_not_what_the_host_sends_is_refused() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let web = web.to_string();
        let key = [("Idempotency-Key", "k")];
        let no_event: Vec<_> = [
            ("Content-Type", "application/json"),
            ("X-Gitlab-Token", SECRET),
            ("Idempotency-Key", "k"),
        ]
        .to_vec();
        let as_form = [
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("X-Gitlab-Event", "Push Hook"),
            ("X-Gitlab-Token", SECRET),
            ("Idempotency-Key", "k"),
        ];
        let before = event_count(&f).await;

        let missing_event = f
            .raw(&post(&at(GITLAB_HOOK_PATH, &web), &no_event, PUSH))
            .await;
        let form = f
            .raw(&post(&at(GITLAB_HOOK_PATH, &web), &as_form, PUSH))
            .await;
        let not_json = gitlab(&f, &web, SECRET, "Push Hook", &key, "ref=main").await;
        let no_ref = gitlab(&f, &web, SECRET, "Push Hook", &key, "{}").await;
        let no_delivery = gitlab(&f, &web, SECRET, "Push Hook", &[], PUSH).await;
        let bad_delivery = gitlab(
            &f,
            &web,
            SECRET,
            "Push Hook",
            &[("Idempotency-Key", "a b")],
            PUSH,
        )
        .await;

        assert_error(&missing_event, ErrorCode::BadRequest);
        assert_error(&form, ErrorCode::UnsupportedMediaType);
        assert_error(&not_json, ErrorCode::BadRequest);
        assert_error(&no_ref, ErrorCode::BadRequest);
        assert_error(&no_delivery, ErrorCode::BadRequest);
        assert_error(&bad_delivery, ErrorCode::BadRequest);
        assert_eq!(event_count(&f).await, before);
    }

    #[tokio::test]
    async fn a_body_over_one_mib_is_refused_declared_or_chunked() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let target = at(GITLAB_HOOK_PATH, &web.to_string());
        let declared = format!(
            "POST {target} HTTP/1.1\r\nHost: rakitrad\r\nContent-Length: {}\r\n\r\n",
            MAX_HOOK_BODY_BYTES + 1
        );
        let mut chunked = format!(
            "POST {target} HTTP/1.1\r\nHost: rakitrad\r\nTransfer-Encoding: chunked\r\n\r\n"
        )
        .into_bytes();
        let chunk = vec![b' '; 64 * 1024];
        for _ in 0..=MAX_HOOK_BODY_BYTES / chunk.len() {
            chunked.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            chunked.extend_from_slice(&chunk);
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let mut largest = String::from(r#"{"ref":"refs/heads/main","pad":""#);
        largest.push_str(&" ".repeat(MAX_HOOK_BODY_BYTES - largest.len() - 2));
        largest.push_str(r#""}"#);

        assert_error(
            &f.raw(declared.as_bytes()).await,
            ErrorCode::PayloadTooLarge,
        );
        assert_error(&f.raw(&chunked).await, ErrorCode::PayloadTooLarge);
        assert_eq!(largest.len(), MAX_HOOK_BODY_BYTES);
        assert_empty(&gitlab_push(&f, web, "big", &largest).await, 202);
    }

    #[tokio::test]
    async fn a_full_queue_turns_a_push_away_so_the_host_can_resend_it() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        for _ in 0..MAX_QUEUED_DEPLOYMENTS {
            f.app
                .database
                .queue_deployment(&owner(), web, DeploymentKind::Upload, None)
                .await
                .unwrap();
        }
        let before = event_count(&f).await;

        let full = gitlab_push(&f, web, "late", PUSH).await;

        assert_error(&full, ErrorCode::Unavailable);
        assert_eq!(event_count(&f).await, before);
        assert_eq!(deployments(&f, web).await.len(), MAX_QUEUED_DEPLOYMENTS);
    }

    #[tokio::test]
    async fn deliveries_past_the_ones_being_read_are_turned_away_unread() {
        let f = fixture().await;
        let [web, ..] = apps(&f).await;
        let all = u32::try_from(MAX_HOOK_READS).unwrap();
        let reading = f.app.receivers.reads.try_acquire_many(all).unwrap();
        let log = rakitra_testkit::log::capture();
        let turned_away = || log.text().matches("delivery was turned away").count();

        let busy = gitlab_push(&f, web, "busy", PUSH).await;
        assert_eq!(turned_away(), 1, "the first one is logged");
        let again = gitlab_push(&f, web, "busy", PUSH).await;
        assert_eq!(turned_away(), 1, "and only the first");
        drop(reading);
        let read = gitlab_push(&f, web, "busy", PUSH).await;
        let next = gitlab_push(&f, web, "next", PUSH).await;

        assert_error(&busy, ErrorCode::Unavailable);
        assert_error(&again, ErrorCode::Unavailable);
        assert_empty(&read, 202);
        assert_empty(&next, 202);
        // A place is held only while a body is read.
        assert_eq!(f.app.receivers.reads.available_permits(), MAX_HOOK_READS);
    }

    #[test]
    fn each_outcome_has_its_own_name() {
        let deployment = rakitra_core::DeploymentId::generate();
        assert_eq!(outcome(&WebhookPush::Duplicate), "duplicate");
        assert_eq!(outcome(&WebhookPush::Coalesced(deployment)), "coalesced");
    }
}
