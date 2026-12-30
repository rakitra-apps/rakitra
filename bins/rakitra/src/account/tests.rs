use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_UNAUTHENTICATED, EXIT_USAGE};

const MINE: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const OTHER: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const ANA: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9eaa";
/// 2026-12-16 10:46:30 UTC.
const AT: i64 = 1_797_417_990_000;

fn session(id: &str, source: &str, user_agent: &str, sudo: &str) -> String {
    format!(
        r#"{{"id":"{id}","user":{{"id":"{ANA}","username":"ana","role":"owner"}},"created_at_unix_ms":{AT},"last_seen_at_unix_ms":{},"expires_at_unix_ms":{},"sudo_until_unix_ms":{sudo},"source":"{source}","user_agent":{user_agent}}}"#,
        AT + 60_000,
        AT + 120_000
    )
}

fn current(id: &str) -> String {
    format!(
        r#"{{"session":{},"csrf_token":null}}"#,
        session(id, "socket:uid=1000", "null", "null")
    )
}

/// The method and path of each request, as `get /v1/session`.
fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

// --- session show ----------------------------------------------------------

#[test]
fn session_show_prints_the_session_kept_here() {
    let script = Script::new(&[("200 OK", &current(MINE))]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "show"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "id                {MINE}\n\
             user              ana\n\
             source            socket:uid=1000\n\
             user agent        none\n\
             created (UTC)     2026-12-16 10:46\n\
             last seen (UTC)   2026-12-16 10:47\n\
             expires (UTC)     2026-12-16 10:48\n\
             sudo until (UTC)  never\n"
        )
    );
    assert_eq!(lines(&script.seen()), ["get /v1/session"]);
}

#[test]
fn session_show_cleans_the_user_agent_and_shows_sudo_mode() {
    let body = format!(
        r#"{{"session":{},"csrf_token":null}}"#,
        session(MINE, "ssh", r#""curl\u001b[2J""#, &AT.to_string())
    );
    let script = Script::new(&[("200 OK", &body)]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "show"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .contains("user agent        curl\u{fffd}[2J\n"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome
            .stdout
            .ends_with("sudo until (UTC)  2026-12-16 10:46\n"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn session_show_with_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &current(MINE))]);
    script.keep(OLD);

    let outcome = rakitra(&["--json", "session", "show"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", current(MINE)));
    script.seen();
}

#[test]
fn session_show_without_a_session_says_how_to_sign_in() {
    let script = Script::new(&[("401 Unauthorized", &error("unauthenticated"))]);

    let outcome = rakitra(&["session", "show"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert!(
        outcome
            .stderr
            .contains("sign in with: rakitra login --remote local"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn session_show_of_an_answer_it_cannot_read_fails() {
    let script = Script::new(&[("200 OK", r#"{"session":1}"#)]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "show"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stdout);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- session list ----------------------------------------------------------

fn sessions() -> String {
    format!(
        r#"{{"current":"{MINE}","sessions":[{},{}]}}"#,
        session(OTHER, "ssh\\u001b", "null", "null"),
        session(MINE, "socket:uid=1000", "null", "null")
    )
}

#[test]
fn session_list_marks_the_current_one() {
    let script = Script::new(&[("200 OK", &sessions())]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "ID                                    CURRENT  SOURCE           LAST SEEN (UTC)   EXPIRES (UTC)\n\
             {OTHER}  no       ssh\u{fffd}             2026-12-16 10:47  2026-12-16 10:48\n\
             {MINE}  yes      socket:uid=1000  2026-12-16 10:47  2026-12-16 10:48\n"
        )
    );
    assert_eq!(lines(&script.seen()), ["get /v1/account/sessions"]);
}

#[test]
fn session_list_with_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &sessions())]);
    script.keep(OLD);

    let outcome = rakitra(&["--json", "session", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", sessions()));
    script.seen();
}

// --- session revoke --------------------------------------------------------

#[test]
fn session_revoke_ends_another_session_and_keeps_this_one() {
    let script = Script::new(&[("200 OK", &current(MINE)), ("204 No Content", "")]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "revoke", OTHER], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("Revoked session {OTHER}.\n"));
    assert_eq!(script.kept().as_deref(), Some(OLD));
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/session".to_owned(),
            format!("delete /v1/account/sessions/{OTHER}")
        ]
    );
}

#[test]
fn session_revoke_of_this_session_signs_out_here() {
    let script = Script::new(&[("200 OK", &current(MINE)), ("204 No Content", "")]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "revoke", MINE], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("Revoked session {MINE}.\nThat was this session: you are signed out of local.\n")
    );
    assert_eq!(script.kept(), None);
    script.seen();
}

#[test]
fn session_revoke_with_json_prints_nothing() {
    for (id, kept) in [(OTHER, Some(OLD)), (MINE, None)] {
        let script = Script::new(&[("200 OK", &current(MINE)), ("204 No Content", "")]);
        script.keep(OLD);

        let outcome = rakitra(
            &["--json", "session", "revoke", id],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout, "");
        assert_eq!(script.kept().as_deref(), kept);
        script.seen();
    }
}

#[test]
fn session_revoke_refuses_what_is_not_a_session_id_before_sending() {
    let (_dir, context) = nowhere();
    for id in [
        "",
        "abc",
        "01936F3E-1A2B-7C3D-8E4F-5A6B7C8D9E01",
        // A UUID of version 4.
        "01936f3e-1a2b-4c3d-8e4f-5a6b7c8d9e01",
        "../01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01",
    ] {
        let outcome = rakitra(&["session", "revoke", id], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{id}: {}", outcome.stderr);
        assert!(outcome.stderr.contains("ID"), "{id}: {}", outcome.stderr);
    }
}

#[test]
fn session_revoke_of_a_session_that_is_gone_is_not_found() {
    let script = Script::new(&[
        ("200 OK", &current(MINE)),
        ("404 Not Found", &error("not_found")),
    ]);
    script.keep(OLD);

    let outcome = rakitra(&["session", "revoke", OTHER], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    assert_eq!(script.kept().as_deref(), Some(OLD));
    script.seen();
}

// --- audit list ------------------------------------------------------------

fn event(seq: i64, actor: &str, target: &str) -> String {
    format!(
        r#"{{"seq":{seq},"id":"{MINE}","at_unix_ms":{AT},"actor":"{actor}","action":"project.create","target":{target},"source":"socket:uid=1000"}}"#
    )
}

fn events(events: &[String]) -> String {
    format!(r#"{{"events":[{}]}}"#, events.join(","))
}

#[test]
fn audit_list_prints_the_first_page() {
    let body = events(&[
        event(1, "root", "null"),
        event(2, "ana\\u001b[2J", r#""shop (x)""#),
    ]);
    let script = Script::new(&[("200 OK", &body)]);
    script.keep(OLD);

    let outcome = rakitra(&["audit", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "SEQ  TIME (UTC)           ACTOR    ACTION          TARGET    SOURCE\n\
         1    2026-12-16 10:46:30  root     project.create  -         socket:uid=1000\n\
         2    2026-12-16 10:46:30  ana\u{fffd}[2J  project.create  shop (x)  socket:uid=1000\n"
    );
    assert_eq!(outcome.stderr, "");
    assert_eq!(lines(&script.seen()), ["get /v1/audit?limit=100"]);
}

#[test]
fn audit_list_says_how_to_read_on_after_a_full_page() {
    let body = events(&[event(6, "root", "null"), event(9, "root", "null")]);
    let script = Script::new(&[("200 OK", &body)]);

    let outcome = rakitra(
        &["audit", "list", "--after", "5", "--limit", "2"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stderr,
        "There may be more: rakitra audit list --remote local --after 9 --limit 2\n"
    );
    assert_eq!(lines(&script.seen()), ["get /v1/audit?limit=2&after=5"]);
}

#[test]
fn audit_list_names_no_limit_it_was_not_given() {
    let page: Vec<String> = (1..=100).map(|seq| event(seq, "root", "null")).collect();
    let script = Script::new(&[("200 OK", &events(&page))]);

    let outcome = rakitra(&["audit", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stderr,
        "There may be more: rakitra audit list --remote local --after 100\n"
    );
    script.seen();
}

#[test]
fn audit_list_of_an_empty_log_prints_the_header_only() {
    let script = Script::new(&[("200 OK", &events(&[]))]);

    let outcome = rakitra(
        &["audit", "list", "--limit", "1"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "SEQ  TIME (UTC)  ACTOR  ACTION  TARGET  SOURCE\n"
    );
    assert_eq!(outcome.stderr, "");
    script.seen();
}

#[test]
fn audit_list_takes_the_bounds_of_after_and_limit() {
    let script = Script::new(&[("200 OK", &events(&[]))]);
    let max = i64::MAX.to_string();

    let outcome = rakitra(
        &["audit", "list", "--after", &max, "--limit", "1000"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        lines(&script.seen()),
        [format!("get /v1/audit?limit=1000&after={max}")]
    );
}

#[test]
fn audit_list_refuses_after_and_limit_out_of_range_before_sending() {
    let (_dir, context) = nowhere();
    let past = (i64::MAX.cast_unsigned() + 1).to_string();
    for args in [
        ["--limit", "0"],
        ["--limit", "1001"],
        ["--limit", "x"],
        ["--after", "-1"],
        ["--after", past.as_str()],
        ["--after", "x"],
    ] {
        let mut all = vec!["audit", "list"];
        all.extend(args);

        let outcome = rakitra(&all, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}

#[test]
fn audit_list_with_json_prints_the_answer_without_a_hint() {
    let body = events(&[event(1, "root", "null")]);
    let script = Script::new(&[("200 OK", &body)]);

    let outcome = rakitra(
        &["--json", "audit", "list", "--limit", "1"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{body}\n"));
    assert_eq!(outcome.stderr, "");
    script.seen();
}

#[test]
fn audit_list_of_an_answer_it_cannot_read_fails() {
    let script = Script::new(&[("200 OK", r#"{"events":1}"#)]);

    let outcome = rakitra(&["audit", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stdout);
    script.seen();
}

#[test]
fn audit_and_session_need_a_subcommand() {
    let (_dir, context) = nowhere();
    for command in ["audit", "session"] {
        let outcome = rakitra(&[command], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{command}");
    }
}

#[test]
fn audit_export_reads_page_after_page_until_a_short_one() {
    let full: Vec<String> = (1..=1000).map(|seq| event(seq, "root", "null")).collect();
    let rest = events(&[event(1001, "root", "null")]);
    let script = Script::new(&[("200 OK", &events(&full)), ("200 OK", &rest)]);

    let outcome = rakitra(&["audit", "export"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout.lines().count(), 1001);
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/audit?limit=1000&after=0",
            "get /v1/audit?limit=1000&after=1000"
        ]
    );
}

#[test]
fn audit_export_of_an_empty_log_prints_nothing() {
    let script = Script::new(&[("200 OK", &events(&[]))]);

    let outcome = rakitra(
        &["audit", "export", "--after", "7"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(lines(&script.seen()), ["get /v1/audit?limit=1000&after=7"]);
}
