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
