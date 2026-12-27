use std::time::Duration;

use crate::config;
use crate::prompt::Answer;
use crate::testing::*;
use crate::{
    EXIT_FAILURE, EXIT_FORBIDDEN, EXIT_INTERRUPTED, EXIT_NOT_FOUND, EXIT_OK, EXIT_UNAUTHENTICATED,
    EXIT_USAGE,
};

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const APP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03";
/// 2026-12-17 10:46:30 UTC.
const CREATED: i64 = 1_797_504_390_000;

fn projects() -> String {
    format!(
        r#"{{"projects":[{{"id":"{PROJECT}","name":"shop","created_at_unix_ms":{CREATED}}},{{"id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9eff","name":"blog","created_at_unix_ms":0}}]}}"#
    )
}

fn environments() -> String {
    format!(
        r#"{{"environments":[{{"id":"{ENVIRONMENT}","project_id":"{PROJECT}","name":"prod","created_at_unix_ms":{CREATED}}}]}}"#
    )
}

fn listings() -> String {
    format!(
        r#"{{"apps":[{{"id":"{APP}","name":"web","project_id":"{PROJECT}","project_name":"shop","environment_id":"{ENVIRONMENT}","environment_name":"prod"}}]}}"#
    )
}

fn app_info() -> String {
    format!(
        r#"{{"id":"{APP}","environment_id":"{ENVIRONMENT}","server_id":"local","name":"web","memory":"512M","cpu":null,"created_at_unix_ms":{CREATED}}}"#
    )
}

/// The method and path of each request, as `get /v1/projects`.
fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

fn bearer(seen: &Seen, token: &str) -> bool {
    seen.head
        .contains(&format!("authorization: bearer {}", token.to_lowercase()))
}

// --- project -------------------------------------------------------------

#[test]
fn project_list_prints_a_table_with_the_kept_token() {
    let script = Script::new(&[("200 OK", &projects())]);
    script.keep(TOKEN);

    let outcome = rakitra(&["project", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "NAME  CREATED (UTC)\nshop  2026-12-17 10:46\nblog  1970-01-01 00:00\n"
    );
    let seen = script.seen();
    assert_eq!(lines(&seen), ["get /v1/projects"]);
    assert!(bearer(&seen[0], TOKEN), "{}", seen[0].head);
}

#[test]
fn project_list_json_prints_the_answer_as_sent() {
    let script = Script::new(&[("200 OK", &projects())]);

    let outcome = rakitra(&["--json", "project", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", projects()));
    script.seen();
}

#[test]
fn project_list_of_nothing_is_the_header_alone() {
    let script = Script::new(&[("200 OK", r#"{"projects":[]}"#)]);

    let outcome = rakitra(&["project", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "NAME  CREATED (UTC)\n");
    script.seen();
}

#[test]
fn project_list_shows_no_control_characters_from_the_server() {
    let script = Script::new(&[(
        "200 OK",
        concat!(
            r#"{"projects":[{"id":"x","name":"a\u001b[2Jb"#,
            "\\u202e",
            r#"","created_at_unix_ms":0}]}"#
        ),
    )]);

    let outcome = rakitra(&["project", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains('\u{1b}') && !outcome.stdout.contains('\u{202e}'));
    assert!(
        outcome.stdout.contains("a\u{fffd}[2Jb\u{fffd}"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn project_list_that_does_not_decode_fails() {
    let script = Script::new(&[("200 OK", r#"{"projects":"no"}"#)]);

    let outcome = rakitra(&["project", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn project_create_sends_the_name() {
    let created = format!(r#"{{"id":"{PROJECT}","name":"shop","created_at_unix_ms":1}}"#);
    let script = Script::new(&[("201 Created", &created)]);

    let outcome = rakitra(&["project", "create", "shop"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Created project shop.\n");
    let seen = script.seen();
    assert_eq!(lines(&seen), ["post /v1/projects"]);
    assert_eq!(seen[0].body, r#"{"name":"shop"}"#);
}

#[test]
fn project_create_json_prints_the_answer() {
    let created = format!(r#"{{"id":"{PROJECT}","name":"shop","created_at_unix_ms":1}}"#);
    let script = Script::new(&[("201 Created", &created)]);

    let outcome = rakitra(
        &["--json", "project", "create", "shop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{created}\n"));
    script.seen();
}

#[test]
fn project_create_of_a_taken_name_passes_the_conflict_on() {
    let script = Script::new(&[("409 Conflict", &error("conflict"))]);

    let outcome = rakitra(&["project", "create", "shop"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.contains("conflict said"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn a_bad_name_is_refused_before_anything_is_sent() {
    for args in [
        &["project", "create", "Shop"][..],
        &["project", "create", ""],
        &["project", "create", "-x-"],
        &["project", "delete", "a/../b", "--yes"],
        &["environment", "list", "UP"],
        &["environment", "create", "shop", "pr od"],
        &["app", "show", "web\u{202e}"],
        &["app", "delete", "../web", "--yes"],
        &["app", "create", "web", "-p", "Shop", "-e", "prod"],
        &["app", "create", "web", "-p", "shop", "-e", "PROD"],
        &["app", "create", "Web", "-p", "shop", "-e", "prod"],
    ] {
        let script = Script::new(&[("200 OK", "{}")]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(script.seen().is_empty(), "{args:?}");
    }
}

#[test]
fn a_long_name_is_refused_before_anything_is_sent() {
    let long = "a".repeat(64);
    let script = Script::new(&[("200 OK", "{}")]);

    let outcome = rakitra(&["project", "create", &long], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("NAME:"), "{}", outcome.stderr);
    assert!(script.seen().is_empty());
}

#[test]
fn project_delete_without_yes_or_a_terminal_sends_nothing() {
    let script = Script::new(&[("200 OK", &projects())]);

    let outcome = rakitra(&["project", "delete", "shop"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--yes"), "{}", outcome.stderr);
    assert!(script.seen().is_empty());
}

#[test]
fn project_delete_with_no_input_needs_yes() {
    let script = Script::new(&[("200 OK", &projects())]);
    let mut prompt = FakePrompt::lines(&["y"]);

    let outcome = rakitra(
        &["--no-input", "project", "delete", "shop"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--yes"), "{}", outcome.stderr);
    assert_eq!(prompt.asked, NOT_ASKED);
    assert!(script.seen().is_empty());
}

#[test]
fn project_delete_with_yes_looks_the_name_up() {
    let script = Script::new(&[("200 OK", &projects()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["project", "delete", "shop", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted project shop.\n");
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/projects",
            &format!("delete /v1/projects/{PROJECT}")
        ]
    );
}

#[test]
fn project_delete_json_prints_nothing() {
    let script = Script::new(&[("200 OK", &projects()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "project", "delete", "shop", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn project_delete_asks_and_deletes_on_yes() {
    for word in ["y", "Y", " yes ", "YES"] {
        let script = Script::new(&[("200 OK", &projects()), ("204 No Content", "")]);
        let mut prompt = FakePrompt::lines(&[word]);

        let outcome = rakitra(
            &["project", "delete", "shop"],
            &script.context,
            None,
            Some(&mut prompt),
        );

        assert_eq!(outcome.code, EXIT_OK, "{word:?}: {}", outcome.stderr);
        assert_eq!(
            prompt.asked,
            [("Delete project shop? [y/N] ".to_owned(), false)]
        );
        assert_eq!(script.seen().len(), 2);
    }
}

#[test]
fn project_delete_keeps_the_project_on_anything_else() {
    for word in ["", "n", "no", "yess", "y y", "ya"] {
        let script = Script::new(&[("200 OK", &projects())]);
        let mut prompt = FakePrompt::lines(&[word]);

        let outcome = rakitra(
            &["--json", "project", "delete", "shop"],
            &script.context,
            None,
            Some(&mut prompt),
        );

        assert_eq!(outcome.code, EXIT_FAILURE, "{word:?}");
        assert!(
            outcome.stderr.contains("\"cancelled\"")
                && outcome.stderr.contains("nothing was deleted\""),
            "{word:?}: {}",
            outcome.stderr
        );
        assert!(script.seen().is_empty(), "{word:?}");
    }
}

#[test]
fn project_delete_keeps_the_project_when_the_answer_ends_or_fails() {
    for answer in [Ok(Answer::End), Err(std::io::Error::other("tty gone"))] {
        let script = Script::new(&[("200 OK", &projects())]);
        let mut prompt = FakePrompt::default();
        prompt.answers.push_back(answer);

        let outcome = rakitra(
            &["--json", "project", "delete", "shop"],
            &script.context,
            None,
            Some(&mut prompt),
        );

        assert_eq!(outcome.code, EXIT_FAILURE);
        assert!(
            outcome.stderr.contains("\"cancelled\"")
                && outcome.stderr.contains("nothing was deleted; "),
            "{}",
            outcome.stderr
        );
        assert!(script.seen().is_empty());
    }
}

#[test]
fn project_delete_stops_on_ctrl_c_at_the_question() {
    let script = Script::new(&[("200 OK", &projects())]);
    let mut prompt = FakePrompt::default();
    prompt.answers.push_back(Ok(Answer::Interrupted));

    let outcome = rakitra(
        &["project", "delete", "shop"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_INTERRUPTED);
    assert!(script.seen().is_empty());
}

#[test]
fn project_delete_of_an_unknown_name_is_not_found() {
    let script = Script::new(&[("200 OK", &projects())]);

    let outcome = rakitra(
        &["project", "delete", "gone", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert!(
        outcome.stderr.contains("no project `gone`")
            && outcome.stderr.contains("rakitra project list"),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.seen().len(), 1);
}

#[test]
fn an_id_from_the_server_that_is_not_an_id_never_reaches_a_path() {
    for id in [
        "../../v1/session",
        "x",
        "01936f3e-1a2b-4c3d-8e4f-5a6b7c8d9e01",
        "",
    ] {
        let listed =
            format!(r#"{{"projects":[{{"id":"{id}","name":"shop","created_at_unix_ms":0}}]}}"#);
        let script = Script::new(&[("200 OK", &listed), ("204 No Content", "")]);

        let outcome = rakitra(
            &["project", "delete", "shop", "--yes"],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_FAILURE, "{id:?}");
        assert!(
            outcome.stderr.contains("an id that is not an id"),
            "{id:?}: {}",
            outcome.stderr
        );
        assert_eq!(lines(&script.seen()), ["get /v1/projects"], "{id:?}");
    }
}

// --- reauth --------------------------------------------------------------

#[test]
fn reauth_at_a_terminal_keeps_the_new_token_and_retries() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
        ("200 OK", &projects()),
        ("204 No Content", ""),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["pw word"]);

    let outcome = rakitra(
        &["project", "delete", "shop", "--yes"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted project shop.\n");
    assert!(outcome.stderr.contains("This needs your password again."));
    assert!(!outcome.stderr.contains(TOKEN) && !outcome.stderr.contains(OLD));
    assert_eq!(prompt.asked, [("Password: ".to_owned(), true)]);
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/projects",
            &format!("delete /v1/projects/{PROJECT}"),
            "post /v1/session/reauth",
            "get /v1/projects",
            &format!("delete /v1/projects/{PROJECT}"),
        ]
    );
    assert!(bearer(&seen[1], OLD) && bearer(&seen[2], OLD));
    assert!(bearer(&seen[3], TOKEN) && bearer(&seen[4], TOKEN));
    assert_eq!(seen[2].body, r#"{"password":"pw word"}"#);
}

#[test]
fn reauth_asks_for_the_second_factor_when_it_is_required() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
        ("401 Unauthorized", &error("second_factor_required")),
        ("200 OK", &good()),
        ("200 OK", &projects()),
        ("204 No Content", ""),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["pw", "123456"]);

    let outcome = rakitra(
        &["project", "delete", "shop", "--yes"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        prompt.asked,
        [
            ("Password: ".to_owned(), true),
            ("TOTP code or recovery code: ".to_owned(), true)
        ]
    );
    let seen = script.seen();
    assert_eq!(seen.len(), 6);
    assert!(seen[3].body.contains("123456"), "{}", seen[3].body);
    assert_eq!(seen[3].body.matches("pw").count(), 1);
}

#[test]
fn reauth_with_a_wrong_password_keeps_the_old_token() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
        ("401 Unauthorized", &error("invalid_credentials")),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["wrong"]);

    let outcome = rakitra(
        &["project", "delete", "shop", "--yes"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert_eq!(script.kept().as_deref(), Some(OLD));
    assert_eq!(script.seen().len(), 3);
}

#[test]
fn reauth_without_a_terminal_is_forbidden() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
    ]);
    script.keep(OLD);

    let outcome = rakitra(
        &["--json", "project", "delete", "shop", "--yes"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_FORBIDDEN);
    assert!(
        outcome.stderr.contains("\"reauth_required\"") && outcome.stderr.contains("terminal"),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.kept().as_deref(), Some(OLD));
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn reauth_with_no_input_is_forbidden_without_asking() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["--no-input", "project", "delete", "shop", "--yes"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FORBIDDEN);
    assert_eq!(prompt.asked, NOT_ASKED);
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn reauth_without_a_session_says_to_sign_in() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
    ]);
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["project", "delete", "shop", "--yes"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FORBIDDEN);
    assert!(
        outcome
            .stderr
            .contains("sign in with: rakitra login --remote local"),
        "{}",
        outcome.stderr
    );
    assert_eq!(prompt.asked, NOT_ASKED);
    script.seen();
}

#[test]
fn reauth_is_tried_once() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["pw", "pw"]);

    let outcome = rakitra(
        &["project", "delete", "shop", "--yes"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FORBIDDEN);
    assert_eq!(prompt.asked.len(), 1);
    assert_eq!(script.seen().len(), 5);
}

#[test]
fn reauth_waits_for_no_password_while_another_rakitra_changes_the_config() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
    ]);
    script.keep(OLD);
    let mut context = script.context.clone();
    context.config_wait = Duration::ZERO;
    let held = config::lock(script.config(), Duration::ZERO, false)
        .unwrap()
        .unwrap();
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["project", "delete", "shop", "--yes"],
        &context,
        None,
        Some(&mut prompt),
    );

    drop(held);
    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.contains("another rakitra"),
        "{}",
        outcome.stderr
    );
    // The old session is not given up for a token that could not be kept.
    assert_eq!(prompt.asked, NOT_ASKED);
    assert_eq!(script.kept().as_deref(), Some(OLD));
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn a_missing_session_ends_with_how_to_sign_in() {
    let script = Script::new(&[("401 Unauthorized", &error("unauthenticated"))]);

    let outcome = rakitra(&["app", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert!(
        outcome
            .stderr
            .contains("unauthenticated said; sign in with: rakitra login --remote local"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn an_unknown_remote_sends_nothing() {
    let script = Script::new(&[("200 OK", &projects())]);

    let outcome = rakitra(
        &["--remote", "nope", "project", "list"],
        &script.context,
        None,
        None,
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(script.seen().is_empty());
}

#[test]
fn a_resource_command_needs_a_subcommand() {
    for command in ["project", "environment", "app"] {
        let (_dir, context) = nowhere();

        let outcome = rakitra(&[command], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{command}");
    }
}

#[test]
fn without_rakitrad_a_list_fails_to_connect() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["project", "list"], &context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
}

// --- environment ---------------------------------------------------------

#[test]
fn environment_list_looks_the_project_up() {
    let script = Script::new(&[("200 OK", &projects()), ("200 OK", &environments())]);

    let outcome = rakitra(
        &["environment", "list", "shop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "NAME  CREATED (UTC)\nprod  2026-12-17 10:46\n"
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/projects",
            &format!("get /v1/projects/{PROJECT}/environments")
        ]
    );
}

#[test]
fn environment_list_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &projects()), ("200 OK", &environments())]);

    let outcome = rakitra(
        &["--json", "environment", "list", "shop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", environments()));
    script.seen();
}

#[test]
fn environment_list_of_an_unknown_project_is_not_found() {
    let script = Script::new(&[("200 OK", r#"{"projects":[]}"#)]);

    let outcome = rakitra(
        &["environment", "list", "shop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert!(
        outcome.stderr.contains("no project `shop`"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn environment_create_sends_the_name() {
    let created = format!(
        r#"{{"id":"{ENVIRONMENT}","project_id":"{PROJECT}","name":"prod","created_at_unix_ms":1}}"#
    );
    let script = Script::new(&[("200 OK", &projects()), ("201 Created", &created)]);

    let outcome = rakitra(
        &["environment", "create", "shop", "prod"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Created environment prod in project shop.\n"
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen)[1],
        format!("post /v1/projects/{PROJECT}/environments")
    );
    assert_eq!(seen[1].body, r#"{"name":"prod"}"#);
}

#[test]
fn environment_create_json_prints_the_answer() {
    let created = format!(
        r#"{{"id":"{ENVIRONMENT}","project_id":"{PROJECT}","name":"prod","created_at_unix_ms":1}}"#
    );
    let script = Script::new(&[("200 OK", &projects()), ("201 Created", &created)]);

    let outcome = rakitra(
        &["--json", "environment", "create", "shop", "prod"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.stdout, format!("{created}\n"));
    script.seen();
}

#[test]
fn environment_delete_looks_both_names_up() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("204 No Content", ""),
    ]);
    let mut prompt = FakePrompt::lines(&["y"]);

    let outcome = rakitra(
        &["environment", "delete", "shop", "prod"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Deleted environment prod of project shop.\n"
    );
    assert_eq!(
        prompt.asked,
        [(
            "Delete environment prod of project shop? [y/N] ".to_owned(),
            false
        )]
    );
    assert_eq!(
        lines(&script.seen())[2],
        format!("delete /v1/environments/{ENVIRONMENT}")
    );
}

#[test]
fn environment_delete_of_an_unknown_environment_is_not_found() {
    let script = Script::new(&[("200 OK", &projects()), ("200 OK", &environments())]);

    let outcome = rakitra(
        &["environment", "delete", "shop", "staging", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert!(
        outcome
            .stderr
            .contains("no environment `staging` in project `shop`")
            && outcome.stderr.contains("rakitra environment list shop"),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn environment_delete_json_prints_nothing() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("204 No Content", ""),
    ]);

    let outcome = rakitra(
        &["--json", "environment", "delete", "shop", "prod", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- app -----------------------------------------------------------------

#[test]
fn app_list_prints_where_each_app_lives() {
    let script = Script::new(&[("200 OK", &listings())]);

    let outcome = rakitra(&["app", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "NAME  PROJECT  ENVIRONMENT  RUNTIME\nweb   shop     prod         native\n"
    );
    assert_eq!(lines(&script.seen()), ["get /v1/apps"]);
}

#[test]
fn app_list_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &listings())]);

    let outcome = rakitra(&["--json", "app", "list"], &script.context, None, None);

    assert_eq!(outcome.stdout, format!("{}\n", listings()));
    script.seen();
}

#[test]
fn app_show_prints_its_settings() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &app_info())]);

    let outcome = rakitra(&["app", "show", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "name           web\nproject        shop\nenvironment    prod\nruntime        native\n\
             memory         512M\n\
             cpu            none\ncreated (UTC)  2026-12-17 10:46\nid             {APP}\n"
        )
    );
    assert_eq!(
        lines(&script.seen()),
        ["get /v1/apps?name=web", &format!("get /v1/apps/{APP}")]
    );
}

#[test]
fn app_show_json_prints_the_app_as_sent() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &app_info())]);

    let outcome = rakitra(
        &["--json", "app", "show", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", app_info()));
    script.seen();
}

#[test]
fn app_show_that_does_not_decode_fails() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", "{}")]);

    let outcome = rakitra(&["app", "show", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn app_show_of_an_unknown_app_is_not_found() {
    // rakitrad filters by name; a listing of another name is not taken.
    let other = listings().replace("\"web\"", "\"webs\"");
    let script = Script::new(&[("200 OK", &other)]);

    let outcome = rakitra(&["app", "show", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert!(
        outcome.stderr.contains("no app `web`") && outcome.stderr.contains("rakitra app list"),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.seen().len(), 1);
}

#[test]
fn app_create_with_flags_sends_its_limits() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
    ]);

    let outcome = rakitra(
        &[
            "app", "create", "web", "-p", "shop", "-e", "prod", "--memory", "512M", "--cpu", "50%",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Created app web in shop/prod.\n");
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/projects",
            &format!("get /v1/projects/{PROJECT}/environments"),
            &format!("post /v1/environments/{ENVIRONMENT}/apps"),
        ]
    );
    assert_eq!(
        seen[2].body,
        r#"{"name":"web","memory":"512M","cpu":"50%"}"#
    );
}

fn container_app_info() -> String {
    app_info().replace(
        r#""name":"web","#,
        r#""name":"web","runtime":"podman","container":{"image":"ghcr.io/me/web:1","port":8080},"#,
    )
}

#[test]
fn app_create_with_an_image_sends_the_container() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &container_app_info()),
    ]);

    let outcome = rakitra(
        &[
            "app",
            "create",
            "web",
            "-p",
            "shop",
            "-e",
            "prod",
            "--image",
            "ghcr.io/me/web:1",
            "--port",
            "8080",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        script.seen()[2].body,
        r#"{"name":"web","container":{"image":"ghcr.io/me/web:1","port":8080}}"#
    );
}

#[test]
fn app_create_refuses_an_engine_it_cannot_send() {
    let base = ["app", "create", "web", "-p", "shop", "-e", "prod"];
    for flags in [
        &["--engine", "docker"][..],
        &["--port", "80", "--container", "--engine", "lxc"],
        &["--port", "80", "--compose", "--engine", "docker"],
    ] {
        let script = Script::new(&[("200 OK", "{}")]);

        let outcome = rakitra(&[&base[..], flags].concat(), &script.context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{flags:?}: {}", outcome.stderr);
    }
}

#[test]
fn app_create_refuses_a_container_it_cannot_send() {
    let base = ["app", "create", "web", "-p", "shop", "-e", "prod"];
    for flags in [
        &["--image", "ghcr.io/me/web:1"][..],
        &["--port", "80"],
        &["--image", "nginx", "--port", "80"],
        &["--image", "", "--port", "80"],
        &["--image", "ghcr.io/me/web:1", "--port", "0"],
        &["--image", "ghcr.io/me/web:1", "--port", "65536"],
        &["--image", "ghcr.io/me/web:1", "--port", "http"],
        &[
            "--image",
            "ghcr.io/me/web:1",
            "--port",
            "80",
            "--git",
            GIT_URL,
        ],
    ] {
        let script = Script::new(&[("200 OK", "{}")]);

        let outcome = rakitra(&[&base[..], flags].concat(), &script.context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{flags:?}: {}", outcome.stderr);
        assert!(script.seen().is_empty(), "{flags:?}");
    }
}

#[test]
fn app_show_names_a_container_apps_image_and_port() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &container_app_info())]);

    let outcome = rakitra(&["app", "show", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    for row in [
        "runtime        podman\n",
        "image          ghcr.io/me/web:1\n",
        "port           8080\n",
    ] {
        assert!(outcome.stdout.contains(row), "{row}: {}", outcome.stdout);
    }
}

fn servers() -> String {
    format!(
        r#"{{"servers":[{{"id":"{ENVIRONMENT}","name":"edge-1","role":"worker","created_at_unix_ms":{CREATED}}}]}}"#
    )
}

#[test]
fn app_create_on_a_server_sends_its_id() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("200 OK", &servers()),
        ("201 Created", &app_info()),
    ]);

    let outcome = rakitra(
        &[
            "app", "create", "web", "-p", "shop", "-e", "prod", "--server", "edge-1",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(lines(&seen)[2], "get /v1/servers");
    assert_eq!(
        seen[3].body,
        format!(r#"{{"name":"web","server_id":"{ENVIRONMENT}"}}"#)
    );
}

#[test]
fn app_create_on_a_server_that_does_not_exist_creates_nothing() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("200 OK", &servers()),
    ]);

    let outcome = rakitra(
        &[
            "app", "create", "web", "-p", "shop", "-e", "prod", "--server", "edge-2",
        ],
        &script.context,
        None,
        None,
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(outcome.stderr.contains("edge-2"), "{}", outcome.stderr);
    assert_eq!(script.seen().len(), 3);
}

#[test]
fn app_create_refuses_a_bad_server_name_before_sending() {
    let script = Script::new(&[]);

    let outcome = rakitra(
        &[
            "app", "create", "web", "-p", "s", "-e", "p", "--server", "a b",
        ],
        &script.context,
        None,
        None,
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(script.seen().is_empty());
}

const GIT_URL: &str = "https://github.com/shop/web.git";

fn git_source(branch: &str) -> String {
    format!(
        r#"{{"url":"{GIT_URL}","branch":"{branch}","has_token":false,"username":null,"has_webhook":false,"created_at_unix_ms":1,"updated_at_unix_ms":1}}"#
    )
}

#[test]
fn app_create_with_git_sets_its_source_after() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
        ("200 OK", &git_source("main")),
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
        ("200 OK", &git_source("dev")),
    ]);
    let base = [
        "app", "create", "web", "-p", "shop", "-e", "prod", "--git", GIT_URL,
    ];

    let main = rakitra(&base, &script.context, None, None);
    let named = rakitra(
        &[&base[..], &["--branch", "dev", "--json"]].concat(),
        &script.context,
        None,
        None,
    );

    assert_eq!(main.code, EXIT_OK, "{}", main.stderr);
    assert_eq!(
        main.stdout,
        format!("Created app web in shop/prod, deploying branch main of {GIT_URL}.\n")
    );
    assert_eq!(named.code, EXIT_OK, "{}", named.stderr);
    assert_eq!(named.stdout, format!("{}\n", app_info()));
    let seen = script.seen();
    assert_eq!(lines(&seen)[3], format!("put /v1/apps/{APP}/git"));
    assert_eq!(
        seen[3].body,
        format!(r#"{{"url":"{GIT_URL}","branch":"main"}}"#)
    );
    assert_eq!(
        seen[7].body,
        format!(r#"{{"url":"{GIT_URL}","branch":"dev"}}"#)
    );
}

#[test]
fn app_create_whose_source_fails_says_the_app_exists_and_what_to_run() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
        ("503 Service Unavailable", &error("unavailable")),
    ]);

    let outcome = rakitra(
        &[
            "app", "create", "web", "-p", "shop", "-e", "prod", "--git", GIT_URL,
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        "rakitra: created app web, but its Git source was not set: unavailable said; \
         set it with: rakitra git set web https://github.com/shop/web.git --branch main --remote local\n"
    );
    assert_eq!(script.seen().len(), 4);
}

#[test]
fn app_create_whose_answer_does_not_decode_sets_no_source() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", "{}"),
    ]);

    let outcome = rakitra(
        &[
            "app", "create", "web", "-p", "shop", "-e", "prod", "--git", GIT_URL,
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: created app web, but its Git source was not set: "),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.seen().len(), 3);
}

#[test]
fn app_create_refuses_a_bad_source_before_sending() {
    let (_dir, context) = nowhere();

    for args in [
        &[
            "app", "create", "web", "-p", "shop", "-e", "prod", "--branch", "dev",
        ][..],
        &[
            "app",
            "create",
            "web",
            "-p",
            "shop",
            "-e",
            "prod",
            "--git",
            "git@github.com:a/b",
        ],
        &[
            "app", "create", "web", "-p", "s", "-e", "p", "--git", GIT_URL, "-b", "a b",
        ],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

#[test]
fn app_create_without_limits_sends_none() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
    ]);

    let outcome = rakitra(
        &[
            "--json",
            "app",
            "create",
            "web",
            "--project",
            "shop",
            "--environment",
            "prod",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", app_info()));
    assert_eq!(script.seen()[2].body, r#"{"name":"web"}"#);
}

#[test]
fn app_create_asks_for_its_project_and_environment() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
    ]);
    let mut prompt = FakePrompt::lines(&[" shop ", "prod"]);

    let outcome = rakitra(
        &["app", "create", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_USAGE, "a name keeps no spaces");
    assert_eq!(prompt.asked, [("Project: ".to_owned(), false)]);
    assert!(script.seen().is_empty());

    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("201 Created", &app_info()),
    ]);
    let mut prompt = FakePrompt::lines(&["shop", "prod"]);

    let outcome = rakitra(
        &["app", "create", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        prompt.asked,
        [
            ("Project: ".to_owned(), false),
            ("Environment: ".to_owned(), false)
        ]
    );
    assert_eq!(script.seen().len(), 3);
}

#[test]
fn app_create_without_a_terminal_needs_both_flags() {
    for (args, flag) in [
        (&["app", "create", "web"][..], "--project"),
        (&["app", "create", "web", "-p", "shop"], "--environment"),
        (
            &["--no-input", "app", "create", "web", "-e", "prod"],
            "--project",
        ),
    ] {
        let script = Script::new(&[("200 OK", &projects())]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}");
        assert!(
            outcome.stderr.contains(flag),
            "{args:?}: {}",
            outcome.stderr
        );
        assert!(script.seen().is_empty(), "{args:?}");
    }
}

#[test]
fn app_create_refuses_bad_limits_before_sending() {
    for (args, flag) in [
        (&["--memory", "lots"][..], "--memory"),
        (&["--memory", "0"], "--memory"),
        (&["--memory=-1M"], "--memory"),
        (&["--cpu", "fast"], "--cpu"),
        (&["--cpu", "0%"], "--cpu"),
        (&["--cpu", "99999999999999999999%"], "--cpu"),
    ] {
        let script = Script::new(&[("200 OK", &projects())]);
        let mut full = vec!["app", "create", "web", "-p", "shop", "-e", "prod"];
        full.extend_from_slice(args);

        let outcome = rakitra(&full, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(
            outcome.stderr.contains(flag),
            "{args:?}: {}",
            outcome.stderr
        );
        assert!(script.seen().is_empty(), "{args:?}");
    }
}

#[test]
fn app_create_in_an_unknown_environment_is_not_found() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", r#"{"environments":[]}"#),
    ]);

    let outcome = rakitra(
        &["app", "create", "web", "-p", "shop", "-e", "prod"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn app_delete_looks_the_name_up() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);
    let mut prompt = FakePrompt::lines(&["yes"]);

    let outcome = rakitra(
        &["app", "delete", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted app web.\n");
    assert_eq!(
        prompt.asked,
        [(
            "Delete app web, its releases, its data and its volumes? [y/N] ".to_owned(),
            false
        )]
    );
    assert_eq!(
        lines(&script.seen()),
        ["get /v1/apps?name=web", &format!("delete /v1/apps/{APP}")]
    );
}

#[test]
fn app_delete_json_prints_nothing() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "app", "delete", "web", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn app_delete_of_an_app_already_gone_is_not_found() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("404 Not Found", &error("not_found")),
    ]);

    let outcome = rakitra(
        &["app", "delete", "web", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    script.seen();
}

#[test]
fn app_container_sends_the_whole_set_of_options() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", "{}")]);

    let outcome = rakitra(
        &[
            "app",
            "container",
            "web",
            "--writable-root",
            "--cap",
            "CHOWN",
            "--cap",
            "SETUID",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("next deployment"),
        "{}",
        outcome.stdout
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web",
            &format!("put /v1/apps/{APP}/container")
        ]
    );
}

#[test]
fn app_container_refuses_an_unknown_capability_before_calling() {
    let script = Script::new(&[]);

    let outcome = rakitra(
        &["app", "container", "web", "--cap", "SYS_ADMIN"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, crate::EXIT_USAGE);
    assert!(script.seen().is_empty());
}

// --- connections ---------------------------------------------------------

#[test]
fn app_connect_looks_up_both_apps_and_posts_the_connection() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &listings()),
        ("201 Created", "{}"),
    ]);

    let outcome = rakitra(
        &["app", "connect", "web", "db", "--to", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("Deploy web again"),
        "{}",
        outcome.stdout
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web",
            "get /v1/apps?name=web",
            &format!("post /v1/apps/{APP}/connections")
        ]
    );
}

#[test]
fn app_connect_refuses_bad_targets_before_calling() {
    for args in [
        &["app", "connect", "web", "db"][..],
        &[
            "app",
            "connect",
            "web",
            "db",
            "--to",
            "a",
            "--address",
            "127.0.0.1:5432",
        ],
        &["app", "connect", "web", "db", "--address", "8.8.8.8:53"],
        &[
            "app",
            "connect",
            "web",
            "db",
            "--address",
            "127.0.0.1:20000",
        ],
        &[
            "app",
            "connect",
            "web",
            "db",
            "--address",
            "169.254.169.254:80",
        ],
        &["app", "connect", "web", "db", "--address", "localhost:5432"],
        &["app", "connect", "web", "DB", "--address", "127.0.0.1:5432"],
        &["app", "strict", "web", "maybe"],
    ] {
        let script = Script::new(&[]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, crate::EXIT_USAGE, "{args:?}");
        assert!(script.seen().is_empty(), "{args:?}");
    }
}

#[test]
fn app_disconnect_deletes_by_name() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["app", "disconnect", "web", "db"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web",
            &format!("delete /v1/apps/{APP}/connections/db")
        ]
    );
}

#[test]
fn app_connections_shows_strict_mode_and_each_target() {
    let network = format!(
        r#"{{"strict":true,"connections":[{{"name":"api","port":30000,"app_id":"{APP}","app_name":"web","address":null,"created_at_unix_ms":{CREATED}}},{{"name":"db","port":30001,"app_id":null,"app_name":null,"address":"127.0.0.1:5432","created_at_unix_ms":{CREATED}}}]}}"#
    );
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &network)]);

    let outcome = rakitra(&["app", "connections", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.starts_with("strict: on\n"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("127.0.0.1:5432"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("30000"), "{}", outcome.stdout);
}

#[test]
fn app_strict_puts_the_mode() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", "{}")]);

    let outcome = rakitra(&["app", "strict", "web", "on"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Strict mode of app web is on.\n");
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web",
            &format!("put /v1/apps/{APP}/strict")
        ]
    );
}

#[test]
fn app_show_says_how_a_built_container_app_is_set_up() {
    for (source, image) in [
        ("true", "named by its Compose file"),
        ("false", "built from its source"),
    ] {
        let info = app_info().replace(
            r#""name":"web","#,
            &format!(
                r#""name":"web","runtime":"docker","container":{{"compose":{source},"port":80,"writable_root":true,"capabilities":["CHOWN","SETUID"]}},"#
            ),
        );
        let script = Script::new(&[("200 OK", &listings()), ("200 OK", &info)]);

        let outcome = rakitra(&["app", "show", "web"], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        for row in [image, "writable root  yes\n", "CHOWN, SETUID\n"] {
            assert!(outcome.stdout.contains(row), "{row}: {}", outcome.stdout);
        }
    }
}

#[test]
fn app_create_of_a_container_built_from_its_source_names_no_image() {
    for (flag, body) in [
        ("--container", r#"{"name":"web","container":{"port":80}}"#),
        (
            "--compose",
            r#"{"name":"web","container":{"compose":true,"port":80}}"#,
        ),
    ] {
        let script = Script::new(&[
            ("200 OK", &projects()),
            ("200 OK", &environments()),
            ("201 Created", &container_app_info()),
        ]);

        let outcome = rakitra(
            &[
                "app", "create", "web", "-p", "shop", "-e", "prod", flag, "--port", "80",
            ],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{flag}: {}", outcome.stderr);
        assert_eq!(script.seen()[2].body, body, "{flag}");
    }
}

#[test]
fn app_connections_says_that_strict_is_on_or_prints_json() {
    let network = r#"{"strict":true,"connections":[]}"#;
    for (args, shown) in [
        (&["app", "connections", "web"][..], "strict: on\n"),
        (&["--json", "app", "connections", "web"], network),
    ] {
        let script = Script::new(&[("200 OK", &listings()), ("200 OK", network)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains(shown), "{}", outcome.stdout);
    }
}
