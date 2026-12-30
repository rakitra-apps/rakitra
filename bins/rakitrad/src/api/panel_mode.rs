//! The panel's mode (step 5.7d, ADR 0022): reading it, switching it and
//! confirming a switch.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use rakitra_api::{ErrorCode, PanelMode, PanelModeRequest, PanelPending, PanelStatus};
use serde::Serialize;
use tracing::error;

use super::{App, answer, failure};
use crate::access::{Caller, Peer, Principal, ops};
use crate::panel::{self, PanelError, Status, Via};

/// Where `caller`'s request came from.
fn via(caller: &Caller) -> Via {
    Via {
        on_panel: caller.on_panel_socket(),
        root: matches!(caller.principal, Principal::Root),
    }
}

/// The mode as the API shows it.
fn status_info(status: &Status) -> PanelStatus {
    let mode = |public| {
        if public {
            PanelMode::Public
        } else {
            PanelMode::Private
        }
    };
    PanelStatus {
        mode: mode(status.public),
        domain: status.domain.clone(),
        pending: status.pending.map(|pending| PanelPending {
            back_to: mode(pending.back_to_public),
            deadline_unix_ms: pending.deadline_unix_ms,
        }),
    }
}

/// `body` as `200`, or the answer to what went wrong.
fn respond<T: Serialize>(body: Result<T, PanelError>) -> Response {
    match body {
        Ok(body) => answer(StatusCode::OK, &body),
        Err(refused) => failure(match refused {
            PanelError::NotReady => ErrorCode::PanelNotReady,
            PanelError::WrongPath => ErrorCode::PanelWrongPath,
            PanelError::NothingPending => ErrorCode::NotFound,
            PanelError::SudoEnded => ErrorCode::ReauthRequired,
            PanelError::Internal(cause) => {
                error!(
                    error = format!("{cause:#}"),
                    "a panel mode operation failed"
                );
                ErrorCode::Internal
            }
        }),
    }
}

/// `GET /v1/panel`.
pub(super) async fn show(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Read);
    respond(
        panel::status(&app.database, permit)
            .await
            .map(|status| status_info(&status)),
    )
}

/// `PUT /v1/panel/mode`.
pub(super) async fn set(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::SetPanelMode);
    let new = body!(request, PanelModeRequest);
    let public = new.mode == PanelMode::Public;
    let done = panel::set_mode(&app.database, permit, via(&caller), public, app.now()).await;
    if done.is_ok() {
        app.routes.notify();
    }
    respond(done.map(|status| status_info(&status)))
}

/// `POST /v1/panel/confirm`.
pub(super) async fn confirm(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::Change);
    respond(
        panel::confirm(&app.database, permit, via(&caller))
            .await
            .map(|status| status_info(&status)),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::IpAddr;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Method;
    use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
    use rakitra_api::{PANEL_CONFIRM_PATH, PANEL_MODE_PATH, PANEL_PATH};
    use rakitra_core::CertificateId;
    use rakitra_db::{Actor, NewCertificate};
    use serde_json::{Value, json};
    use zeroize::Zeroizing;

    use super::super::session::tests::{Fixture, MINUTE_MS, NOW, fixture, parts};
    use super::*;
    use crate::login::tests::PASSWORD;

    const DAY_MS: i64 = 86_400_000;

    fn local() -> Peer {
        Peer::new(1000)
    }

    fn panel_side() -> Peer {
        Peer::new(1000).on_panel("203.0.113.7".parse::<IpAddr>().unwrap())
    }

    fn root() -> Peer {
        Peer::new(0)
    }

    enum Call {
        Show,
        Set,
        Confirm,
    }

    /// `call` made by `peer` with `token`, and `body` if there is one.
    async fn ask(
        f: &Fixture,
        call: Call,
        peer: Peer,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let (method, path) = match call {
            Call::Show => (Method::GET, PANEL_PATH),
            Call::Set => (Method::PUT, PANEL_MODE_PATH),
            Call::Confirm => (Method::POST, PANEL_CONFIRM_PATH),
        };
        let mut builder = Request::builder().method(method).uri(path);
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
        let (state, peer) = (State(f.app.clone()), Extension(peer));
        let response = match call {
            Call::Show => show(state, peer, request).await,
            Call::Set => set(state, peer, request).await,
            Call::Confirm => confirm(state, peer, request).await,
        };
        let (status, _, body) = parts(response).await;
        (status, body)
    }

    fn switch(mode: &str) -> Value {
        json!({"mode": mode})
    }

    /// Signs `ops` in, with a recovery code when it has a second factor.
    async fn sign_in(f: &Fixture, code: Option<&str>) -> String {
        let mut body = json!({"username": "ops", "password": PASSWORD, "transport": "bearer"});
        if let Some(code) = code {
            body["second_factor"] = json!({"recovery_code": code});
        }
        let answer = f.sign_in(&body).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        answer.json()["token"].as_str().unwrap().to_owned()
    }

    fn owner() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    async fn set_domain(f: &Fixture) -> rakitra_db::Domain {
        f.app
            .database
            .set_panel_domain(&owner(), &"panel.example.com".parse().unwrap())
            .await
            .unwrap()
    }

    async fn certify(f: &Fixture, domain: &rakitra_db::Domain, not_after: i64) {
        let new = NewCertificate {
            id: CertificateId::generate(),
            chain: "chain".to_owned(),
            key: Zeroizing::new("key".to_owned()),
            not_before_unix_ms: NOW - DAY_MS,
            not_after_unix_ms: not_after,
        };
        f.app
            .database
            .set_certificate(&owner(), &f.keyring, domain.id, &new)
            .await
            .unwrap();
    }

    /// A server that can go public: a domain with a certificate, and an
    /// owner with a second factor, signed in once with each recovery code.
    async fn ready() -> (Fixture, Vec<String>) {
        let f = fixture().await;
        let codes = super::super::session::tests::enroll(&f).await;
        let domain = set_domain(&f).await;
        certify(&f, &domain, NOW + 30 * DAY_MS).await;
        (f, codes)
    }

    #[tokio::test]
    async fn going_public_waits_to_be_confirmed_through_the_panel() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        let token = sign_in(&f, Some(&codes[0])).await;
        let before = ask(&f, Call::Show, local(), Some(&token), None).await;

        let set = ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await;
        let early = ask(&f, Call::Confirm, local(), Some(&token), None).await;
        let confirmed = ask(&f, Call::Confirm, panel_side(), Some(&token), None).await;
        let again = ask(&f, Call::Confirm, panel_side(), Some(&token), None).await;

        assert_eq!(
            before.1,
            json!({"mode": "private", "domain": "panel.example.com"})
        );
        assert_eq!(set.0, 200, "{set:?}");
        assert_eq!(set.1["mode"], "public");
        assert_eq!(set.1["pending"]["back_to"], "private");
        assert_eq!(
            set.1["pending"]["deadline_unix_ms"],
            NOW + panel::CONFIRM_WITHIN_MS
        );
        assert_eq!(early.1["error"]["code"], "panel_wrong_path");
        assert_eq!(confirmed.0, 200, "{confirmed:?}");
        assert_eq!(confirmed.1["mode"], "public");
        assert!(confirmed.1.get("pending").is_none());
        assert_eq!(again.1["error"]["code"], "not_found");
        assert!(f.app.database.panel_is_public().await.unwrap());
    }

    #[tokio::test]
    async fn going_public_needs_a_domain_a_valid_certificate_and_an_owner_with_a_second_factor() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let codes = super::super::session::tests::enroll(&f).await;
        let token = sign_in(&f, Some(&codes[0])).await;
        let mut seen = Vec::new();

        seen.push(ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await);
        let domain = set_domain(&f).await;
        seen.push(ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await);
        certify(&f, &domain, NOW).await;
        seen.push(ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await);
        certify(&f, &domain, NOW + DAY_MS).await;
        f.app
            .database
            .remove_totp(&owner(), f.user.id, None)
            .await
            .unwrap();
        let plain = sign_in(&f, None).await;
        seen.push(ask(&f, Call::Set, local(), Some(&plain), Some(switch("public"))).await);

        for (status, body) in &seen {
            assert_eq!(*status, 409, "{body}");
            assert_eq!(body["error"]["code"], "panel_not_ready");
        }
        assert!(!f.app.database.panel_is_public().await.unwrap());
        assert_eq!(f.app.database.panel_revert().await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_member_with_a_second_factor_does_not_open_the_panel_to_the_public() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let member = f
            .app
            .database
            .create_user(
                &owner(),
                &"eve".parse().unwrap(),
                rakitra_db::Role::Member,
                &crate::login::tests::hash(),
            )
            .await
            .unwrap();
        super::super::session::tests::enroll_at(&f.app.database, &f.keyring, &member).await;
        let domain = set_domain(&f).await;
        certify(&f, &domain, NOW + 30 * DAY_MS).await;
        let token = sign_in(&f, None).await;

        let (status, body) =
            ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await;

        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"]["code"], "panel_not_ready");
        assert!(!f.app.database.panel_is_public().await.unwrap());
    }

    #[tokio::test]
    async fn going_private_is_done_from_the_server_and_confirmed_there() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        f.app
            .database
            .set_panel_mode(&owner(), true, None)
            .await
            .unwrap();
        let token = sign_in(&f, Some(&codes[0])).await;

        let through_panel = ask(
            &f,
            Call::Set,
            panel_side(),
            Some(&token),
            Some(switch("private")),
        )
        .await;
        let set = ask(
            &f,
            Call::Set,
            local(),
            Some(&token),
            Some(switch("private")),
        )
        .await;
        let wrong = ask(&f, Call::Confirm, panel_side(), Some(&token), None).await;
        let confirmed = ask(&f, Call::Confirm, local(), Some(&token), None).await;

        assert_eq!(through_panel.1["error"]["code"], "panel_wrong_path");
        assert_eq!(set.0, 200, "{set:?}");
        assert_eq!(set.1["mode"], "private");
        assert_eq!(set.1["pending"]["back_to"], "public");
        assert_eq!(wrong.1["error"]["code"], "panel_wrong_path");
        assert_eq!(confirmed.0, 200, "{confirmed:?}");
        assert!(confirmed.1.get("pending").is_none());
        assert!(!f.app.database.panel_is_public().await.unwrap());
    }

    #[tokio::test]
    async fn root_on_the_server_socket_switches_at_once_with_only_a_domain() {
        rakitra_testkit::log::init();
        let f = fixture().await;

        let none = ask(&f, Call::Set, root(), None, Some(switch("public"))).await;
        set_domain(&f).await;
        let public = ask(&f, Call::Set, root(), None, Some(switch("public"))).await;
        let private = ask(&f, Call::Set, root(), None, Some(switch("private"))).await;
        let shown = ask(&f, Call::Show, root(), None, None).await;
        let confirmed = ask(&f, Call::Confirm, root(), None, None).await;

        assert_eq!(none.1["error"]["code"], "panel_not_ready");
        assert_eq!(public.0, 200, "{public:?}");
        assert_eq!(public.1["mode"], "public");
        assert!(public.1.get("pending").is_none());
        assert_eq!(private.1["mode"], "private");
        assert_eq!(shown.0, 401, "{shown:?}");
        assert_eq!(confirmed.0, 401, "{confirmed:?}");
    }

    #[tokio::test]
    async fn switching_needs_sudo_mode_and_a_known_mode() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        let token = sign_in(&f, Some(&codes[0])).await;

        let unknown = ask(&f, Call::Set, local(), Some(&token), Some(switch("open"))).await;
        let empty = ask(&f, Call::Set, local(), Some(&token), Some(json!({}))).await;
        f.at(NOW + 11 * MINUTE_MS);
        let stale = ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await;
        let none = ask(&f, Call::Set, local(), None, Some(switch("public"))).await;

        assert_eq!(unknown.0, 400, "{unknown:?}");
        assert_eq!(empty.0, 400, "{empty:?}");
        assert_eq!(stale.1["error"]["code"], "reauth_required");
        assert_eq!(none.0, 401, "{none:?}");
        assert!(!f.app.database.panel_is_public().await.unwrap());
    }

    #[tokio::test]
    async fn a_switch_nobody_confirms_is_undone_by_the_timer() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        let token = sign_in(&f, Some(&codes[0])).await;
        ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await;
        let routes = crate::proxy_routes::RoutesChanged::default();
        let mut changed = routes.subscribe();
        let deadline = NOW + panel::CONFIRM_WITHIN_MS;

        let early = panel::revert_if_due(&f.app.database, deadline - 1).await;
        let timer = tokio::spawn(panel::keep_to_the_deadline(
            f.app.database.clone(),
            routes,
            move || deadline,
            Duration::from_millis(10),
        ));
        let told = tokio::time::timeout(Duration::from_secs(20), changed.changed()).await;
        timer.abort();

        assert!(!early.unwrap());
        assert!(told.is_ok());
        assert!(!f.app.database.panel_is_public().await.unwrap());
        assert_eq!(f.app.database.panel_revert().await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_unconfirmed_close_does_not_reopen_a_panel_that_is_no_longer_fit() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        f.app
            .database
            .set_panel_mode(&owner(), true, None)
            .await
            .unwrap();
        let token = sign_in(&f, Some(&codes[0])).await;
        ask(
            &f,
            Call::Set,
            local(),
            Some(&token),
            Some(switch("private")),
        )
        .await;
        // The certificate lapses while the switch waits.
        let deadline = NOW + panel::CONFIRM_WITHIN_MS + 100 * 24 * 60 * MINUTE_MS;

        let undone = panel::revert_if_due(&f.app.database, deadline).await;

        assert!(undone.unwrap());
        assert!(!f.app.database.panel_is_public().await.unwrap());
        assert_eq!(f.app.database.panel_revert().await.unwrap(), None);
    }

    #[tokio::test]
    async fn every_refusal_has_its_answer() {
        rakitra_testkit::log::init();
        let cases = [
            (PanelError::NotReady, 409, "panel_not_ready"),
            (PanelError::WrongPath, 403, "panel_wrong_path"),
            (PanelError::NothingPending, 404, "not_found"),
            (PanelError::SudoEnded, 403, "reauth_required"),
            (
                PanelError::Internal(anyhow::anyhow!("boom")),
                500,
                "internal",
            ),
        ];
        for (refusal, status, code) in cases {
            let answer = parts(respond::<()>(Err(refusal))).await;

            assert_eq!(answer.0, status, "{code}");
            assert_eq!(answer.2["error"]["code"], code);
        }
    }

    #[tokio::test]
    async fn a_failed_database_is_an_internal_error_everywhere() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        let token = sign_in(&f, Some(&codes[0])).await;
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        let user = super::super::caller_of(&f.app, local(), &Method::POST, &headers)
            .await
            .unwrap();
        let database = f.app.database.clone();
        database.clone().close().await.unwrap();
        let now = NOW + 1;
        let on_server = Via {
            on_panel: false,
            root: false,
        };

        let status = panel::status(&database, user.authorize(now).unwrap()).await;
        let public = panel::set_mode(
            &database,
            user.authorize(now).unwrap(),
            on_server,
            true,
            now,
        )
        .await;
        let private = panel::set_mode(
            &database,
            user.authorize(now).unwrap(),
            on_server,
            false,
            now,
        )
        .await;
        let confirmed = panel::confirm(&database, user.authorize(now).unwrap(), on_server).await;
        let timed = panel::revert_if_due(&database, now).await;
        let mode = panel::mode(&database).await;

        for result in [status, public, private, confirmed] {
            assert!(matches!(result, Err(PanelError::Internal(_))), "{result:?}");
        }
        assert!(timed.is_err());
        assert!(mode.is_err());
    }

    #[tokio::test]
    async fn the_timer_goes_on_after_a_failed_look() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let database = f.app.database.clone();
        database.clone().close().await.unwrap();
        let looked = std::sync::Arc::new(tokio::sync::Notify::new());
        let ticks = std::sync::Arc::clone(&looked);
        let timer = tokio::spawn(panel::keep_to_the_deadline(
            database,
            crate::proxy_routes::RoutesChanged::default(),
            move || {
                ticks.notify_one();
                NOW
            },
            Duration::from_millis(10),
        ));

        // The second look starts after the first one failed and was logged.
        let seen = tokio::time::timeout(Duration::from_secs(20), async {
            looked.notified().await;
            looked.notified().await;
        })
        .await;
        timer.abort();

        assert!(seen.is_ok());
    }

    #[tokio::test]
    async fn the_status_shows_the_domain_and_what_waits() {
        rakitra_testkit::log::init();
        let (f, codes) = ready().await;
        let token = sign_in(&f, Some(&codes[0])).await;
        ask(&f, Call::Set, local(), Some(&token), Some(switch("public"))).await;

        let shown = ask(&f, Call::Show, panel_side(), Some(&token), None).await;

        assert_eq!(shown.0, 200, "{shown:?}");
        assert_eq!(shown.1["mode"], "public");
        assert_eq!(shown.1["domain"], "panel.example.com");
        assert_eq!(shown.1["pending"]["back_to"], "private");
    }
}
