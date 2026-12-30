use crate::prompt::Answer;
use crate::testing::*;
use crate::{
    EXIT_FAILURE, EXIT_INTERRUPTED, EXIT_NOT_FOUND, EXIT_OK, EXIT_UNAUTHENTICATED, EXIT_USAGE,
};

const ANA: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const BUDI: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";

fn user(id: &str, username: &str, role: &str) -> String {
    format!(r#"{{"id":"{id}","username":"{username}","role":"{role}"}}"#)
}

fn users() -> String {
    format!(
        r#"{{"users":[{},{}]}}"#,
        user(ANA, "ana", "owner"),
        user(BUDI, "budi", "owner")
    )
}

/// The method and path of each request, as `get /v1/users`.
fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

fn signed_in_with(seen: &Seen) -> bool {
    seen.head.contains("authorization:")
}

/// `GET /v1/session` for a session of the user `id`.
fn session_of(id: &str, username: &str) -> String {
    format!(
        r#"{{"session":{{"id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9eff","user":{},"created_at_unix_ms":1,"last_seen_at_unix_ms":2,"expires_at_unix_ms":3,"sudo_until_unix_ms":4,"source":"cli","user_agent":null}},"csrf_token":null}}"#,
        user(id, username, "owner")
    )
}

// --- list ------------------------------------------------------------------

#[test]
fn user_list_prints_a_table() {
    let script = Script::new(&[("200 OK", &users())]);
    script.keep(OLD);

    let outcome = rakitra(&["user", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "USERNAME  ROLE   ID\n\
             ana       owner  {ANA}\n\
             budi      owner  {BUDI}\n"
        )
    );
    let seen = script.seen();
    assert_eq!(lines(&seen), ["get /v1/users"]);
    assert!(signed_in_with(&seen[0]));
}

#[test]
fn user_list_with_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &users())]);

    let outcome = rakitra(&["--json", "user", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", users()));
    script.seen();
}

#[test]
fn user_list_cleans_names_and_shows_a_role_it_does_not_know() {
    let body = format!(r#"{{"users":[{}]}}"#, user(ANA, "ana\\u001b[2J", "auditor"));
    let script = Script::new(&[("200 OK", &body)]);

    let outcome = rakitra(&["user", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains('\u{1b}'), "{:?}", outcome.stdout);
    assert!(
        outcome.stdout.contains("ana\u{fffd}[2J   unknown"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

// --- root's emergency path -------------------------------------------------

#[test]
fn without_a_session_requests_go_unsigned_for_rakitrad_to_judge() {
    // Root on the socket: rakitrad knows the uid and lets these through.
    let script = Script::new(&[
        ("200 OK", &users()),
        ("200 OK", &users()),
        ("204 No Content", ""),
    ]);

    let list = rakitra(&["user", "list"], &script.context, None, None);
    let revoke = rakitra(
        &["user", "revoke-sessions", "budi"],
        &script.context,
        None,
        None,
    );

    assert_eq!(list.code, EXIT_OK, "{}", list.stderr);
    assert_eq!(revoke.code, EXIT_OK, "{}", revoke.stderr);
    let seen = script.seen();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|seen| !signed_in_with(seen)));
}

#[test]
fn an_operation_off_the_emergency_path_says_how_to_sign_in() {
    let script = Script::new(&[("401 Unauthorized", &error("unauthenticated"))]);

    let outcome = rakitra(
        &["user", "delete", "budi", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED, "{}", outcome.stderr);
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
fn the_first_owner_is_created_without_a_session() {
    let script = Script::new(&[("201 Created", &user(ANA, "ana", "owner"))]);
    let mut prompt = FakePrompt::lines(&["correct horse battery", "correct horse battery"]);

    let outcome = rakitra(
        &["user", "create", "ana"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Created user ana (owner).\n");
    assert_eq!(
        prompt.asked,
        [
            ("New password for ana: ".to_owned(), true),
            ("Repeat it: ".to_owned(), true)
        ]
    );
    let seen = script.seen();
    assert_eq!(lines(&seen), ["post /v1/users"]);
    assert!(!signed_in_with(&seen[0]));
    assert_eq!(
        seen[0].body,
        r#"{"username":"ana","password":"correct horse battery"}"#
    );
}

#[test]
fn a_second_owner_from_root_is_a_conflict() {
    let script = Script::new(&[("409 Conflict", &error("conflict"))]);

    let outcome = rakitra(
        &["user", "create", "budi"],
        &script.context,
        Some("correct horse battery\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("conflict said"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

// --- create ------------------------------------------------------------------

#[test]
fn user_create_reads_the_password_from_stdin_without_a_terminal() {
    let script = Script::new(&[("201 Created", &user(BUDI, "budi", "owner"))]);

    let outcome = rakitra(
        &["--no-input", "user", "create", "budi"],
        &script.context,
        Some("pass word with = and \"quotes\"\r\nnext line\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(
        seen[0].body,
        r#"{"username":"budi","password":"pass word with = and \"quotes\""}"#
    );
}

#[test]
fn user_create_with_json_prints_the_answer() {
    let created = user(BUDI, "budi", "owner");
    let script = Script::new(&[("201 Created", &created)]);

    let outcome = rakitra(
        &["--json", "user", "create", "budi"],
        &script.context,
        Some("correct horse battery\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{created}\n"));
    script.seen();
}

#[test]
fn passwords_that_differ_send_nothing() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&["correct horse battery", "correct horse batterY"]);

    let outcome = rakitra(
        &["user", "create", "ana"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("the two passwords differ"),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("correct"), "{}", outcome.stderr);
    assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
}

#[test]
fn ctrl_c_at_the_password_sends_nothing() {
    for asked in 0..2 {
        let (_dir, context) = nowhere();
        let mut prompt = FakePrompt::lines(&["correct horse battery"]);
        prompt.answers.truncate(asked);
        prompt.answers.push_back(Ok(Answer::Interrupted));

        let outcome = rakitra(
            &["user", "reset-password", "ana"],
            &context,
            None,
            Some(&mut prompt),
        );

        assert_eq!(
            outcome.code, EXIT_INTERRUPTED,
            "{asked}: {}",
            outcome.stderr
        );
        assert_eq!(prompt.asked.len(), asked + 1);
    }
}

#[test]
fn a_password_the_server_refuses_is_an_argument_error() {
    let script = Script::new(&[("422 Unprocessable Entity", &error("password_too_short"))]);

    let outcome = rakitra(
        &["user", "create", "ana"],
        &script.context,
        Some("short\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(!outcome.stderr.contains("short\n"), "{}", outcome.stderr);
    script.seen();
}

#[test]
fn reauth_sends_the_same_new_user_again() {
    let created = user(BUDI, "budi", "owner");
    let script = Script::new(&[
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
        ("201 Created", &created),
    ]);
    script.keep(OLD);
    let mut prompt = FakePrompt::lines(&["new one here!", "new one here!", "my own pw"]);

    let outcome = rakitra(
        &["user", "create", "budi"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        prompt.asked,
        [
            ("New password for budi: ".to_owned(), true),
            ("Repeat it: ".to_owned(), true),
            ("Password: ".to_owned(), true),
        ]
    );
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "post /v1/users",
            "post /v1/session/reauth",
            "post /v1/users"
        ]
    );
    assert_eq!(seen[0].body, seen[2].body);
    assert_eq!(seen[1].body, r#"{"password":"my own pw"}"#);
}

// --- delete ------------------------------------------------------------------

#[test]
fn user_delete_finds_the_user_by_name_and_deletes_it() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);
    let mut prompt = FakePrompt::lines(&["yes"]);

    let outcome = rakitra(
        &["user", "delete", "budi"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted user budi.\n");
    assert_eq!(
        prompt.asked,
        [(
            "Delete user budi, with their sessions? [y/N] ".to_owned(),
            false
        )]
    );
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/users".to_owned(),
            format!("delete /v1/users/{BUDI}")
        ]
    );
}

#[test]
fn user_delete_keeps_the_user_on_no() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&["n"]);

    let outcome = rakitra(
        &["user", "delete", "budi"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("nothing was deleted"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn user_delete_without_a_terminal_needs_yes() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["user", "delete", "budi"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("--yes"), "{}", outcome.stderr);
}

#[test]
fn user_delete_with_json_prints_nothing() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "user", "delete", "ana", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn the_last_owner_is_kept() {
    let script = Script::new(&[("200 OK", &users()), ("409 Conflict", &error("last_owner"))]);

    let outcome = rakitra(
        &["user", "delete", "ana", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("last_owner said"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

// --- reset-password ------------------------------------------------------------

#[test]
fn user_reset_password_sets_the_password_of_that_user() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);
    let mut prompt = FakePrompt::lines(&["a brand new one", "a brand new one"]);

    let outcome = rakitra(
        &["user", "reset-password", "ana"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Set a new password for ana; every session of theirs ended.\n"
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/users".to_owned(),
            format!("put /v1/users/{ANA}/password")
        ]
    );
    assert_eq!(seen[1].body, r#"{"password":"a brand new one"}"#);
}

#[test]
fn user_reset_password_with_json_prints_nothing() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "user", "reset-password", "ana"],
        &script.context,
        Some("a brand new one\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn user_reset_password_without_a_password_sends_nothing() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(
        &["--no-input", "user", "reset-password", "ana"],
        &context,
        Some(""),
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
}

// --- reset-second-factor -------------------------------------------------------

#[test]
fn user_reset_second_factor_asks_then_removes_it() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);
    let mut prompt = FakePrompt::lines(&["Y"]);

    let outcome = rakitra(
        &["user", "reset-second-factor", "budi"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Removed the second factor of budi; every session of theirs ended. \
         They can set it up again once signed in.\n"
    );
    assert_eq!(
        prompt.asked,
        [(
            "Remove the TOTP and recovery codes of budi? [y/N] ".to_owned(),
            false
        )]
    );
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/users".to_owned(),
            format!("delete /v1/users/{BUDI}/second-factor")
        ]
    );
}

#[test]
fn user_reset_second_factor_keeps_it_on_no() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&[""]);

    let outcome = rakitra(
        &["user", "reset-second-factor", "budi"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("nothing was deleted"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn user_reset_second_factor_with_json_prints_nothing() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "user", "reset-second-factor", "budi", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- revoke-sessions -----------------------------------------------------------

#[test]
fn user_revoke_sessions_ends_them_without_asking() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);
    let mut prompt = FakePrompt::default();

    let outcome = rakitra(
        &["user", "revoke-sessions", "budi"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Ended every session of budi.\n");
    assert_eq!(prompt.asked, NOT_ASKED);
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/users".to_owned(),
            format!("delete /v1/users/{BUDI}/sessions")
        ]
    );
}

#[test]
fn user_revoke_sessions_with_json_prints_nothing() {
    let script = Script::new(&[("200 OK", &users()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["--json", "user", "revoke-sessions", "budi"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- every command naming a user -------------------------------------------------

const EVERY_COMMAND: [&[&str]; 5] = [
    &["user", "create", "carla"],
    &["user", "delete", "carla", "--yes"],
    &["user", "reset-password", "carla"],
    &["user", "reset-second-factor", "carla", "--yes"],
    &["user", "revoke-sessions", "carla"],
];

#[test]
fn every_user_command_refuses_a_bad_or_reserved_username_before_anything() {
    for bad in ["Carla", "root", "rakitrad", "-carla", "a-", ""] {
        let (_dir, context) = nowhere();
        for args in EVERY_COMMAND {
            let mut args = args.to_vec();
            args[2] = bad;
            let mut prompt = FakePrompt::lines(&["pw pw pw pw pw", "pw pw pw pw pw"]);

            let outcome = rakitra(&args, &context, None, Some(&mut prompt));

            assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
            assert!(
                outcome.stderr.contains("USERNAME"),
                "{args:?}: {}",
                outcome.stderr
            );
            assert_eq!(prompt.asked, NOT_ASKED, "{args:?}");
        }
    }
}

#[test]
fn every_user_command_but_create_reports_a_user_that_is_not_there() {
    for args in &EVERY_COMMAND[1..] {
        let script = Script::new(&[("200 OK", &users())]);

        let outcome = rakitra(args, &script.context, Some("correct horse battery\n"), None);

        assert_eq!(outcome.code, EXIT_NOT_FOUND, "{args:?}: {}", outcome.stderr);
        assert!(
            outcome
                .stderr
                .contains("there is no user `carla`; see them with: rakitra user list"),
            "{args:?}: {}",
            outcome.stderr
        );
        assert_eq!(lines(&script.seen()), ["get /v1/users"], "{args:?}");
    }
}

#[test]
fn every_user_command_refuses_an_id_from_the_server_that_is_not_one() {
    let body = format!(r#"{{"users":[{}]}}"#, user("../sessions", "carla", "owner"));
    for args in &EVERY_COMMAND[1..] {
        let script = Script::new(&[("200 OK", &body)]);

        let outcome = rakitra(args, &script.context, Some("correct horse battery\n"), None);

        assert_eq!(outcome.code, EXIT_FAILURE, "{args:?}: {}", outcome.stderr);
        assert!(
            outcome.stderr.contains("an id that is not an id"),
            "{args:?}: {}",
            outcome.stderr
        );
        assert_eq!(lines(&script.seen()), ["get /v1/users"], "{args:?}");
    }
}

// --- a session kept here ---------------------------------------------------

#[test]
fn a_stale_session_tells_root_how_to_take_the_emergency_path() {
    // Root with an expired token of its own: signing in again may be
    // impossible, so the way without a session is named too.
    for args in [
        &["user", "list"][..],
        &["user", "create", "ana"],
        &["user", "revoke-sessions", "ana"],
    ] {
        let script = Script::new(&[("401 Unauthorized", &error("unauthenticated"))]);
        script.keep(OLD);

        let outcome = rakitra(args, &script.context, Some("a brand new one\n"), None);

        assert_eq!(outcome.code, EXIT_UNAUTHENTICATED, "{args:?}");
        assert!(
            outcome.stderr.ends_with(
                "; sign in with: rakitra login --remote local; or, as root on the server, \
                 sign out with rakitra logout --remote local to act without a session\n"
            ),
            "{args:?}: {}",
            outcome.stderr
        );
        script.seen();
    }
}

#[test]
fn without_a_session_a_refusal_names_no_logout() {
    let script = Script::new(&[("401 Unauthorized", &error("unauthenticated"))]);

    let outcome = rakitra(&["user", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert!(!outcome.stderr.contains("logout"), "{}", outcome.stderr);
    script.seen();
}

#[test]
fn a_change_to_another_user_keeps_the_session() {
    let script = Script::new(&[
        ("200 OK", &session_of(BUDI, "budi")),
        ("200 OK", &users()),
        ("204 No Content", ""),
    ]);
    script.keep(OLD);

    let outcome = rakitra(
        &["user", "revoke-sessions", "ana"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Ended every session of ana.\n");
    assert_eq!(script.kept().as_deref(), Some(OLD));
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/session".to_owned(),
            "get /v1/users".to_owned(),
            format!("delete /v1/users/{ANA}/sessions")
        ]
    );
    assert!(seen.iter().all(signed_in_with));
}

#[test]
fn a_change_to_your_own_account_signs_you_out_here() {
    // rakitrad ends every session of the user, the one kept here too.
    let own = |args: &[&str], stdout: &str| {
        let script = Script::new(&[
            ("200 OK", &session_of(ANA, "ana")),
            ("200 OK", &users()),
            ("204 No Content", ""),
        ]);
        script.keep(OLD);
        let outcome = rakitra(args, &script.context, Some("a brand new one\n"), None);

        assert_eq!(outcome.code, EXIT_OK, "{args:?}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, stdout, "{args:?}");
        assert_eq!(script.kept(), None, "{args:?}");
        script.seen();
    };
    let out = "That was your own account: you are signed out of local.\n";

    own(
        &["user", "delete", "ana", "--yes"],
        &format!("Deleted user ana.\n{out}"),
    );
    own(
        &["user", "reset-password", "ana"],
        &format!("Set a new password for ana; every session of theirs ended.\n{out}"),
    );
    own(
        &["user", "reset-second-factor", "ana", "--yes"],
        &format!(
            "Removed the second factor of ana; every session of theirs ended. They can set \
             it up again once signed in.\n{out}"
        ),
    );
    own(
        &["user", "revoke-sessions", "ana"],
        &format!("Ended every session of ana.\n{out}"),
    );
    own(&["--json", "user", "revoke-sessions", "ana"], "");
}

#[test]
fn a_token_that_cannot_be_forgotten_is_only_a_warning() {
    // The change is made on rakitrad: a busy config must not report it
    // as failed, or it would be tried again with a dead session.
    let script = Script::new(&[
        ("200 OK", &session_of(ANA, "ana")),
        ("200 OK", &users()),
        ("204 No Content", ""),
    ]);
    script.keep(OLD);
    let mut context = script.context.clone();
    context.config_wait = std::time::Duration::ZERO;
    let path = context.config.clone().unwrap();
    let held = crate::config::lock(&path, std::time::Duration::ZERO, false)
        .unwrap()
        .unwrap();

    let outcome = rakitra(&["user", "revoke-sessions", "ana"], &context, None, None);

    drop(held);
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Ended every session of ana.\n");
    assert!(
        outcome.stderr.contains(
            "warning: the change was made and ended your session, but its token is still \
             kept here: another rakitra is changing"
        ),
        "{}",
        outcome.stderr
    );
    assert!(
        outcome
            .stderr
            .contains("; drop it with: rakitra logout --remote local"),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.kept().as_deref(), Some(OLD));
    script.seen();
}

#[test]
fn user_create_sends_the_role_that_was_asked_for() {
    for role in ["owner", "member"] {
        let script = Script::new(&[("201 Created", &user(BUDI, "budi", role))]);

        let outcome = rakitra(
            &["--no-input", "user", "create", "budi", "--role", role],
            &script.context,
            Some("correct horse battery\n"),
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        let seen = script.seen();
        assert!(
            seen[0].body.contains(&format!(r#""role":"{role}""#)),
            "{}",
            seen[0].body
        );
    }
}
