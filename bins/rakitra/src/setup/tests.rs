use super::memory_kib;
use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};

const PRIVATE: &str = r#"{"mode":"private"}"#;
const PUBLIC: &str = r#"{"mode":"public"}"#;
const ONE_USER: &str = r#"{"users":[{"id":"u1","username":"ana","role":"owner","created_at_unix_ms":1,"totp_enabled":false}]}"#;

#[test]
fn memory_is_read_from_meminfo() {
    assert_eq!(
        memory_kib("MemTotal:        1011234 kB\nMemFree: 5 kB\n"),
        Some(1_011_234)
    );
}

#[test]
fn memory_is_unknown_when_meminfo_has_no_total_or_a_bad_number() {
    assert_eq!(memory_kib(""), None);
    assert_eq!(memory_kib("MemFree: 5 kB\n"), None);
    assert_eq!(memory_kib("MemTotal: lots kB\n"), None);
    assert_eq!(memory_kib("MemTotal:\n"), None);
}

#[test]
fn the_firewall_without_a_terminal_needs_confirm_firewall_before_any_request() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["setup"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("--confirm-firewall"));
}

#[test]
fn steps_belong_to_the_custom_profile() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["setup", "--steps", "ssh"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("--profile custom"));
}

#[test]
fn custom_without_steps_and_without_a_terminal_is_a_usage_error() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["setup", "--profile", "custom"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("--steps"));
}

#[test]
fn an_unknown_step_or_profile_is_a_usage_error() {
    let (_dir, context) = nowhere();

    for args in [
        &["setup", "--profile", "loose"][..],
        &["setup", "--profile", "custom", "--steps", "dance"][..],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}

#[test]
fn a_bad_admin_or_panel_domain_is_refused_before_any_request() {
    let (_dir, context) = nowhere();

    for args in [
        &["setup", "--confirm-firewall", "--admin", "Bad Name"][..],
        &[
            "setup",
            "--confirm-firewall",
            "--panel-domain",
            "*.example.com",
        ][..],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}

#[test]
fn a_custom_setup_runs_only_its_steps_and_leaves_an_existing_owner_alone() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("sysctl: done"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("owner: ana exists"));
    assert!(outcome.stdout.contains("panel: private"));
    assert!(outcome.stdout.contains("second factor: not asked"));
    let seen = script.seen();
    assert!(seen[0].head.starts_with("post /v1/host/harden"));
    assert_eq!(seen[0].body, r#"{"step":"sysctl"}"#);
    assert!(seen[1].head.starts_with("get /v1/users"));
    assert!(seen[2].head.starts_with("get /v1/panel"));
    assert_eq!(seen.len(), 3);
}

#[test]
fn the_firewall_is_loaded_with_the_ssh_port_and_then_confirmed() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(
        &[
            "setup",
            "--profile",
            "custom",
            "--steps",
            "firewall",
            "--ssh-port",
            "2222",
            "--confirm-firewall",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert!(seen[0].head.starts_with("post /v1/host/firewall "));
    assert_eq!(seen[0].body, r#"{"ssh_port":2222}"#);
    assert!(seen[1].head.starts_with("post /v1/host/firewall/confirm"));
}

#[test]
fn a_firewall_that_ran_out_before_the_confirm_says_to_run_setup_again() {
    let script = Script::new(&[("204 No Content", ""), ("409 Conflict", &error("conflict"))]);

    let outcome = rakitra(
        &[
            "setup",
            "--profile",
            "custom",
            "--steps",
            "firewall",
            "--confirm-firewall",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("run setup again"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn ssh_without_an_authorized_key_explains_why_it_stays_as_it_is() {
    let script = Script::new(&[("409 Conflict", &error("conflict"))]);

    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "ssh"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("authorized_keys"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn a_caller_that_is_not_root_is_told_to_run_it_as_root() {
    let script = Script::new(&[("403 Forbidden", &error("forbidden"))]);

    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        None,
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(outcome.stderr.contains("as root"), "{}", outcome.stderr);
    script.seen();
}

#[test]
fn the_panel_domain_is_set_once_and_a_second_run_leaves_it() {
    let args = [
        "setup",
        "--profile",
        "custom",
        "--steps",
        "sysctl",
        "--panel-domain",
        "Panel.Example.com",
    ];
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("404 Not Found", &error("not_found")),
        (
            "200 OK",
            r#"{"host":"panel.example.com","certificate":{"state":"none","failures":0}}"#,
        ),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(&args, &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .contains("panel domain: set to panel.example.com")
    );
    let seen = script.seen();
    assert!(seen[3].head.starts_with("put /v1/panel/domain"));
    assert_eq!(seen[3].body, r#"{"host":"panel.example.com"}"#);

    let again = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        (
            "200 OK",
            r#"{"host":"panel.example.com","certificate":{"state":"none","failures":0}}"#,
        ),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(&args, &again.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .contains("panel domain: already panel.example.com")
    );
    assert_eq!(again.seen().len(), 4);
}

#[test]
fn a_standard_setup_that_runs_out_of_answers_stops_and_fails() {
    let script = Script::new(&[("204 No Content", "")]);

    let outcome = rakitra(
        &[
            "setup",
            "--profile",
            "standard",
            "--confirm-firewall",
            "--no-input",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert_eq!(script.seen().len(), 1);
}

#[test]
fn a_strict_setup_turns_a_public_panel_back_to_a_plan_to_make_it_private() {
    // Strict takes every step (the swap file only on a small server), and
    // the firewall asks for its confirmation after it is loaded.
    let calls = super::with_swap_when_small(super::Step::ALL.to_vec()).len() + 1;
    let mut replies = vec![("204 No Content", ""); calls];
    replies.push(("200 OK", ONE_USER));
    replies.push(("200 OK", PUBLIC));
    let script = Script::new(&replies);

    let outcome = rakitra(
        &["setup", "--profile", "strict", "--confirm-firewall"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("rakitra panel mode private"));
    script.seen();
}

#[test]
fn json_output_lists_the_steps_and_what_comes_next() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(
        &[
            "--json",
            "setup",
            "--profile",
            "custom",
            "--steps",
            "sysctl",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let shown: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
    assert_eq!(shown["steps"][0]["step"], "sysctl");
    assert!(shown["next"].is_array());
    script.seen();
}
