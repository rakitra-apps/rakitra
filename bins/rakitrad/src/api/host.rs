//! The host's firewall and hardening (step 6.4, ADR 0025): root, on the
//! server's own socket, asks `rakitrad`, which asks `rakitra-helper`. The
//! helper accepts nobody else, so this is the only way in for `rakitra
//! setup`.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rakitra_api::{ErrorCode, FirewallRequest, HardenRequest, HardenStep};
use rakitra_ipc::helper::{self, HelperFailure, HelperRequest, HelperResponse, SshPort};
use rakitra_runtime::RuntimeError;
use tracing::error;

use super::{App, failure};
use crate::access::{Peer, ops};
use rakitra_db::Actor;

/// What the helper's answer means to the caller.
fn code(answer: Result<HelperResponse, RuntimeError>) -> Option<ErrorCode> {
    match answer {
        Ok(HelperResponse::Done) => None,
        Ok(_) | Err(RuntimeError::UnexpectedAnswer) => Some(ErrorCode::Internal),
        Err(RuntimeError::Refused(
            HelperFailure::FirewallPending
            | HelperFailure::NothingPending
            | HelperFailure::NoSshKey
            | HelperFailure::NotInstalled,
        )) => Some(ErrorCode::Conflict),
        Err(other) => {
            error!(error = format!("{other:#}"), "a host request failed");
            Some(ErrorCode::Unavailable)
        }
    }
}

/// `204` when `answer` is the helper's `Done` and the change is audited,
/// else the answer to what went wrong.
async fn finish(
    app: &App,
    actor: &Actor,
    action: &str,
    target: &str,
    answer: Result<HelperResponse, RuntimeError>,
) -> Response {
    if let Some(refused) = code(answer) {
        return failure(refused);
    }
    // The change is made already; a failed record is logged, not undone.
    if let Err(cause) = app.database.record_host_change(actor, action, target).await {
        error!(error = %cause, "recording a host change failed");
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /v1/host/firewall`.
pub(super) async fn apply_firewall(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::HardenHost);
    let new = body!(request, FirewallRequest);
    let Ok(ssh_port) = SshPort::try_from(new.ssh_port) else {
        return failure(ErrorCode::BadRequest);
    };
    let answer = app
        .helper
        .ask(HelperRequest::ApplyFirewall { ssh_port })
        .await;
    finish(
        &app,
        permit.actor(),
        "host.firewall",
        &ssh_port.get().to_string(),
        answer,
    )
    .await
}

/// `POST /v1/host/firewall/confirm`.
pub(super) async fn confirm_firewall(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::HardenHost);
    let answer = app.helper.ask(HelperRequest::ConfirmFirewall).await;
    finish(
        &app,
        permit.actor(),
        "host.firewall.confirm",
        "firewall",
        answer,
    )
    .await
}

/// The step as the helper names it, and as the audit log does.
fn step_name(step: HardenStep) -> (&'static str, helper::HardenStep) {
    match step {
        HardenStep::Sysctl => ("sysctl", helper::HardenStep::Sysctl),
        HardenStep::Swap => ("swap", helper::HardenStep::Swap),
        HardenStep::AutoUpdates => ("auto_updates", helper::HardenStep::AutoUpdates),
        HardenStep::Ssh => ("ssh", helper::HardenStep::Ssh),
    }
}

/// `POST /v1/host/harden`.
pub(super) async fn harden(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::HardenHost);
    let new = body!(request, HardenRequest);
    let (name, step) = step_name(new.step);
    let answer = app.helper.ask(HelperRequest::Harden { step }).await;
    finish(&app, permit.actor(), "host.harden", name, answer).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::body::Body;
    use axum::http::Method;
    use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
    use rakitra_api::{HOST_FIREWALL_CONFIRM_PATH, HOST_FIREWALL_PATH, HOST_HARDEN_PATH};
    use rakitra_runtime::HelperClient;
    use serde_json::{Value, json};

    use super::super::session::tests::{Fixture, fixture, parts};
    use super::*;
    use crate::login::tests::PASSWORD;

    enum Call {
        Firewall,
        Confirm,
        Harden,
    }

    /// `call` made by `peer` with `token` and `body`, to a helper that is
    /// not there.
    async fn ask(
        f: &Fixture,
        call: Call,
        peer: Peer,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let missing = std::path::PathBuf::from("/nonexistent/rakitra-helper.sock");
        let app = f.app.clone().with_helper(HelperClient::new(missing));
        let path = match call {
            Call::Firewall => HOST_FIREWALL_PATH,
            Call::Confirm => HOST_FIREWALL_CONFIRM_PATH,
            Call::Harden => HOST_HARDEN_PATH,
        };
        let mut builder = Request::builder().method(Method::POST).uri(path);
        if let Some(token) = token {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = match body {
            Some(body) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        let (state, peer) = (State(app), Extension(peer));
        let response = match call {
            Call::Firewall => apply_firewall(state, peer, request).await,
            Call::Confirm => confirm_firewall(state, peer, request).await,
            Call::Harden => harden(state, peer, request).await,
        };
        let (status, _, body) = parts(response).await;
        (status, body)
    }

    async fn token(f: &Fixture) -> String {
        let body = json!({"username": "ops", "password": PASSWORD, "transport": "bearer"});
        let answer = f.sign_in(&body).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        answer.json()["token"].as_str().unwrap().to_owned()
    }

    fn port(port: u16) -> Value {
        json!({"ssh_port": port})
    }

    fn step(step: &str) -> Value {
        json!({"step": step})
    }

    #[tokio::test]
    async fn a_change_that_is_made_is_answered_even_when_its_record_cannot_be_kept() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let actor = Actor::new("root", "socket").unwrap();

        let recorded = finish(
            &f.app,
            &actor,
            "host.harden",
            "swap",
            Ok(HelperResponse::Done),
        )
        .await;
        assert_eq!(recorded.status(), StatusCode::NO_CONTENT);
        assert!(
            f.app
                .database
                .audit_events(0, 1000)
                .await
                .unwrap()
                .iter()
                .any(|event| event.action == "host.harden")
        );

        f.app.database.fail_call(0);
        let unrecorded = finish(
            &f.app,
            &actor,
            "host.firewall",
            "22",
            Ok(HelperResponse::Done),
        )
        .await;
        assert_eq!(
            unrecorded.status(),
            StatusCode::NO_CONTENT,
            "the change stands"
        );
        assert!(
            f.app
                .database
                .audit_events(0, 1000)
                .await
                .unwrap()
                .iter()
                .all(|event| event.action != "host.firewall")
        );
    }

    #[tokio::test]
    async fn root_without_a_session_reaches_the_helper_and_finds_it_missing() {
        rakitra_testkit::log::init();
        let f = fixture().await;

        let firewall = ask(&f, Call::Firewall, Peer::new(0), None, Some(port(22))).await;
        let confirm = ask(&f, Call::Confirm, Peer::new(0), None, None).await;
        let harden = ask(&f, Call::Harden, Peer::new(0), None, Some(step("swap"))).await;

        for (status, body) in [firewall, confirm, harden] {
            assert_eq!(status, 503, "{body}");
            assert_eq!(body["error"]["code"], "unavailable");
        }
        // Nothing was done, so nothing is audited.
        let events = f.app.database.audit_events(0, 1000).await.unwrap();
        assert!(
            events
                .iter()
                .all(|event| !event.action.starts_with("host."))
        );
    }

    #[tokio::test]
    async fn an_owner_may_not_do_it_even_signed_in() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let token = token(&f).await;

        let firewall = ask(
            &f,
            Call::Firewall,
            Peer::new(1000),
            Some(&token),
            Some(port(22)),
        )
        .await;
        let confirm = ask(&f, Call::Confirm, Peer::new(1000), Some(&token), None).await;
        let harden = ask(
            &f,
            Call::Harden,
            Peer::new(1000),
            Some(&token),
            Some(step("ssh")),
        )
        .await;

        for (status, body) in [firewall, confirm, harden] {
            assert_eq!(status, 403, "{body}");
            assert_eq!(body["error"]["code"], "forbidden");
        }
    }

    #[tokio::test]
    async fn someone_other_than_root_without_a_session_is_turned_away() {
        rakitra_testkit::log::init();
        let f = fixture().await;

        let firewall = ask(&f, Call::Firewall, Peer::new(1000), None, Some(port(22))).await;
        let harden = ask(&f, Call::Harden, Peer::new(1000), None, Some(step("ssh"))).await;

        for (status, body) in [firewall, harden] {
            assert_eq!(status, 401, "{body}");
            assert_eq!(body["error"]["code"], "unauthorized");
        }
    }

    #[tokio::test]
    async fn a_port_that_cannot_be_the_ssh_port_is_refused_before_the_helper_is_asked() {
        rakitra_testkit::log::init();
        let f = fixture().await;

        for bad in [0, 80, 443, 20_000, 25_000, 29_999] {
            let (status, body) = ask(&f, Call::Firewall, Peer::new(0), None, Some(port(bad))).await;
            assert_eq!(status, 400, "{bad}: {body}");
            assert_eq!(body["error"]["code"], "bad_request");
        }
        for good in [1, 22, 2222, 19_999, 30_000, 65_535] {
            let (status, _) = ask(&f, Call::Firewall, Peer::new(0), None, Some(port(good))).await;
            assert_eq!(status, 503, "{good}");
        }
    }

    #[tokio::test]
    async fn a_body_that_is_not_the_documented_one_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;

        let seen = [
            ask(&f, Call::Harden, Peer::new(0), None, Some(step("reboot"))).await,
            ask(&f, Call::Harden, Peer::new(0), None, Some(json!({}))).await,
            ask(&f, Call::Harden, Peer::new(0), None, None).await,
            ask(
                &f,
                Call::Firewall,
                Peer::new(0),
                None,
                Some(json!({"ssh_port": 22, "x": 1})),
            )
            .await,
        ];

        // The third has no body and no content type: not JSON at all.
        for ((status, body), expected) in seen.into_iter().zip([400, 400, 415, 400]) {
            assert_eq!(status, expected, "{body}");
        }
    }

    #[test]
    fn what_the_helper_refuses_is_a_conflict_and_what_it_cannot_do_is_unavailable() {
        rakitra_testkit::log::init();
        for refused in [
            HelperFailure::FirewallPending,
            HelperFailure::NothingPending,
            HelperFailure::NoSshKey,
            HelperFailure::NotInstalled,
        ] {
            assert_eq!(
                code(Err(RuntimeError::Refused(refused))),
                Some(ErrorCode::Conflict)
            );
        }
        assert_eq!(
            code(Err(RuntimeError::Refused(HelperFailure::CommandFailed))),
            Some(ErrorCode::Unavailable)
        );
        assert_eq!(code(Ok(HelperResponse::Done)), None);
        assert_eq!(code(Ok(HelperResponse::Pong)), Some(ErrorCode::Internal));
        assert_eq!(
            code(Err(RuntimeError::UnexpectedAnswer)),
            Some(ErrorCode::Internal)
        );
    }

    #[test]
    fn every_step_has_the_name_the_audit_log_shows() {
        rakitra_testkit::log::init();
        let all = [
            (HardenStep::Sysctl, "sysctl", helper::HardenStep::Sysctl),
            (HardenStep::Swap, "swap", helper::HardenStep::Swap),
            (
                HardenStep::AutoUpdates,
                "auto_updates",
                helper::HardenStep::AutoUpdates,
            ),
            (HardenStep::Ssh, "ssh", helper::HardenStep::Ssh),
        ];
        for (api, name, helped) in all {
            assert_eq!(step_name(api), (name, helped));
        }
    }
}
