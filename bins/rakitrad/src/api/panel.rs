//! What a request on `panel.sock` passes before it reaches the API
//! (ADR 0022): the mode must be public, and rakitra-proxy must say which
//! address it comes from.

use std::net::IpAddr;

use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::Response;
use rakitra_api::ErrorCode;
use tracing::error;

use super::{App, failure};
use crate::access::Peer;
use crate::panel::{self, Mode};

/// The header rakitra-proxy sets to the client's address (ADR 0017). It
/// replaces whatever the client sent.
const CLIENT_HEADER: &str = "x-real-ip";

/// Lets a request through only while the panel is public and it names its
/// client, and hands it on as coming from that address.
pub(super) async fn gate(State(app): State<App>, mut request: Request, next: Next) -> Response {
    match panel::mode(&app.database).await {
        Ok(Mode::Public) => {}
        Ok(Mode::Private) => return failure(ErrorCode::Forbidden),
        Err(cause) => {
            error!(error = %cause, "reading the panel mode failed");
            return failure(ErrorCode::Internal);
        }
    }
    let Some(client) = client(request.headers()) else {
        return failure(ErrorCode::BadRequest);
    };
    // The server sets the peer on every request; without one there is
    // nothing to say who is asking.
    let Some(peer) = request.extensions().get::<Peer>().copied() else {
        return failure(ErrorCode::Internal);
    };
    request.extensions_mut().insert(peer.on_panel(client));
    next.run(request).await
}

/// The one address `headers` name.
fn client(headers: &HeaderMap) -> Option<IpAddr> {
    let mut sent = headers.get_all(CLIENT_HEADER).iter();
    let (Some(value), None) = (sent.next(), sent.next()) else {
        return None;
    };
    value.to_str().ok()?.parse().ok()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rakitra_api::{AUDIT_PATH, HEALTH_PATH, SESSION_PATH, USERS_PATH};
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::{Actor, SettingKey, User};
    use serde_json::{Value, json};

    use super::super::session::tests::{NOW, enroll_at};
    use super::super::tests::assert_error;
    use super::super::{App, panel_router, router};
    use super::*;
    use crate::login::tests::{PASSWORD, TURN, hash};
    use crate::server::tests::{Answer, Running, exchange, settings, start_with};

    /// The same API on both of its sockets.
    struct Panel {
        _turn: tokio::sync::MutexGuard<'static, ()>,
        local: Running,
        public: Running,
        app: App,
        keyring: Arc<Keyring>,
        user: User,
    }

    async fn panel() -> Panel {
        let turn = TURN.lock().await;
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        let keyring = Arc::new(Keyring::new([key]).unwrap());
        let keys = Arc::clone(&keyring);
        let mut kept = None;
        let local = start_with(settings(), |database| {
            let app = App::new(database, keys, Arc::new(|| NOW));
            kept = Some(app.clone());
            router(app, Duration::from_secs(30))
        });
        let app = kept.unwrap();
        let public = start_with(settings(), |_| {
            panel_router(app.clone(), Duration::from_secs(30))
        });
        let user = app
            .database
            .create_first_owner(
                &Actor::new("owner", "socket").unwrap(),
                &"ops".parse().unwrap(),
                &hash(),
            )
            .await
            .unwrap();
        let panel = Panel {
            _turn: turn,
            local,
            public,
            app,
            keyring,
            user,
        };
        panel.set_mode("public").await;
        panel
    }

    impl Panel {
        async fn set_mode(&self, mode: &str) {
            let key: SettingKey = panel::MODE_KEY.parse().unwrap();
            self.app.database.set_setting(&key, mode).await.unwrap();
        }

        /// Gives `ops` a TOTP secret; its recovery codes.
        async fn enroll(&self) -> Vec<String> {
            enroll_at(&self.app.database, &self.keyring, &self.user).await
        }
    }

    /// Sends `method target` to `server` with `headers` and `body`.
    async fn send(
        server: &Running,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Answer {
        use std::fmt::Write as _;
        let mut raw = format!("{method} {target} HTTP/1.1\r\nHost: rakitra\r\n");
        for (name, value) in headers {
            write!(raw, "{name}: {value}\r\n").unwrap();
        }
        let text = body.map_or_default(Value::to_string);
        if body.is_some() {
            write!(
                raw,
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                text.len()
            )
            .unwrap();
        }
        write!(raw, "\r\n{text}").unwrap();
        exchange(&server.path, raw.as_bytes()).await.unwrap()
    }

    const CLIENT: (&str, &str) = ("X-Real-IP", "203.0.113.7");

    fn login(password: &str, second: Option<&str>) -> Value {
        let mut body = json!({"username": "ops", "password": password, "transport": "bearer"});
        if let Some(code) = second {
            body["second_factor"] = json!({"recovery_code": code});
        }
        body
    }

    async fn sign_in(server: &Running, body: &Value) -> Answer {
        send(server, "POST", SESSION_PATH, &[CLIENT], Some(body)).await
    }

    fn bearer(answer: &Answer) -> String {
        assert_eq!(answer.status, 200, "{answer:?}");
        format!("Bearer {}", answer.json()["token"].as_str().unwrap())
    }

    #[tokio::test]
    async fn private_mode_answers_nothing_on_the_panel_socket() {
        rakitra_testkit::log::init();
        let p = panel().await;

        for mode in ["private", "Public", ""] {
            p.set_mode(mode).await;
            let health = send(&p.public, "GET", HEALTH_PATH, &[CLIENT], None).await;
            let login = sign_in(&p.public, &login(PASSWORD, None)).await;
            let local = send(&p.local, "GET", HEALTH_PATH, &[], None).await;

            assert_error(&health, ErrorCode::Forbidden);
            assert_error(&login, ErrorCode::Forbidden);
            assert_eq!(local.status, 200, "{local:?}");
        }
    }

    #[tokio::test]
    async fn a_panel_that_cannot_read_its_mode_answers_internal() {
        rakitra_testkit::log::init();
        let p = panel().await;
        p.app.database.clone().close().await.unwrap();

        let health = send(&p.public, "GET", HEALTH_PATH, &[CLIENT], None).await;

        assert_error(&health, ErrorCode::Internal);
    }

    #[test]
    fn a_client_header_that_is_not_text_names_no_one() {
        rakitra_testkit::log::init();
        let mut headers = HeaderMap::new();
        headers.insert(
            CLIENT_HEADER,
            axum::http::HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap(),
        );

        assert_eq!(client(&headers), None);
    }

    #[tokio::test]
    async fn a_panel_request_names_exactly_one_client_address() {
        rakitra_testkit::log::init();
        let p = panel().await;

        for headers in [
            &[][..],
            &[("X-Real-IP", "")][..],
            &[("X-Real-IP", "example.com")][..],
            &[("X-Real-IP", "203.0.113.7:443")][..],
            &[("X-Real-IP", "203.0.113.7, 10.0.0.1")][..],
            &[CLIENT, CLIENT][..],
            &[("X-Forwarded-For", "203.0.113.7")][..],
        ] {
            let answer = send(&p.public, "GET", HEALTH_PATH, headers, None).await;
            assert_error(&answer, ErrorCode::BadRequest);
        }
        for address in ["203.0.113.7", "2001:db8::1"] {
            let headers = [("X-Real-IP", address)];
            let answer = send(&p.public, "GET", HEALTH_PATH, &headers, None).await;
            assert_eq!(answer.status, 200, "{address}: {answer:?}");
        }
    }

    #[tokio::test]
    async fn a_request_without_its_peer_is_not_let_through_the_gate() {
        rakitra_testkit::log::init();
        let p = panel().await;
        // The gate as `panel_router` has it, behind a layer that loses the
        // peer the server names.
        let strangers = start_with(settings(), |_| {
            axum::Router::new()
                .route(HEALTH_PATH, axum::routing::get(|| async {}))
                .layer(axum::middleware::from_fn_with_state(p.app.clone(), gate))
                .layer(axum::middleware::from_fn(
                    |mut request: Request, next: Next| async move {
                        request.extensions_mut().remove::<Peer>();
                        next.run(request).await
                    },
                ))
        });

        let answer = send(&strangers, "GET", HEALTH_PATH, &[CLIENT], None).await;

        assert_eq!(answer.status, 500, "{answer:?}");
        assert_eq!(answer.json()["error"]["code"], "internal");
    }

    #[tokio::test]
    async fn the_client_address_is_the_source_on_the_panel_socket_only() {
        rakitra_testkit::log::init();
        let p = panel().await;
        let codes = p.enroll().await;

        let public = sign_in(&p.public, &login(PASSWORD, Some(&codes[0]))).await;
        let local = sign_in(&p.local, &login(PASSWORD, Some(&codes[1]))).await;

        assert_eq!(public.json()["session"]["source"], "203.0.113.7");
        let own = format!("socket:uid={}", crate::server::tests::own_uid());
        assert_eq!(local.json()["session"]["source"], own.as_str());
        let token = bearer(&local);
        let audit = send(
            &p.local,
            "GET",
            AUDIT_PATH,
            &[("Authorization", &token)],
            None,
        )
        .await;
        assert!(audit.body.contains("203.0.113.7"), "{audit:?}");
    }

    #[tokio::test]
    async fn an_account_without_totp_cannot_sign_in_through_the_panel() {
        rakitra_testkit::log::init();
        let p = panel().await;

        let right = sign_in(&p.public, &login(PASSWORD, None)).await;
        let wrong = sign_in(&p.public, &login("wrong password", None)).await;
        let coded = sign_in(&p.public, &login(PASSWORD, Some("aaaa-bbbb-cccc"))).await;
        let local = sign_in(&p.local, &login(PASSWORD, None)).await;

        assert_error(&right, ErrorCode::SignInFailed);
        assert_error(&coded, ErrorCode::SignInFailed);
        assert_eq!(right.body, wrong.body);
        assert_eq!(local.status, 200, "{local:?}");
    }

    #[tokio::test]
    async fn right_passwords_of_an_account_without_totp_are_counted_as_wrong() {
        rakitra_testkit::log::init();
        let p = panel().await;

        let mut statuses = Vec::new();
        for _ in 0..7 {
            statuses.push(sign_in(&p.public, &login(PASSWORD, None)).await.status);
        }

        assert_eq!(statuses, [401, 401, 401, 401, 401, 429, 429]);
        // The panel's lockout is not the local socket's.
        let local = sign_in(&p.local, &login(PASSWORD, None)).await;
        assert_eq!(local.status, 200, "{local:?}");
    }

    #[tokio::test]
    async fn a_session_of_an_account_without_totp_is_refused_on_the_panel() {
        rakitra_testkit::log::init();
        let p = panel().await;
        let local = sign_in(&p.local, &login(PASSWORD, None)).await;
        let token = bearer(&local);
        let auth = [CLIENT, ("Authorization", token.as_str())];

        let before = send(&p.public, "GET", USERS_PATH, &auth, None).await;
        let codes = p.enroll().await;
        // Enrolling ends the old session; a new one has the second factor.
        let again = sign_in(&p.local, &login(PASSWORD, Some(&codes[0]))).await;
        let token = bearer(&again);
        let auth = [CLIENT, ("Authorization", token.as_str())];
        let after = send(&p.public, "GET", USERS_PATH, &auth, None).await;

        assert_error(&before, ErrorCode::Unauthorized);
        assert_eq!(after.status, 200, "{after:?}");
    }

    /// The status of an unsigned delivery to `target` from `address`.
    async fn deliver(server: &Running, target: &str, address: &str) -> u16 {
        let headers = [("X-Real-IP", address)];
        send(server, "POST", target, &headers, Some(&json!({})))
            .await
            .status
    }

    #[tokio::test]
    async fn bad_webhook_deliveries_are_limited_per_client_on_the_panel() {
        rakitra_testkit::log::init();
        let p = panel().await;
        let target = format!("/v1/hooks/{}/github", rakitra_core::AppId::generate());
        let mut first = Vec::new();
        for _ in 0..12 {
            first.push(deliver(&p.public, &target, "203.0.113.7").await);
        }
        let other = deliver(&p.public, &target, "203.0.113.8").await;
        let mut local = Vec::new();
        for _ in 0..12 {
            local.push(deliver(&p.local, &target, "203.0.113.7").await);
        }

        assert_eq!(first[..10], [401; 10]);
        assert_eq!(first[10..], [429, 429]);
        assert_eq!(other, 401);
        assert_eq!(local, [401; 12]);
    }

    #[tokio::test]
    async fn a_panel_request_without_a_session_is_never_root() {
        rakitra_testkit::log::init();
        let p = panel().await;

        let answer = send(&p.public, "GET", USERS_PATH, &[CLIENT], None).await;

        assert_error(&answer, ErrorCode::Unauthorized);
    }
}
