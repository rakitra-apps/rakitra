use std::io::{self, Read};

use crate::prompt::Answer;
use crate::session::read_all;
use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_FORBIDDEN, EXIT_INTERRUPTED, EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

use super::{MAX_ENV_VALUE, MAX_REQUEST_BODY};

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const APP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03";
/// 2026-12-17 10:46:30 UTC.
const UPDATED: i64 = 1_797_504_390_000;
const URL: &str = "https://github.com/shop/web.git";
const HOOK_SECRET: &str = "rkh1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn listings() -> String {
    format!(
        r#"{{"apps":[{{"id":"{APP}","name":"web","project_id":"{PROJECT}","project_name":"shop","environment_id":"{ENVIRONMENT}","environment_name":"prod"}}]}}"#
    )
}

fn env_vars() -> String {
    format!(
        r#"{{"env_vars":[{{"name":"API_KEY","created_at_unix_ms":1,"updated_at_unix_ms":{UPDATED}}},{{"name":"DATABASE_URL","created_at_unix_ms":1,"updated_at_unix_ms":0}}]}}"#
    )
}

fn env_var(name: &str) -> String {
    format!(r#"{{"name":"{name}","created_at_unix_ms":1,"updated_at_unix_ms":2}}"#)
}

fn source(token: &str, webhook: bool) -> String {
    format!(
        r#"{{"url":"{URL}","branch":"main","has_token":{},"username":{token},"has_webhook":{webhook},"created_at_unix_ms":1,"updated_at_unix_ms":{UPDATED}}}"#,
        token != "null"
    )
}

/// The method and path of each request, as `get /v1/apps?name=web`.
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

// --- env list ------------------------------------------------------------

#[test]
fn env_list_prints_the_names_and_when_they_changed() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_vars())]);
    script.keep(TOKEN);

    let outcome = rakitra(&["env", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "NAME          UPDATED (UTC)\n\
         API_KEY       2026-12-17 10:46\n\
         DATABASE_URL  1970-01-01 00:00\n"
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        ["get /v1/apps?name=web", &on_app("get /v1/apps/{id}/env")]
    );
}

#[test]
fn env_list_json_prints_the_answer_as_sent() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_vars())]);

    let outcome = rakitra(
        &["env", "list", "web", "--json"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", env_vars()));
    script.seen();
}

#[test]
fn env_of_an_app_that_does_not_exist_is_not_found() {
    let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

    let outcome = rakitra(&["env", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(
        outcome.stderr,
        "rakitra: there is no app `web`; see them with: rakitra app list\n"
    );
    assert_eq!(script.seen().len(), 1);
}

#[test]
fn env_with_a_bad_app_or_var_name_sends_nothing() {
    let (_dir, context) = nowhere();

    for args in [
        &["env", "list", "Web"][..],
        &["env", "get", "web", "1A"],
        &["env", "set", "web", "A-B=1"],
        &["env", "set", "web", "=1"],
        &["env", "set", "web", "PORT=1"],
        &["env", "delete", "web", "A B", "--yes"],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

// --- env get -------------------------------------------------------------

#[test]
fn env_get_into_a_pipe_writes_the_value_exactly() {
    let value = r#"{"name":"KEY","value":"line one\nline two\u001b[2J\n"}"#;
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", value)]);

    let outcome = rakitra(&["env", "get", "web", "KEY"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "line one\nline two\u{1b}[2J\n");
    let seen = script.seen();
    assert_eq!(
        seen[1].head.lines().next(),
        Some(&*on_app("get /v1/apps/{id}/env/key http/1.1"))
    );
}

#[test]
fn env_get_at_a_terminal_cleans_the_value_and_ends_the_line() {
    let value = r#"{"name":"KEY","value":"a\nb\u001b[2J\u202e"}"#;
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", value)]);

    let outcome = rakitra_on_terminal(&["env", "get", "web", "KEY"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "a\u{fffd}b\u{fffd}[2J\u{fffd}\n");
    script.seen();
}

#[test]
fn env_get_json_prints_the_answer_as_sent() {
    let value = r#"{"name":"KEY","value":"v\n"}"#;
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", value)]);

    let outcome = rakitra_on_terminal(
        &["--json", "env", "get", "web", "KEY"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{value}\n"));
    script.seen();
}

#[test]
fn env_get_asks_for_the_password_again_in_sudo_mode() {
    let value = r#"{"name":"KEY","value":"v"}"#;
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
        ("200 OK", &listings()),
        ("200 OK", value),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["env", "get", "web", "KEY"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "v");
    assert_eq!(prompt.asked, [("Password: ".to_owned(), true)]);
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    assert_eq!(script.seen().len(), 5);
}

#[test]
fn env_get_without_a_terminal_for_sudo_is_forbidden() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("403 Forbidden", &error("reauth_required")),
    ]);
    script.keep(OLD);

    let outcome = rakitra(&["env", "get", "web", "KEY"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FORBIDDEN, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn env_get_of_a_var_that_does_not_exist_is_not_found() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("404 Not Found", &error("not_found")),
    ]);

    let outcome = rakitra(&["env", "get", "web", "KEY"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn env_get_of_an_answer_that_does_not_decode_fails() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", r#"{"name":"KEY"}"#)]);

    let outcome = rakitra(&["env", "get", "web", "KEY"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- env set -------------------------------------------------------------

#[test]
fn env_set_takes_a_value_from_the_argument() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("MODE"))]);

    let outcome = rakitra(
        &["env", "set", "web", "MODE=a=b c"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Set MODE of app web.\n");
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web",
            &on_app("put /v1/apps/{id}/env/mode")
        ]
    );
    assert_eq!(seen[1].body, r#"{"value":"a=b c"}"#);
}

#[test]
fn env_set_takes_an_empty_value_from_the_argument() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("MODE"))]);

    let outcome = rakitra(&["env", "set", "web", "MODE="], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(script.seen()[1].body, r#"{"value":""}"#);
}

#[test]
fn env_set_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("MODE"))]);

    let outcome = rakitra(
        &["env", "set", "web", "MODE=1", "--json"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", env_var("MODE")));
    script.seen();
}

#[test]
fn env_set_asks_for_the_value_without_echo_at_a_terminal() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("API_KEY"))]);
    let mut prompt = FakePrompt::lines(&["s3cret"]);

    let outcome = rakitra(
        &["env", "set", "web", "API_KEY"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(prompt.asked, [("Value of API_KEY: ".to_owned(), true)]);
    assert!(!outcome.stdout.contains("s3cret") && !outcome.stderr.contains("s3cret"));
    assert_eq!(script.seen()[1].body, r#"{"value":"s3cret"}"#);
}

#[test]
fn env_set_interrupted_at_the_prompt_sends_nothing() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::default();
    prompt.answers.push_back(Ok(Answer::Interrupted));

    let outcome = rakitra(
        &["env", "set", "web", "K"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_INTERRUPTED);
}

#[test]
fn env_set_reads_all_of_stdin_less_one_final_newline() {
    for (stdin, sent) in [
        ("a\nb\n\n", r#"{"value":"a\nb\n"}"#),
        ("a\r\n", r#"{"value":"a"}"#),
        ("a", r#"{"value":"a"}"#),
        ("", r#"{"value":""}"#),
    ] {
        let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("K"))]);

        let outcome = rakitra(
            &["env", "set", "web", "K"],
            &script.context,
            Some(stdin),
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{stdin:?}: {}", outcome.stderr);
        assert_eq!(script.seen()[1].body, sent, "{stdin:?}");
    }
}

#[test]
fn env_set_with_no_input_reads_stdin_even_at_a_terminal() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("K"))]);
    let mut prompt = FakePrompt::default();

    let outcome = rakitra(
        &["env", "set", "web", "K", "--no-input"],
        &script.context,
        Some("v\n"),
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(prompt.asked, NOT_ASKED);
    assert_eq!(script.seen()[1].body, r#"{"value":"v"}"#);
}

#[test]
fn env_set_without_a_value_source_says_where_to_put_it() {
    let (_dir, context) = nowhere();

    let piped = rakitra(&["env", "set", "web", "K"], &context, None, None);
    let batch = rakitra(
        &["env", "set", "web", "K", "--no-input"],
        &context,
        None,
        None,
    );

    assert_eq!(piped.code, EXIT_USAGE);
    assert_eq!(
        piped.stderr,
        "rakitra: the value cannot be asked without a terminal on stderr; pipe it to stdin\n"
    );
    assert_eq!(batch.code, EXIT_USAGE);
    assert_eq!(
        batch.stderr,
        "rakitra: the value is read from stdin with --no-input, and stdin is a terminal\n"
    );
}

#[test]
fn env_set_takes_the_longest_value_one_request_carries() {
    let wrapper = r#"{"value":""}"#.len();
    let longest = "x".repeat(MAX_REQUEST_BODY - wrapper);
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("K"))]);

    let fits = rakitra(
        &["env", "set", "web", "K"],
        &script.context,
        Some(&format!("{longest}\n")),
        None,
    );
    let (_dir, context) = nowhere();
    let over = rakitra(
        &["env", "set", "web", "K"],
        &context,
        Some(&format!("{longest}x")),
        None,
    );
    // Short, but each quote is sent as two bytes.
    let quotes = format!("K={}", "\"".repeat(MAX_REQUEST_BODY / 2));
    let escaped = rakitra(&["env", "set", "web", &quotes], &context, None, None);

    assert_eq!(fits.code, EXIT_OK, "{}", fits.stderr);
    assert_eq!(script.seen()[1].body.len(), MAX_REQUEST_BODY);
    assert_eq!(over.code, EXIT_USAGE);
    assert_eq!(
        over.stderr,
        "rakitra: the value is too long to send: 65537 bytes as JSON, and rakitrad reads \
         at most 65536 bytes in a request\n"
    );
    assert_eq!(escaped.code, EXIT_USAGE);
    assert!(
        escaped.stderr.contains("too long to send: 65548 bytes"),
        "{}",
        escaped.stderr
    );
}

#[test]
fn env_set_of_the_longest_value_rakitrad_keeps_fails_on_the_request_limit() {
    let (_dir, context) = nowhere();
    let longest = "x".repeat(MAX_ENV_VALUE);

    let outcome = rakitra(&["env", "set", "web", "K"], &context, Some(&longest), None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(
        outcome.stderr.contains("too long to send: 65548 bytes"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn env_set_refuses_a_value_over_the_limit_rakitrad_keeps() {
    let (_dir, context) = nowhere();
    let over = "x".repeat(MAX_ENV_VALUE + 1);

    let piped = rakitra(&["env", "set", "web", "K"], &context, Some(&over), None);
    let argument = format!("K={over}");
    let typed = rakitra(&["env", "set", "web", &argument], &context, None, None);

    for outcome in [piped, typed] {
        assert_eq!(outcome.code, EXIT_USAGE);
        assert!(
            outcome.stderr.ends_with("is longer than 65536 bytes\n"),
            "{}",
            outcome.stderr
        );
    }
}

#[test]
fn env_set_reads_the_file_exactly() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &env_var("CERT"))]);
    let file = script.dir.path().join("cert.pem");
    std::fs::write(&file, "-----BEGIN-----\nAA==\n-----END-----\n").unwrap();

    let outcome = rakitra(
        &[
            "env",
            "set",
            "web",
            "CERT",
            "--from-file",
            file.to_str().unwrap(),
        ],
        &script.context,
        Some("not this"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        script.seen()[1].body,
        r#"{"value":"-----BEGIN-----\nAA==\n-----END-----\n"}"#
    );
}

#[test]
fn env_set_refuses_a_file_it_cannot_use_and_sends_nothing() {
    let (dir, context) = nowhere();
    let nul = dir.path().join("nul");
    std::fs::write(&nul, b"a\0b").unwrap();
    let latin1 = dir.path().join("latin1");
    std::fs::write(&latin1, b"caf\xe9").unwrap();
    let large = dir.path().join("large");
    std::fs::write(&large, vec![b'x'; MAX_ENV_VALUE + 1]).unwrap();
    let missing = dir.path().join("missing");

    for (file, said) in [
        (&nul, "rakitra: the value may not contain NUL\n"),
        (&latin1, "rakitra: --from-file is not UTF-8\n"),
        (&large, "rakitra: --from-file is longer than 65536 bytes\n"),
    ] {
        let outcome = rakitra(
            &[
                "env",
                "set",
                "web",
                "K",
                "--from-file",
                file.to_str().unwrap(),
            ],
            &context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
        assert_eq!(outcome.stderr, said);
    }
    let outcome = rakitra(
        &[
            "env",
            "set",
            "web",
            "K",
            "--from-file",
            missing.to_str().unwrap(),
        ],
        &context,
        None,
        None,
    );
    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: --from-file: cannot open the file: "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn env_set_refuses_a_value_twice() {
    let (dir, context) = nowhere();
    let file = dir.path().join("v");
    std::fs::write(&file, "v").unwrap();

    let outcome = rakitra(
        &[
            "env",
            "set",
            "web",
            "K=v",
            "--from-file",
            file.to_str().unwrap(),
        ],
        &context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "rakitra: --from-file cannot be used with NAME=VALUE\n"
    );
}

#[test]
fn env_set_passes_the_refusal_of_rakitrad_on() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("422 Unprocessable Entity", &error("too_many_env_vars")),
    ]);

    let outcome = rakitra(
        &["env", "set", "web", "MODE=1"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(outcome.stderr, "rakitra: too_many_env_vars said\n");
    script.seen();
}

// --- env delete ----------------------------------------------------------

#[test]
fn env_delete_with_yes_deletes() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["env", "delete", "web", "KEY", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted env var KEY of app web.\n");
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/apps?name=web",
            &on_app("delete /v1/apps/{id}/env/key")
        ]
    );
}

#[test]
fn env_delete_asks_first_and_keeps_the_var_on_no() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&["n"]);

    let asked = rakitra(
        &["env", "delete", "web", "KEY"],
        &context,
        None,
        Some(&mut prompt),
    );
    let piped = rakitra(&["env", "delete", "web", "KEY"], &context, None, None);

    assert_eq!(asked.code, EXIT_FAILURE);
    assert_eq!(asked.stderr, "rakitra: nothing was deleted\n");
    assert_eq!(
        prompt.asked,
        [("Delete env var KEY of app web? [y/N] ".to_owned(), false)]
    );
    assert_eq!(piped.code, EXIT_USAGE);
}

// --- git show ------------------------------------------------------------

#[test]
fn git_show_prints_the_source_without_secrets() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &source(r#""x-access-token""#, true)),
    ]);

    let outcome = rakitra(&["git", "show", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "url            {URL}\n\
             branch         main\n\
             token          set, sent as x-access-token\n\
             webhook        set\n\
             updated (UTC)  2026-12-17 10:46\n"
        )
    );
    assert_eq!(
        lines(&script.seen()),
        ["get /v1/apps?name=web", &on_app("get /v1/apps/{id}/git")]
    );
}

#[test]
fn git_show_says_none_for_what_is_not_set() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &source("null", false))]);

    let outcome = rakitra(&["git", "show", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("token          none\n"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("webhook        none\n"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn git_show_of_a_token_without_a_username_says_set() {
    let odd = source("null", false).replace(r#""has_token":false"#, r#""has_token":true"#);
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &odd)]);

    let outcome = rakitra(&["git", "show", "web"], &script.context, None, None);

    assert!(
        outcome.stdout.contains("token          set\n"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn git_show_json_prints_the_answer_and_a_missing_source_is_not_found() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &source("null", false)),
        ("200 OK", &listings()),
        ("404 Not Found", &error("not_found")),
        ("200 OK", &listings()),
        ("200 OK", r#"{"url":1}"#),
    ]);

    let json = rakitra(
        &["--json", "git", "show", "web"],
        &script.context,
        None,
        None,
    );
    let missing = rakitra(&["git", "show", "web"], &script.context, None, None);
    let garbled = rakitra(&["git", "show", "web"], &script.context, None, None);

    assert_eq!(json.stdout, format!("{}\n", source("null", false)));
    assert_eq!(missing.code, EXIT_NOT_FOUND);
    assert_eq!(garbled.code, EXIT_FAILURE);
    script.seen();
}

// --- git set and delete ---------------------------------------------------

#[test]
fn git_set_follows_main_unless_a_branch_is_named() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &source("null", false)),
        ("200 OK", &listings()),
        ("200 OK", &source("null", false)),
    ]);

    let main = rakitra(&["git", "set", "web", URL], &script.context, None, None);
    let named = rakitra(
        &["git", "set", "web", URL, "--branch", "release/1.x"],
        &script.context,
        None,
        None,
    );

    assert_eq!(main.code, EXIT_OK, "{}", main.stderr);
    assert_eq!(
        main.stdout,
        format!("Set the Git source of app web: branch main of {URL}.\n")
    );
    assert_eq!(named.code, EXIT_OK, "{}", named.stderr);
    let seen = script.seen();
    assert_eq!(lines(&seen)[1], on_app("put /v1/apps/{id}/git"));
    assert_eq!(
        seen[1].body,
        format!(r#"{{"url":"{URL}","branch":"main"}}"#)
    );
    assert_eq!(
        seen[3].body,
        format!(r#"{{"url":"{URL}","branch":"release/1.x"}}"#)
    );
}

#[test]
fn git_set_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &source("null", false))]);

    let outcome = rakitra(
        &["git", "set", "web", URL, "--json"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.stdout, format!("{}\n", source("null", false)));
    script.seen();
}

#[test]
fn git_set_refuses_a_url_or_branch_git_would_not_take_before_sending() {
    let (_dir, context) = nowhere();

    for args in [
        &["git", "set", "web", "http://github.com/shop/web.git"][..],
        &[
            "git",
            "set",
            "web",
            "https://ana:pw@github.com/shop/web.git",
        ],
        &["git", "set", "web", "--", "-x"],
        &["git", "set", "web", URL, "--branch", "a..b"],
        &["git", "set", "web", URL, "--branch", ""],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("ana:pw"), "{}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

#[test]
fn git_delete_asks_first_and_deletes_with_yes() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);
    let mut prompt = FakePrompt::lines(&["yes"]);

    let outcome = rakitra(
        &["git", "delete", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted the Git source of app web.\n");
    assert_eq!(
        prompt.asked,
        [(
            "Delete the Git source of app web, with its token and webhook? [y/N] ".to_owned(),
            false
        )]
    );
    assert_eq!(lines(&script.seen())[1], on_app("delete /v1/apps/{id}/git"));
}

// --- git token -----------------------------------------------------------

#[test]
fn git_token_set_asks_for_the_token_of_the_source_it_names() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &source("null", false)),
        ("200 OK", &listings()),
        ("204 No Content", ""),
    ]);
    let mut prompt = FakePrompt::lines(&["ghp_abc"]);

    let outcome = rakitra(
        &["git", "token", "set", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Set the Git token of app web.\n");
    assert_eq!(prompt.asked, [(format!("Token for {URL}: "), true)]);
    assert!(!outcome.stdout.contains("ghp_abc") && !outcome.stderr.contains("ghp_abc"));
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web",
            &on_app("get /v1/apps/{id}/git"),
            "get /v1/apps?name=web",
            &on_app("put /v1/apps/{id}/git/token"),
        ]
    );
    assert_eq!(
        seen[3].body,
        format!(r#"{{"url":"{URL}","token":"ghp_abc","username":null}}"#)
    );
}

#[test]
fn git_token_set_with_url_username_and_file_asks_nothing() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);
    let file = script.dir.path().join("token");
    std::fs::write(&file, "glpat-xyz\n").unwrap();
    let other = "https://gitlab.com/shop/web.git";

    let outcome = rakitra(
        &[
            "--json",
            "git",
            "token",
            "set",
            "web",
            "--url",
            other,
            "--username",
            "oauth2",
            "--from-file",
            file.to_str().unwrap(),
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        script.seen()[1].body,
        format!(r#"{{"url":"{other}","token":"glpat-xyz","username":"oauth2"}}"#)
    );
}

#[test]
fn git_token_set_reads_stdin_without_a_terminal() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["git", "token", "set", "web", "--url", URL],
        &script.context,
        Some("t0k\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(script.seen()[1].body.contains(r#""token":"t0k""#));
}

#[test]
fn git_token_set_refuses_a_bad_token_username_or_url_and_sends_no_token() {
    let (dir, context) = nowhere();
    let long = dir.path().join("long");
    std::fs::write(&long, "x".repeat(1025)).unwrap();
    let long = long.to_str().unwrap();

    for (args, stdin) in [
        (
            &["git", "token", "set", "web", "--url", URL][..],
            "two words",
        ),
        (&["git", "token", "set", "web", "--url", URL], ""),
        (
            &[
                "git",
                "token",
                "set",
                "web",
                "--url",
                URL,
                "--from-file",
                long,
            ],
            "",
        ),
        (
            &["git", "token", "set", "web", "--url", "http://x.y/z"],
            "t",
        ),
        (
            &[
                "git",
                "token",
                "set",
                "web",
                "--url",
                URL,
                "--username",
                "a b",
            ],
            "t",
        ),
    ] {
        let outcome = rakitra(args, &context, Some(stdin), None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("two words"), "{}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

#[test]
fn git_token_set_for_a_source_that_moved_passes_the_conflict_on() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("409 Conflict", &error("git_source_changed")),
    ]);

    let outcome = rakitra(
        &["git", "token", "set", "web", "--url", URL],
        &script.context,
        Some("t"),
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stderr, "rakitra: git_source_changed said\n");
    script.seen();
}

#[test]
fn git_token_set_without_a_source_is_not_found_before_asking() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("404 Not Found", &error("not_found")),
    ]);
    let mut prompt = FakePrompt::default();

    let outcome = rakitra(
        &["git", "token", "set", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(prompt.asked, NOT_ASKED);
    script.seen();
}

#[test]
fn git_token_set_refuses_a_source_url_it_would_not_send() {
    let odd = source("null", false).replace(URL, "http://github.com/shop/web.git");
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &odd)]);
    let mut prompt = FakePrompt::default();

    let outcome = rakitra(
        &["git", "token", "set", "web"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.starts_with("rakitra: the source's URL"),
        "{}",
        outcome.stderr
    );
    assert_eq!(prompt.asked, NOT_ASKED);
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn git_token_delete_with_yes_deletes() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["git", "token", "delete", "web", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted the Git token of app web.\n");
    assert_eq!(
        lines(&script.seen())[1],
        on_app("delete /v1/apps/{id}/git/token")
    );
}

// --- git webhook ---------------------------------------------------------

#[test]
fn git_webhook_create_shows_the_secret_once_with_where_to_send() {
    let shown = format!(r#"{{"secret":"{HOOK_SECRET}"}}"#);
    let script = Script::new(&[("200 OK", &listings()), ("201 Created", &shown)]);

    let outcome = rakitra(
        &["git", "webhook", "create", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "The webhook secret of app web, shown only this once:\n\n  {HOOK_SECRET}\n\n\
             Deliveries go to the panel's address, at this path:\n  \
             GitHub: /v1/hooks/{APP}/github  (content type application/json)\n  \
             GitLab: /v1/hooks/{APP}/gitlab\n"
        )
    );
    let seen = script.seen();
    assert_eq!(lines(&seen)[1], on_app("post /v1/apps/{id}/git/webhook"));
    assert_eq!(seen[1].body, "");
}

#[test]
fn git_webhook_create_json_prints_the_answer_and_cleans_the_text() {
    let shown = format!(r#"{{"secret":"{HOOK_SECRET}"}}"#);
    let odd = r#"{"secret":"a\u001b[2J"}"#;
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("201 Created", &shown),
        ("200 OK", &listings()),
        ("201 Created", odd),
        ("200 OK", &listings()),
        ("201 Created", "{}"),
    ]);

    let json = rakitra(
        &["--json", "git", "webhook", "create", "web"],
        &script.context,
        None,
        None,
    );
    let cleaned = rakitra(
        &["git", "webhook", "create", "web"],
        &script.context,
        None,
        None,
    );
    let garbled = rakitra(
        &["git", "webhook", "create", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(json.stdout, format!("{shown}\n"));
    assert!(
        cleaned.stdout.contains("  a\u{fffd}[2J\n"),
        "{}",
        cleaned.stdout
    );
    assert_eq!(garbled.code, EXIT_FAILURE);
    script.seen();
}

#[test]
fn git_webhook_delete_with_yes_deletes() {
    let script = Script::new(&[("200 OK", &listings()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "git", "webhook", "delete", "web", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        lines(&script.seen())[1],
        on_app("delete /v1/apps/{id}/git/webhook")
    );
}

#[test]
fn git_webhook_delete_asks_first() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&[""]);

    let outcome = rakitra(
        &["git", "webhook", "delete", "web"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(
        prompt.asked,
        [("Delete the webhook of app web? [y/N] ".to_owned(), false)]
    );
}

// --- read_all ------------------------------------------------------------

/// A reader that fails.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("gone"))
    }
}

#[test]
fn read_all_trims_one_newline_only_when_asked() {
    let read = |text: &[u8], trim| {
        read_all(&mut &text[..], "it", 4, trim).map(|value| {
            use secrecy::ExposeSecret;
            value.expose_secret().to_owned()
        })
    };

    assert_eq!(read(b"abcd\r\n", true).unwrap(), "abcd");
    assert_eq!(read(b"ab\n\n", true).unwrap(), "ab\n");
    assert_eq!(read(b"ab\r", true).unwrap(), "ab\r");
    assert_eq!(read(b"ab\n", false).unwrap(), "ab\n");
    assert_eq!(read(b"", true).unwrap(), "");
    assert_eq!(read(b"\n", true).unwrap(), "");
    assert_eq!(read(b"\r\n", true).unwrap(), "");
    assert_eq!(
        read(b"abcd\n", false).unwrap_err().message,
        "it is longer than 4 bytes"
    );
    assert_eq!(
        read(b"abcde\n", true).unwrap_err().message,
        "it is longer than 4 bytes"
    );
    // More after a trimmed newline is not dropped unseen.
    assert_eq!(
        read(b"abcd\r\nzz", true).unwrap_err().message,
        "it is longer than 4 bytes"
    );
    assert_eq!(
        read(b"abcd\nz", true).unwrap_err().message,
        "it is longer than 4 bytes"
    );
    assert_eq!(read(b"\xff", true).unwrap_err().message, "it is not UTF-8");
    assert_eq!(
        read_all(&mut Broken, "it", 4, true).unwrap_err().message,
        "cannot read it: gone"
    );
}

#[test]
fn counter_counts_what_is_written_and_has_nothing_to_flush() {
    use std::io::Write;
    let mut counter = super::Counter(0);

    counter.write_all(b"abc").unwrap();
    counter.flush().unwrap();
    counter.write_all(b"de").unwrap();

    assert_eq!(counter.0, 5);
}

/// Every command of an app, with what it needs to reach rakitrad.
const EVERY_COMMAND: [(&[&str], Option<&str>); 13] = [
    (&["env", "list", "web"], None),
    (&["env", "get", "web", "K"], None),
    (&["env", "set", "web", "K=v"], None),
    (&["env", "delete", "web", "K", "-y"], None),
    (&["git", "show", "web"], None),
    (&["git", "set", "web", URL], None),
    (&["git", "delete", "web", "-y"], None),
    (&["git", "token", "set", "web"], Some("t")),
    (&["git", "token", "set", "web", "--url", URL], Some("t")),
    (&["git", "token", "delete", "web", "-y"], None),
    (&["git", "webhook", "create", "web"], None),
    (&["git", "webhook", "delete", "web", "-y"], None),
    (&["env", "set", "web", "K"], Some("v")),
];

#[test]
fn every_command_of_an_app_that_does_not_exist_is_not_found() {
    for (args, stdin) in EVERY_COMMAND {
        let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

        let outcome = rakitra(args, &script.context, stdin, None);

        assert_eq!(outcome.code, EXIT_NOT_FOUND, "{args:?}: {}", outcome.stderr);
        assert_eq!(script.seen().len(), 1, "{args:?}");
    }
}

#[test]
fn every_command_refuses_an_app_id_that_is_not_one() {
    let odd = listings().replace(APP, "../../v1/users");
    for (args, stdin) in EVERY_COMMAND {
        let script = Script::new(&[("200 OK", &odd)]);

        let outcome = rakitra(args, &script.context, stdin, None);

        assert_eq!(outcome.code, EXIT_FAILURE, "{args:?}: {}", outcome.stderr);
        assert_eq!(script.seen().len(), 1, "{args:?}");
    }
}

#[test]
fn every_command_refuses_a_bad_app_name_or_remote_before_sending() {
    let (_dir, context) = nowhere();
    for (args, stdin) in EVERY_COMMAND {
        let named: Vec<&str> = args
            .iter()
            .map(|arg| if *arg == "web" { "Web" } else { arg })
            .collect();
        let remote: Vec<&str> = ["--remote", "No Such"]
            .iter()
            .chain(args)
            .copied()
            .collect();

        for args in [named, remote] {
            let outcome = rakitra(&args, &context, stdin, None);

            assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        }
    }
}

#[test]
fn git_deletes_without_yes_or_a_terminal_send_nothing() {
    let (_dir, context) = nowhere();
    for args in [
        &["git", "delete", "web"][..],
        &["git", "token", "delete", "web"],
        &["git", "webhook", "delete", "web"],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}

#[test]
fn git_token_set_stops_on_a_source_it_cannot_read_or_a_token_it_cannot_get() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", r#"{"url":1}"#)]);
    let (_dir, context) = nowhere();

    let garbled = rakitra(
        &["git", "token", "set", "web"],
        &script.context,
        Some("t"),
        None,
    );
    let no_token = rakitra(
        &["git", "token", "set", "web", "--url", URL],
        &context,
        None,
        None,
    );

    assert_eq!(garbled.code, EXIT_FAILURE, "{}", garbled.stderr);
    assert_eq!(script.seen().len(), 2);
    assert_eq!(no_token.code, EXIT_USAGE, "{}", no_token.stderr);
}

#[test]
fn git_webhook_delete_passes_a_failure_on() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("404 Not Found", &error("not_found")),
    ]);

    let outcome = rakitra(
        &["git", "webhook", "delete", "web", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(outcome.stdout, "");
    script.seen();
}
