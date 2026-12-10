//! The HTTP routes of the API (ADR 0004, `docs/api/openapi.json`).
//!
//! Every answer is JSON, including the failures, and carries
//! `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`. No route
//! takes a body, so a request that declares one is refused before routing.

use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rakitra_api::{
    API_VERSION, ErrorBody, ErrorCode, HEALTH_PATH, Health, JSON, VERSION_PATH, VersionInfo,
};
use rakitra_db::{Database, SCHEMA_VERSION};
use rakitra_ipc::PROTOCOL_VERSION;
use serde::Serialize;
use tracing::{error, warn};

/// The body sent when even serializing an answer failed.
const INTERNAL_BODY: &str =
    r#"{"error":{"code":"internal","message":"rakitrad failed to answer; see its log"}}"#;

/// The routes, with `database` as their state and every request limited to
/// `timeout`.
pub(crate) fn router(database: Database, timeout: Duration) -> Router {
    Router::new()
        .route(HEALTH_PATH, get(health))
        .route(VERSION_PATH, get(version))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .with_state(database)
        .layer(middleware::from_fn_with_state(timeout, guard))
}

/// Refuses bodies, limits the time a request may take, and adds the
/// headers every answer carries.
async fn guard(State(timeout): State<Duration>, request: Request, next: Next) -> Response {
    let mut response = if declares_body(request.headers()) {
        failure(ErrorCode::PayloadTooLarge)
    } else if let Ok(response) = tokio::time::timeout(timeout, next.run(request)).await {
        response
    } else {
        warn!(timeout_ms = timeout.as_millis(), "a request took too long");
        failure(ErrorCode::Unavailable)
    };
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// Whether a request says it carries a body. HTTP/1.1 has one only with a
/// `Transfer-Encoding` or a non-zero `Content-Length`.
fn declares_body(headers: &HeaderMap) -> bool {
    headers.contains_key(TRANSFER_ENCODING)
        || headers
            .get_all(CONTENT_LENGTH)
            .iter()
            .any(|length| length.as_bytes() != b"0")
}

async fn health(State(database): State<Database>) -> Response {
    match database.check().await {
        Ok(()) => answer(StatusCode::OK, &Health::OK),
        Err(error) => {
            warn!(%error, "health check: the database cannot be read");
            failure(ErrorCode::Unavailable)
        }
    }
}

async fn version() -> Response {
    answer(
        StatusCode::OK,
        &VersionInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            api: API_VERSION,
            ipc: PROTOCOL_VERSION,
            schema: SCHEMA_VERSION,
        },
    )
}

async fn not_found() -> Response {
    failure(ErrorCode::NotFound)
}

async fn method_not_allowed() -> Response {
    failure(ErrorCode::MethodNotAllowed)
}

/// The error answer for `code`.
fn failure(code: ErrorCode) -> Response {
    let status = StatusCode::from_u16(code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    answer(status, &ErrorBody::new(code))
}

/// `body` as JSON with `status`.
fn answer<T: Serialize>(status: StatusCode, body: &T) -> Response {
    match serde_json::to_vec(body) {
        Ok(bytes) => (
            status,
            [(CONTENT_TYPE, HeaderValue::from_static(JSON))],
            bytes,
        )
            .into_response(),
        Err(error) => {
            error!(%error, "serializing an answer failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(CONTENT_TYPE, HeaderValue::from_static(JSON))],
                INTERNAL_BODY,
            )
                .into_response()
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::HashMap;

    use axum::body::to_bytes;
    use rakitra_api::PATHS;
    use serde_json::json;

    use super::*;
    use crate::server::tests::{Answer, exchange, get, own_uid, settings, start, start_with};

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn assert_error(answer: &Answer, code: ErrorCode) {
        assert_eq!(answer.status, code.status(), "{answer:?}");
        assert_eq!(
            answer.json(),
            serde_json::to_value(ErrorBody::new(code)).unwrap()
        );
        assert_hardened(answer);
    }

    fn assert_hardened(answer: &Answer) {
        assert_eq!(answer.header("content-type"), Some(JSON), "{answer:?}");
        assert_eq!(
            answer.header("cache-control"),
            Some("no-store"),
            "{answer:?}"
        );
        assert_eq!(
            answer.header("x-content-type-options"),
            Some("nosniff"),
            "{answer:?}"
        );
    }

    #[tokio::test]
    async fn health_is_ok_while_the_database_reads() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        let answer = get(&running.path, HEALTH_PATH).await;

        assert_eq!(answer.status, 200);
        assert_eq!(answer.json(), json!({"status": "ok"}));
        assert_hardened(&answer);
        running.stop().await;
    }

    #[tokio::test]
    async fn health_is_unavailable_once_the_database_is_closed() {
        let log = rakitra_testkit::log::capture();
        let running = start(settings(vec![own_uid()]), TIMEOUT);
        running.database.clone().close().await.unwrap();

        let answer = get(&running.path, HEALTH_PATH).await;

        assert_error(&answer, ErrorCode::Unavailable);
        // The reason goes to the log only, never to the client.
        let text = log.text();
        assert!(
            text.contains("health check: the database cannot be read error=the database is closed"),
            "{text}"
        );
        assert!(!answer.body.contains("closed"), "{}", answer.body);
        running.stop().await;
    }

    #[tokio::test]
    async fn version_names_the_release_and_every_protocol() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        let answer = get(&running.path, VERSION_PATH).await;

        assert_eq!(answer.status, 200);
        assert_eq!(
            answer.json(),
            json!({
                "version": env!("CARGO_PKG_VERSION"),
                "api": 1,
                "ipc": 1,
                "schema": 4,
            })
        );
        assert_hardened(&answer);
        running.stop().await;
    }

    #[tokio::test]
    async fn every_documented_path_answers_get() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        for path in PATHS {
            let answer = get(&running.path, path).await;
            assert_eq!(answer.status, 200, "{path}");
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn unknown_paths_are_not_found() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        for path in [
            "/",
            "/v1",
            "/v1/",
            "/v1/health/",
            "/V1/HEALTH",
            "/v2/health",
            "/v1/health/../version",
            "/v1/%68ealth",
            "/v1//health",
        ] {
            assert_error(&get(&running.path, path).await, ErrorCode::NotFound);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn head_answers_like_get_without_a_body() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        for path in PATHS {
            let request = format!("HEAD {path} HTTP/1.1\r\nHost: x\r\n\r\n");
            let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
            assert_eq!(answer.status, 200, "{path}");
            assert_eq!(answer.body, "", "{path}");
            assert_hardened(&answer);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn a_query_string_does_not_change_the_route() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        let answer = get(&running.path, "/v1/version?format=xml").await;

        assert_eq!(answer.status, 200);
        running.stop().await;
    }

    #[tokio::test]
    async fn other_methods_are_not_allowed() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let request = format!("{method} {HEALTH_PATH} HTTP/1.1\r\nHost: x\r\n\r\n");
            let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
            assert_error(&answer, ErrorCode::MethodNotAllowed);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn requests_with_a_body_are_refused_unread() {
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        for request in [
            "POST /v1/health HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhello",
            "GET /v1/version HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}",
            "GET /nowhere HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        ] {
            let answer = exchange(&running.path, request.as_bytes()).await.unwrap();
            assert_error(&answer, ErrorCode::PayloadTooLarge);
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn malformed_requests_get_no_route() {
        let log = rakitra_testkit::log::capture();
        let running = start(settings(vec![own_uid()]), TIMEOUT);

        for request in [
            &b"NOT HTTP\r\n\r\n"[..],
            b"GET /v1/health HTTP/9.9\r\n\r\n",
            b"GET /v1/health HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
            b"\x00\xff\r\n\r\n",
        ] {
            let answer = exchange(&running.path, request).await;
            // hyper answers 400 or closes; nothing reaches a route.
            assert!(
                answer.as_ref().is_none_or(|answer| answer.status == 400),
                "{request:?}: {answer:?}"
            );
        }
        let text = log.text();
        assert!(text.contains("a connection ended with an error"), "{text}");
        running.stop().await;
    }

    #[tokio::test]
    async fn a_route_that_takes_too_long_is_unavailable() {
        let running = start_with(settings(vec![own_uid()]), |_| {
            Router::new()
                .route(
                    "/stuck",
                    axum::routing::get(std::future::pending::<Response>),
                )
                .layer(middleware::from_fn_with_state(
                    Duration::from_millis(10),
                    guard,
                ))
        });

        let answer = get(&running.path, "/stuck").await;

        assert_error(&answer, ErrorCode::Unavailable);
        running.stop().await;
    }

    #[test]
    fn internal_body_is_the_internal_error_answer() {
        let expected = serde_json::to_string(&ErrorBody::new(ErrorCode::Internal)).unwrap();

        assert_eq!(INTERNAL_BODY, expected);
    }

    #[tokio::test]
    async fn an_answer_that_does_not_serialize_becomes_an_internal_error() {
        let log = rakitra_testkit::log::capture();
        // JSON object keys must be strings; a tuple key cannot be written.
        let unwritable = HashMap::from([((1_u8, 2_u8), 3_u8)]);

        let response = answer(StatusCode::OK, &unwritable);

        let text = log.text();
        assert!(
            text.contains("ERROR")
                && text.contains("serializing an answer failed error=key must be a string"),
            "{text}"
        );
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()[CONTENT_TYPE], JSON);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, INTERNAL_BODY.as_bytes());
    }

    #[test]
    fn every_error_code_has_a_valid_status() {
        for code in ErrorCode::ALL {
            assert_eq!(failure(code).status().as_u16(), code.status(), "{code:?}");
        }
    }

    #[test]
    fn only_a_transfer_encoding_or_a_non_zero_length_declares_a_body() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.append(*name, HeaderValue::from_static(value));
            }
            map
        };

        assert!(!declares_body(&headers(&[])));
        assert!(!declares_body(&headers(&[("content-length", "0")])));
        assert!(!declares_body(&headers(&[(
            "content-type",
            "application/json"
        )])));
        assert!(declares_body(&headers(&[("content-length", "1")])));
        assert!(declares_body(&headers(&[("content-length", "00")])));
        assert!(declares_body(&headers(&[("transfer-encoding", "chunked")])));
        assert!(declares_body(&headers(&[(
            "transfer-encoding",
            "identity"
        )])));
        assert!(declares_body(&headers(&[
            ("content-length", "0"),
            ("content-length", "5")
        ])));
    }
}
