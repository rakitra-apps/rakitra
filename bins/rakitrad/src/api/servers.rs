//! The join of a worker (step 7.1, ADR 0026): `POST /v1/agent/join`. It
//! takes no session and no CSRF token: the one-time join token is the only
//! proof. A client that keeps failing is made to wait, as for webhooks, and
//! only a few joins are read at once. Every refusal of the token answers
//! alike (`401`), and no answer or log line repeats the token.

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{ErrorCode, JoinRequest, JoinResponse};
use tracing::{error, warn};

use super::{App, answer, failure, throttled};
use crate::access::Peer;
use crate::servers::{self, JoinError};

/// How many joins may be read at once. Anyone can send one, so this bounds
/// what they hold.
pub(super) const MAX_JOIN_READS: usize = 4;

/// `POST /v1/agent/join`.
pub(super) async fn join(State(app): State<App>, request: Request) -> Response {
    let pending = match admit_client(&app, &request) {
        Ok(pending) => pending,
        Err(refused) => return refused,
    };
    let Ok(place) = app.receivers.joins.try_acquire() else {
        warn!("a join was turned away: {MAX_JOIN_READS} are being read");
        return failure(ErrorCode::Unavailable);
    };
    let client = request.extensions().get::<Peer>().and_then(|p| p.client());
    let own = client.map(|client| app.receivers.joining.take(client));
    if matches!(own, Some(None)) {
        return failure(ErrorCode::Unavailable);
    }
    let read = super::body::<JoinRequest>(request).await;
    drop((place, own));
    let joining = match read {
        Ok(joining) => joining,
        Err(refused) => {
            if let Some(pending) = pending {
                pending.failed();
            }
            return refused;
        }
    };
    let joined = servers::join(
        &app.database,
        &app.keyring,
        &joining.token,
        &joining.csr_pem,
        &joining.box_public_key,
        app.now(),
    )
    .await;
    match joined {
        Ok(joined) => answer(
            StatusCode::OK,
            &JoinResponse {
                certificate_pem: joined.certificate_pem,
                ca_pem: joined.ca_pem,
            },
        ),
        Err(JoinError::Refused) => {
            if let Some(pending) = pending {
                pending.failed();
            }
            failure(ErrorCode::Unauthorized)
        }
        Err(JoinError::BadRequest) => {
            if let Some(pending) = pending {
                pending.failed();
            }
            failure(ErrorCode::BadRequest)
        }
        Err(JoinError::Internal(cause)) => {
            error!(error = format!("{cause:#}"), "a join failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Through the panel, joins come from anywhere: a client that keeps
/// failing is made to wait. `None` for a join on the local socket.
fn admit_client<'a>(
    app: &'a App,
    request: &Request,
) -> Result<Option<crate::throttle::Pending<'a>>, Response> {
    let Some(client) = request
        .extensions()
        .get::<Peer>()
        .and_then(|peer| peer.client())
    else {
        return Ok(None);
    };
    app.join_failures
        .admit(&client.to_string(), app.now())
        .map(Some)
        .map_err(|wait| throttled(wait.secs()))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_api::{AGENT_JOIN_PATH, SERVER_PATH, SERVERS_PATH};
    use rakitra_core::ServerName;
    use rakitra_pki::WorkerRequest;
    use serde_json::{Value, json};

    use super::super::session::tests::{Fixture, bearer, error_json, fixture};
    use crate::server::tests::Answer;

    fn csr(name: &str) -> String {
        let name: ServerName = name.parse().unwrap();
        WorkerRequest::generate(&name).unwrap().csr_pem
    }

    async fn add(f: &Fixture, auth: &[(&str, String)], name: &str) -> Answer {
        f.send("POST", SERVERS_PATH, auth, Some(&json!({"name": name})))
            .await
    }

    /// A well-formed box key: 32 bytes as 64 lowercase hex digits.
    const BOX_KEY: &str = "0707070707070707070707070707070707070707070707070707070707070707";

    async fn join(f: &Fixture, token: &str, csr_pem: &str) -> Answer {
        join_with_key(f, token, csr_pem, BOX_KEY).await
    }

    async fn join_with_key(f: &Fixture, token: &str, csr_pem: &str, key: &str) -> Answer {
        let body = json!({"token": token, "csr_pem": csr_pem, "box_public_key": key});
        f.send("POST", AGENT_JOIN_PATH, &[], Some(&body)).await
    }

    /// The server `name` in a listing.
    fn named(listed: &Answer, name: &str) -> Value {
        listed.json()["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|server| server["name"] == name)
            .unwrap()
            .clone()
    }

    fn token_of(answer: &Answer) -> String {
        answer.json()["token"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn a_worker_joins_once_with_its_token_and_gets_a_certificate() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let added = add(&f, &auth, "edge-1").await;
        assert_eq!(added.status, 201, "{added:?}");
        let token = token_of(&added);

        let joined = join(&f, &token, &csr("edge-1")).await;
        let again = join(&f, &token, &csr("edge-1")).await;

        assert_eq!(joined.status, 200, "{joined:?}");
        let body = joined.json();
        for key in ["certificate_pem", "ca_pem"] {
            assert!(
                body[key]
                    .as_str()
                    .unwrap()
                    .starts_with("-----BEGIN CERTIFICATE-----"),
                "{key}"
            );
        }
        assert_eq!(again.status, 401);
        assert_eq!(
            again.json(),
            error_json(rakitra_api::ErrorCode::Unauthorized)
        );
        let listed = f.send("GET", SERVERS_PATH, &auth, None).await;
        let worker = named(&listed, "edge-1");
        assert_eq!(worker["name"], "edge-1");
        assert!(worker["certificate_expires_at_unix_ms"].is_i64());
        assert!(worker.get("token_expires_at_unix_ms").is_none());
    }

    #[tokio::test]
    async fn the_certificate_names_the_worker_not_the_request() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let token = token_of(&add(&f, &auth, "edge-1").await);

        // A request that claims another name gets the token's worker.
        let joined = join(&f, &token, &csr("edge-2")).await;

        assert_eq!(joined.status, 200, "{joined:?}");
        let workers = f.app.database.workers().await.unwrap();
        assert_eq!(workers.len(), 1);
        assert_eq!(workers[0].server.name.as_str(), "edge-1");
        assert!(workers[0].certificate_not_after_unix_ms.is_some());
    }

    #[tokio::test]
    async fn an_unknown_or_malformed_token_is_refused_alike() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        add(&f, &auth, "edge-1").await;
        let unknown = format!("rjt1_{}", "0".repeat(64));

        for token in [unknown.as_str(), "nope", ""] {
            let refused = join(&f, token, &csr("edge-1")).await;
            assert_eq!(refused.status, 401, "{token}");
            assert_eq!(
                refused.json(),
                error_json(rakitra_api::ErrorCode::Unauthorized)
            );
        }
    }

    #[tokio::test]
    async fn a_bad_request_leaves_the_token_unspent() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let token = token_of(&add(&f, &auth, "edge-1").await);

        let bad = join(&f, &token, "not a request").await;
        let good = join(&f, &token, &csr("edge-1")).await;

        assert_eq!(bad.status, 400, "{bad:?}");
        assert_eq!(good.status, 200, "{good:?}");
    }

    #[tokio::test]
    async fn a_bad_box_key_is_refused_and_leaves_the_token_unspent() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let token = token_of(&add(&f, &auth, "edge-1").await);
        let zero = "0".repeat(64);
        let upper = BOX_KEY.to_uppercase().replace('0', "A");
        let wrong = [
            "",
            "07",
            zero.as_str(),
            upper.as_str(),
            &BOX_KEY[..62],
            &format!("{BOX_KEY}07"),
        ];

        for key in wrong {
            let bad = join_with_key(&f, &token, &csr("edge-1"), key).await;
            assert_eq!(bad.status, 400, "{key}: {bad:?}");
        }
        let good = join(&f, &token, &csr("edge-1")).await;

        assert_eq!(good.status, 200, "{good:?}");
    }

    /// A join as `proxy` would pass it on from the network.
    fn panel_join(body: &Value) -> axum::extract::Request {
        axum::http::Request::builder()
            .method("POST")
            .uri(AGENT_JOIN_PATH)
            .header("Content-Type", "application/json")
            .extension(crate::access::Peer::new(1000).on_panel("203.0.113.7".parse().unwrap()))
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    }

    async fn through_panel(f: &Fixture, body: &Value) -> u16 {
        super::join(axum::extract::State(f.app.clone()), panel_join(body))
            .await
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn a_join_from_the_network_that_fails_is_counted_against_its_client() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let token = token_of(&add(&f, &auth, "edge-1").await);
        let unknown = format!("rjt1_{}", "0".repeat(64));
        let bad_body = json!({"token": "t", "csr_pem": "c", "box_public_key": 7});
        let unknown_token =
            json!({"token": unknown, "csr_pem": csr("edge-1"), "box_public_key": BOX_KEY});
        let bad_csr =
            json!({"token": token, "csr_pem": "not a request", "box_public_key": BOX_KEY});
        let good = json!({"token": token, "csr_pem": csr("edge-1"), "box_public_key": BOX_KEY});

        let statuses = [
            through_panel(&f, &bad_body).await,
            through_panel(&f, &unknown_token).await,
            through_panel(&f, &bad_csr).await,
            through_panel(&f, &good).await,
        ];

        assert_eq!(statuses[..3], [400, 401, 400]);
        // Failures so far make this client wait, even with the right token.
        assert!(matches!(statuses[3], 200 | 429), "{statuses:?}");
    }

    #[tokio::test]
    async fn a_client_that_keeps_failing_to_join_from_the_network_is_made_to_wait() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let token = token_of(&add(&f, &auth, "edge-1").await);
        let unknown = format!("rjt1_{}", "0".repeat(64));
        let wrong = json!({"token": unknown, "csr_pem": csr("edge-1"), "box_public_key": BOX_KEY});
        let good = json!({"token": token, "csr_pem": csr("edge-1"), "box_public_key": BOX_KEY});

        let mut turned_away = false;
        for _ in 0..40 {
            if through_panel(&f, &wrong).await == 429 {
                turned_away = true;
                break;
            }
        }

        assert!(turned_away, "a client that fails over and over waits");
        assert_eq!(through_panel(&f, &good).await, 429);
        // On the local socket nobody is a client to make wait.
        for _ in 0..40 {
            let local = join(&f, &unknown, &csr("edge-1")).await;
            assert_eq!(local.status, 401, "{local:?}");
        }
    }

    #[tokio::test]
    async fn a_join_is_turned_away_while_all_places_are_taken() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let held = f
            .app
            .receivers
            .joins
            .try_acquire_many(u32::try_from(super::MAX_JOIN_READS).unwrap())
            .unwrap();

        let answer = f
            .send("POST", AGENT_JOIN_PATH, &[], Some(&json!({"token": "t"})))
            .await;
        drop(held);

        assert_eq!(answer.status, 503, "{answer:?}");
    }

    #[tokio::test]
    async fn one_client_cannot_take_every_place_for_joins() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let body = json!({"token": "t"});
        let client = panel_join(&body)
            .extensions()
            .get::<crate::server::Peer>()
            .and_then(|peer| peer.client())
            .unwrap();
        let held = [
            f.app.receivers.joining.take(client),
            f.app.receivers.joining.take(client),
        ];

        let answer = through_panel(&f, &body).await;
        drop(held);

        assert_eq!(answer, 503);
        assert_ne!(through_panel(&f, &body).await, 503);
    }

    #[tokio::test]
    async fn a_join_without_a_box_key_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let body = json!({"token": "t", "csr_pem": "c"});

        let answer = f.send("POST", AGENT_JOIN_PATH, &[], Some(&body)).await;

        assert_eq!(answer.status, 400, "{answer:?}");
    }

    #[tokio::test]
    async fn a_join_body_with_more_than_it_takes_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let body = json!({"token": "t", "csr_pem": "c", "box_public_key": BOX_KEY, "name": "x"});

        let answer = f.send("POST", AGENT_JOIN_PATH, &[], Some(&body)).await;

        assert_eq!(answer.status, 400, "{answer:?}");
    }

    #[tokio::test]
    async fn removing_a_worker_cancels_its_token() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let added = add(&f, &auth, "edge-1").await;
        let id = added.json()["server"]["id"].as_str().unwrap().to_owned();
        let token = token_of(&added);

        let removed = f
            .send("DELETE", &SERVER_PATH.replace("{id}", &id), &auth, None)
            .await;
        let late = join(&f, &token, &csr("edge-1")).await;

        assert_eq!(removed.status, 204, "{removed:?}");
        assert_eq!(late.status, 401);
    }

    #[tokio::test]
    async fn removing_a_joined_worker_revokes_its_certificate() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let added = add(&f, &auth, "edge-1").await;
        let id = added.json()["server"]["id"].as_str().unwrap().to_owned();
        join(&f, &token_of(&added), &csr("edge-1")).await;
        assert_eq!(f.app.database.workers().await.unwrap().len(), 1);

        f.send("DELETE", &SERVER_PATH.replace("{id}", &id), &auth, None)
            .await;

        assert!(
            f.app.database.workers().await.unwrap().is_empty(),
            "{:?}",
            f.app.database.workers().await.unwrap()
        );
    }

    #[tokio::test]
    async fn the_main_server_cannot_be_removed() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        // The fixture starts without a server, as before the first start.
        assert!(
            crate::workloads::register_main(&f.app.database)
                .await
                .unwrap()
        );
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let listed = f.send("GET", SERVERS_PATH, &auth, None).await;
        let main = listed.json()["servers"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let refused = f
            .send("DELETE", &SERVER_PATH.replace("{id}", &main), &auth, None)
            .await;

        assert_eq!(refused.status, 409, "{refused:?}");
    }

    #[tokio::test]
    async fn a_taken_or_bad_name_is_refused_and_nothing_is_added() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        add(&f, &auth, "edge-1").await;

        let taken = add(&f, &auth, "edge-1").await;
        let bad = add(&f, &auth, "Edge_1").await;

        assert_eq!(taken.status, 409, "{taken:?}");
        assert_eq!(bad.status, 422, "{bad:?}");
        assert_eq!(f.app.database.workers().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn adding_a_worker_without_a_session_is_refused() {
        rakitra_testkit::log::init();
        let f = fixture().await;

        let anonymous = add(&f, &[], "edge-1").await;

        assert_eq!(anonymous.status, 401, "{anonymous:?}");
        assert!(
            f.app.database.workers().await.unwrap().is_empty(),
            "{:?}",
            f.app.database.workers().await.unwrap()
        );
    }

    #[tokio::test]
    async fn the_token_is_shown_in_the_answer_and_listed_only_as_an_end_time() {
        rakitra_testkit::log::init();
        let f = fixture().await;
        let signed = f.signed_in("bearer").await;
        let auth = [bearer(&signed)];
        let added = add(&f, &auth, "edge-1").await;
        let token = token_of(&added);

        let listed = f.send("GET", SERVERS_PATH, &auth, None).await;

        assert!(token.starts_with("rjt1_"));
        assert!(added.json()["token_expires_at_unix_ms"].is_i64());
        let text = serde_json::to_string(&listed.json()).unwrap();
        assert!(!text.contains(&token));
        let worker = named(&listed, "edge-1");
        assert!(worker["token_expires_at_unix_ms"].is_i64());
    }

    /// The most database calls any of the walks below makes.
    const WALK_LIMIT: u64 = 60;

    #[tokio::test]
    async fn a_database_call_that_fails_never_leaves_a_worker_without_a_token() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..WALK_LIMIT {
            let f = fixture().await;
            let signed = f.signed_in("bearer").await;
            let auth = [bearer(&signed)];
            f.app.database.fail_call(n);

            let added = add(&f, &auth, "edge-1").await;

            let made = added.status == 201;
            if !made {
                // A refused call is not a half-made worker.
                let workers = f.app.database.workers().await.unwrap();
                assert!(workers.is_empty(), "{n}: {added:?} {workers:?}");
            }
            if f.app.database.calls_made() <= n {
                assert!(made, "{n}: {added:?}");
                walked = true;
                break;
            }
        }
        assert!(walked);
    }

    #[tokio::test]
    async fn a_database_call_that_fails_never_spends_a_token_for_nothing() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..WALK_LIMIT {
            let f = fixture().await;
            let signed = f.signed_in("bearer").await;
            let auth = [bearer(&signed)];
            let token = token_of(&add(&f, &auth, "edge-1").await);
            f.app.database.fail_call(n);

            let joined = join(&f, &token, &csr("edge-1")).await;

            if f.app.database.calls_made() > n {
                assert_ne!(joined.status, 200, "{n}: {joined:?}");
                // The same token still opens the door once the database
                // is back.
                let again = join(&f, &token, &csr("edge-1")).await;
                assert_eq!(again.status, 200, "{n}: {again:?}");
            } else {
                assert_eq!(joined.status, 200, "{n}: {joined:?}");
                walked = true;
                break;
            }
        }
        assert!(walked);
    }

    #[tokio::test]
    async fn a_database_call_that_fails_never_half_removes_a_worker() {
        rakitra_testkit::log::init();
        let mut walked = false;
        for n in 0..WALK_LIMIT {
            let f = fixture().await;
            let signed = f.signed_in("bearer").await;
            let auth = [bearer(&signed)];
            let added = add(&f, &auth, "edge-1").await;
            let id = added.json()["server"]["id"].as_str().unwrap().to_owned();
            let path = SERVER_PATH.replace("{id}", &id);
            f.app.database.fail_call(n);

            let removed = f.send("DELETE", &path, &auth, None).await;

            if f.app.database.calls_made() > n {
                assert_ne!(removed.status, 204, "{n}: {removed:?}");
                let again = f.send("DELETE", &path, &auth, None).await;
                assert_eq!(again.status, 204, "{n}: {again:?}");
            } else {
                assert_eq!(removed.status, 204, "{n}: {removed:?}");
                walked = true;
                break;
            }
        }
        assert!(walked);
    }
}
