//! Tests of `rakitra token`.

use crate::testing::*;
use crate::{EXIT_NOT_FOUND, EXIT_OK};

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const TOKEN_ID: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9a01";
const MADE: &str = "rkt1_shown_once";

fn projects() -> String {
    format!(r#"{{"projects":[{{"id":"{PROJECT}","name":"shop","created_at_unix_ms":1}}]}}"#)
}

fn token(name: &str, project: &str, access: &str, used: &str) -> String {
    format!(
        r#"{{"id":"{TOKEN_ID}","name":"{name}","project_id":"{project}","access":"{access}","created_at_unix_ms":0,"expires_at_unix_ms":0,"last_used_at_unix_ms":{used}}}"#
    )
}

/// The method and path of each request, as `get /v1/databases`.
fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

#[test]
fn list_names_the_project_and_keeps_an_id_it_cannot_name() {
    let listed = format!(
        r#"{{"tokens":[{},{}]}}"#,
        token("ci", PROJECT, "write", "0"),
        token("old", "lost", "read", "null"),
    );
    let script = Script::new(&[("200 OK", &listed), ("200 OK", &projects())]);

    let outcome = rakitra(&["token", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    for wanted in ["shop", "lost", "write", "read", "never", "1970-01-01 00:00"] {
        assert!(outcome.stdout.contains(wanted), "{}", outcome.stdout);
    }
    assert_eq!(
        lines(&script.seen()),
        ["get /v1/account/tokens", "get /v1/projects"]
    );
}

#[test]
fn list_with_json_asks_for_the_tokens_alone() {
    let script = Script::new(&[("200 OK", r#"{"tokens":[]}"#)]);

    let outcome = rakitra(&["--json", "token", "list"], &script.context, None, None);

    assert_eq!(outcome.stdout, "{\"tokens\":[]}\n", "{}", outcome.stderr);
    assert_eq!(lines(&script.seen()), ["get /v1/account/tokens"]);
}

#[test]
fn create_shows_the_token_once() {
    let made = format!(
        r#"{{"token":"{MADE}","info":{}}}"#,
        token("ci", PROJECT, "write", "null")
    );
    for json in [false, true] {
        let script = Script::new(&[("200 OK", &projects()), ("201 Created", &made)]);
        let mut args = vec![
            "token",
            "create",
            "ci",
            "-p",
            "shop",
            "--access",
            "write",
            "--expires",
            "7",
        ];
        if json {
            args.push("--json");
        }

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains(MADE), "{}", outcome.stdout);
        assert_eq!(outcome.stdout.contains("shown only now"), !json);
        let seen = script.seen();
        assert_eq!(lines(&seen)[1], "post /v1/account/tokens");
        assert!(seen[1].body.contains("\"write\""), "{}", seen[1].body);
    }
}

#[test]
fn create_reads_only_unless_told() {
    let made = format!(
        r#"{{"token":"{MADE}","info":{}}}"#,
        token("ci", PROJECT, "read", "null")
    );
    let script = Script::new(&[("200 OK", &projects()), ("201 Created", &made)]);

    let outcome = rakitra(
        &["token", "create", "ci", "-p", "shop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(script.seen()[1].body.contains("\"read\""));
}

#[test]
fn delete_finds_the_token_by_name() {
    let listed = format!(r#"{{"tokens":[{}]}}"#, token("ci", PROJECT, "read", "null"));
    let script = Script::new(&[("200 OK", &listed), ("204 No Content", "")]);
    let outcome = rakitra(&["token", "delete", "ci"], &script.context, None, None);
    assert_eq!(outcome.stdout, "Deleted token ci.\n", "{}", outcome.stderr);
    assert_eq!(
        lines(&script.seen())[1],
        format!("delete /v1/account/tokens/{TOKEN_ID}")
    );

    let script = Script::new(&[("200 OK", r#"{"tokens":[]}"#)]);
    let outcome = rakitra(&["token", "delete", "ci"], &script.context, None, None);
    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    script.seen();
}

#[test]
fn every_token_command_passes_on_a_refusal_and_refuses_a_bad_name() {
    for args in [
        &["token", "list"][..],
        &["token", "create", "ci", "-p", "shop"],
        &["token", "delete", "ci"],
    ] {
        let refused = error("forbidden");
        let script = Script::new(&[("403 Forbidden", &refused)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert!(
            outcome.stderr.contains("forbidden said"),
            "{args:?} {}",
            outcome.stderr
        );
        script.seen();
    }
    for args in [
        &["token", "create", "../x", "-p", "shop"][..],
        &["token", "create", "ci", "-p", "../x"],
        &["token", "delete", "../x"],
    ] {
        let script = Script::new(&[]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(
            outcome.code,
            crate::EXIT_USAGE,
            "{args:?} {}",
            outcome.stderr
        );
        assert!(script.seen().is_empty());
    }
}
