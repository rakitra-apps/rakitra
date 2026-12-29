use crate::testing::*;
use crate::{EXIT_OK, EXIT_USAGE};

const OFF: &str = r#"{"ca":null,"set_by_flag":false}"#;

#[test]
fn enable_without_a_terminal_needs_the_flag_before_any_request() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["acme", "enable"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("--acme-terms-agreed"));
}

#[test]
fn a_no_at_the_terminal_agrees_to_nothing() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&["n"]);

    let outcome = rakitra(&["acme", "enable"], &context, None, Some(&mut prompt));

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
}

#[test]
fn enable_orders_from_production_unless_staging_is_asked_for() {
    for (extra, staging) in [(None, false), (Some("--staging"), true)] {
        let script = Script::new(&[("204 No Content", "")]);
        let mut args = vec!["acme", "enable", "--acme-terms-agreed"];
        args.extend(extra);

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout.contains("staging"), staging);
        assert_eq!(
            script.seen()[0].body,
            format!(r#"{{"terms_agreed":true,"staging":{staging},"email":null}}"#)
        );
    }
}

#[test]
fn status_says_whether_certificates_are_ordered() {
    for (reply, shown) in [
        (OFF, "certificates: off"),
        (
            r#"{"ca":"production","set_by_flag":false}"#,
            "ordered from Let's Encrypt\n",
        ),
        (r#"{"ca":"custom","set_by_flag":true}"#, "rakitrad's flags"),
    ] {
        let script = Script::new(&[("200 OK", reply)]);

        let outcome = rakitra(&["acme", "status"], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains(shown), "{}", outcome.stdout);
        script.seen();
    }
}

#[test]
fn status_prints_the_answer_as_sent_with_json() {
    let script = Script::new(&[("200 OK", OFF)]);

    let outcome = rakitra(&["--json", "acme", "status"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{OFF}\n"));
    script.seen();
}

#[test]
fn enable_says_which_ca_was_chosen_with_json() {
    for (extra, ca) in [(None, "production"), (Some("--staging"), "staging")] {
        let script = Script::new(&[("204 No Content", "")]);
        let mut args = vec!["--json", "acme", "enable", "--acme-terms-agreed"];
        args.extend(extra);

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains(ca), "{}", outcome.stdout);
        script.seen();
    }
}
