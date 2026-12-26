use std::time::Duration;

use rakitra_api::{ErrorCode, VersionInfo};
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::*;

const VERSION_BODY: &str = r#"{"version":"0.1.0","api":1,"ipc":3,"schema":7}"#;
const TOKEN: &str = "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Reads one request head from `io` and returns it as text.
async fn read_head<T: AsyncRead + Unpin>(io: &mut T) -> String {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let read = io.read(&mut byte).await.unwrap();
        assert_eq!(read, 1, "the client closed before the end of the head");
        head.extend_from_slice(&byte);
    }
    String::from_utf8(head).unwrap()
}

/// How long a test waits for the client or a fake rakitrad: one that broke
/// leaves the other waiting, for bytes that never come or for an answer
/// for as long as an answer may take.
const PATIENCE: Duration = Duration::from_secs(2);

/// Waits for the fake rakitrad `task`, failing the test if it hangs.
async fn finished<T>(task: JoinHandle<T>) -> T {
    tokio::time::timeout(PATIENCE, task)
        .await
        .expect("the fake rakitrad finishes in time")
        .unwrap()
}

/// Waits for the client's `work`, failing the test if it hangs.
async fn soon<F: Future>(work: F) -> F::Output {
    tokio::time::timeout(PATIENCE, work)
        .await
        .expect("the client is done in time")
}

/// A fake rakitrad on the other end of a pipe: it reads one request, writes
/// `answer`, and returns the request head.
fn serve(answer: Vec<u8>) -> (Client, JoinHandle<String>) {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let head = read_head(&mut far).await;
        far.write_all(&answer).await.unwrap();
        far.flush().await.unwrap();
        // Keeps the pipe open until the client is done with it.
        let mut rest = Vec::new();
        let _ = far.read_to_end(&mut rest).await;
        head
    });
    let client = Client::over(near);
    (client, server)
}

/// As [`serve`], but returns everything the client sent: the head and
/// whatever followed it until the client was dropped.
fn serve_all(answer: Vec<u8>) -> (Client, JoinHandle<String>) {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let mut sent = read_head(&mut far).await.into_bytes();
        far.write_all(&answer).await.unwrap();
        far.flush().await.unwrap();
        let _ = far.read_to_end(&mut sent).await;
        String::from_utf8(sent).unwrap()
    });
    let client = Client::over(near);
    (client, server)
}

fn answer(status: &str, body: &[u8]) -> Vec<u8> {
    let mut answer = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend_from_slice(body);
    answer
}

fn token() -> SessionToken {
    SessionToken::new(SecretString::from(TOKEN)).unwrap()
}

#[tokio::test]
async fn get_parses_the_answer_and_sends_host_and_accept() {
    let (mut client, server) = serve(answer("200 OK", VERSION_BODY.as_bytes()));

    let version: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    drop(client);

    assert_eq!(version.version, "0.1.0");
    assert_eq!((version.api, version.ipc, version.schema), (1, 3, 7));
    let head = finished(server).await.to_ascii_lowercase();
    assert!(head.starts_with("get /v1/version http/1.1\r\n"), "{head}");
    assert!(head.contains("\r\nhost: rakitra\r\n"), "{head}");
    assert!(head.contains("\r\naccept: application/json\r\n"), "{head}");
    assert!(!head.contains("authorization"), "{head}");
}

#[tokio::test]
async fn a_set_token_goes_out_as_a_bearer_header() {
    let (mut client, server) = serve(answer("200 OK", VERSION_BODY.as_bytes()));
    client.set_token(token());

    let _: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    drop(client);

    let head = finished(server).await;
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("\r\nauthorization: bearer {TOKEN}\r\n")),
        "{head}"
    );
}

#[tokio::test]
async fn post_raw_sends_the_body_as_json_and_keeps_the_answer() {
    let (mut client, server) = serve_all(answer("200 OK", br#"{"b": 2}"#));
    client.set_token(token());

    let body = soon(client.post_raw("/v1/session", &serde_json::json!({"a": 1})))
        .await
        .unwrap();
    drop(client);

    assert_eq!(&body[..], br#"{"b": 2}"#);
    let sent = finished(server).await;
    let lower = sent.to_ascii_lowercase();
    assert!(lower.starts_with("post /v1/session http/1.1\r\n"), "{sent}");
    assert!(
        lower.contains("\r\ncontent-type: application/json\r\n"),
        "{sent}"
    );
    assert!(lower.contains("\r\ncontent-length: 7\r\n"), "{sent}");
    assert!(lower.contains("\r\nhost: rakitra\r\n"), "{sent}");
    assert!(lower.contains("\r\nauthorization: bearer "), "{sent}");
    assert!(sent.ends_with("\r\n\r\n{\"a\":1}"), "{sent}");
}

#[tokio::test]
async fn post_done_sends_the_body_and_reports_a_refusal() {
    let (mut client, server) = serve_all(answer("204 No Content", b""));
    soon(client.post_done("/v1/x", &serde_json::json!({"a": 1})))
        .await
        .unwrap();
    drop(client);
    let sent = finished(server).await;
    assert!(
        sent.to_ascii_lowercase()
            .starts_with("post /v1/x http/1.1\r\n"),
        "{sent}"
    );
    assert!(sent.ends_with("\r\n\r\n{\"a\":1}"), "{sent}");

    let (mut client, _server) = serve(answer(
        "403 Forbidden",
        br#"{"error":{"code":"forbidden","message":"no"}}"#,
    ));
    let refused = soon(client.post_done("/v1/x", &1)).await.unwrap_err();
    assert!(
        matches!(refused, Error::Api { status: 403, .. }),
        "{refused:?}"
    );
}

#[tokio::test]
async fn post_empty_done_sends_a_post_without_a_body_and_reports_a_refusal() {
    let (mut client, server) = serve_all(answer("204 No Content", b""));
    soon(client.post_empty_done("/v1/y")).await.unwrap();
    drop(client);
    let sent = finished(server).await;
    assert!(
        sent.to_ascii_lowercase()
            .starts_with("post /v1/y http/1.1\r\n"),
        "{sent}"
    );

    let (mut client, _server) = serve(answer(
        "409 Conflict",
        br#"{"error":{"code":"conflict","message":"no"}}"#,
    ));
    let refused = soon(client.post_empty_done("/v1/y")).await.unwrap_err();
    assert!(
        matches!(refused, Error::Api { status: 409, .. }),
        "{refused:?}"
    );
}

#[tokio::test]
async fn post_raw_refuses_an_answer_that_is_not_json_and_reports_errors() {
    let (mut client, _server) = serve(answer("200 OK", b"{"));
    let not_json = soon(client.post_raw("/v1/x", &1)).await.unwrap_err();
    let (mut client, _server) = serve(answer(
        "401 Unauthorized",
        br#"{"error":{"code":"sign_in_failed","message":"no"}}"#,
    ));
    let refused = soon(client.post_raw("/v1/x", &1)).await.unwrap_err();

    assert!(matches!(not_json, Error::Decode(_)), "{not_json:?}");
    assert!(
        matches!(&refused, Error::Api { status: 401, detail } if detail.code == ErrorCode::SignInFailed),
        "{refused:?}"
    );
}

/// A body serde cannot write as JSON.
struct Unwritable;

impl Serialize for Unwritable {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("no"))
    }
}

#[tokio::test]
async fn a_body_that_cannot_be_json_is_refused_before_sending() {
    let (mut client, server) = serve(answer("200 OK", b"{}"));

    let error = soon(client.post_raw("/v1/x", &Unwritable))
        .await
        .unwrap_err();
    // Whatever goes out next is the first request the server sees.
    soon(client.get_raw("/v1/version")).await.unwrap();
    drop(client);

    assert!(matches!(error, Error::Encode(_)), "{error:?}");
    assert!(finished(server).await.starts_with("GET /v1/version "));
}

#[tokio::test]
async fn delete_sends_no_body_and_ignores_the_answer_body() {
    let (mut client, server) = serve_all(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec());

    soon(client.delete("/v1/session")).await.unwrap();
    drop(client);

    let sent = finished(server).await;
    let lower = sent.to_ascii_lowercase();
    assert!(
        lower.starts_with("delete /v1/session http/1.1\r\n"),
        "{sent}"
    );
    assert!(!lower.contains("content-type"), "{sent}");
    assert!(sent.ends_with("\r\n\r\n"), "{sent}");
}

#[tokio::test]
async fn post_empty_raw_sends_no_body_and_keeps_the_answer() {
    let (mut client, server) = serve_all(answer("201 Created", br#"{"s": 1}"#));

    let body = soon(client.post_empty_raw("/v1/apps/a/git/webhook"))
        .await
        .unwrap();
    drop(client);

    assert_eq!(&body[..], br#"{"s": 1}"#);
    let sent = finished(server).await;
    let lower = sent.to_ascii_lowercase();
    assert!(
        lower.starts_with("post /v1/apps/a/git/webhook http/1.1\r\n"),
        "{sent}"
    );
    assert!(!lower.contains("content-type"), "{sent}");
    assert!(sent.ends_with("\r\n\r\n"), "{sent}");
}

#[tokio::test]
async fn post_empty_raw_refuses_what_is_not_json_and_reports_errors() {
    let (mut client, _server) = serve(answer("201 Created", b""));
    let not_json = soon(client.post_empty_raw("/v1/x")).await.unwrap_err();
    let (mut client, _server) = serve(answer(
        "404 Not Found",
        br#"{"error":{"code":"not_found","message":"no"}}"#,
    ));
    let refused = soon(client.post_empty_raw("/v1/x")).await.unwrap_err();

    assert!(matches!(not_json, Error::Decode(_)), "{not_json:?}");
    assert!(
        matches!(refused, Error::Api { status: 404, .. }),
        "{refused:?}"
    );
}

#[tokio::test]
async fn put_raw_sends_the_body_as_json_and_keeps_the_answer() {
    let (mut client, server) = serve_all(answer("200 OK", br#"{"b": 2}"#));

    let body = soon(client.put_raw("/v1/apps/a/env/K", &serde_json::json!({"value": "v"})))
        .await
        .unwrap();
    drop(client);

    assert_eq!(&body[..], br#"{"b": 2}"#);
    let sent = finished(server).await;
    let lower = sent.to_ascii_lowercase();
    assert!(
        lower.starts_with("put /v1/apps/a/env/k http/1.1\r\n"),
        "{sent}"
    );
    assert!(
        lower.contains("\r\ncontent-type: application/json\r\n"),
        "{sent}"
    );
    assert!(sent.ends_with("\r\n\r\n{\"value\":\"v\"}"), "{sent}");
}

#[tokio::test]
async fn put_raw_refuses_an_unwritable_body_an_answer_that_is_not_json_and_errors() {
    let (mut client, server) = serve(answer("200 OK", b"{"));
    let unwritable = soon(client.put_raw("/v1/x", &Unwritable))
        .await
        .unwrap_err();
    let not_json = soon(client.put_raw("/v1/x", &1)).await.unwrap_err();
    drop(client);
    let (mut client, _server) = serve(answer(
        "422 Unprocessable Entity",
        br#"{"error":{"code":"env_var_invalid","message":"no"}}"#,
    ));
    let refused = soon(client.put_raw("/v1/x", &1)).await.unwrap_err();

    assert!(matches!(unwritable, Error::Encode(_)), "{unwritable:?}");
    assert!(matches!(not_json, Error::Decode(_)), "{not_json:?}");
    assert!(
        matches!(refused, Error::Api { status: 422, .. }),
        "{refused:?}"
    );
    // The unwritable body never went out: the first request is the second.
    assert!(finished(server).await.starts_with("PUT /v1/x "));
}

#[tokio::test]
async fn put_sends_the_body_and_ignores_the_answer_body() {
    let (mut client, server) = serve_all(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec());

    soon(client.put("/v1/apps/a/git/token", &serde_json::json!({"t": 1})))
        .await
        .unwrap();
    drop(client);

    let sent = finished(server).await;
    assert!(
        sent.starts_with("PUT /v1/apps/a/git/token HTTP/1.1\r\n"),
        "{sent}"
    );
    assert!(sent.ends_with("\r\n\r\n{\"t\":1}"), "{sent}");
}

#[tokio::test]
async fn put_refuses_an_unwritable_body_and_reports_errors() {
    let (mut client, server) = serve(answer(
        "409 Conflict",
        br#"{"error":{"code":"git_source_changed","message":"no"}}"#,
    ));
    let unwritable = soon(client.put("/v1/x", &Unwritable)).await.unwrap_err();
    let refused = soon(client.put("/v1/x", &1)).await.unwrap_err();
    drop(client);

    assert!(matches!(unwritable, Error::Encode(_)), "{unwritable:?}");
    assert!(
        matches!(refused, Error::Api { status: 409, .. }),
        "{refused:?}"
    );
    assert!(finished(server).await.starts_with("PUT /v1/x "));
}

#[tokio::test]
async fn delete_reports_an_error_answer() {
    let (mut client, _server) = serve(answer(
        "401 Unauthorized",
        br#"{"error":{"code":"unauthorized","message":"no"}}"#,
    ));

    let error = soon(client.delete("/v1/session")).await.unwrap_err();

    assert!(matches!(error, Error::Api { status: 401, .. }), "{error:?}");
}

#[tokio::test]
async fn an_error_answer_keeps_the_code_and_message_of_rakitrad() {
    let body = br#"{"error":{"code":"not_found","message":"no app is called web"}}"#;
    let (mut client, _server) = serve(answer("404 Not Found", body));

    let error = soon(client.get::<VersionInfo>("/v1/apps/web"))
        .await
        .unwrap_err();

    let Error::Api { status, detail } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*status, 404);
    assert_eq!(detail.code, ErrorCode::NotFound);
    assert_eq!(error.to_string(), "no app is called web");
}

#[tokio::test]
async fn an_error_answer_without_an_error_body_names_the_status() {
    let (mut client, _server) = serve(answer("502 Bad Gateway", b"<html>down</html>"));

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    let Error::Api { status, detail } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*status, 502);
    assert_eq!(detail.code, ErrorCode::Unknown);
    assert_eq!(detail.message, "rakitrad answered with HTTP status 502");
}

#[tokio::test]
async fn an_unknown_error_code_is_read_as_unknown() {
    let body = br#"{"error":{"code":"from_the_future","message":"later"}}"#;
    let (mut client, _server) = serve(answer("409 Conflict", body));

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    let Error::Api { status, detail } = error else {
        panic!("{error:?}");
    };
    assert_eq!(status, 409);
    assert_eq!(detail.code, ErrorCode::Unknown);
    assert_eq!(detail.message, "later");
}

#[tokio::test]
async fn a_success_that_is_not_the_expected_json_is_a_decode_error() {
    let (mut client, _server) = serve(answer("200 OK", br#"{"version":1}"#));

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Decode(_)), "{error:?}");
}

#[tokio::test]
async fn get_raw_keeps_the_bytes_as_sent() {
    let body = br#"{"schema":7,"later":[1],"version":"0.1.0","api":1,"ipc":3}"#;
    let (mut client, _server) = serve(answer("200 OK", body));

    let raw = soon(client.get_raw("/v1/version")).await.unwrap();

    assert_eq!(&raw[..], &body[..]);
}

#[tokio::test]
async fn get_raw_refuses_what_is_not_one_json_document() {
    for body in [&b"{} {}"[..], b"{", b"", b"\x1b[31m"] {
        let (mut client, _server) = serve(answer("200 OK", body));

        let error = soon(client.get_raw("/v1/version")).await.unwrap_err();

        assert!(matches!(error, Error::Decode(_)), "{body:?}: {error:?}");
    }
}

#[tokio::test]
async fn get_raw_reports_an_error_answer() {
    let (mut client, _server) = serve(answer("401 Unauthorized", b""));

    let error = soon(client.get_raw("/v1/version")).await.unwrap_err();

    assert!(matches!(error, Error::Api { status: 401, .. }), "{error:?}");
}

#[tokio::test]
async fn an_answer_over_the_cap_is_refused() {
    let body = vec![b'x'; MAX_ANSWER + 1];
    let (mut client, _server) = serve(answer("200 OK", &body));

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::TooLarge), "{error:?}");
}

#[tokio::test]
async fn a_peer_that_closes_without_answering_breaks_the_connection() {
    let (near, mut far) = tokio::io::duplex(1024);
    let server = tokio::spawn(async move {
        read_head(&mut far).await;
    });
    let mut client = Client::over(near);

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Connection(_)), "{error:?}");
    finished(server).await;
}

#[tokio::test]
async fn a_body_cut_short_breaks_the_connection() {
    let (near, mut far) = tokio::io::duplex(1024);
    tokio::spawn(async move {
        read_head(&mut far).await;
        far.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"ver")
            .await
            .unwrap();
    });
    let mut client = Client::over(near);

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Connection(_)), "{error:?}");
}

/// Answers nothing and reports when the client end closes.
fn silent_peer(mut far: DuplexStream) -> JoinHandle<usize> {
    tokio::spawn(async move {
        read_head(&mut far).await;
        let mut rest = Vec::new();
        far.read_to_end(&mut rest).await.unwrap()
    })
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_never_answers_times_out_and_the_drop_closes_the_pipe() {
    let (near, far) = tokio::io::duplex(1024);
    let peer = silent_peer(far);
    let mut client = Client::over(near);
    let started = tokio::time::Instant::now();

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Timeout), "{error:?}");
    assert_eq!(started.elapsed(), ANSWER_TIMEOUT);
    drop(client);
    let closed = tokio::time::timeout(Duration::from_secs(1), peer).await;
    assert_eq!(closed.unwrap().unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_client_stops_a_connection_stuck_on_a_peer_that_never_reads() {
    // A pipe too small for the request head, and a peer that never reads:
    // the connection task blocks on its write and would stay so forever.
    let (near, mut far) = tokio::io::duplex(8);
    let mut client = Client::over(near);

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();
    assert!(matches!(error, Error::Timeout), "{error:?}");

    drop(client);
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Both the client and the connection task let go of the pipe.
    let error = far.write_all(b"x").await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

/// A fake rakitrad on the other end of a pipe that answers each request
/// with the next of `answers` and closes its connection, as rakitrad does,
/// while `rakitra bridge` keeps the pipe open for the next one. Returns
/// the request heads.
fn serve_each(answers: Vec<Vec<u8>>) -> (Client, JoinHandle<Vec<String>>) {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let mut heads = Vec::new();
        for answer in answers {
            heads.push(read_head(&mut far).await);
            far.write_all(&answer).await.unwrap();
        }
        let _ = far.read_to_end(&mut Vec::new()).await;
        heads
    });
    (Client::over(near), server)
}

/// `answer` as rakitrad sends it: the connection closes after it.
fn closing(status: &str, body: &[u8]) -> Vec<u8> {
    let mut answer = format!(
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend_from_slice(body);
    answer
}

#[tokio::test]
async fn requests_over_a_stream_take_turns_as_connections_of_their_own() {
    let not_found = br#"{"error":{"code":"not_found","message":"no such thing"}}"#;
    let (mut client, server) = serve_each(vec![
        closing("200 OK", VERSION_BODY.as_bytes()),
        // An error answer read whole leaves the stream clean.
        closing("404 Not Found", not_found),
        // As does an answer that does not say it closes.
        answer("200 OK", VERSION_BODY.as_bytes()),
    ]);

    let first: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    let error = soon(client.get::<VersionInfo>("/v1/apps/x"))
        .await
        .unwrap_err();
    let third: VersionInfo = soon(client.get("/v1/health")).await.unwrap();

    assert_eq!(first.schema, 7);
    assert!(matches!(error, Error::Api { status: 404, .. }), "{error:?}");
    assert_eq!(third.schema, 7);
    drop(client);
    let heads = finished(server).await;
    assert!(heads[0].starts_with("GET /v1/version "), "{heads:?}");
    assert!(heads[1].starts_with("GET /v1/apps/x "), "{heads:?}");
    assert!(heads[2].starts_with("GET /v1/health "), "{heads:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stream_left_in_the_middle_of_a_request_is_not_used_again() {
    let (near, far) = tokio::io::duplex(1024);
    let peer = silent_peer(far);
    let mut client = Client::over(near);

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();
    assert!(matches!(error, Error::Timeout), "{error:?}");
    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Unusable), "{error:?}");
    assert_eq!(
        error.to_string(),
        "the connection to rakitrad was left in the middle of a request"
    );
    drop(client);
    // Nothing of the second request was sent.
    assert_eq!(finished(peer).await, 0);
}

#[tokio::test]
async fn a_stream_whose_answer_was_not_read_whole_is_not_used_again() {
    let big = closing("200 OK", &vec![b'x'; MAX_ANSWER + 1]);
    let (mut client, _server) = serve_each(vec![big]);

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::TooLarge), "{error:?}");
    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Unusable), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stream_whose_request_was_not_sent_whole_is_not_used_again() {
    let (near, mut far) = tokio::io::duplex(1024);
    // Answers before reading the body, and never reads it.
    let peer = tokio::spawn(async move {
        read_head(&mut far).await;
        far.write_all(&closing("200 OK", b"{}")).await.unwrap();
        far
    });
    let mut client = Client::over(near);

    client.put("/v1/x", &"y".repeat(8192)).await.unwrap();
    let far = finished(peer).await;
    let started = tokio::time::Instant::now();
    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Unusable), "{error:?}");
    assert_eq!(started.elapsed(), FINISH_WAIT);
    drop(far);
}

#[tokio::test]
async fn every_request_to_the_socket_has_a_connection_of_its_own() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let path = dir.path().join("api.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let mut heads = Vec::new();
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().await.unwrap();
            heads.push(read_head(&mut stream).await);
            stream
                .write_all(&closing("200 OK", VERSION_BODY.as_bytes()))
                .await
                .unwrap();
            // rakitrad closes: a second request here would find it gone.
        }
        heads
    });

    let mut client = Client::connect(&path).await.unwrap();
    for _ in 0..3 {
        let version: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
        assert_eq!(version.schema, 7);
    }

    assert_eq!(finished(server).await.len(), 3);
}

#[tokio::test]
async fn a_socket_that_is_gone_before_a_later_request_fails_to_connect() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let path = dir.path().join("api.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_head(&mut stream).await;
        stream
            .write_all(&closing("200 OK", VERSION_BODY.as_bytes()))
            .await
            .unwrap();
    });
    let mut client = Client::connect(&path).await.unwrap();
    let _: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    finished(server).await;
    std::fs::remove_file(&path).unwrap();

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Connect(_)), "{error:?}");
}

#[tokio::test]
async fn an_answer_of_four_mebibytes_is_read() {
    let body = vec![b'x'; 4_194_304];
    let (mut client, _server) = serve(answer("500 Internal Server Error", &body));

    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Api { status: 500, .. }), "{error:?}");
}

#[tokio::test]
async fn a_path_without_a_leading_slash_is_refused_before_sending() {
    let (near, far) = tokio::io::duplex(1024);
    let mut client = Client::over(near);

    let error = soon(client.get::<VersionInfo>("v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::InvalidPath), "{error:?}");
    drop(far);
}

#[tokio::test]
async fn a_path_that_is_not_a_uri_is_refused_before_sending() {
    let (near, far) = tokio::io::duplex(1024);
    let mut client = Client::over(near);

    let error = soon(client.get::<VersionInfo>("/v1/a b"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::InvalidPath), "{error:?}");
    drop(far);
}

#[tokio::test]
async fn connect_reaches_a_listening_socket() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let path = dir.path().join("api.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let head = read_head(&mut stream).await;
        stream
            .write_all(&answer("200 OK", VERSION_BODY.as_bytes()))
            .await
            .unwrap();
        head
    });

    let mut client = Client::connect(&path).await.unwrap();
    let version: VersionInfo = soon(client.get("/v1/version")).await.unwrap();

    assert_eq!(version.schema, 7);
    assert!(finished(server).await.starts_with("GET /v1/version "));
}

#[tokio::test]
async fn connect_to_a_missing_socket_fails_with_the_io_error() {
    let dir = rakitra_testkit::private_dir().unwrap();

    let error = Client::connect(&dir.path().join("absent.sock"))
        .await
        .unwrap_err();

    let Error::Connect(source) = error else {
        panic!("{error:?}");
    };
    assert_eq!(source.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_well_formed_token_is_kept() {
    assert_eq!(token().expose(), TOKEN);
}

#[test]
fn tokens_that_are_not_rks1_and_64_lowercase_hex_digits_are_refused() {
    let digits = &TOKEN[TOKEN_PREFIX.len()..];
    let bad = [
        String::new(),
        "rks1_".to_owned(),
        format!("rks2_{digits}"),
        format!("RKS1_{digits}"),
        digits.to_owned(),
        format!("rks1_{}", digits.to_ascii_uppercase()),
        format!("rks1_{}", &digits[1..]),
        format!("{TOKEN}0"),
        format!("rks1_{}g", &digits[1..]),
        format!("rks1_{} ", &digits[1..]),
        format!("rks1_{}\n", &digits[1..]),
        format!("rks1_{}é", &digits[2..]),
    ];
    for text in bad {
        assert_eq!(
            SessionToken::new(SecretString::from(text.clone())).unwrap_err(),
            InvalidToken,
            "{text:?}"
        );
    }
}

#[test]
fn every_hex_digit_is_accepted() {
    let text = format!("rks1_{}", "0123456789abcdef".repeat(4));
    assert!(SessionToken::new(SecretString::from(text)).is_ok());
}

#[test]
fn debug_hides_the_token() {
    let token = token();

    let shown = format!("{token:?}");

    assert_eq!(shown, "SessionToken(..)");
    assert!(!format!("{:?}", token.header).contains("0123"));
}

#[test]
fn the_api_error_shows_only_the_message() {
    let error = Error::Api {
        status: 403,
        detail: ErrorDetail {
            code: ErrorCode::Unknown,
            message: "nope".to_owned(),
        },
    };

    assert_eq!(error.to_string(), "nope");
}

#[test]
fn an_error_body_with_unknown_fields_still_parses() {
    let detail = error_detail(
        StatusCode::CONFLICT,
        br#"{"error":{"code":"not_found","message":"m","hint":"h"},"trace":1}"#,
    );

    assert_eq!(detail.code, ErrorCode::NotFound);
    assert_eq!(detail.message, "m");
}

#[test]
fn an_empty_error_body_names_the_status() {
    let detail = error_detail(StatusCode::BAD_REQUEST, b"");

    assert_eq!(detail.code, ErrorCode::Unknown);
    assert_eq!(detail.message, "rakitrad answered with HTTP status 400");
}

#[tokio::test]
async fn the_client_and_its_requests_can_move_between_threads() {
    fn is_send<T: Send>(_: &T) {}
    let (near, _far) = tokio::io::duplex(8);
    let mut client = Client::over(near);

    let request = client.get::<VersionInfo>("/v1/version");
    is_send(&request);
    drop(request);
    is_send(&client);
}

/// How long a fake rakitrad waits for the rest of an upload's body.
const BODY_WAIT: Duration = Duration::from_secs(10);

/// A fake rakitrad that reads one upload whole before it answers: the
/// head, then `content-length` bytes, or chunks up to the last one. It
/// returns the head and the body as sent, chunk framing included.
fn serve_upload(answer: Vec<u8>) -> (Client, JoinHandle<(String, Vec<u8>)>) {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let head = read_head(&mut far).await;
        let lower = head.to_ascii_lowercase();
        let length = lower
            .split("\r\n")
            .find_map(|line| line.strip_prefix("content-length: "))
            .map(|length| length.parse::<usize>().unwrap());
        let mut body = Vec::new();
        // A body that stops short fails the test instead of hanging it.
        tokio::time::timeout(BODY_WAIT, async {
            if let Some(length) = length {
                body.resize(length, 0);
                far.read_exact(&mut body).await.unwrap();
            } else {
                let mut byte = [0_u8; 1];
                while !body.ends_with(b"\r\n0\r\n\r\n") && body != b"0\r\n\r\n" {
                    assert_eq!(far.read(&mut byte).await.unwrap(), 1);
                    body.push(byte[0]);
                }
            }
        })
        .await
        .expect("the client stopped sending the body");
        far.write_all(&answer).await.unwrap();
        far.flush().await.unwrap();
        let mut rest = Vec::new();
        let _ = far.read_to_end(&mut rest).await;
        (head, body)
    });
    let client = Client::over(near);
    (client, server)
}

/// The body of a chunked upload, without its framing.
fn unchunked(mut sent: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let end = sent.windows(2).position(|pair| pair == b"\r\n").unwrap();
        let size = usize::from_str_radix(std::str::from_utf8(&sent[..end]).unwrap(), 16).unwrap();
        if size == 0 {
            return body;
        }
        let rest = sent[end..].strip_prefix(b"\r\n").unwrap();
        let (chunk, rest) = rest.split_at(size);
        body.extend_from_slice(chunk);
        sent = rest.strip_prefix(b"\r\n").unwrap();
    }
}

const QUEUED: &[u8] = br#"{"id":"d"}"#;

#[tokio::test]
async fn an_upload_of_known_length_is_sent_as_gzip_with_its_length() {
    let (mut client, server) = serve_upload(answer("202 Accepted", QUEUED));
    client.set_token(token());
    let archive: Vec<u8> = (0..200_000_u32)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect();
    let sent = archive.clone();

    let body = soon(
        client.upload_raw("/v1/apps/a/deployments", Some(200_000), move |out| {
            out.write_all(&sent)
        }),
    )
    .await
    .unwrap();
    drop(client);

    assert_eq!(&body[..], QUEUED);
    let (head, received) = finished(server).await;
    let lower = head.to_ascii_lowercase();
    assert!(
        lower.starts_with("post /v1/apps/a/deployments http/1.1\r\n"),
        "{head}"
    );
    assert!(
        lower.contains("\r\ncontent-type: application/gzip\r\n"),
        "{head}"
    );
    assert!(lower.contains("\r\ncontent-length: 200000\r\n"), "{head}");
    assert!(lower.contains("\r\naccept: application/json\r\n"), "{head}");
    assert!(lower.contains("\r\nauthorization: bearer "), "{head}");
    assert!(!lower.contains("transfer-encoding"), "{head}");
    assert_eq!(received, archive);
}

#[tokio::test]
async fn an_upload_of_unknown_length_is_sent_in_chunks() {
    let (mut client, server) = serve_upload(answer("202 Accepted", QUEUED));
    let archive: Vec<u8> = (0..150_000_u32)
        .map(|n| u8::try_from(n % 7).unwrap())
        .collect();
    let sent = archive.clone();

    let body = soon(
        client.upload_raw("/v1/apps/a/deployments", None, move |out| {
            // Small writes, as an encoder makes them.
            for piece in sent.chunks(1000) {
                out.write_all(piece)?;
            }
            Ok(())
        }),
    )
    .await
    .unwrap();
    drop(client);

    assert_eq!(&body[..], QUEUED);
    let (head, received) = finished(server).await;
    let lower = head.to_ascii_lowercase();
    assert!(
        lower.contains("\r\ntransfer-encoding: chunked\r\n"),
        "{head}"
    );
    assert!(!lower.contains("content-length"), "{head}");
    assert_eq!(unchunked(&received), archive);
}

#[tokio::test]
async fn an_empty_upload_of_unknown_length_still_ends() {
    let (mut client, server) = serve_upload(answer("202 Accepted", QUEUED));

    soon(client.upload_raw("/v1/apps/a/deployments", None, |_| Ok(())))
        .await
        .unwrap();
    drop(client);

    let (_, received) = finished(server).await;
    assert_eq!(unchunked(&received), b"");
}

#[tokio::test]
async fn a_failed_write_stops_the_upload_with_its_own_error() {
    let (near, far) = tokio::io::duplex(64 * 1024);
    let _peer = silent_peer(far);
    let mut client = Client::over(near);

    let error = soon(client.upload_raw("/v1/apps/a/deployments", None, |out| {
        out.write_all(b"part of it")?;
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "no read"))
    }))
    .await
    .unwrap_err();

    let Error::Upload(cause) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(cause.to_string(), "no read");
    assert_eq!(error.to_string(), "cannot send the upload");
}

#[tokio::test]
async fn an_upload_shorter_than_its_length_is_stopped() {
    let (near, far) = tokio::io::duplex(64 * 1024);
    let _peer = silent_peer(far);
    let mut client = Client::over(near);

    let error = soon(
        client.upload_raw("/v1/apps/a/deployments", Some(10), |out| {
            out.write_all(b"123456789")
        }),
    )
    .await
    .unwrap_err();

    let Error::Upload(cause) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(cause.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(cause.to_string(), "it ended after 9 of its 10 bytes");
}

#[tokio::test]
async fn an_upload_longer_than_its_length_is_stopped() {
    let (near, far) = tokio::io::duplex(64 * 1024);
    let _peer = silent_peer(far);
    let mut client = Client::over(near);

    let error = soon(
        client.upload_raw("/v1/apps/a/deployments", Some(10), |out| {
            out.write_all(b"12345678901")
        }),
    )
    .await
    .unwrap_err();

    let Error::Upload(cause) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(cause.to_string(), "it is larger than 10 bytes");
}

#[tokio::test]
async fn an_upload_may_reach_its_cap_but_not_pass_it() {
    let (mut client, server) = serve_upload(answer("202 Accepted", QUEUED));
    soon(client.upload("/v1/apps/a/deployments", None, 5, |out| {
        out.write_all(b"12345")
    }))
    .await
    .unwrap();
    drop(client);
    let (_, received) = finished(server).await;
    assert_eq!(unchunked(&received), b"12345");

    let (near, far) = tokio::io::duplex(64 * 1024);
    let _peer = silent_peer(far);
    let mut client = Client::over(near);
    let error = soon(client.upload("/v1/apps/a/deployments", None, 5, |out| {
        out.write_all(b"123")?;
        out.write_all(b"456")
    }))
    .await
    .unwrap_err();

    let Error::Upload(cause) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(cause.to_string(), "it is larger than 5 bytes");
}

#[test]
fn an_upload_without_a_length_is_capped_at_what_rakitrad_takes() {
    assert_eq!(rakitra_api::MAX_UPLOAD_BYTES, 512 * 1024 * 1024);
}

#[tokio::test]
async fn an_error_answer_to_an_upload_is_an_api_error() {
    let refused = br#"{"error":{"code":"no_git_source","message":"no source"}}"#;
    let (mut client, _server) = serve_upload(answer("409 Conflict", refused));

    let error = soon(client.upload_raw("/v1/apps/a/deployments", Some(3), |out| {
        out.write_all(b"abc")
    }))
    .await
    .unwrap_err();

    assert!(matches!(error, Error::Api { status: 409, .. }), "{error:?}");
    assert_eq!(error.to_string(), "no source");
}

#[tokio::test]
async fn an_upload_answered_with_text_that_is_not_json_is_refused() {
    let (mut client, _server) = serve_upload(answer("202 Accepted", b"queued"));

    let error =
        soon(client.upload_raw("/v1/apps/a/deployments", Some(1), |out| out.write_all(b"a")))
            .await
            .unwrap_err();

    assert!(matches!(error, Error::Decode(_)), "{error:?}");
}

#[tokio::test]
async fn an_upload_to_a_path_without_a_leading_slash_is_refused() {
    let (near, _far) = tokio::io::duplex(1024);
    let mut client = Client::over(near);

    let error = soon(client.upload_raw("v1/apps", None, |_| Ok(())))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::InvalidPath), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn an_upload_waits_for_its_answer_as_long_as_an_upload_may_take() {
    let (near, far) = tokio::io::duplex(64 * 1024);
    let _peer = silent_peer(far);
    let mut client = Client::over(near);
    let started = tokio::time::Instant::now();

    let error = client
        .upload_raw("/v1/apps/a/deployments", Some(1), |out| out.write_all(b"a"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Timeout), "{error:?}");
    assert_eq!(started.elapsed(), UPLOAD_TIMEOUT);
    assert_eq!(UPLOAD_TIMEOUT, Duration::from_mins(16));
}

#[tokio::test]
async fn an_upload_cut_off_by_rakitrad_fails_on_the_connection() {
    let (near, far) = tokio::io::duplex(1024);
    // Goes once it has read the head.
    let peer = tokio::spawn(async move {
        let mut far = far;
        read_head(&mut far).await;
    });
    let mut client = Client::over(near);

    let error = soon(
        client.upload_raw("/v1/apps/a/deployments", None, move |out| {
            let block = vec![0; 65_536];
            (0..10_000).try_for_each(|_| out.write_all(&block))
        }),
    )
    .await
    .unwrap_err();
    finished(peer).await;

    assert!(matches!(error, Error::Connection(_)), "{error:?}");
}

#[tokio::test]
async fn an_upload_stops_writing_once_the_connection_is_gone() {
    let (near, far) = tokio::io::duplex(1024);
    // Answers before reading the body.
    let peer = tokio::spawn(async move {
        let mut far = far;
        read_head(&mut far).await;
        far.write_all(&answer("413 Payload Too Large", b""))
            .await
            .unwrap();
        // Kept open, unread: the body stays stuck until the client goes.
        far
    });
    let mut client = Client::over(near);
    let (done, outcomes) = std::sync::mpsc::channel();

    let error = soon(
        client.upload_raw("/v1/apps/a/deployments", None, move |out| {
            // Far more than the pipe and the queue hold.
            let block = vec![0; 65_536];
            let outcome = (0..10_000).try_for_each(|_| out.write_all(&block));
            done.send(outcome.map_err(|error| error.to_string()))
                .unwrap();
            Ok(())
        }),
    )
    .await
    .unwrap_err();
    let far = finished(peer).await;
    drop(client);

    assert!(matches!(error, Error::Api { status: 413, .. }), "{error:?}");
    // Waited for off the runtime, which must run to drop the connection.
    let outcome =
        tokio::task::spawn_blocking(move || outcomes.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(outcome.unwrap_err(), "rakitrad stopped reading the upload");
    drop(far);
}

fn chunks(sender: mpsc::Sender<io::Result<Bytes>>) -> Chunks {
    Chunks {
        sender,
        buffer: Vec::new(),
        written: 0,
        max: 10,
    }
}

#[test]
fn an_upload_that_ends_well_keeps_nothing_and_sends_nothing() {
    let (sender, mut chunks_sent) = mpsc::channel(1);
    let failed = Mutex::new(None);

    chunks(sender).end(Ok(()), &failed);

    assert!(failed.lock().unwrap().is_none());
    assert!(chunks_sent.try_recv().is_err());
}

#[test]
fn an_upload_that_fails_keeps_why_and_fails_the_body() {
    let (sender, mut chunks_sent) = mpsc::channel(1);
    let failed = Mutex::new(None);

    chunks(sender).end(
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "no")),
        &failed,
    );

    let kept = failed.lock().unwrap().take().unwrap();
    assert_eq!(kept.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(kept.to_string(), "no");
    let sent = chunks_sent.try_recv().unwrap().unwrap_err();
    assert_eq!(sent.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn an_upload_whose_body_was_dropped_keeps_nothing() {
    let (sender, chunks_sent) = mpsc::channel(1);
    drop(chunks_sent);
    let failed = Mutex::new(None);

    chunks(sender).end(
        Err(io::Error::new(io::ErrorKind::BrokenPipe, Dropped)),
        &failed,
    );

    assert!(failed.lock().unwrap().is_none());
}

#[test]
fn a_poisoned_slot_still_keeps_why_an_upload_failed() {
    let (sender, _chunks_sent) = mpsc::channel(1);
    let failed = Mutex::new(None);
    let _ = std::panic::catch_unwind(|| {
        let _held = failed.lock().unwrap();
        panic!("poison it");
    });

    chunks(sender).end(Err(io::Error::other("no")), &failed);

    assert!(
        failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    );
}

#[test]
fn an_upload_queues_its_bytes_64_kib_at_a_time() {
    let (sender, mut chunks_sent) = mpsc::channel(4);
    let mut out = Chunks {
        sender,
        buffer: Vec::new(),
        written: 0,
        max: 1 << 20,
    };

    io::Write::write_all(&mut out, &vec![1; 65_535]).unwrap();
    assert!(chunks_sent.try_recv().is_err());
    io::Write::write_all(&mut out, &[2; 2]).unwrap();

    let chunk = chunks_sent.try_recv().unwrap().unwrap();
    assert_eq!(chunk.len(), 65_537);
    assert_eq!(CHUNK, 65_536);
}

#[test]
fn a_whole_body_ends_when_its_bytes_do_and_an_upload_only_when_its_sender_does() {
    assert!(RequestBody::Whole(Full::new(Bytes::new())).is_end_stream());
    assert!(!RequestBody::Whole(Full::new(Bytes::from_static(b"x"))).is_end_stream());
    let (_sender, chunks) = mpsc::channel(1);
    assert!(
        !RequestBody::Upload {
            chunks,
            length: Some(0)
        }
        .is_end_stream()
    );
}

#[tokio::test]
async fn the_debug_form_names_the_peer_and_how_its_last_turn_went() {
    let (near, _far) = tokio::io::duplex(64);
    let client = Client::over(near);

    let shown = format!("{client:?}");

    assert!(shown.contains("Stream(Fresh)"), "{shown}");
}

/// Lends `io` the way a request over [`Peer::Stream`] does.
async fn lent<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(io: T) -> Lent {
    let io: Box<dyn Io> = Box::new(io);
    Lent(Arc::new(tokio::sync::Mutex::new(io)).lock_owned().await)
}

#[tokio::test]
async fn a_lent_stream_passes_a_flush_on() {
    let (near, mut far) = tokio::io::duplex(64);
    let mut lent = lent(tokio::io::BufWriter::new(near)).await;

    lent.write_all(b"ping").await.unwrap();
    lent.flush().await.unwrap();

    let mut got = [0_u8; 4];
    tokio::time::timeout(PATIENCE, far.read_exact(&mut got))
        .await
        .expect("the flushed bytes arrive")
        .unwrap();
    assert_eq!(&got, b"ping");
}

#[tokio::test]
async fn a_lent_stream_flushes_on_shutdown_and_stays_open() {
    let (near, mut far) = tokio::io::duplex(64);
    let mut lent = lent(tokio::io::BufWriter::new(near)).await;
    let mut got = [0_u8; 4];

    lent.write_all(b"ping").await.unwrap();
    lent.shutdown().await.unwrap();
    tokio::time::timeout(PATIENCE, far.read_exact(&mut got))
        .await
        .expect("the bytes before the shutdown arrive")
        .unwrap();
    assert_eq!(&got, b"ping");

    lent.write_all(b"pong").await.unwrap();
    lent.flush().await.unwrap();
    tokio::time::timeout(PATIENCE, far.read_exact(&mut got))
        .await
        .expect("the stream is still open")
        .unwrap();
    assert_eq!(&got, b"pong");
}

mod stream;

/// A connector whose connections are pipes to fake servers, one per
/// request, or a refusal.
struct Pipes {
    answers: Mutex<Vec<Vec<u8>>>,
    heads: Arc<Mutex<Vec<JoinHandle<String>>>>,
}

impl Connector for Pipes {
    fn host(&self) -> String {
        "panel.example.com".to_owned()
    }

    fn connect(&self) -> Dial<'_> {
        Box::pin(async move {
            let Some(answer) = self.answers.lock().unwrap().pop() else {
                return Err(io::Error::other("no more connections"));
            };
            let (near, mut far) = tokio::io::duplex(64 * 1024);
            let server = tokio::spawn(async move {
                let head = read_head(&mut far).await;
                far.write_all(&answer).await.unwrap();
                far.flush().await.unwrap();
                let mut rest = Vec::new();
                let _ = far.read_to_end(&mut rest).await;
                head
            });
            self.heads.lock().unwrap().push(server);
            let near: Box<dyn Io> = Box::new(near);
            Ok(near)
        })
    }
}

#[tokio::test]
async fn a_dialing_client_gets_a_new_connection_for_every_request() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let version = answer("200 OK", VERSION_BODY.as_bytes());
    let mut client = Client::dialing(Pipes {
        answers: Mutex::new(vec![version.clone(), version]),
        heads: Arc::clone(&heads),
    });
    client.set_token(SessionToken::new(SecretString::from(TOKEN)).unwrap());

    let first: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    let second: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    let refused = soon(client.get::<VersionInfo>("/v1/version")).await;

    assert_eq!(first.api, 1);
    assert_eq!(second.api, 1);
    assert!(matches!(refused, Err(Error::Connect(_))), "{refused:?}");
    let sent: Vec<_> = heads.lock().unwrap().drain(..).collect();
    assert_eq!(sent.len(), 2);
    for head in sent {
        let head = finished(head).await;
        assert!(head.starts_with("GET /v1/version HTTP/1.1\r\n"), "{head}");
        assert!(head.contains(&format!("Bearer {TOKEN}")), "{head}");
        assert!(
            head.to_lowercase().contains("host: panel.example.com\r\n"),
            "{head}"
        );
    }
}

#[tokio::test]
async fn a_connector_that_never_answers_times_out() {
    struct Never;
    impl Connector for Never {
        fn host(&self) -> String {
            "never".to_owned()
        }

        fn connect(&self) -> Dial<'_> {
            Box::pin(std::future::pending())
        }
    }
    tokio::time::pause();
    let mut client = Client::dialing(Never);

    let result = client.get::<VersionInfo>("/v1/version").await;

    assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
}
