use std::fmt::Write as _;

use rakitra_api::{
    APP_LOG_STREAM_PATH, APP_LOGS_PATH, DEFAULT_LOG_LINES, ErrorCode, MAX_LOG_LINES,
    MAX_LOG_STREAM_SECS, MAX_LOG_STREAMS,
};
use rakitra_core::{AppId, AppPort, LogCursor, LogLines};
use rakitra_db::{Actor, NewApp};
use rakitra_ipc::helper::{HelperFailure, LogEntry};
use rakitra_runtime::AppLog;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout;

use super::super::session::tests::{Fixture, NOW, bearer, fixture_shaped};
use super::super::tests::{assert_error, assert_hardened};
use super::*;
use crate::server::Settings;
use crate::server::tests::{PATIENCE, settings};
use crate::session::IDLE_TIMEOUT_MS;

const fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

/// Fast polls, no comment, and an end soon after the first reads.
const BRIEF: LogTiming = LogTiming {
    poll: ms(10),
    keep_alive: Duration::from_secs(3600),
    max_age: ms(300),
};

/// Fast polls and no end within a test.
const LASTING: LogTiming = LogTiming {
    poll: ms(10),
    keep_alive: Duration::from_secs(3600),
    max_age: Duration::from_secs(3600),
};

/// A fixture with a fake engine, its streams at `timing`'s pace, behind
/// `served`; the app `web`'s id and a bearer header for `ops`.
async fn served_at(
    engine: bool,
    served: Settings,
    timing: LogTiming,
) -> (Fixture, String, (&'static str, String)) {
    let f = fixture_shaped(engine, served, |app| app.with_log_timing(timing)).await;
    let id = web(&f).await.to_string();
    let auth = bearer(&f.signed_in("bearer").await);
    (f, id, auth)
}

async fn served(timing: LogTiming) -> (Fixture, String, (&'static str, String)) {
    served_at(true, settings(), timing).await
}

/// The app `web`, straight in the database.
async fn web(f: &Fixture) -> AppId {
    let actor = Actor::new("owner", "socket").unwrap();
    let db = &f.app.database;
    crate::workloads::register_main(db).await.unwrap();
    let server = db.servers().await.unwrap()[0].id;
    let project = db
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = db
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let new = NewApp {
        environment_id: environment.id,
        server_id: server,
        name: "web".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    db.create_app(&actor, &new).await.unwrap().id
}

fn logs_of(id: &str, query: &str) -> String {
    format!("{}{query}", APP_LOGS_PATH.replace("{id}", id))
}

fn stream_of(id: &str, query: &str) -> String {
    format!("{}{query}", APP_LOG_STREAM_PATH.replace("{id}", id))
}

fn cursor(text: &str) -> LogCursor {
    text.parse().unwrap()
}

fn entry(message: &str) -> LogEntry {
    LogEntry {
        time: 1_796_947_200_000_000,
        port: AppPort::try_from(20_001).unwrap(),
        priority: Some(6),
        message: message.to_owned(),
    }
}

/// A log that holds `messages`, ending at `at`.
fn page(messages: &[&str], at: Option<&str>) -> AppLog {
    AppLog {
        entries: messages.iter().map(|message| entry(message)).collect(),
        cursor: at.map(cursor),
    }
}

/// The event `log` the stream sends for `entry(message)`.
fn event_of(message: &str, id: Option<&str>) -> String {
    let mut text = format!(
        "event: log\ndata: {{\"time_unix_us\":1796947200000000,\"port\":20001,\
         \"priority\":6,\"message\":\"{message}\"}}\n"
    );
    if let Some(id) = id {
        writeln!(text, "id: {id}").unwrap();
    }
    text.push('\n');
    text
}

fn script(f: &Fixture, reads: impl IntoIterator<Item = Result<AppLog, HelperFailure>>) {
    f.app.deploys.fake_driver().script_logs(reads);
}

/// The log reads the fake runtime saw.
fn reads(f: &Fixture) -> Vec<String> {
    f.app
        .deploys
        .fake_driver()
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("logs "))
        .collect()
}

/// A chunked body, put together; it must end with its last chunk, as a
/// stream that ends rather than one that is cut.
fn dechunk(body: &str) -> String {
    assert!(body.ends_with("0\r\n\r\n"), "the stream was cut: {body:?}");
    let mut whole = String::new();
    let mut rest = body;
    loop {
        let (size, after) = rest.split_once("\r\n").unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        if size == 0 {
            return whole;
        }
        let (chunk, tail) = after.split_at(size);
        whole.push_str(chunk);
        rest = tail.strip_prefix("\r\n").unwrap();
    }
}

/// Opens a stream and reads its head; the connection stays open.
async fn open(f: &Fixture, target: &str, headers: &[(&str, String)]) -> (UnixStream, String) {
    let mut stream = UnixStream::connect(&f.running.path).await.unwrap();
    let mut raw = format!("GET {target} HTTP/1.1\r\nHost: rakitrad\r\n");
    for (name, value) in headers {
        write!(raw, "{name}: {value}\r\n").unwrap();
    }
    raw.push_str("\r\n");
    stream.write_all(raw.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        timeout(PATIENCE, stream.read_exact(&mut byte))
            .await
            .unwrap()
            .unwrap();
        head.extend_from_slice(&byte);
    }
    (stream, String::from_utf8(head).unwrap())
}

/// The rest of an open stream, until the server ends it.
async fn rest(mut stream: UnixStream) -> String {
    let mut bytes = Vec::new();
    timeout(PATIENCE, stream.read_to_end(&mut bytes))
        .await
        .expect("the stream did not end")
        .unwrap();
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn a_read_shows_the_last_entries_and_where_to_go_on() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    script(&f, [Ok(page(&["one", "two"], Some("s=1;i=2")))]);
    let answer = f.send("GET", &logs_of(&id, ""), &[auth], None).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_hardened(&answer);
    let line = |message: &str| json!({"time_unix_us": 1_796_947_200_000_000_u64, "port": 20_001, "priority": 6, "message": message});
    assert_eq!(
        answer.json(),
        json!({"entries": [line("one"), line("two")], "cursor": "s=1;i=2"})
    );
    assert_eq!(reads(&f), ["logs web after=- max=100"]);
}

#[tokio::test]
async fn a_read_takes_a_count_and_an_escaped_cursor() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    script(&f, [Ok(page(&[], None))]);
    let answer = f
        .send(
            "GET",
            &logs_of(&id, "?lines=200&after=s%3D1%3bi%3D2"),
            std::slice::from_ref(&auth),
            None,
        )
        .await;
    // The fake answers its own cursor back when it has no read scripted;
    // this one found nothing and no cursor.
    assert_eq!(answer.json(), json!({"entries": [], "cursor": null}));
    let answer = f
        .send(
            "GET",
            &logs_of(&id, "?after=s=1;i=3&lines=1"),
            &[auth],
            None,
        )
        .await;
    assert_eq!(answer.json(), json!({"entries": [], "cursor": "s=1;i=3"}));
    assert_eq!(
        reads(&f),
        [
            "logs web after=s=1;i=2 max=200",
            "logs web after=s=1;i=3 max=1"
        ]
    );
}

#[tokio::test]
async fn a_bad_query_is_refused_before_any_read() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    for query in [
        "?lines=0",
        "?lines=201",
        "?lines=abc",
        "?lines=+5",
        "?lines=1&lines=2",
        "?lines=",
        "?lines",
        "?after=",
        "?after=a&after=b",
        "?after=a%2",
        "?after=a%zz",
        "?after=a%+1",
        "?after=a%C3",
        "?after=a%2Fb",
        "?other=1",
        "?&",
    ] {
        let answer = f
            .send(
                "GET",
                &logs_of(&id, query),
                std::slice::from_ref(&auth),
                None,
            )
            .await;
        assert_eq!(answer.status, 400, "{query}: {answer:?}");
        assert_error(&answer, ErrorCode::BadRequest);
    }
    assert_eq!(reads(&f), Vec::<String>::new());
}

#[tokio::test]
async fn an_unknown_app_has_no_log() {
    rakitra_testkit::log::init();
    let (f, _, auth) = served(BRIEF).await;
    let other = AppId::generate().to_string();
    for target in [logs_of(&other, ""), stream_of(&other, "")] {
        let answer = f
            .send("GET", &target, std::slice::from_ref(&auth), None)
            .await;
        assert_error(&answer, ErrorCode::NotFound);
    }
    assert_eq!(reads(&f), Vec::<String>::new());
    assert_eq!(f.app.log_streams.free(), MAX_LOG_STREAMS);
}

#[tokio::test]
async fn without_a_runtime_the_log_is_unavailable() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served_at(false, settings(), BRIEF).await;
    for target in [logs_of(&id, ""), stream_of(&id, "")] {
        let answer = f
            .send("GET", &target, std::slice::from_ref(&auth), None)
            .await;
        assert_error(&answer, ErrorCode::Unavailable);
    }
    assert_eq!(f.app.log_streams.free(), MAX_LOG_STREAMS);
}

#[tokio::test]
async fn a_refused_read_answers_by_its_cause() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    let cases = [
        (HelperFailure::InUse, "", ErrorCode::Unavailable),
        (HelperFailure::InUse, "?after=c=1", ErrorCode::Unavailable),
        // Only a cursor journalctl cannot place makes it fail.
        (
            HelperFailure::CommandFailed,
            "?after=c=1",
            ErrorCode::BadRequest,
        ),
        (HelperFailure::CommandFailed, "", ErrorCode::Unavailable),
        (
            HelperFailure::TimedOut,
            "?after=c=1",
            ErrorCode::Unavailable,
        ),
    ];
    for (failure, query, code) in cases {
        for target in [logs_of(&id, query), stream_of(&id, query)] {
            script(&f, [Err(failure)]);
            let answer = f
                .send("GET", &target, std::slice::from_ref(&auth), None)
                .await;
            assert_eq!(answer.status, code.status(), "{target} {failure:?}");
            assert_error(&answer, code);
        }
    }
    // A stream that could not start gave its slot back.
    assert_eq!(f.app.log_streams.free(), MAX_LOG_STREAMS);
}

#[tokio::test]
async fn a_stream_sends_the_log_as_events_until_it_is_old() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    script(
        &f,
        [
            Ok(page(&["one", "two"], Some("c=1"))),
            Ok(page(&["three"], Some("c=2"))),
        ],
    );
    let answer = f.send("GET", &stream_of(&id, ""), &[auth], None).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.header("content-type"), Some(EVENT_STREAM));
    assert_eq!(answer.header("cache-control"), Some("no-store"));
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    // Only the last event of a read carries the cursor, and nothing but
    // events: no comment within the keep-alive.
    assert_eq!(
        dechunk(&answer.body),
        [
            event_of("one", None),
            event_of("two", Some("c=1")),
            event_of("three", Some("c=2")),
        ]
        .concat()
    );
    let reads = reads(&f);
    assert_eq!(
        reads.get(..3).unwrap(),
        [
            "logs web after=- max=100",
            "logs web after=c=1 max=200",
            "logs web after=c=2 max=200",
        ]
    );
    // Every later read goes on from the last cursor, until the end.
    assert!(
        reads
            .iter()
            .skip(2)
            .all(|read| read == "logs web after=c=2 max=200")
    );
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_quiet_stream_sends_a_comment_now_and_then() {
    rakitra_testkit::log::init();
    let timing = LogTiming {
        poll: ms(10),
        keep_alive: ms(40),
        max_age: ms(300),
    };
    let (f, id, auth) = served(timing).await;
    let answer = f.send("GET", &stream_of(&id, ""), &[auth], None).await;
    let body = dechunk(&answer.body);
    let comments = body.matches(": keep-alive\n\n").count();
    assert_eq!(body, ": keep-alive\n\n".repeat(comments));
    // At most one per keep-alive, however fast it polls.
    assert!((1..=8).contains(&comments), "{comments}: {body:?}");
}

#[tokio::test]
async fn a_stream_goes_on_after_a_comment() {
    rakitra_testkit::log::init();
    let timing = LogTiming {
        poll: ms(10),
        keep_alive: ms(40),
        max_age: ms(1000),
    };
    let (f, id, auth) = served(timing).await;
    // Six quiet reads take more than a keep-alive, then an entry comes.
    let quiet = (0..6).map(|_| Ok(page(&[], None)));
    script(&f, quiet.chain([Ok(page(&["late"], None))]));
    let answer = f.send("GET", &stream_of(&id, ""), &[auth], None).await;
    let body = dechunk(&answer.body);
    let (before, after) = body.split_once(&event_of("late", None)).unwrap();
    assert!(before.starts_with(": keep-alive\n\n"), "{body:?}");
    assert_eq!(
        before,
        ": keep-alive\n\n".repeat(before.matches(':').count())
    );
    assert_eq!(after, ": keep-alive\n\n".repeat(after.matches(':').count()));
}

#[tokio::test]
async fn a_comment_waits_for_a_quiet_keep_alive() {
    rakitra_testkit::log::init();
    let timing = LogTiming {
        poll: ms(10),
        keep_alive: ms(250),
        max_age: ms(300),
    };
    let (f, id, auth) = served(timing).await;
    // An entry every read keeps the stream from being quiet.
    let busy = (0..40).map(|_| Ok(page(&["tick"], Some("c=1"))));
    script(&f, busy);
    let answer = f.send("GET", &stream_of(&id, ""), &[auth], None).await;
    let body = dechunk(&answer.body);
    assert!(!body.contains(": keep-alive"), "{body:?}");
}

#[tokio::test]
async fn a_cursor_header_goes_before_the_query() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    // The first read finds no cursor, so the next goes on from the asked
    // one; then a read without a cursor keeps the last.
    script(&f, [Ok(page(&[], None)), Ok(page(&["late"], None))]);
    let resumed = ("Last-Event-ID", "s=9".to_owned());
    let answer = f
        .send(
            "GET",
            &stream_of(&id, "?after=s=1"),
            &[auth.clone(), resumed],
            None,
        )
        .await;
    assert_eq!(dechunk(&answer.body), event_of("late", None));
    let seen = reads(&f);
    assert_eq!(
        seen.get(..3).unwrap(),
        [
            "logs web after=s=9 max=100",
            "logs web after=s=9 max=200",
            "logs web after=s=9 max=200",
        ]
    );
    let answer = f
        .send("GET", &stream_of(&id, "?after=s%3D1"), &[auth], None)
        .await;
    assert_eq!(answer.status, 200);
    assert!(reads(&f).contains(&"logs web after=s=1 max=100".to_owned()));
}

#[tokio::test]
async fn a_bad_stream_request_is_refused() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(BRIEF).await;
    let cases: [(&str, &[(&str, &str)]); 5] = [
        ("?lines=5", &[]),
        ("?after=", &[]),
        ("", &[("Last-Event-ID", "not a cursor")]),
        ("", &[("Last-Event-ID", "")]),
        ("", &[("Last-Event-ID", "s=1"), ("Last-Event-ID", "s=2")]),
    ];
    for (query, extra) in cases {
        let mut headers = vec![auth.clone()];
        headers.extend(
            extra
                .iter()
                .map(|(name, value)| (*name, (*value).to_owned())),
        );
        let answer = f.send("GET", &stream_of(&id, query), &headers, None).await;
        assert_error(&answer, ErrorCode::BadRequest);
    }
    assert_eq!(reads(&f), Vec::<String>::new());
    assert_eq!(f.app.log_streams.free(), MAX_LOG_STREAMS);
}

#[tokio::test]
async fn a_busy_helper_skips_a_read_and_a_failed_one_ends_the_stream() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(LASTING).await;
    script(
        &f,
        [
            Ok(page(&[], Some("c=1"))),
            Err(HelperFailure::InUse),
            Ok(page(&["late"], None)),
            Err(HelperFailure::TimedOut),
        ],
    );
    let answer = f.send("GET", &stream_of(&id, ""), &[auth], None).await;
    assert_eq!(dechunk(&answer.body), event_of("late", None));
    assert_eq!(
        reads(&f),
        [
            "logs web after=- max=100",
            "logs web after=c=1 max=200",
            "logs web after=c=1 max=200",
            "logs web after=c=1 max=200",
        ]
    );
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stream_ends_with_an_idle_session() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(LASTING).await;
    let (stream, head) = open(&f, &stream_of(&id, ""), std::slice::from_ref(&auth)).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    // Reading the session again records no use: an open stream does not
    // keep its session alive.
    f.at(NOW + IDLE_TIMEOUT_MS + 1);
    assert_eq!(dechunk(&rest(stream).await), "");
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
    let answer = f.current(&[auth]).await;
    assert_eq!(answer.status, 401, "{answer:?}");
}

#[tokio::test]
async fn a_stream_ends_with_a_signed_out_session() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(LASTING).await;
    let (stream, _) = open(&f, &stream_of(&id, ""), std::slice::from_ref(&auth)).await;
    let answer = f
        .send("DELETE", rakitra_api::SESSION_PATH, &[auth], None)
        .await;
    assert_eq!(answer.status, 204, "{answer:?}");
    assert_eq!(dechunk(&rest(stream).await), "");
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stream_ends_when_its_session_cannot_be_read() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(LASTING).await;
    let (stream, _) = open(&f, &stream_of(&id, ""), &[auth]).await;
    f.app.database.clone().close().await.unwrap();
    assert_eq!(dechunk(&rest(stream).await), "");
}

#[tokio::test]
async fn a_stream_ends_with_its_app() {
    rakitra_testkit::log::init();
    let (f, id, auth) = served(LASTING).await;
    let (stream, _) = open(&f, &stream_of(&id, ""), &[auth]).await;
    let actor = Actor::new("owner", "socket").unwrap();
    f.app
        .database
        .delete_app(&actor, id.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(dechunk(&rest(stream).await), "");
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stream_ends_when_its_client_stops_reading() {
    rakitra_testkit::log::init();
    let timing = LogTiming {
        poll: ms(10),
        keep_alive: ms(200),
        max_age: Duration::from_secs(3600),
    };
    let (f, id, auth) = served(timing).await;
    // Far more than the socket and the stream's buffer hold.
    let long = "x".repeat(4000);
    let messages = vec![long.as_str(); 50];
    script(&f, (0..40).map(|_| Ok(page(&messages, Some("c=1")))));
    let (_stream, head) = open(&f, &stream_of(&id, ""), &[auth]).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    // The client keeps its connection but reads nothing more.
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn at_most_four_streams_are_open_at_once() {
    rakitra_testkit::log::init();
    let wide = Settings {
        max_connections: 8,
        ..settings()
    };
    // A client that is gone is noticed when the stream next writes to
    // it, so these streams send a comment often.
    let chatty = LogTiming {
        keep_alive: ms(20),
        ..LASTING
    };
    let (f, id, auth) = served_at(true, wide, chatty).await;
    let mut open_ones = Vec::new();
    for _ in 0..MAX_LOG_STREAMS {
        let (stream, head) = open(&f, &stream_of(&id, ""), std::slice::from_ref(&auth)).await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        open_ones.push(stream);
    }
    assert_eq!(f.app.log_streams.free(), 0);
    let answer = f
        .send(
            "GET",
            &stream_of(&id, ""),
            std::slice::from_ref(&auth),
            None,
        )
        .await;
    assert_error(&answer, ErrorCode::TooManyLogStreams);
    // A read of a page needs no slot.
    let answer = f
        .send("GET", &logs_of(&id, ""), std::slice::from_ref(&auth), None)
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    // A client that goes away gives its slot back.
    drop(open_ones);
    timeout(PATIENCE, f.app.log_streams.all_closed())
        .await
        .unwrap();
    let (_stream, head) = open(&f, &stream_of(&id, ""), &[auth]).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
}

#[tokio::test]
async fn a_stream_outlives_its_connection_deadline() {
    rakitra_testkit::log::init();
    // Long enough for a sign-in to hash its password.
    let short = Settings {
        connection_timeout: Duration::from_secs(2),
        ..settings()
    };
    let timing = LogTiming {
        poll: ms(10),
        keep_alive: Duration::from_secs(3600),
        max_age: ms(2500),
    };
    let (f, id, auth) = served_at(true, short, timing).await;
    let answer = f.send("GET", &stream_of(&id, ""), &[auth], None).await;
    // Each read pushes the deadline back, so the stream ends of age, with
    // its last chunk, rather than being cut.
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(dechunk(&answer.body), "");
}

#[test]
fn escapes_are_decoded_strictly() {
    rakitra_testkit::log::init();
    assert_eq!(unescape("s%3D1%3bi%3D2").as_deref(), Some("s=1;i=2"));
    assert_eq!(unescape("plain").as_deref(), Some("plain"));
    assert_eq!(unescape("").as_deref(), Some(""));
    assert_eq!(unescape("%C3%A9").as_deref(), Some("é"));
    for broken in ["%", "a%4", "%zz", "%+1", "%-1", "%C3", "%FF"] {
        assert_eq!(unescape(broken), None, "{broken}");
    }
}

#[test]
fn a_query_asks_for_the_last_lines_by_default() {
    rakitra_testkit::log::init();
    let default = LogQuery {
        after: None,
        lines: LogLines::DEFAULT,
    };
    assert_eq!(log_query(None, true), Some(default.clone()));
    assert_eq!(log_query(Some(""), true), Some(default.clone()));
    assert_eq!(log_query(Some(""), false), Some(default));
    assert_eq!(
        log_query(Some("after=c%3D1"), false),
        Some(LogQuery {
            after: Some(cursor("c=1")),
            lines: LogLines::DEFAULT,
        })
    );
    assert_eq!(log_query(Some("lines=7"), false), None);
    assert_eq!(
        log_query(Some("lines=7"), true).map(|query| query.lines.get()),
        Some(7)
    );
}

#[test]
fn an_entry_cannot_break_out_of_its_event() {
    rakitra_testkit::log::init();
    let mut text = String::new();
    let hostile = entry("a\n\nevent: admin\r\ndata: x\nid: evil");
    event(&mut text, &hostile, None);
    assert_eq!(text.matches('\n').count(), 3, "{text:?}");
    assert!(text.starts_with("event: log\ndata: {"), "{text:?}");
    assert!(!text.contains('\r'));
    assert_eq!(events(&[], Some(&cursor("c=1"))), None);
}

#[test]
fn streams_keep_the_pace_adr_0015_sets() {
    rakitra_testkit::log::init();
    assert_eq!(
        LogTiming::default(),
        LogTiming {
            poll: Duration::from_secs(1),
            keep_alive: Duration::from_secs(15),
            max_age: Duration::from_secs(3600),
        }
    );
    assert_eq!(MAX_LOG_STREAM_SECS, 3600);
    assert_eq!(MAX_LOG_STREAMS, 4);
    assert_eq!(LogStreams::new(BRIEF).free(), 4);
    assert_eq!(STREAM_LEASE, Duration::from_secs(30));
    assert_eq!(STREAM_BUFFER, 4);
    // The API's figures are the core's.
    assert_eq!(MAX_LOG_LINES, LogLines::MAX.get());
    assert_eq!(DEFAULT_LOG_LINES, LogLines::DEFAULT.get());
}
