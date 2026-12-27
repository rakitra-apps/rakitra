use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

fn shown(host: &str, certificate: &str) -> String {
    format!(r#"{{"host":"{host}","certificate":{certificate}}}"#)
}

const NONE: &str = r#"{"state":"none","failures":0}"#;

#[test]
fn panel_domain_without_a_host_shows_the_domain_and_its_certificate() {
    let script = Script::new(&[("200 OK", &shown("panel.example.com", NONE))]);

    let outcome = rakitra(&["panel", "domain"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "panel.example.com\ncertificate: none\n");
    assert!(script.seen()[0].head.starts_with("get /v1/panel/domain"));
}

#[test]
fn panel_domain_prints_json_as_it_came() {
    let body = shown("panel.example.com", NONE);
    let script = Script::new(&[("200 OK", &body)]);

    let outcome = rakitra(&["--json", "panel", "domain"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{body}\n"));
}

#[test]
fn panel_domain_with_no_domain_set_is_not_found_and_says_how_to_set_one() {
    let script = Script::new(&[("404 Not Found", &error("not_found"))]);

    let outcome = rakitra(&["panel", "domain"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert!(
        outcome.stderr.contains("rakitra panel domain HOST"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn panel_domain_with_a_host_sends_it_in_lowercase() {
    let script = Script::new(&[("200 OK", &shown("panel.example.com", NONE))]);

    let outcome = rakitra(
        &["panel", "domain", "Panel.Example.COM"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "The panel's domain is panel.example.com.\n");
    let seen = script.seen();
    assert!(seen[0].head.starts_with("put /v1/panel/domain"));
    assert_eq!(seen[0].body, r#"{"host":"panel.example.com"}"#);
}

#[test]
fn panel_domain_refuses_what_is_not_one_exact_host_before_any_request() {
    let (_dir, context) = nowhere();

    for host in ["*.example.com", "exa mple.com", "bad-.example.com", ""] {
        let outcome = rakitra(&["panel", "domain", host], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{host}: {}", outcome.stderr);
    }
}

#[test]
fn panel_domain_reports_a_public_panel() {
    let script = Script::new(&[("409 Conflict", &error("panel_is_public"))]);

    let outcome = rakitra(
        &["panel", "domain", "panel.example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.contains("panel_is_public said"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn panel_status_shows_the_mode_the_domain_and_what_waits() {
    let body = r#"{"mode":"public","domain":"panel.example.com","pending":{"back_to":"private","deadline_unix_ms":1796947500000}}"#;
    let script = Script::new(&[("200 OK", body)]);

    let outcome = rakitra(&["panel", "status"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .starts_with("mode: public\ndomain: panel.example.com\n")
    );
    assert!(
        outcome
            .stdout
            .contains("waiting: goes back to private at 2026-12-"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("rakitra panel confirm"));
    assert!(script.seen()[0].head.starts_with("get /v1/panel "));
}

#[test]
fn panel_status_of_a_bare_panel_is_one_line() {
    let script = Script::new(&[("200 OK", r#"{"mode":"private"}"#)]);

    let outcome = rakitra(&["panel", "status"], &script.context, None, None);

    assert_eq!(outcome.stdout, "mode: private\n");
    script.seen();
}

#[test]
fn panel_mode_sends_the_mode_and_shows_the_answer() {
    for mode in ["public", "private"] {
        let body = format!(r#"{{"mode":"{mode}"}}"#);
        let script = Script::new(&[("200 OK", &body)]);

        let outcome = rakitra(&["panel", "mode", mode], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout, format!("mode: {mode}\n"));
        let seen = script.seen();
        assert!(seen[0].head.starts_with("put /v1/panel/mode"));
        assert_eq!(seen[0].body, body);
    }
}

#[test]
fn panel_mode_takes_only_public_or_private() {
    let (_dir, context) = nowhere();

    for args in [
        &["panel", "mode"][..],
        &["panel", "mode", "open"][..],
        &["panel", "mode", "Public"][..],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}

#[test]
fn panel_mode_reports_a_panel_that_is_not_ready() {
    let script = Script::new(&[("409 Conflict", &error("panel_not_ready"))]);

    let outcome = rakitra(&["panel", "mode", "public"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.contains("panel_not_ready said"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn panel_confirm_posts_nothing_and_shows_the_mode() {
    let script = Script::new(&[("200 OK", r#"{"mode":"public"}"#)]);

    let outcome = rakitra(&["panel", "confirm"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "mode: public\n");
    assert!(script.seen()[0].head.starts_with("post /v1/panel/confirm"));
}

#[test]
fn panel_confirm_with_nothing_waiting_is_not_found() {
    let script = Script::new(&[("404 Not Found", &error("not_found"))]);

    let outcome = rakitra(&["panel", "confirm"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    script.seen();
}

#[test]
fn panel_json_prints_the_answer_as_it_came() {
    let script = Script::new(&[("200 OK", r#"{"mode":"private"}"#)]);

    let outcome = rakitra(&["--json", "panel", "status"], &script.context, None, None);

    assert_eq!(outcome.stdout, "{\"mode\":\"private\"}\n");
    script.seen();
}

#[test]
fn a_change_of_the_panel_prints_the_answer_as_sent_with_json() {
    for args in [
        &["--json", "panel", "domain", "panel.example.com"][..],
        &["--json", "panel", "mode", "private"],
        &["--json", "panel", "confirm"],
    ] {
        let script = Script::new(&[("200 OK", r#"{"as":"sent"}"#)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{args:?}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, "{\"as\":\"sent\"}\n", "{args:?}");
        script.seen();
    }
}
