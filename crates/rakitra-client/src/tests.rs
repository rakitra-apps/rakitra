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

/// A fake rakitrad on the other end of a pipe: it reads one request, writes
/// `answer`, and returns the request head.
async fn serve(answer: Vec<u8>) -> (Client, JoinHandle<String>) {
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
    let client = Client::over(near).await.unwrap();
    (client, server)
}

/// As [`serve`], but returns everything the client sent: the head and
/// whatever followed it until the client was dropped.
async fn serve_all(answer: Vec<u8>) -> (Client, JoinHandle<String>) {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let mut sent = read_head(&mut far).await.into_bytes();
        far.write_all(&answer).await.unwrap();
        far.flush().await.unwrap();
        let _ = far.read_to_end(&mut sent).await;
        String::from_utf8(sent).unwrap()
    });
    let client = Client::over(near).await.unwrap();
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
    let (mut client, server) = serve(answer("200 OK", VERSION_BODY.as_bytes())).await;

    let version: VersionInfo = client.get("/v1/version").await.unwrap();
    drop(client);

    assert_eq!(version.version, "0.1.0");
    assert_eq!((version.api, version.ipc, version.schema), (1, 3, 7));
    let head = server.await.unwrap().to_ascii_lowercase();
    assert!(head.starts_with("get /v1/version http/1.1\r\n"), "{head}");
    assert!(head.contains("\r\nhost: rakitra\r\n"), "{head}");
    assert!(head.contains("\r\naccept: application/json\r\n"), "{head}");
    assert!(!head.contains("authorization"), "{head}");
}

#[tokio::test]
async fn a_set_token_goes_out_as_a_bearer_header() {
    let (mut client, server) = serve(answer("200 OK", VERSION_BODY.as_bytes())).await;
    client.set_token(token());

    let _: VersionInfo = client.get("/v1/version").await.unwrap();
    drop(client);

    let head = server.await.unwrap();
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("\r\nauthorization: bearer {TOKEN}\r\n")),
        "{head}"
    );
}

#[tokio::test]
async fn post_raw_sends_the_body_as_json_and_keeps_the_answer() {
    let (mut client, server) = serve_all(answer("200 OK", br#"{"b": 2}"#)).await;
    client.set_token(token());

    let body = client
        .post_raw("/v1/session", &serde_json::json!({"a": 1}))
        .await
        .unwrap();
    drop(client);

    assert_eq!(&body[..], br#"{"b": 2}"#);
    let sent = server.await.unwrap();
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
async fn post_raw_refuses_an_answer_that_is_not_json_and_reports_errors() {
    let (mut client, _server) = serve(answer("200 OK", b"{")).await;
    let not_json = client.post_raw("/v1/x", &1).await.unwrap_err();
    let (mut client, _server) = serve(answer(
        "401 Unauthorized",
        br#"{"error":{"code":"sign_in_failed","message":"no"}}"#,
    ))
    .await;
    let refused = client.post_raw("/v1/x", &1).await.unwrap_err();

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
    let (mut client, server) = serve(answer("200 OK", b"{}")).await;

    let error = client.post_raw("/v1/x", &Unwritable).await.unwrap_err();
    // Whatever goes out next is the first request the server sees.
    client.get_raw("/v1/version").await.unwrap();
    drop(client);

    assert!(matches!(error, Error::Encode(_)), "{error:?}");
    assert!(server.await.unwrap().starts_with("GET /v1/version "));
}

#[tokio::test]
async fn delete_sends_no_body_and_ignores_the_answer_body() {
    let (mut client, server) = serve_all(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec()).await;

    client.delete("/v1/session").await.unwrap();
    drop(client);

    let sent = server.await.unwrap();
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
    let (mut client, server) = serve_all(answer("201 Created", br#"{"s": 1}"#)).await;

    let body = client
        .post_empty_raw("/v1/apps/a/git/webhook")
        .await
        .unwrap();
    drop(client);

    assert_eq!(&body[..], br#"{"s": 1}"#);
    let sent = server.await.unwrap();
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
    let (mut client, _server) = serve(answer("201 Created", b"")).await;
    let not_json = client.post_empty_raw("/v1/x").await.unwrap_err();
    let (mut client, _server) = serve(answer(
        "404 Not Found",
        br#"{"error":{"code":"not_found","message":"no"}}"#,
    ))
    .await;
    let refused = client.post_empty_raw("/v1/x").await.unwrap_err();

    assert!(matches!(not_json, Error::Decode(_)), "{not_json:?}");
    assert!(
        matches!(refused, Error::Api { status: 404, .. }),
        "{refused:?}"
    );
}

#[tokio::test]
async fn put_raw_sends_the_body_as_json_and_keeps_the_answer() {
    let (mut client, server) = serve_all(answer("200 OK", br#"{"b": 2}"#)).await;

    let body = client
        .put_raw("/v1/apps/a/env/K", &serde_json::json!({"value": "v"}))
        .await
        .unwrap();
    drop(client);

    assert_eq!(&body[..], br#"{"b": 2}"#);
    let sent = server.await.unwrap();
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
    let (mut client, server) = serve(answer("200 OK", b"{")).await;
    let unwritable = client.put_raw("/v1/x", &Unwritable).await.unwrap_err();
    let not_json = client.put_raw("/v1/x", &1).await.unwrap_err();
    drop(client);
    let (mut client, _server) = serve(answer(
        "422 Unprocessable Entity",
        br#"{"error":{"code":"env_var_invalid","message":"no"}}"#,
    ))
    .await;
    let refused = client.put_raw("/v1/x", &1).await.unwrap_err();

    assert!(matches!(unwritable, Error::Encode(_)), "{unwritable:?}");
    assert!(matches!(not_json, Error::Decode(_)), "{not_json:?}");
    assert!(
        matches!(refused, Error::Api { status: 422, .. }),
        "{refused:?}"
    );
    // The unwritable body never went out: the first request is the second.
    assert!(server.await.unwrap().starts_with("PUT /v1/x "));
}

#[tokio::test]
async fn put_sends_the_body_and_ignores_the_answer_body() {
    let (mut client, server) = serve_all(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec()).await;

    client
        .put("/v1/apps/a/git/token", &serde_json::json!({"t": 1}))
        .await
        .unwrap();
    drop(client);

    let sent = server.await.unwrap();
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
    ))
    .await;
    let unwritable = client.put("/v1/x", &Unwritable).await.unwrap_err();
    let refused = client.put("/v1/x", &1).await.unwrap_err();
    drop(client);

    assert!(matches!(unwritable, Error::Encode(_)), "{unwritable:?}");
    assert!(
        matches!(refused, Error::Api { status: 409, .. }),
        "{refused:?}"
    );
    assert!(server.await.unwrap().starts_with("PUT /v1/x "));
}

#[tokio::test]
async fn delete_reports_an_error_answer() {
    let (mut client, _server) = serve(answer(
        "401 Unauthorized",
        br#"{"error":{"code":"unauthorized","message":"no"}}"#,
    ))
    .await;

    let error = client.delete("/v1/session").await.unwrap_err();

    assert!(matches!(error, Error::Api { status: 401, .. }), "{error:?}");
}

#[tokio::test]
async fn an_error_answer_keeps_the_code_and_message_of_rakitrad() {
    let body = br#"{"error":{"code":"not_found","message":"no app is called web"}}"#;
    let (mut client, _server) = serve(answer("404 Not Found", body)).await;

    let error = client.get::<VersionInfo>("/v1/apps/web").await.unwrap_err();

    let Error::Api { status, detail } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*status, 404);
    assert_eq!(detail.code, ErrorCode::NotFound);
    assert_eq!(error.to_string(), "no app is called web");
}

#[tokio::test]
async fn an_error_answer_without_an_error_body_names_the_status() {
    let (mut client, _server) = serve(answer("502 Bad Gateway", b"<html>down</html>")).await;

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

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
    let (mut client, _server) = serve(answer("409 Conflict", body)).await;

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    let Error::Api { status, detail } = error else {
        panic!("{error:?}");
    };
    assert_eq!(status, 409);
    assert_eq!(detail.code, ErrorCode::Unknown);
    assert_eq!(detail.message, "later");
}

#[tokio::test]
async fn a_success_that_is_not_the_expected_json_is_a_decode_error() {
    let (mut client, _server) = serve(answer("200 OK", br#"{"version":1}"#)).await;

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Decode(_)), "{error:?}");
}

#[tokio::test]
async fn get_raw_keeps_the_bytes_as_sent() {
    let body = br#"{"schema":7,"later":[1],"version":"0.1.0","api":1,"ipc":3}"#;
    let (mut client, _server) = serve(answer("200 OK", body)).await;

    let raw = client.get_raw("/v1/version").await.unwrap();

    assert_eq!(&raw[..], &body[..]);
}

#[tokio::test]
async fn get_raw_refuses_what_is_not_one_json_document() {
    for body in [&b"{} {}"[..], b"{", b"", b"\x1b[31m"] {
        let (mut client, _server) = serve(answer("200 OK", body)).await;

        let error = client.get_raw("/v1/version").await.unwrap_err();

        assert!(matches!(error, Error::Decode(_)), "{body:?}: {error:?}");
    }
}

#[tokio::test]
async fn get_raw_reports_an_error_answer() {
    let (mut client, _server) = serve(answer("401 Unauthorized", b"")).await;

    let error = client.get_raw("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Api { status: 401, .. }), "{error:?}");
}

#[tokio::test]
async fn an_answer_over_the_cap_is_refused() {
    let body = vec![b'x'; MAX_ANSWER + 1];
    let (mut client, _server) = serve(answer("200 OK", &body)).await;

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::TooLarge), "{error:?}");
}

#[tokio::test]
async fn a_peer_that_closes_without_answering_breaks_the_connection() {
    let (near, mut far) = tokio::io::duplex(1024);
    let server = tokio::spawn(async move {
        read_head(&mut far).await;
    });
    let mut client = Client::over(near).await.unwrap();

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Connection(_)), "{error:?}");
    server.await.unwrap();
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
    let mut client = Client::over(near).await.unwrap();

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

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
    let mut client = Client::over(near).await.unwrap();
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
    let (near, _far) = tokio::io::duplex(8);
    let mut client = Client::over(near).await.unwrap();
    let connection = client.connection.abort_handle();

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();
    assert!(matches!(error, Error::Timeout), "{error:?}");
    assert!(!connection.is_finished());

    drop(client);
    tokio::time::sleep(Duration::from_secs(1)).await;

    assert!(connection.is_finished());
}

#[tokio::test]
async fn an_answer_of_four_mebibytes_is_read() {
    let body = vec![b'x'; 4_194_304];
    let (mut client, _server) = serve(answer("500 Internal Server Error", &body)).await;

    let error = client.get::<VersionInfo>("/v1/version").await.unwrap_err();

    assert!(matches!(error, Error::Api { status: 500, .. }), "{error:?}");
}

#[tokio::test]
async fn a_path_without_a_leading_slash_is_refused_before_sending() {
    let (near, far) = tokio::io::duplex(1024);
    let mut client = Client::over(near).await.unwrap();

    let error = client.get::<VersionInfo>("v1/version").await.unwrap_err();

    assert!(matches!(error, Error::InvalidPath), "{error:?}");
    drop(far);
}

#[tokio::test]
async fn a_path_that_is_not_a_uri_is_refused_before_sending() {
    let (near, far) = tokio::io::duplex(1024);
    let mut client = Client::over(near).await.unwrap();

    let error = client.get::<VersionInfo>("/v1/a b").await.unwrap_err();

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
    let version: VersionInfo = client.get("/v1/version").await.unwrap();

    assert_eq!(version.schema, 7);
    assert!(server.await.unwrap().starts_with("GET /v1/version "));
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
    let mut client = Client::over(near).await.unwrap();

    let request = client.get::<VersionInfo>("/v1/version");
    is_send(&request);
    drop(request);
    is_send(&client);
}
