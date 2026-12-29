//! Sends arbitrary bytes to rakitrad's API as one connection, served
//! exactly as the API socket serves it: the same router, limits and
//! deadlines. Whatever arrives, at most one answer comes back, an answer
//! from a route is JSON with the hardening headers, and a file of the web
//! UI (ADR 0054) carries the page's policy.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rakitra_db::Database;
use rakitra_testkit::PrivateDir;
use tokio::runtime::Runtime;

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
});

/// One database for every run, since opening SQLite per input would
/// dominate. Its directory is kept with it for as long as the process runs.
static DATABASE: LazyLock<(PrivateDir, Database)> = LazyLock::new(|| {
    let dir = rakitra_testkit::private_dir().expect("a directory");
    let database = Database::open(&dir.path().join("data")).expect("a database");
    (dir, database)
});

/// Statuses the routes answer with; all carry the headers, and JSON when
/// they have a body.
const ROUTE_STATUSES: &[u16] = &[200, 202, 204, 400, 401, 403, 404, 405, 413, 415, 429, 500, 503];

/// Statuses hyper answers itself, before any route, without a body. A
/// route answers 400 too, with JSON.
const HYPER_STATUSES: &[u16] = &[400, 431, 505];

/// A file of the web UI, which may be kept and is not JSON. Its body may
/// be binary; a length that covers all of it shows one answer.
fn is_web_file(answer: &[u8]) -> bool {
    let Some(end) = answer.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let (head, body) = answer.split_at(end);
    let head = std::str::from_utf8(head)
        .expect("a head is UTF-8")
        .to_ascii_lowercase();
    if !head.contains("\r\ncontent-security-policy: ") || head.contains("\r\ncache-control: no-store")
    {
        return false;
    }
    let status = head.split(' ').nth(1).expect("a status line");
    assert!(["200", "304"].contains(&status), "{head}");
    assert!(head.contains("\r\nx-content-type-options: nosniff"), "{head}");
    assert!(head.contains("frame-ancestors 'none'"), "{head}");
    if head.starts_with("http/1.1 ") {
        assert!(head.contains("\r\nconnection: close"), "{head}");
    }
    let length: usize = head
        .split("\r\ncontent-length: ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let sent = body.len().saturating_sub(4);
    // HEAD and 304 answers have no body.
    assert!(sent == 0 || sent == length, "one answer: {head}");
    true
}

fn check(answer: &[u8]) {
    if answer.is_empty() || is_web_file(answer) {
        return;
    }
    let text = std::str::from_utf8(answer).expect("an answer is UTF-8");
    // An HTTP/1.0 request is answered in HTTP/1.0.
    let answers = text.matches("HTTP/1.1 ").count() + text.matches("HTTP/1.0 ").count();
    assert_eq!(answers, 1, "one answer: {text}");
    let (head, body) = text.split_once("\r\n\r\n").expect("a complete head");
    let (version, rest) = head.split_at_checked(9).expect("a status line");
    let status: u16 = Some(rest)
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse().ok())
        .expect("a status line");
    let head = head.to_ascii_lowercase();
    // hyper's own answers carry no JSON; a route's 400 does.
    if HYPER_STATUSES.contains(&status) && !head.contains("\r\ncontent-type: application/json") {
        return;
    }
    assert!(ROUTE_STATUSES.contains(&status), "status {status}: {text}");
    assert!(head.contains("\r\ncache-control: no-store"), "{text}");
    assert!(head.contains("\r\nx-content-type-options: nosniff"), "{text}");
    // HTTP/1.0 closes by default; HTTP/1.1 must be told.
    if version == "HTTP/1.1 " {
        assert!(head.contains("\r\nconnection: close"), "{text}");
    }
    // HEAD and 204 answers have no body.
    if !body.is_empty() {
        assert!(head.contains("\r\ncontent-type: application/json"), "{text}");
        serde_json::from_str::<serde_json::Value>(body).expect("a JSON body");
    }
}

fuzz_target!(|data: &[u8]| {
    let answer = RUNTIME
        .block_on(rakitrad::fuzzing::answer(DATABASE.1.clone(), data))
        .expect("a socket pair");
    check(&answer);
});
