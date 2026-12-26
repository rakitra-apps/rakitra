use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

/// Serves one connection: reads the request, answers with `reply`, and
/// gives back what it read.
async fn serve(reply: Vec<u8>) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            seen.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&seen);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")
                            .map(str::to_owned)
                    })
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(0);
                if body.len() >= length {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        stream.write_all(&reply).await.unwrap();
        stream.shutdown().await.ok();
        String::from_utf8_lossy(&seen).into_owned()
    });
    (port, task)
}

fn ok(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn local(method: Method, target: &str) -> Request {
    Request::new(method, "localhost", target)
}

#[tokio::test]
async fn a_request_is_written_with_its_headers_and_body() {
    let (port, seen) = serve(ok(r#"{"ok":true}"#)).await;
    let https = Https::plain(port).unwrap();
    let request = local(Method::Post, "/zones?name=a")
        .header("Authorization", "Bearer token-1")
        .json(&serde_json::json!({"a": 1}));

    let response = https.call(request).await.unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.json().unwrap()["ok"], true);
    let seen = seen.await.unwrap().to_lowercase();
    assert!(
        seen.starts_with("post /zones?name=a http/1.1\r\n"),
        "{seen}"
    );
    assert!(seen.contains("host: localhost\r\n"));
    assert!(seen.contains("authorization: bearer token-1\r\n"));
    assert!(seen.contains("content-type: application/json\r\n"));
    assert!(seen.contains("connection: close\r\n"));
    assert!(seen.ends_with("{\"a\":1}"));
}

#[tokio::test]
async fn an_error_status_is_a_response_not_an_error() {
    let (port, _) = serve(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno".to_vec()).await;

    let response = Https::plain(port)
        .unwrap()
        .call(local(Method::Get, "/"))
        .await
        .unwrap();

    assert_eq!(response.status, 403);
    assert_eq!(response.body, b"no");
    assert!(response.json().is_none());
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused() {
    let big = "a".repeat(BODY_MAX + 1);
    let (port, _) = serve(ok(&big)).await;

    let error = Https::plain(port)
        .unwrap()
        .call(local(Method::Get, "/"))
        .await
        .unwrap_err();

    assert_eq!(error, HttpError::TooLarge);
}

#[tokio::test]
async fn a_body_cut_short_is_a_connect_error_not_a_too_large_one() {
    let cut = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort".to_vec();
    let (port, _) = serve(cut).await;

    let error = Https::plain(port)
        .unwrap()
        .call(local(Method::Get, "/"))
        .await
        .unwrap_err();

    assert_eq!(error, HttpError::Connect);
}

#[tokio::test]
async fn a_body_at_the_limit_is_read() {
    let exact = "a".repeat(BODY_MAX);
    let (port, _) = serve(ok(&exact)).await;

    let response = Https::plain(port)
        .unwrap()
        .call(local(Method::Get, "/"))
        .await
        .unwrap();

    assert_eq!(response.body.len(), BODY_MAX);
}

#[tokio::test]
async fn a_server_that_is_not_there_is_a_connect_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let error = Https::plain(port)
        .unwrap()
        .call(local(Method::Get, "/"))
        .await
        .unwrap_err();

    assert_eq!(error, HttpError::Connect);
}

#[tokio::test]
async fn a_target_without_a_slash_is_invalid() {
    let error = Https::plain(1)
        .unwrap()
        .call(local(Method::Get, "zones"))
        .await
        .unwrap_err();

    assert_eq!(error, HttpError::Invalid);
}

#[tokio::test]
async fn a_header_that_is_not_valid_is_invalid() {
    let request = local(Method::Get, "/").header("Bad Name", "x");

    let error = Https::plain(1).unwrap().call(request).await.unwrap_err();

    assert_eq!(error, HttpError::Invalid);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_says_nothing_times_out_after_twenty_seconds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hold = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
        drop(stream);
    });

    let error = Https::plain(port)
        .unwrap()
        .call(local(Method::Get, "/"))
        .await
        .unwrap_err();

    assert_eq!(error, HttpError::Timeout);
    hold.abort();
}

#[test]
fn debug_leaves_out_the_headers() {
    let request = local(Method::Get, "/").header("Authorization", "Bearer secret-token");

    let text = format!("{request:?}");

    assert!(!text.contains("secret-token"));
    assert!(text.contains("localhost"));
}

#[test]
fn the_methods_are_written_in_capitals() {
    let names: Vec<_> = [
        Method::Get,
        Method::Post,
        Method::Put,
        Method::Patch,
        Method::Delete,
    ]
    .iter()
    .map(|m| m.as_str())
    .collect();

    assert_eq!(names, ["GET", "POST", "PUT", "PATCH", "DELETE"]);
}

#[test]
fn a_store_that_would_trust_nothing_is_refused() {
    let garbage = rustls::pki_types::CertificateDer::from(vec![0_u8; 8]);

    assert!(matches!(root_store(&[]), Err(HttpError::Connect)));
    assert!(matches!(root_store(&[garbage]), Err(HttpError::Connect)));
}
