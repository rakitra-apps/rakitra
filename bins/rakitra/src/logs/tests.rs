use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rakitra_api::APP_LOG_STREAM_PATH;

use crate::testing::*;
use crate::{
    Context, EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_UNAUTHENTICATED, EXIT_USAGE, Io, run,
};

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const APP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03";
/// 2026-12-17 10:46:30.123456 UTC.
const AT: u64 = 1_797_504_390_123_456;

fn listings() -> String {
    format!(
        r#"{{"apps":[{{"id":"{APP}","name":"web","project_id":"{PROJECT}","project_name":"shop","environment_id":"{ENVIRONMENT}","environment_name":"prod"}}]}}"#
    )
}

fn entry(seconds: u64, message: &str) -> String {
    let time = seconds
        .checked_mul(1_000_000)
        .and_then(|us| us.checked_add(AT))
        .unwrap();
    format!(r#"{{"time_unix_us":{time},"port":8080,"priority":6,"message":"{message}"}}"#)
}

fn page() -> String {
    format!(
        r#"{{"entries":[{},{}],"cursor":"s=1;i=2"}}"#,
        entry(0, "started"),
        entry(1, r"a\u001b[2Jb")
    )
}

/// One `log` event, with `id` when given.
fn event(data: &str, id: Option<&str>) -> String {
    let id = id.map_or_else(String::new, |id| format!("id: {id}\n"));
    format!("event: log\ndata: {data}\n{id}\n")
}

fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

fn on_app(path: &str) -> String {
    path.replace("{id}", APP)
}

/// Whether `seen` went on from `id`.
fn from(seen: &Seen) -> Option<String> {
    seen.head.lines().find_map(|line| {
        line.to_ascii_lowercase()
            .strip_prefix("last-event-id: ")
            .map(str::to_owned)
    })
}

// --- the last lines ----------------------------------------------------------

#[test]
fn logs_prints_the_last_lines_cleaned() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &page())]);

    let outcome = rakitra(&["logs", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "2026-12-17 10:46:30  8080  started\n\
         2026-12-17 10:46:31  8080  a\u{fffd}[2Jb\n"
    );
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/apps?name=web".to_owned(),
            on_app("get /v1/apps/{id}/logs")
        ]
    );
}

#[test]
fn logs_of_an_empty_log_prints_nothing() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", r#"{"entries":[],"cursor":null}"#),
    ]);

    let outcome = rakitra(&["logs", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn logs_asks_for_as_many_lines_as_given() {
    for (given, sent) in [("1", "1"), ("200", "200"), ("007", "7")] {
        let script = Script::new(&[("200 OK", &listings()), ("200 OK", &page())]);

        let outcome = rakitra(
            &["logs", "web", "--lines", given],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(
            lines(&script.seen())[1],
            on_app(&format!("get /v1/apps/{{id}}/logs?lines={sent}"))
        );
    }
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &page())]);
    let outcome = rakitra(&["logs", "-n", "3", "web"], &script.context, None, None);
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(lines(&script.seen())[1].ends_with("/logs?lines=3"));
}

#[test]
fn logs_with_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &page())]);

    let outcome = rakitra(&["--json", "logs", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", page()));
    script.seen();
}

#[test]
fn logs_refuses_bad_arguments_before_any_request() {
    let (_dir, context) = nowhere();
    for args in [
        &["logs", "web", "--lines", "0"][..],
        &["logs", "web", "--lines", "201"],
        &["logs", "web", "--lines", "-1"],
        &["logs", "web", "--lines", "many"],
        &["logs", "web", "-f", "--lines", "5"],
        &["logs", "Web"],
        &["logs"],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, "", "{args:?}");
    }
}

#[test]
fn logs_of_an_app_that_is_not_there_is_not_found() {
    let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

    let outcome = rakitra(&["logs", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    script.seen();
}

#[test]
fn logs_refuses_a_page_that_is_not_a_log() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", r#"{"entries":3}"#)]);

    let outcome = rakitra(&["logs", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    script.seen();
}

// --- following ---------------------------------------------------------------

/// A run of `logs -f web` against `answers` after the app's lookup. It ends
/// when the answers run out and the connection with them.
fn follow(args: &[&str], answers: &[String]) -> (Outcome, Vec<Seen>) {
    let mut all = vec![json_answer("200 OK", &listings())];
    all.extend_from_slice(answers);
    let script = Script::raw(all);
    let outcome = rakitra(args, &script.context, None, None);
    (outcome, script.seen())
}

#[test]
fn logs_follow_prints_each_entry_and_goes_on_from_the_last_id() {
    let first = format!(
        ": keep-alive\n\n{}{}event: other\ndata: {{}}\n\n",
        event(&entry(0, "one"), None),
        event(&entry(1, "two"), Some("c=2")),
    );
    let second = event(&entry(2, "three"), Some("c=3"));

    let (outcome, seen) = follow(
        &["logs", "-f", "web"],
        &[
            event_stream(&first),
            event_stream(&second),
            json_answer("404 Not Found", &error("not_found")),
        ],
    );

    assert_eq!(
        outcome.stdout,
        "2026-12-17 10:46:30  8080  one\n\
         2026-12-17 10:46:31  8080  two\n\
         2026-12-17 10:46:32  8080  three\n"
    );
    // The app went away between two streams.
    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    let stream = on_app("get /v1/apps/{id}/logs/stream");
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web".to_owned(),
            stream.clone(),
            stream.clone(),
            stream
        ]
    );
    assert!(
        seen[1].head.contains("accept: text/event-stream"),
        "{}",
        seen[1].head
    );
    assert_eq!(from(&seen[1]), None);
    assert_eq!(from(&seen[2]).as_deref(), Some("c=2"));
    assert_eq!(from(&seen[3]).as_deref(), Some("c=3"));
}

#[test]
fn logs_follow_keeps_the_last_id_over_a_stream_without_one() {
    let (outcome, seen) = follow(
        &["logs", "--follow", "web"],
        &[
            event_stream(&event(&entry(0, "one"), Some("c=1"))),
            event_stream(": keep-alive\n\n"),
            json_answer("404 Not Found", &error("not_found")),
        ],
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(from(&seen[2]).as_deref(), Some("c=1"));
    assert_eq!(from(&seen[3]).as_deref(), Some("c=1"));
}

#[test]
fn logs_follow_with_json_prints_each_entry_as_sent_on_its_own_line() {
    let stream = format!(
        "{}{}",
        event(&entry(0, "one"), None),
        event(
            r#"{"time_unix_us":1,"port":1,"priority":null,"message":"x","new":true}"#,
            None
        )
    );

    let (outcome, _) = follow(&["--json", "logs", "-f", "web"], &[event_stream(&stream)]);

    assert_eq!(
        outcome.stdout,
        format!(
            "{}\n{}\n",
            entry(0, "one"),
            r#"{"time_unix_us":1,"port":1,"priority":null,"message":"x","new":true}"#
        )
    );
    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with(r#"{"error":{"code":"transport_failed""#),
        "{}",
        outcome.stderr
    );
}

#[test]
fn logs_follow_stops_at_an_entry_that_is_not_a_log_entry() {
    for (args, data) in [
        (
            &["--json", "logs", "-f", "web"][..],
            "{\ndata: \"time_unix_us\":1}",
        ),
        (&["--json", "logs", "-f", "web"], r#"{"port":1}"#),
        (&["logs", "-f", "web"], r#"{"port":1}"#),
        (&["logs", "-f", "web"], "[]"),
    ] {
        let stream = format!("{}{}", event(&entry(0, "one"), None), event(data, None));

        let (outcome, seen) = follow(args, &[event_stream(&stream)]);

        assert_eq!(outcome.code, EXIT_FAILURE, "{data}");
        assert_eq!(
            outcome.stdout.lines().count(),
            1,
            "{data}: {}",
            outcome.stdout
        );
        assert!(
            outcome.stderr.contains("not what this client expects"),
            "{data}: {}",
            outcome.stderr
        );
        assert_eq!(seen.len(), 2, "{data}");
    }
}

#[test]
fn logs_follow_signed_out_says_how_to_sign_in() {
    let (outcome, _) = follow(
        &["logs", "-f", "web"],
        &[json_answer("401 Unauthorized", &error("unauthenticated"))],
    );

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert_eq!(
        outcome.stderr,
        "rakitra: unauthenticated said; sign in with: rakitra login --remote local\n"
    );
}

#[test]
fn logs_follow_ends_when_the_app_is_gone() {
    let (outcome, seen) = follow(
        &["logs", "-f", "web"],
        &[
            event_stream(&event(&entry(0, "one"), Some("c=1"))),
            json_answer("404 Not Found", &error("not_found")),
        ],
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "2026-12-17 10:46:30  8080  one\n");
    // The same id, never the name again.
    assert_eq!(seen.len(), 3);
    assert_eq!(lines(&seen)[2], on_app("get /v1/apps/{id}/logs/stream"));
}

#[test]
fn logs_follow_refuses_an_answer_that_is_not_a_stream() {
    let (outcome, _) = follow(&["logs", "-f", "web"], &[json_answer("200 OK", "{}")]);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(
        outcome.stderr,
        "rakitra: the event stream of rakitrad cannot be read: \
         the answer is not an event stream\n"
    );
}

#[test]
fn logs_follow_waits_before_it_opens_a_stream_again() {
    let mut script = Script::raw(vec![
        json_answer("200 OK", &listings()),
        event_stream(": keep-alive\n\n"),
    ]);
    script.context.log_reopen = Duration::from_millis(300);
    let started = Instant::now();

    let outcome = rakitra(&["logs", "-f", "web"], &script.context, None, None);

    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn logs_follow_of_an_app_that_is_not_there_is_not_found() {
    let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

    let outcome = rakitra(&["logs", "-f", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    script.seen();
}

/// A stdout whose reader has gone after `room` bytes.
struct Closing {
    taken: Vec<u8>,
    room: usize,
}

impl Write for Closing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.taken.len().saturating_add(bytes.len()) > self.room {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.taken.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn logs_follow_stops_quietly_once_stdout_is_closed() {
    for json in [false, true] {
        let stream = format!(
            "{}{}{}",
            event(&entry(0, "one"), None),
            event(&entry(1, "two"), None),
            event(&entry(2, "three"), None)
        );
        let script = Script::raw(vec![
            json_answer("200 OK", &listings()),
            event_stream(&stream),
            event_stream(&stream),
        ]);
        let mut stdout = Closing {
            taken: Vec::new(),
            // One line, not two.
            room: if json { 100 } else { 50 },
        };
        let mut stderr = Vec::new();
        let io = Io {
            stdin: None,
            prompt: None,
            stdout: &mut stdout,
            stdout_terminal: false,
            stderr: &mut stderr,
            stdout_gone: &|| false,
        };
        let args = if json {
            vec!["--json", "logs", "-f", "web"]
        } else {
            vec!["logs", "-f", "web"]
        };

        let code = run(args.into_iter().map(OsString::from), &script.context, io);

        assert_eq!(code, EXIT_FAILURE);
        assert_eq!(String::from_utf8(stderr).unwrap(), "", "{json}");
        let taken = String::from_utf8(stdout.taken).unwrap();
        assert!(taken.contains("one"), "{taken}");
        assert!(!taken.contains("two"), "{taken}");
        // It stopped at once: the second stream was never asked for.
        assert_eq!(script.seen().len(), 2, "{json}");
    }
}

/// A stdout that notes once anything was written to it.
struct Noting {
    taken: Vec<u8>,
    wrote: Arc<AtomicBool>,
}

impl Write for Noting {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.taken.extend_from_slice(bytes);
        self.wrote.store(true, Ordering::SeqCst);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads one request head from `reader`.
fn head(reader: &mut BufReader<UnixStream>) -> String {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut head).unwrap(), 0, "{head}");
    }
    head
}

#[test]
fn logs_follow_stops_on_a_quiet_stream_once_the_reader_of_stdout_is_gone() {
    let script = Script::raw(Vec::new());
    let socket = script.dir.path().join("quiet.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (report, seen) = mpsc::channel();
    thread::spawn(move || {
        let (app, _) = listener.accept().unwrap();
        let mut app = BufReader::new(app);
        head(&mut app);
        app.get_mut()
            .write_all(json_answer("200 OK", &listings()).as_bytes())
            .unwrap();
        drop(app);
        let (log, _) = listener.accept().unwrap();
        let mut log = BufReader::new(log);
        let head = head(&mut log);
        let entry = event(&entry(0, "one"), Some("c=1"));
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{entry}\r\n",
            entry.len()
        );
        log.get_mut().write_all(answer.as_bytes()).unwrap();
        // Quiet from here: only the client going away ends it.
        log.get_ref()
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut rest = Vec::new();
        let _ = report.send((head, log.read_to_end(&mut rest).is_ok()));
    });
    let context = Context {
        socket,
        stdout_check: Duration::from_millis(10),
        tls: crate::Tls::default(),
        ..script.context.clone()
    };
    let wrote = Arc::new(AtomicBool::new(false));
    let (done, outcome) = mpsc::channel();
    let runner = {
        let wrote = Arc::clone(&wrote);
        thread::spawn(move || {
            let mut stdout = Noting {
                taken: Vec::new(),
                wrote: Arc::clone(&wrote),
            };
            let mut stderr = Vec::new();
            // Gone once it has taken the entry.
            let gone = move || wrote.load(Ordering::SeqCst);
            let io = Io {
                stdin: None,
                prompt: None,
                stdout: &mut stdout,
                stdout_terminal: false,
                stderr: &mut stderr,
                stdout_gone: &gone,
            };
            let code = run(["logs", "-f", "web"].map(OsString::from), &context, io);
            done.send((code, stdout.taken, stderr)).unwrap();
        })
    };

    let (code, taken, stderr) = outcome
        .recv_timeout(Duration::from_secs(10))
        .expect("logs -f stops once the reader is gone");
    runner.join().unwrap();
    let (head, closed) = seen
        .recv_timeout(Duration::from_secs(10))
        .expect("the fake rakitrad sees the stream go");

    assert_eq!(code, EXIT_FAILURE);
    assert_eq!(String::from_utf8(stderr).unwrap(), "");
    assert!(String::from_utf8(taken).unwrap().contains("one"));
    assert!(
        head.starts_with(&format!("GET {} ", on_app(APP_LOG_STREAM_PATH))),
        "{head}"
    );
    assert!(closed, "the stream was left open");
    assert!(wrote.load(Ordering::SeqCst));
}
