use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

const MAIN: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const EDGE: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
/// 2026-12-17 10:46:30 UTC.
const END: i64 = 1_797_504_390_000;

fn servers() -> String {
    format!(
        r#"{{"servers":[{{"id":"{EDGE}","name":"edge-1","role":"worker","created_at_unix_ms":0,"certificate_expires_at_unix_ms":{END}}},{{"id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03","name":"edge-2","role":"worker","created_at_unix_ms":0,"token_expires_at_unix_ms":{END}}},{{"id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e04","name":"edge-3","role":"worker","created_at_unix_ms":0}},{{"id":"{MAIN}","name":"main","role":"main","created_at_unix_ms":0}}]}}"#
    )
}

fn invite() -> String {
    format!(
        r#"{{"server":{{"id":"{EDGE}","name":"edge-1","role":"worker","created_at_unix_ms":0}},"token":"rjt1_abc","token_expires_at_unix_ms":{END}}}"#
    )
}

#[test]
fn list_shows_the_state_of_each_server() {
    let script = Script::new(&[("200 OK", &servers())]);

    let outcome = rakitra(&["server", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "NAME    ROLE    STATUS      UNTIL (UTC)\n\
         edge-1  worker  joined      2026-12-17 10:46\n\
         edge-2  worker  pending     2026-12-17 10:46\n\
         edge-3  worker  not joined\n\
         main    main    main\n"
    );
    script.seen();
}

#[test]
fn list_json_prints_the_answer_as_sent() {
    let script = Script::new(&[("200 OK", &servers())]);

    let outcome = rakitra(&["--json", "server", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", servers()));
    script.seen();
}

#[test]
fn add_prints_the_token_once_with_what_to_do() {
    let script = Script::new(&[("201 Created", &invite())]);

    let outcome = rakitra(&["server", "add", "edge-1"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("rjt1_abc"), "{}", outcome.stdout);
    assert!(outcome.stdout.contains("2026-12-17 10:46"));
    assert!(outcome.stdout.contains("shown once"));
    let seen = script.seen();
    assert_eq!(seen[0].body, r#"{"name":"edge-1"}"#);
}

#[test]
fn add_replaces_terminal_controls_in_the_token() {
    let hostile = invite().replace("rjt1_abc", r"rjt1_\u001b]52;c;eA==\u0007\u009b2J\u202e");
    let script = Script::new(&[("201 Created", &hostile)]);

    let outcome = rakitra(&["server", "add", "edge-1"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        !outcome
            .stdout
            .contains(['\u{1b}', '\u{7}', '\u{9b}', '\u{202e}']),
        "{:?}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("rjt1_\u{fffd}]52"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn add_json_prints_the_answer() {
    let script = Script::new(&[("201 Created", &invite())]);

    let outcome = rakitra(
        &["--json", "server", "add", "edge-1"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", invite()));
    script.seen();
}

#[test]
fn add_of_a_bad_name_sends_nothing() {
    let script = Script::new(&[]);

    let outcome = rakitra(&["server", "add", "Bad Name"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(script.seen().is_empty());
}

#[test]
fn add_of_a_taken_name_passes_the_conflict_on() {
    let script = Script::new(&[("409 Conflict", &error("conflict"))]);

    let outcome = rakitra(&["server", "add", "edge-1"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn remove_looks_the_name_up_by_id() {
    let script = Script::new(&[("200 OK", &servers()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["server", "remove", "edge-1", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted server edge-1.\n");
    let seen = script.seen();
    let sent: Vec<&str> = seen
        .iter()
        .map(|seen| seen.head.lines().next().unwrap_or_default())
        .collect();
    assert_eq!(
        sent,
        [
            "get /v1/servers http/1.1",
            &format!("delete /v1/servers/{EDGE} http/1.1")
        ]
    );
}

#[test]
fn remove_without_yes_or_a_terminal_sends_nothing() {
    let script = Script::new(&[("200 OK", &servers())]);

    let outcome = rakitra(&["server", "remove", "edge-1"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--yes"), "{}", outcome.stderr);
    assert!(script.seen().is_empty());
}

#[test]
fn remove_of_an_unknown_server_is_not_found() {
    let script = Script::new(&[("200 OK", &servers())]);

    let outcome = rakitra(
        &["server", "remove", "nope", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert!(
        outcome.stderr.contains("rakitra server list"),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.seen().len(), 1);
}

#[test]
fn list_shows_no_control_characters_from_the_server() {
    let script = Script::new(&[(
        "200 OK",
        r#"{"servers":[{"id":"x","name":"a\u001b[2Jb","role":"worker","created_at_unix_ms":0}]}"#,
    )]);

    let outcome = rakitra(&["server", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains('\u{1b}'));
    script.seen();
}
