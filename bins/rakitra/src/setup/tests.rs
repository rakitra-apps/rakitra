use super::memory_kib;
use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};

const PRIVATE: &str = r#"{"mode":"private"}"#;
const ACME_ON: &str = r#"{"ca":"production","set_by_flag":false}"#;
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
fn a_swap_file_is_for_servers_up_to_1_5_gib() {
    assert!(super::is_small_memory(1_572_864));
    assert!(!super::is_small_memory(1_572_865));
    assert!(super::is_small_memory(1));
}

#[test]
fn a_refused_step_says_what_may_have_refused_it() {
    let refuse = |step: &str, code: &str| {
        super::refused(
            step,
            crate::Failure {
                exit: EXIT_FAILURE,
                code: code.to_owned(),
                message: "no".to_owned(),
            },
        )
        .message
    };
    assert_eq!(
        refuse("ssh", "conflict"),
        "ssh: no; SSH passwords stay on until a login has a key in authorized_keys"
    );
    assert_eq!(
        refuse("swap", "conflict"),
        "swap: no; see what waits with: rakitra audit list"
    );
    assert_eq!(
        refuse("ssh", "forbidden"),
        "ssh: no; run this as root on the server: sudo -i"
    );
    assert_eq!(
        refuse("swap", "unauthorized"),
        "swap: no; run this as root on the server: sudo -i"
    );
    assert_eq!(refuse("swap", "other"), "swap: no");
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
        ("200 OK", ACME_ON),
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
    assert!(seen[2].head.starts_with("get /v1/host/acme"));
    assert!(seen[3].head.starts_with("get /v1/panel"));
    assert_eq!(seen.len(), 4);
}

#[test]
fn the_firewall_is_loaded_with_the_ssh_port_and_then_confirmed() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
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
        ("200 OK", ACME_ON),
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
    assert!(seen[4].head.starts_with("put /v1/panel/domain"));
    assert_eq!(seen[4].body, r#"{"host":"panel.example.com"}"#);

    let again = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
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
    assert_eq!(again.seen().len(), 5);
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
    replies.push(("200 OK", ACME_ON));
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
fn a_new_server_without_a_session_finishes_and_says_what_is_left() {
    let unauthorized = error("unauthorized");
    for (profile, next) in [
        ("strict", "rakitra panel status"),
        ("standard", "rakitra panel mode public"),
    ] {
        let calls = super::with_swap_when_small(super::Step::ALL.to_vec()).len() + 1;
        let mut replies = vec![("204 No Content", ""); calls];
        replies.push(("200 OK", ONE_USER));
        replies.push(("200 OK", ACME_ON));
        replies.push(("401 Unauthorized", &unauthorized));
        replies.push((
            "200 OK",
            r#"{"host":"panel.example.com","certificate":{"state":"none","failures":0}}"#,
        ));
        replies.push(("401 Unauthorized", &unauthorized));
        let script = Script::new(&replies);

        let outcome = rakitra(
            &[
                "setup",
                "--profile",
                profile,
                "--confirm-firewall",
                "--panel-domain",
                "panel.example.com",
            ],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(
            outcome
                .stdout
                .contains("panel domain: set to panel.example.com")
        );
        assert!(outcome.stdout.contains("panel: not checked"));
        assert!(outcome.stdout.contains(next), "{}", outcome.stdout);
        script.seen();
    }
}

#[test]
fn another_refusal_to_read_the_panel_still_fails_the_setup() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
        ("403 Forbidden", &forbidden()),
    ]);

    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        None,
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(outcome.stderr.contains("panel"), "{}", outcome.stderr);
    script.seen();
}

#[test]
fn json_output_lists_the_steps_and_what_comes_next() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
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

const NO_USERS: &str = r#"{"users":[]}"#;
const ENROLLMENT: &str =
    r#"{"otpauth_uri":"otpauth://totp/Rakitra:ana?secret=ABC","expires_at_unix_ms":9}"#;
const CODES: &str = r#"{"codes":["AAAA-BBBB-CCCC-DDDD","EEEE-FFFF-GGGG-HHHH"]}"#;

fn forbidden() -> String {
    error("forbidden")
}

#[test]
fn a_new_owner_is_made_and_enrolls_the_second_factor_at_a_terminal() {
    let signed = good();
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", NO_USERS),
        ("201 Created", "{}"),
        ("200 OK", ACME_ON),
        ("200 OK", PRIVATE),
        ("200 OK", &signed),
        ("200 OK", ENROLLMENT),
        ("200 OK", CODES),
        ("204 No Content", ""),
    ]);
    let mut prompt = FakePrompt::lines(&[
        "ana",
        "correct horse battery",
        "correct horse battery",
        "123 456",
    ]);

    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("owner: created ana"));
    assert!(outcome.stdout.contains("second factor: enrolled"));
    assert!(outcome.stderr.contains("otpauth://totp/Rakitra:ana"));
    for code in ["AAAA-BBBB-CCCC-DDDD", "EEEE-FFFF-GGGG-HHHH"] {
        assert!(outcome.stdout.contains(code), "{code} was not shown");
    }
    assert_eq!(prompt.asked[0].0, "First owner's username: ");
    assert!(!prompt.asked[0].1);
    assert!(prompt.asked[1].1, "the password is not echoed");
    let seen = script.seen();
    assert!(seen[2].head.starts_with("post /v1/users"));
    assert!(
        seen[6].head.starts_with("post /v1/account/totp"),
        "{}",
        seen[6].head
    );
    assert_eq!(seen[7].body, r#"{"code":"123456"}"#);
    assert!(seen[8].head.starts_with("delete /v1/session"));
}

#[test]
fn the_enrollment_is_shown_and_the_codes_are_kept_in_json_output() {
    let signed = good();
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", NO_USERS),
        ("201 Created", "{}"),
        ("200 OK", ACME_ON),
        ("200 OK", PRIVATE),
        ("200 OK", &signed),
        ("200 OK", ENROLLMENT),
        ("200 OK", CODES),
        ("204 No Content", ""),
    ]);
    let mut prompt = FakePrompt::lines(&[
        "ana",
        "correct horse battery",
        "correct horse battery",
        "123 456",
    ]);

    let outcome = rakitra(
        &[
            "setup",
            "--profile",
            "custom",
            "--steps",
            "sysctl",
            "--json",
        ],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let shown: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
    assert_eq!(
        shown["recovery_codes"],
        serde_json::json!(["AAAA-BBBB-CCCC-DDDD", "EEEE-FFFF-GGGG-HHHH"])
    );
    assert!(outcome.stderr.contains("otpauth://totp/Rakitra:ana"));
    script.seen();
}

#[test]
fn an_owner_with_a_second_factor_already_is_left_alone() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
        ("200 OK", PUBLIC),
        ("401 Unauthorized", &error("second_factor_required")),
    ]);
    let mut prompt = FakePrompt::lines(&["correct horse battery"]);

    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("panel: public"));
    assert!(outcome.stdout.contains("second factor: already set"));
    assert!(prompt.asked[0].0.contains("Password of ana"));
    script.seen();
}

#[test]
fn a_refused_sign_in_or_enrollment_stops_the_second_factor_and_ends_the_session() {
    let signed = good();
    for (replies, code) in [
        (vec![("403 Forbidden", forbidden())], "sign in"),
        (
            vec![
                ("200 OK", signed.clone()),
                ("403 Forbidden", forbidden()),
                ("204 No Content", String::new()),
            ],
            "start",
        ),
        (
            vec![
                ("200 OK", signed.clone()),
                ("200 OK", "nonsense".to_owned()),
                ("204 No Content", String::new()),
            ],
            "decode the start",
        ),
        (
            vec![
                ("200 OK", signed.clone()),
                ("200 OK", ENROLLMENT.to_owned()),
                ("403 Forbidden", forbidden()),
                ("204 No Content", String::new()),
            ],
            "confirm",
        ),
        (
            vec![
                ("200 OK", signed.clone()),
                ("200 OK", ENROLLMENT.to_owned()),
                ("200 OK", "nonsense".to_owned()),
                ("204 No Content", String::new()),
            ],
            "decode the codes",
        ),
        (
            vec![("200 OK", "nonsense".to_owned())],
            "decode the session",
        ),
    ] {
        let mut all: Vec<(&str, &str)> = vec![
            ("204 No Content", ""),
            ("200 OK", ONE_USER),
            ("200 OK", ACME_ON),
            ("200 OK", PRIVATE),
        ];
        all.extend(replies.iter().map(|(s, b)| (*s, b.as_str())));
        let script = Script::new(&all);
        let mut prompt = FakePrompt::lines(&["pw", "123456"]);

        let outcome = rakitra(
            &["setup", "--profile", "custom", "--steps", "sysctl"],
            &script.context,
            None,
            Some(&mut prompt),
        );

        assert_ne!(outcome.code, EXIT_OK, "{code}: {}", outcome.stderr);
        assert!(!outcome.stdout.contains("enrolled"), "{code}");
        script.seen();
    }
}

#[test]
fn a_custom_profile_asks_for_its_steps_and_the_firewall_for_its_check() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
        ("200 OK", PRIVATE),
        ("401 Unauthorized", &error("second_factor_required")),
    ]);
    let mut prompt = FakePrompt::lines(&["y", "n", "", "No", "x", "", "pw"]);

    let outcome = rakitra(
        &["setup", "--profile", "custom"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(prompt.asked[0].0.contains("firewall"));
    assert!(
        prompt.asked[5].0.contains("NEW ssh session"),
        "{:?}",
        prompt.asked
    );
    assert!(outcome.stdout.contains("firewall: done"));
    assert!(!outcome.stdout.contains("sysctl"));
    script.seen();
}

#[test]
fn a_standard_setup_of_a_private_panel_without_a_domain_says_what_to_do_next() {
    let calls = super::with_swap_when_small(super::Step::ALL.to_vec()).len() + 1;
    let mut replies = vec![("204 No Content", ""); calls];
    replies.push(("200 OK", ONE_USER));
    replies.push(("200 OK", ACME_ON));
    replies.push(("200 OK", PRIVATE));
    let script = Script::new(&replies);

    let outcome = rakitra(
        &["setup", "--profile", "standard", "--confirm-firewall"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("rakitra panel domain HOST"));
    assert!(outcome.stdout.contains("rakitra panel mode public"));
    script.seen();
}

#[test]
fn an_owner_without_a_terminal_comes_from_the_flag_and_stdin() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", NO_USERS),
        ("201 Created", "{}"),
        ("200 OK", ACME_ON),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(
        &[
            "setup",
            "--profile",
            "custom",
            "--steps",
            "sysctl",
            "--admin",
            "ana",
        ],
        &script.context,
        Some("correct horse battery\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("owner: created ana"));
    assert!(outcome.stdout.contains("second factor: not asked"));
    script.seen();
}

#[test]
fn a_first_owner_needs_a_name_a_matching_password_and_a_valid_username() {
    // No name and nobody to ask.
    let script = Script::new(&[("204 No Content", ""), ("200 OK", NO_USERS)]);
    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        None,
    );
    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("--admin"));
    script.seen();

    // A name that is not one.
    let script = Script::new(&[("204 No Content", ""), ("200 OK", NO_USERS)]);
    let mut prompt = FakePrompt::lines(&["Not A Name"]);
    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        Some(&mut prompt),
    );
    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    script.seen();

    // Passwords that differ.
    let script = Script::new(&[("204 No Content", ""), ("200 OK", NO_USERS)]);
    let mut prompt = FakePrompt::lines(&["ana", "one one one one", "two two two two"]);
    let outcome = rakitra(
        &["setup", "--profile", "custom", "--steps", "sysctl"],
        &script.context,
        None,
        Some(&mut prompt),
    );
    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("differ"));
    script.seen();
}

#[test]
fn each_request_of_a_setup_can_be_refused_or_answered_with_nonsense() {
    let args = [
        "setup",
        "--profile",
        "custom",
        "--steps",
        "sysctl",
        "--admin",
        "ana",
        "--panel-domain",
        "panel.example.com",
    ];
    let ok: [(&str, &str); 7] = [
        ("204 No Content", ""),
        ("200 OK", NO_USERS),
        ("201 Created", "{}"),
        ("200 OK", ACME_ON),
        ("404 Not Found", ""),
        ("200 OK", "{}"),
        ("200 OK", PRIVATE),
    ];
    let not_found = error("not_found");
    for at in 0..ok.len() {
        for (status, body) in [
            ("403 Forbidden", forbidden()),
            ("200 OK", "nonsense".to_owned()),
        ] {
            let mut replies = ok.map(|(s, b)| (s, b.to_owned())).to_vec();
            if replies[4].1.is_empty() {
                replies[4].1.clone_from(&not_found);
            }
            replies[at] = (status, body);
            replies.truncate(at + 1);
            let borrowed: Vec<(&str, &str)> =
                replies.iter().map(|(s, b)| (*s, b.as_str())).collect();
            let script = Script::new(&borrowed);

            let outcome = rakitra(
                &args,
                &script.context,
                Some("correct horse battery\n"),
                None,
            );

            // Nonsense where nothing is read (an answer to a write) is fine.
            let read_nothing = status == "200 OK" && matches!(at, 0 | 2 | 5);
            if !read_nothing {
                assert_ne!(outcome.code, EXIT_OK, "{at} {status}: {}", outcome.stderr);
            }
            script.seen();
        }
    }
}

const ACME_OFF: &str = r#"{"ca":null,"set_by_flag":false}"#;

const SYSCTL: [&str; 5] = ["setup", "--profile", "custom", "--steps", "sysctl"];

#[test]
fn without_a_terminal_and_without_the_flag_nothing_is_agreed_to() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_OFF),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(&SYSCTL, &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("certificates: off"));
    assert!(outcome.stdout.contains("rakitra acme enable"));
    let seen = script.seen();
    assert!(seen.iter().all(|request| !request.head.starts_with("put ")));
}

#[test]
fn the_flag_agrees_and_sends_the_address_and_the_ca() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_OFF),
        ("204 No Content", ""),
        ("200 OK", PRIVATE),
    ]);
    let mut args = SYSCTL.to_vec();
    args.extend([
        "--acme-terms-agreed",
        "--acme-email",
        "ops@example.com",
        "--acme-staging",
    ]);

    let outcome = rakitra(&args, &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("certificates: turned on"));
    let seen = script.seen();
    assert!(seen[3].head.starts_with("put /v1/host/acme"));
    assert_eq!(
        seen[3].body,
        r#"{"terms_agreed":true,"staging":true,"email":"ops@example.com"}"#
    );
}

#[test]
fn only_a_typed_yes_agrees_at_a_terminal() {
    for (answer, agreed) in [("y", true), ("yes", true), ("", false), ("n", false)] {
        let mut replies = vec![
            ("204 No Content", ""),
            ("200 OK", ONE_USER),
            ("200 OK", ACME_OFF),
        ];
        if agreed {
            replies.push(("204 No Content", ""));
        }
        replies.push(("200 OK", PRIVATE));
        let refusal = error("second_factor_required");
        replies.push(("401 Unauthorized", &refusal));
        let script = Script::new(&replies);
        let mut prompt = FakePrompt::lines(&[answer, "correct horse battery"]);

        let outcome = rakitra(&SYSCTL, &script.context, None, Some(&mut prompt));

        assert_eq!(outcome.code, EXIT_OK, "{answer:?}: {}", outcome.stderr);
        assert!(prompt.asked[0].0.contains("letsencrypt.org/repository"));
        let put = script
            .seen()
            .iter()
            .any(|request| request.head.starts_with("put /v1/host/acme"));
        assert_eq!(put, agreed, "{answer:?}");
    }
}

#[test]
fn a_standard_setup_with_a_panel_domain_set_does_not_ask_for_one() {
    let private = r#"{"mode":"private","domain":"panel.example.com"}"#;
    let calls = super::with_swap_when_small(super::Step::ALL.to_vec()).len() + 1;
    let mut replies = vec![("204 No Content", ""); calls];
    replies.push(("200 OK", ONE_USER));
    replies.push(("200 OK", ACME_ON));
    replies.push(("200 OK", private));
    let script = Script::new(&replies);

    let outcome = rakitra(
        &["setup", "--profile", "standard", "--confirm-firewall"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("rakitra panel mode public"));
    assert!(!outcome.stdout.contains("rakitra panel domain HOST"));
}

#[test]
fn another_panel_domain_replaces_the_one_that_was_set() {
    let script = Script::new(&[
        ("204 No Content", ""),
        ("200 OK", ONE_USER),
        ("200 OK", ACME_ON),
        (
            "200 OK",
            r#"{"host":"old.example.com","certificate":{"state":"none","failures":0}}"#,
        ),
        (
            "200 OK",
            r#"{"host":"panel.example.com","certificate":{"state":"none","failures":0}}"#,
        ),
        ("200 OK", PRIVATE),
    ]);

    let outcome = rakitra(
        &[
            "setup",
            "--profile",
            "custom",
            "--steps",
            "sysctl",
            "--panel-domain",
            "panel.example.com",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .contains("panel domain: set to panel.example.com")
    );
    assert_eq!(script.seen().len(), 6);
}
