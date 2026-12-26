use std::net::Ipv4Addr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

async fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

/// Checks `/healthz` of an app that answers `response`; what it was asked,
/// and what the check found.
async fn asked(response: &'static str) -> (String, Result<(), String>) {
    let (listener, address) = listener().await;
    let app = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(request).unwrap()
    });
    let path: HealthPath = "/healthz".parse().unwrap();
    let found = check(address, Some(&path)).await;
    // Bounded: a check that never connects leaves the app waiting.
    let request = tokio::time::timeout(Duration::from_secs(10), app)
        .await
        .unwrap()
        .unwrap();
    let host = format!("host: {address}\r\n");
    assert!(request.contains(&host), "{request}");
    (request, found)
}

#[tokio::test]
async fn without_a_path_a_connection_is_enough() {
    rakitra_testkit::log::init();
    let (_listener, address) = listener().await;

    assert_eq!(check(address, None).await, Ok(()));
}

#[tokio::test]
async fn a_port_nothing_listens_on_fails() {
    rakitra_testkit::log::init();
    let (listener, address) = listener().await;
    drop(listener);

    let failure = check(address, None).await.unwrap_err();

    assert!(failure.starts_with("connecting to "), "{failure}");
}

#[tokio::test]
async fn success_and_redirects_pass() {
    rakitra_testkit::log::init();
    for response in [
        "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n",
        "HTTP/1.1 204 No Content\r\n\r\n",
        // The body is not waited for.
        "HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n",
        // Nor is the redirect followed: the app gets one request.
        "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0\r\n\r\n",
    ] {
        let (request, found) = asked(response).await;
        assert_eq!(found, Ok(()), "{response}");
        assert!(request.starts_with("GET /healthz HTTP/1.1\r\n"));
    }
}

#[tokio::test]
async fn an_error_status_fails_and_says_only_the_status() {
    rakitra_testkit::log::init();
    for (response, status) in [
        (
            "HTTP/1.1 404 Not Found\r\ncontent-length: 6\r\n\r\nsecret",
            "404 Not Found",
        ),
        (
            "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n",
            "500 Internal Server Error",
        ),
    ] {
        let (_, found) = asked(response).await;
        assert_eq!(found, Err(format!("/healthz answered {status}")));
    }
}

#[tokio::test]
async fn an_answer_that_is_not_http_fails() {
    rakitra_testkit::log::init();
    let (_, found) = asked("SSH-2.0-OpenSSH\r\n\r\n").await;

    let failure = found.unwrap_err();
    assert!(failure.starts_with("asking /healthz of "), "{failure}");
}

#[tokio::test]
async fn an_attempt_with_no_answer_ends() {
    rakitra_testkit::log::init();
    let found = within(Duration::ZERO, std::future::pending()).await;

    assert_eq!(
        found,
        Err("the health check got no answer in time".to_owned())
    );
}
