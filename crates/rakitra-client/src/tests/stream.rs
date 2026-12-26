//! [`Client::event_stream`] against a scripted peer.

use super::*;

/// What a scripted peer does once it has read a request head.
enum Step {
    Write(Vec<u8>),
    Wait(Duration),
}

/// The head of a stream answer with `kind` as its content type.
fn head(kind: &str) -> Step {
    Step::Write(
        format!("HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ntransfer-encoding: chunked\r\n\r\n")
            .into_bytes(),
    )
}

/// One chunk of a chunked body.
fn chunk(bytes: &[u8]) -> Step {
    let mut chunk = format!("{:x}\r\n", bytes.len()).into_bytes();
    chunk.extend_from_slice(bytes);
    chunk.extend_from_slice(b"\r\n");
    Step::Write(chunk)
}

/// The end of a chunked body.
fn end() -> Step {
    Step::Write(b"0\r\n\r\n".to_vec())
}

/// A peer that answers each request in turn with its script, returns the
/// heads it read, and closes the pipe after the last.
fn scripted(scripts: Vec<Vec<Step>>) -> (Client, JoinHandle<Vec<String>>) {
    let (near, mut far) = tokio::io::duplex(64 * 1024);
    let peer = tokio::spawn(async move {
        let mut heads = Vec::new();
        for script in scripts {
            heads.push(read_head(&mut far).await);
            for step in script {
                match step {
                    Step::Write(bytes) => {
                        far.write_all(&bytes).await.unwrap();
                        far.flush().await.unwrap();
                    }
                    Step::Wait(time) => tokio::time::sleep(time).await,
                }
            }
        }
        heads
    });
    (Client::over(near), peer)
}

fn log(data: &str, id: Option<&str>) -> Event {
    Event {
        name: "log".to_owned(),
        data: data.to_owned(),
        id: id.map(str::to_owned),
    }
}

const PATH: &str = "/v1/apps/7/logs/stream";

#[tokio::test]
async fn a_stream_gives_its_events_as_they_come_and_then_ends() {
    let (mut client, peer) = scripted(vec![vec![
        head(EVENT_STREAM),
        chunk(b": keep-alive\n\nevent: log\ndata: a\nid: c=1\n"),
        chunk(b"\nevent: log\ndata: b\nid: c=2\n\nevent: log\ndata: cut"),
        end(),
    ]]);
    client.set_token(token());

    let mut stream = soon(client.event_stream(PATH, Some("c=0"))).await.unwrap();

    // "b" is read with "a", so the id is that of "a" until "b" is taken.
    assert_eq!(
        soon(stream.next()).await.unwrap(),
        Some(log("a", Some("c=1")))
    );
    assert_eq!(stream.last_id(), Some("c=1"));
    assert_eq!(
        soon(stream.next()).await.unwrap(),
        Some(log("b", Some("c=2")))
    );
    assert_eq!(stream.last_id(), Some("c=2"));
    assert_eq!(soon(stream.next()).await.unwrap(), None);
    assert_eq!(soon(stream.next()).await.unwrap(), None);
    drop(stream);
    drop(client);
    let heads = finished(peer).await;
    let head = heads[0].to_ascii_lowercase();
    assert!(
        head.starts_with(&format!("get {} http/1.1\r\n", PATH.to_ascii_lowercase())),
        "{head}"
    );
    assert!(head.contains("\r\naccept: text/event-stream\r\n"), "{head}");
    assert!(!head.contains("application/json"), "{head}");
    assert!(head.contains("\r\nlast-event-id: c=0\r\n"), "{head}");
    assert!(
        head.contains(&format!("\r\nauthorization: bearer {TOKEN}\r\n")),
        "{head}"
    );
}

#[tokio::test]
async fn a_stream_that_ended_can_go_on_over_the_same_connection() {
    let (mut client, peer) = scripted(vec![
        vec![head(EVENT_STREAM), chunk(b"data: a\n\nid: c=1\n\n"), end()],
        vec![head(EVENT_STREAM), chunk(b"data: b\n\n"), end()],
    ]);

    let mut stream = soon(client.event_stream(PATH, None)).await.unwrap();
    assert_eq!(soon(stream.next()).await.unwrap().unwrap().data, "a");
    assert_eq!(soon(stream.next()).await.unwrap(), None);
    let last = stream.last_id().map(str::to_owned);
    let mut stream = soon(client.event_stream(PATH, last.as_deref()))
        .await
        .unwrap();

    assert_eq!(soon(stream.next()).await.unwrap().unwrap().data, "b");
    assert_eq!(soon(stream.next()).await.unwrap(), None);
    drop(client);
    let heads = finished(peer).await;
    assert!(
        !heads[0].to_ascii_lowercase().contains("last-event-id"),
        "{}",
        heads[0]
    );
    assert!(
        heads[1]
            .to_ascii_lowercase()
            .contains("\r\nlast-event-id: c=1\r\n"),
        "{}",
        heads[1]
    );
}

#[tokio::test]
async fn the_events_before_an_unreadable_part_come_first_and_then_the_stream_stops() {
    let (mut client, _peer) = scripted(vec![vec![
        head(EVENT_STREAM),
        chunk(b"event: log\ndata: a\n\ndata: \xff\n\n"),
        end(),
    ]]);

    let mut stream = soon(client.event_stream(PATH, None)).await.unwrap();

    assert_eq!(soon(stream.next()).await.unwrap(), Some(log("a", None)));
    let error = soon(stream.next()).await.unwrap_err();
    assert!(
        matches!(error, Error::Stream(sse::StreamError::NotUtf8)),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "the event stream of rakitrad cannot be read"
    );
    assert_eq!(soon(stream.next()).await.unwrap(), None);
}

#[tokio::test]
async fn trailers_after_the_body_are_skipped() {
    let (mut client, _peer) = scripted(vec![vec![
        head(EVENT_STREAM),
        chunk(b"data: a\n\n"),
        Step::Write(b"0\r\nx-trailer: 1\r\n\r\n".to_vec()),
    ]]);

    let mut stream = soon(client.event_stream(PATH, None)).await.unwrap();

    assert_eq!(soon(stream.next()).await.unwrap().unwrap().data, "a");
    assert_eq!(soon(stream.next()).await.unwrap(), None);
}

#[tokio::test]
async fn a_connection_that_breaks_in_the_middle_is_an_error() {
    let (mut client, _peer) = scripted(vec![vec![head(EVENT_STREAM), chunk(b"data: a\n\n")]]);

    let mut stream = soon(client.event_stream(PATH, None)).await.unwrap();

    assert_eq!(soon(stream.next()).await.unwrap().unwrap().data, "a");
    let error = soon(stream.next()).await.unwrap_err();
    assert!(matches!(error, Error::Connection(_)), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn keep_alives_hold_a_quiet_stream_open_and_silence_breaks_it() {
    let quiet = STREAM_IDLE.checked_sub(Duration::from_secs(1)).unwrap();
    let (mut client, _peer) = scripted(vec![vec![
        head(EVENT_STREAM),
        Step::Wait(quiet),
        chunk(b": keep-alive\n\n"),
        Step::Wait(quiet),
        chunk(b": keep-alive\n\n"),
        Step::Wait(quiet),
        chunk(b"data: a\n\n"),
        Step::Wait(STREAM_IDLE * 2),
    ]]);
    let mut stream = client.event_stream(PATH, None).await.unwrap();
    let started = tokio::time::Instant::now();

    assert_eq!(stream.next().await.unwrap().unwrap().data, "a");
    assert_eq!(started.elapsed(), quiet * 3);
    let error = stream.next().await.unwrap_err();

    assert!(matches!(error, Error::Timeout), "{error:?}");
    assert_eq!(started.elapsed(), quiet * 3 + STREAM_IDLE);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_never_comes_times_out() {
    let (near, far) = tokio::io::duplex(1024);
    let _peer = silent_peer(far);
    let mut client = Client::over(near);
    let started = tokio::time::Instant::now();

    let error = client.event_stream(PATH, None).await.unwrap_err();

    assert!(matches!(error, Error::Timeout), "{error:?}");
    assert_eq!(started.elapsed(), ANSWER_TIMEOUT);
}

#[tokio::test(start_paused = true)]
async fn an_error_answer_must_come_whole_in_time() {
    let (mut client, _peer) = scripted(vec![vec![
        Step::Write(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 10\r\n\r\n{".to_vec()),
        Step::Wait(ANSWER_TIMEOUT * 2),
    ]]);

    let error = client.event_stream(PATH, None).await.unwrap_err();

    assert!(matches!(error, Error::Timeout), "{error:?}");
}

#[tokio::test]
async fn an_error_answer_is_given_with_its_code() {
    let body = br#"{"error":{"code":"too_many_log_streams","message":"too many log streams"}}"#;
    let (mut client, _peer) = serve(answer("429 Too Many Requests", body));

    let error = soon(client.event_stream(PATH, None)).await.unwrap_err();

    let Error::Api { status, detail } = error else {
        panic!("{error:?}");
    };
    assert_eq!(status, 429);
    assert_eq!(detail.code, ErrorCode::TooManyLogStreams);
    assert_eq!(detail.message, "too many log streams");
}

#[tokio::test]
async fn an_answer_of_another_kind_is_refused() {
    for kind in [
        None,
        Some("application/json"),
        Some("text/event-streamx"),
        Some("text/plain; text/event-stream"),
    ] {
        let head = kind.map_or_else(
            || "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n".to_owned(),
            |kind| format!("HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: 0\r\n\r\n"),
        );
        let (mut client, _peer) = serve(head.into_bytes());

        let error = soon(client.event_stream(PATH, None)).await.unwrap_err();

        assert!(
            matches!(error, Error::Stream(sse::StreamError::NotAStream)),
            "{kind:?}: {error:?}"
        );
    }
}

#[tokio::test]
async fn the_kind_is_read_without_its_parameters_or_case() {
    for kind in [
        "text/event-stream; charset=utf-8",
        "Text/Event-Stream",
        " text/event-stream ",
    ] {
        let (mut client, _peer) = scripted(vec![vec![head(kind), chunk(b"data: a\n\n"), end()]]);

        let mut stream = soon(client.event_stream(PATH, None)).await.unwrap();

        assert_eq!(
            soon(stream.next()).await.unwrap().unwrap().data,
            "a",
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_path_or_an_id_that_cannot_be_sent_is_refused_before_sending() {
    let (near, mut far) = tokio::io::duplex(1024);
    let peer = tokio::spawn(async move {
        let mut sent = Vec::new();
        far.read_to_end(&mut sent).await.unwrap()
    });
    let mut client = Client::over(near);

    for (path, id) in [
        ("v1/apps", None),
        (PATH, Some("a\nb")),
        (PATH, Some("caf\u{e9}\u{0}")),
    ] {
        let error = soon(client.event_stream(path, id)).await.unwrap_err();
        assert!(
            matches!(error, Error::InvalidPath),
            "{path} {id:?}: {error:?}"
        );
    }
    drop(client);
    assert_eq!(finished(peer).await, 0);
}

#[tokio::test]
async fn a_stream_left_before_its_end_leaves_the_byte_stream_unusable() {
    let (mut client, _peer) = scripted(vec![vec![
        head(EVENT_STREAM),
        chunk(b"data: a\n\n"),
        Step::Wait(Duration::from_secs(60)),
    ]]);

    let mut stream = soon(client.event_stream(PATH, None)).await.unwrap();
    assert_eq!(soon(stream.next()).await.unwrap().unwrap().data, "a");
    drop(stream);
    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Unusable), "{error:?}");
}

#[tokio::test]
async fn an_answer_of_another_kind_leaves_the_byte_stream_unusable() {
    let (mut client, _peer) =
        scripted(vec![vec![head("text/plain"), chunk(b"data: a\n\n"), end()]]);

    let refused = soon(client.event_stream(PATH, None)).await.unwrap_err();
    let error = soon(client.get::<VersionInfo>("/v1/version"))
        .await
        .unwrap_err();

    assert!(matches!(refused, Error::Stream(_)), "{refused:?}");
    assert!(matches!(error, Error::Unusable), "{error:?}");
}

#[tokio::test]
async fn an_error_answer_to_a_stream_leaves_the_byte_stream_usable() {
    let refused = br#"{"error":{"code":"not_found","message":"no"}}"#;
    let (mut client, peer) = scripted(vec![
        vec![Step::Write(answer("404 Not Found", refused))],
        vec![Step::Write(answer("200 OK", VERSION_BODY.as_bytes()))],
    ]);

    let error = soon(client.event_stream(PATH, None)).await.unwrap_err();
    let version: VersionInfo = soon(client.get("/v1/version")).await.unwrap();
    drop(client);

    assert!(matches!(error, Error::Api { status: 404, .. }), "{error:?}");
    assert_eq!(version.version, "0.1.0");
    assert_eq!(finished(peer).await.len(), 2);
}
