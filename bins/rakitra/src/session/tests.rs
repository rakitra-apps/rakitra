use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rakitra_testkit::PrivateDir;
use secrecy::SecretString;

use super::*;
use crate::prompt::Prompt;
use crate::{EXIT_OK, EXIT_USAGE, run};

const TOKEN: &str = "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// What a prompt that was never used asked.
const NOT_ASKED: [(String, bool); 0] = [];
const OLD: &str = "rks1_ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

fn signed_in(username: &str, token: &str) -> String {
    format!(
        r#"{{"session":{{"id":"s1","user":{{"id":"u1","username":"{username}","role":"owner"}},"created_at_unix_ms":1,"last_seen_at_unix_ms":1,"expires_at_unix_ms":2,"sudo_until_unix_ms":null,"source":"socket:uid=1000","user_agent":null}},"token":{token},"csrf_token":null}}"#
    )
}

fn good() -> String {
    signed_in("ana", &format!("\"{TOKEN}\""))
}

fn error(code: &str) -> String {
    format!(r#"{{"error":{{"code":"{code}","message":"{code} said"}}}}"#)
}

/// One request as the fake rakitrad saw it.
#[derive(Debug)]
struct Seen {
    head: String,
    body: String,
}

/// A fake rakitrad that answers one request per connection with the next
/// of its replies, and returns what it was sent.
struct Script {
    dir: PrivateDir,
    context: Context,
    thread: JoinHandle<Vec<Seen>>,
}

impl Script {
    fn new(replies: &[(&str, &str)]) -> Self {
        let dir = rakitra_testkit::private_dir().unwrap();
        let socket = dir.path().join("api.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let answers: Vec<String> = replies
            .iter()
            .map(|(status, body)| {
                format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                )
            })
            .collect();
        let thread = thread::spawn(move || {
            let mut seen = Vec::new();
            for answer in answers {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut head = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        // The knock of `seen`: nothing more is coming.
                        return seen;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut stream = reader.into_inner();
                stream.write_all(answer.as_bytes()).unwrap();
                let _ = stream.read_to_end(&mut Vec::new());
                seen.push(Seen {
                    head: head.to_ascii_lowercase(),
                    body: String::from_utf8(body).unwrap(),
                });
            }
            seen
        });
        let config = dir
            .path()
            .join("config")
            .join("rakitra")
            .join("config.json");
        Self {
            context: Context {
                socket,
                config: Some(config),
                ssh: crate::Ssh::default(),
                config_wait: crate::CONFIG_WAIT,
            },
            dir,
            thread,
        }
    }

    fn config(&self) -> &Path {
        self.context.config.as_deref().unwrap()
    }

    /// The token kept for `local`, if any.
    fn kept(&self) -> Option<String> {
        config::load(self.config())
            .unwrap()
            .token(config::LOCAL)
            .map(|token| token.expose().to_owned())
    }

    fn keep(&self, token: &str) {
        let mut kept = Config::default();
        kept.set_token(
            config::LOCAL,
            Some(SessionToken::new(SecretString::from(token)).unwrap()),
        );
        config::save(self.config(), &kept).unwrap();
    }

    /// What was sent. A run that made fewer requests than there are
    /// replies is let go with an empty connection, rather than waited for.
    fn seen(self) -> Vec<Seen> {
        if !self.thread.is_finished() {
            let _ = UnixStream::connect(&self.context.socket);
        }
        self.thread.join().unwrap()
    }
}

/// A prompt that gives its answers in order and records its questions.
#[derive(Default)]
struct FakePrompt {
    answers: VecDeque<io::Result<Answer>>,
    asked: Vec<(String, bool)>,
}

impl FakePrompt {
    fn lines(lines: &[&str]) -> Self {
        Self {
            answers: lines
                .iter()
                .map(|line| Ok(Answer::Line((*line).to_owned())))
                .collect(),
            asked: Vec::new(),
        }
    }
}

impl Prompt for FakePrompt {
    fn ask(&mut self, label: &str, hidden: bool) -> io::Result<Answer> {
        self.asked.push((label.to_owned(), hidden));
        self.answers.pop_front().unwrap_or(Ok(Answer::End))
    }
}

struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
}

fn rakitra(
    args: &[&str],
    context: &Context,
    stdin: Option<&str>,
    prompt: Option<&mut FakePrompt>,
) -> Outcome {
    let mut input = stdin.map(|text| Cursor::new(text.as_bytes().to_vec()));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let io = Io {
        stdin: input.as_mut().map(|input| -> &mut dyn BufRead { input }),
        prompt: prompt.map(|prompt| -> &mut dyn Prompt { prompt }),
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let code = run(args.iter().map(OsString::from), context, io);
    Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

/// A context whose socket and config are both missing from a private dir.
fn nowhere() -> (PrivateDir, Context) {
    let dir = rakitra_testkit::private_dir().unwrap();
    let context = Context {
        socket: dir.path().join("absent.sock"),
        config: Some(dir.path().join("rakitra").join("config.json")),
        ssh: crate::Ssh::default(),
        config_wait: crate::CONFIG_WAIT,
    };
    (dir, context)
}

#[test]
fn login_with_piped_secrets_keeps_the_token() {
    let script = Script::new(&[("200 OK", &good())]);

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw word\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Signed in to local as ana.\n");
    assert_eq!(outcome.stderr, "");
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    let seen = script.seen();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].head.starts_with("post /v1/session http/1.1\r\n"),
        "{}",
        seen[0].head
    );
    assert!(!seen[0].head.contains("authorization"), "{}", seen[0].head);
    assert_eq!(
        seen[0].body,
        r#"{"username":"ana","password":"pw word","transport":"bearer"}"#
    );
}

#[test]
fn login_with_json_prints_the_answer_without_the_token() {
    let script = Script::new(&[("200 OK", &good())]);

    let outcome = rakitra(
        &["--json", "login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains(TOKEN), "{}", outcome.stdout);
    let printed: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(&good()).unwrap();
    expected.as_object_mut().unwrap().remove("token");
    assert_eq!(printed, expected);
    assert!(outcome.stdout.ends_with("}\n"));
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
}

#[test]
fn login_on_a_terminal_asks_everything_and_hides_the_secrets() {
    let script = Script::new(&[
        ("401 Unauthorized", &error("second_factor_required")),
        ("200 OK", &good()),
    ]);
    let mut prompt = FakePrompt::lines(&["ana", "pw", "123456"]);

    let outcome = rakitra(&["login"], &script.context, None, Some(&mut prompt));

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Signed in to local as ana.\n");
    assert_eq!(
        prompt.asked,
        [
            ("Username: ".to_owned(), false),
            ("Password: ".to_owned(), true),
            ("TOTP code or recovery code: ".to_owned(), true),
        ]
    );
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    let seen = script.seen();
    assert_eq!(
        seen[0].body,
        r#"{"username":"ana","password":"pw","transport":"bearer"}"#
    );
    assert_eq!(
        seen[1].body,
        r#"{"username":"ana","password":"pw","second_factor":{"totp":"123456"},"transport":"bearer"}"#
    );
}

#[test]
fn login_reads_a_recovery_code_from_stdin() {
    let script = Script::new(&[
        ("401 Unauthorized", &error("second_factor_required")),
        ("200 OK", &good()),
    ]);

    let outcome = rakitra(
        &["login", "--username", "ana", "--no-input"],
        &script.context,
        Some("pw\nABCD-EFGH-IJKL-MNOP\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(
        seen[1].body,
        r#"{"username":"ana","password":"pw","second_factor":{"recovery_code":"ABCD-EFGH-IJKL-MNOP"},"transport":"bearer"}"#
    );
}

#[test]
fn a_refused_sign_in_keeps_nothing() {
    let script = Script::new(&[("401 Unauthorized", &error("sign_in_failed"))]);

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert_eq!(outcome.stderr, "rakitra: sign_in_failed said\n");
    assert_eq!(outcome.stdout, "");
    assert!(!script.config().exists());
}

#[test]
fn a_refused_second_factor_keeps_nothing() {
    let script = Script::new(&[
        ("401 Unauthorized", &error("second_factor_required")),
        ("401 Unauthorized", &error("sign_in_failed")),
    ]);

    let outcome = rakitra(
        &["--json", "login", "--username", "ana"],
        &script.context,
        Some("pw\n000000\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_UNAUTHENTICATED);
    assert_eq!(
        outcome.stderr,
        "{\"error\":{\"code\":\"sign_in_failed\",\"message\":\"sign_in_failed said\"}}\n"
    );
    assert!(!script.config().exists());
}

#[test]
fn a_missing_second_factor_is_a_usage_error() {
    let script = Script::new(&[("401 Unauthorized", &error("second_factor_required"))]);

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "rakitra: the input ended before the answer\n"
    );
    assert!(!script.config().exists());
}

#[test]
fn login_replaces_the_token_it_had_and_ends_its_session() {
    let script = Script::new(&[("200 OK", &good()), ("204 No Content", "")]);
    script.keep(OLD);

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    let seen = script.seen();
    assert_eq!(seen.len(), 2);
    assert!(
        seen[0].head.starts_with("post /v1/session "),
        "{}",
        seen[0].head
    );
    assert!(!seen[0].head.contains("authorization"), "{}", seen[0].head);
    assert!(
        seen[1].head.starts_with("delete /v1/session "),
        "{}",
        seen[1].head
    );
    assert!(
        seen[1]
            .head
            .contains(&format!("authorization: bearer {}", OLD.to_lowercase())),
        "{}",
        seen[1].head
    );
}

#[test]
fn a_previous_session_that_had_already_ended_is_no_warning() {
    let script = Script::new(&[
        ("200 OK", &good()),
        ("401 Unauthorized", &error("unauthenticated")),
    ]);
    script.keep(OLD);

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.stdout, "Signed in to local as ana.\n");
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
}

#[test]
fn a_previous_session_that_could_not_be_ended_is_a_warning() {
    for json in [false, true] {
        let script = Script::new(&[
            ("200 OK", &good()),
            ("500 Internal Server Error", &error("internal")),
        ]);
        script.keep(OLD);
        let mut args = vec!["login", "--username", "ana"];
        if json {
            args.push("--json");
        }

        let outcome = rakitra(&args, &script.context, Some("pw\n"), None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        let warning = "warning: the previous session was not ended and may still be alive: ";
        if json {
            let body: serde_json::Value = serde_json::from_str(&outcome.stderr).unwrap();
            assert_eq!(body["error"]["code"], "internal");
            let message = body["error"]["message"].as_str().unwrap();
            assert!(message.starts_with(warning), "{message}");
        } else {
            assert!(
                outcome.stderr.starts_with(&format!("rakitra: {warning}")),
                "{}",
                outcome.stderr
            );
        }
        assert!(!outcome.stderr.contains(OLD) && !outcome.stderr.contains(TOKEN));
        assert!(!outcome.stdout.contains(TOKEN));
        assert_eq!(script.kept().as_deref(), Some(TOKEN));
    }
}

#[test]
fn a_username_from_the_server_cannot_steer_the_terminal() {
    let script = Script::new(&[(
        "200 OK",
        &signed_in("an\\u001b[2Ja", &format!("\"{TOKEN}\"")),
    )]);

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Signed in to local as an\u{fffd}[2Ja.\n");
}

#[test]
fn a_sign_in_without_a_usable_token_keeps_nothing() {
    for token in ["null", "\"rks1_short\""] {
        let script = Script::new(&[("200 OK", &signed_in("ana", token))]);

        let outcome = rakitra(
            &["login", "--username", "ana"],
            &script.context,
            Some("pw\n"),
            None,
        );

        assert_eq!(outcome.code, EXIT_FAILURE, "{token}");
        assert_eq!(
            outcome.stderr,
            "rakitra: rakitrad signed in without a session token this client can keep\n"
        );
        assert!(!script.config().exists());
    }
}

#[test]
fn an_answer_that_is_not_a_sign_in_keeps_nothing() {
    let script = Script::new(&[("200 OK", r#"{"token":"x"}"#)]);

    let outcome = rakitra(
        &["--json", "login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with("{\"error\":{\"code\":\"transport_failed\""),
        "{}",
        outcome.stderr
    );
    assert!(!script.config().exists());
}

#[test]
fn a_missing_username_is_a_usage_error() {
    let (_dir, context) = nowhere();
    let cases: [(&[&str], Option<&str>, bool, &str); 4] = [
        (
            &["login"],
            Some("pw\n"),
            false,
            "--username is required without a terminal",
        ),
        (
            &["login", "--no-input"],
            Some("pw\n"),
            false,
            "--username is required with --no-input",
        ),
        (
            &["login", "--no-input"],
            None,
            true,
            "--username is required with --no-input",
        ),
        (
            &["--json", "login"],
            None,
            false,
            "--username is required without a terminal",
        ),
    ];
    for (args, stdin, terminal, message) in cases {
        let mut prompt = FakePrompt::lines(&["ana", "pw"]);

        let outcome = rakitra(args, &context, stdin, terminal.then_some(&mut prompt));

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}");
        assert!(
            outcome.stderr.contains(message),
            "{args:?}: {}",
            outcome.stderr
        );
        assert_eq!(prompt.asked, NOT_ASKED, "{args:?}");
    }
}

#[test]
fn no_input_reads_the_password_from_stdin_even_on_a_terminal() {
    let script = Script::new(&[("200 OK", &good())]);
    let mut prompt = FakePrompt::lines(&["wrong"]);

    let outcome = rakitra(
        &["--no-input", "login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(prompt.asked, NOT_ASKED);
    assert!(script.seen()[0].body.contains(r#""password":"pw""#));
}

#[test]
fn no_input_on_a_terminal_cannot_read_a_password() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["--no-input", "login", "--username", "ana"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "rakitra: the password is read from stdin with --no-input, and stdin is a terminal\n"
    );
    assert_eq!(prompt.asked, NOT_ASKED);
}

#[test]
fn an_empty_stdin_is_a_usage_error() {
    let (_dir, context) = nowhere();
    let outcome = rakitra(&["login", "--username", "ana"], &context, Some(""), None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "rakitra: the input ended before the answer\n"
    );
}

#[test]
fn ctrl_c_at_a_prompt_stops_the_login() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt {
        answers: VecDeque::from([Ok(Answer::Interrupted)]),
        asked: Vec::new(),
    };

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_INTERRUPTED);
    assert_eq!(outcome.stderr, "rakitra: interrupted\n");
    assert_eq!(outcome.stdout, "");
}

#[test]
fn a_prompt_that_fails_is_a_usage_error() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt {
        answers: VecDeque::from([Err(io::Error::other("gone"))]),
        asked: Vec::new(),
    };

    let outcome = rakitra(&["--json", "login"], &context, None, Some(&mut prompt));

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "{\"error\":{\"code\":\"invalid_argument\",\"message\":\"cannot read the answer: gone\"}}\n"
    );
}

#[test]
fn a_broken_config_fails_before_the_password_is_asked() {
    let (dir, context) = nowhere();
    let path = context.config.clone().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"{}").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let mut prompt = FakePrompt::lines(&["ana", "pw"]);

    let outcome = rakitra(&["--json", "login"], &context, None, Some(&mut prompt));

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with("{\"error\":{\"code\":\"config_invalid\""),
        "{}",
        outcome.stderr
    );
    assert_eq!(prompt.asked, NOT_ASKED);
    drop(dir);
}

#[test]
fn without_a_config_path_nothing_is_asked() {
    let (_dir, mut context) = nowhere();
    context.config = None;
    let mut prompt = FakePrompt::lines(&["ana", "pw"]);
    for args in [&["login"][..], &["logout"][..]] {
        let outcome = rakitra(args, &context, None, Some(&mut prompt));

        assert_eq!(outcome.code, EXIT_FAILURE);
        assert_eq!(
            outcome.stderr,
            "rakitra: cannot tell where the config file goes: set HOME or XDG_CONFIG_HOME\n"
        );
    }
    assert_eq!(prompt.asked, NOT_ASKED);
}

#[test]
fn a_remote_that_is_not_listed_is_a_usage_error() {
    let (_dir, context) = nowhere();
    for args in [
        &["--remote", "prod", "login"][..],
        &["logout", "--remote", "prod"][..],
        &["--remote", "prod", "version"][..],
    ] {
        let outcome = rakitra(args, &context, Some("pw\n"), None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}");
        assert_eq!(
            outcome.stderr,
            "rakitra: --remote: there is no remote `prod`; see them with: rakitra remote list\n"
        );
    }
    let outcome = rakitra(&["--remote", "Local", "version"], &context, None, None);
    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: --remote: a remote name has"),
        "{}",
        outcome.stderr
    );
    let outcome = rakitra(&["--remote", "local", "logout"], &context, None, None);
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
}

/// A config directory the user cannot write to; `None` for root, who can.
fn read_only(script: &Script) -> Option<PathBuf> {
    let dir = script.config().parent().unwrap().to_path_buf();
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();
    (rakitra_testkit::own_uid().unwrap() != 0).then_some(dir)
}

#[test]
fn a_token_that_cannot_be_saved_fails_the_login() {
    let script = Script::new(&[("200 OK", &good())]);
    let Some(dir) = read_only(&script) else {
        return;
    };

    let outcome = rakitra(
        &["login", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.starts_with(&format!(
            "rakitra: cannot write {}",
            script.config().display()
        )),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains(TOKEN));
    assert!(!script.config().exists());
}

#[test]
fn six_digits_are_a_totp_code_and_anything_else_a_recovery_code() {
    let padded = format!("123 456{}", " ".repeat(20));
    let cases = [
        ("123456", "totp", "123456"),
        ("000000", "totp", "000000"),
        ("123 456", "totp", "123456"),
        ("123456 \t", "totp", "123456"),
        (" 123456", "totp", "123456"),
        ("1\u{a0}2 3 4 5 6", "totp", "123456"),
        (&padded, "totp", "123456"),
        ("12345", "recovery_code", "12345"),
        ("1234567", "recovery_code", "1234567"),
        ("12345a", "recovery_code", "12345a"),
        (" 12345", "recovery_code", " 12345"),
        ("123 4567", "recovery_code", "123 4567"),
        ("12345 a", "recovery_code", "12345 a"),
        ("１２３４５６", "recovery_code", "１２３４５６"),
        ("٠١٢٣٤٥", "recovery_code", "٠١٢٣٤٥"),
        (
            "ABCD-EFGH-IJKL-MNOP",
            "recovery_code",
            "ABCD-EFGH-IJKL-MNOP",
        ),
        ("", "recovery_code", ""),
    ];
    for (code, kind, sent) in cases {
        let value = serde_json::to_value(second_factor(code)).unwrap();
        assert_eq!(value, serde_json::json!({ kind: sent }), "{code:?}");
    }
}

#[test]
fn logout_without_a_session_says_so() {
    let (_dir, context) = nowhere();

    let text = rakitra(&["logout"], &context, None, None);
    let json = rakitra(&["logout", "--json"], &context, None, None);

    assert_eq!(
        (text.code, text.stdout.as_str()),
        (EXIT_OK, "Not signed in to local.\n")
    );
    assert_eq!((json.code, json.stdout.as_str()), (EXIT_OK, ""));
    assert_eq!(json.stderr, "");
}

#[test]
fn logout_ends_the_session_and_forgets_the_token() {
    for (status, body) in [
        ("204 No Content", ""),
        ("401 Unauthorized", &*error("unauthorized")),
    ] {
        let script = Script::new(&[(status, body)]);
        script.keep(TOKEN);

        let outcome = rakitra(&["logout"], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{status}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, "Signed out of local.\n");
        assert_eq!(outcome.stderr, "");
        assert_eq!(script.kept(), None);
        let seen = script.seen();
        assert!(
            seen[0].head.starts_with("delete /v1/session http/1.1\r\n"),
            "{}",
            seen[0].head
        );
        assert!(
            seen[0]
                .head
                .contains(&format!("\r\nauthorization: bearer {TOKEN}\r\n")),
            "{}",
            seen[0].head
        );
    }
}

#[test]
fn logout_with_json_prints_nothing() {
    let script = Script::new(&[("204 No Content", "")]);
    script.keep(TOKEN);

    let outcome = rakitra(&["--json", "logout"], &script.context, None, None);

    assert_eq!((outcome.code, outcome.stdout.as_str()), (EXIT_OK, ""));
    assert_eq!(script.kept(), None);
}

#[test]
fn logout_forgets_the_token_even_when_rakitrad_is_unreachable() {
    let (dir, context) = nowhere();
    let path = context.config.clone().unwrap();
    let mut kept = Config::default();
    kept.set_token(
        config::LOCAL,
        Some(SessionToken::new(SecretString::from(TOKEN)).unwrap()),
    );
    config::save(&path, &kept).unwrap();

    let outcome = rakitra(&["logout"], &context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.starts_with(
            "rakitra: signed out here, but rakitrad did not end the session, which may still be alive: "
        ),
        "{}",
        outcome.stderr
    );
    assert!(config::load(&path).unwrap().token(config::LOCAL).is_none());
    drop(dir);
}

#[test]
fn logout_keeps_the_code_of_a_refusal() {
    let script = Script::new(&[("403 Forbidden", &error("forbidden"))]);
    script.keep(TOKEN);

    let outcome = rakitra(&["--json", "logout"], &script.context, None, None);

    assert_eq!(outcome.code, crate::EXIT_FORBIDDEN);
    assert_eq!(
        outcome.stderr,
        "{\"error\":{\"code\":\"forbidden\",\"message\":\"signed out here, but rakitrad did not end the session, which may still be alive: forbidden said\"}}\n"
    );
    assert_eq!(script.kept(), None);
}

#[test]
fn a_logout_that_cannot_be_saved_fails() {
    let script = Script::new(&[("204 No Content", "")]);
    script.keep(TOKEN);
    let Some(dir) = read_only(&script) else {
        return;
    };

    let outcome = rakitra(&["logout"], &script.context, None, None);

    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.starts_with("rakitra: cannot write "),
        "{}",
        outcome.stderr
    );
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
    drop(script.dir);
}

#[test]
fn a_terminal_without_stderr_cannot_ask_for_a_password() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["login", "--username", "ana"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "rakitra: the password cannot be asked without a terminal on stderr; pipe it to stdin\n"
    );
}

/// An `ssh` that reads the head of a request and answers `reply` (a
/// status line), or does `script` instead.
fn fake_ssh(script: &str) -> crate::Ssh {
    crate::Ssh {
        program: OsString::from("/bin/sh"),
        args: vec![OsString::from("-c"), OsString::from(script)],
        grace: std::time::Duration::from_secs(30),
        batch: false,
    }
}

fn answering(status: &str, body: &str) -> crate::Ssh {
    fake_ssh(&format!(
        "while IFS= read -r l; do [ ${{#l}} -le 1 ] && break; done; \
         printf 'HTTP/1.1 {status}\\r\\ncontent-type: application/json\\r\\ncontent-length: {}\\r\\n\\r\\n%s' '{body}'; \
         exec cat >/dev/null",
        body.len()
    ))
}

/// Writes a config with `prod` (signed in) and `staging`, `prod` the
/// default.
fn two_remotes(context: &Context) {
    let mut config = Config::default();
    for (name, address) in [
        ("prod", "ssh://prod.example"),
        ("staging", "ssh://ana@staging.example:2222"),
    ] {
        let Ok(crate::remote::Address::Ssh(ssh)) = address.parse() else {
            panic!("{address}");
        };
        config.add(name.parse().unwrap(), ssh);
    }
    config.set_token(
        "prod",
        Some(SessionToken::new(SecretString::from(TOKEN)).unwrap()),
    );
    config.set_current("prod".parse().unwrap());
    config::save(context.config.as_deref().unwrap(), &config).unwrap();
}

fn load_config(context: &Context) -> Config {
    config::load(context.config.as_deref().unwrap()).unwrap()
}

#[test]
fn remote_list_shows_local_first_and_marks_the_default() {
    let (_dir, context) = nowhere();
    two_remotes(&context);

    let outcome = rakitra(&["remote", "list"], &context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "  NAME     ADDRESS                         SIGNED IN\n\
         \x20 local    local                           no\n\
         * prod     ssh://prod.example              yes\n\
         \x20 staging  ssh://ana@staging.example:2222  no\n"
    );
}

#[test]
fn remote_list_with_json_names_the_default() {
    let (_dir, context) = nowhere();
    two_remotes(&context);

    let outcome = rakitra(&["--json", "remote", "list"], &context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        concat!(
            r#"{"current":"prod","remotes":["#,
            r#"{"name":"local","address":"local","signed_in":false},"#,
            r#"{"name":"prod","address":"ssh://prod.example","signed_in":true},"#,
            r#"{"name":"staging","address":"ssh://ana@staging.example:2222","signed_in":false}]}"#,
            "\n"
        )
    );
}

#[test]
fn remote_list_without_a_config_is_local_alone() {
    let (_dir, context) = nowhere();
    let homeless = Context {
        config: None,
        ..context.clone()
    };

    for context in [&context, &homeless] {
        let outcome = rakitra(&["remote", "list"], context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(
            outcome.stdout,
            "  NAME   ADDRESS  SIGNED IN\n* local  local    no\n"
        );
    }
}

#[test]
fn remote_use_makes_a_remote_the_default() {
    let (_dir, context) = nowhere();
    two_remotes(&context);

    let outcome = rakitra(&["remote", "use", "staging"], &context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "The default remote is now staging.\n");
    assert_eq!(load_config(&context).current().as_str(), "staging");

    let outcome = rakitra(&["--json", "remote", "use", "local"], &context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(load_config(&context).current().is_local());
}

#[test]
fn remote_use_of_a_remote_that_is_not_listed_is_a_usage_error() {
    let (_dir, context) = nowhere();
    two_remotes(&context);

    for (name, message) in [
        (
            "dev",
            "rakitra: there is no remote `dev`; see them with: rakitra remote list\n",
        ),
        ("-x", ""),
        ("Prod", "rakitra: a remote name has"),
    ] {
        let outcome = rakitra(&["remote", "use", "--", name], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{name}");
        assert!(outcome.stderr.starts_with(message), "{}", outcome.stderr);
        assert_eq!(load_config(&context).current().as_str(), "prod");
    }
}

#[test]
fn remote_remove_ends_the_session_then_forgets_the_remote() {
    let (_dir, mut context) = nowhere();
    two_remotes(&context);
    context.ssh = answering("204 No Content", "");

    let outcome = rakitra(&["remote", "remove", "prod"], &context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Removed prod.\n");
    let config = load_config(&context);
    assert!(config.remote("prod").is_none());
    assert!(config.current().is_local());
    assert!(config.remote("staging").is_some());
}

#[test]
fn remote_remove_of_a_remote_without_a_session_reaches_nothing() {
    let (_dir, mut context) = nowhere();
    two_remotes(&context);
    context.ssh = fake_ssh("exit 255");

    let outcome = rakitra(
        &["--json", "remote", "remove", "staging"],
        &context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(load_config(&context).remote("staging").is_none());
}

#[test]
fn remote_remove_of_a_session_that_had_ended_is_no_failure() {
    let (_dir, mut context) = nowhere();
    two_remotes(&context);
    context.ssh = answering("401 Unauthorized", &error("unauthenticated"));

    let outcome = rakitra(&["remote", "remove", "prod"], &context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(load_config(&context).remote("prod").is_none());
}

#[test]
fn remote_remove_forgets_the_remote_even_when_its_session_was_not_ended() {
    let (_dir, mut context) = nowhere();
    two_remotes(&context);
    context.ssh = fake_ssh("exit 255");

    let outcome = rakitra(&["remote", "remove", "prod"], &context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.starts_with(
            "rakitra: removed prod here, but rakitrad did not end its session, which may still be alive: ssh failed (exit status: 255)"
        ),
        "{}",
        outcome.stderr
    );
    assert!(load_config(&context).remote("prod").is_none());
}

#[test]
fn remote_remove_keeps_local_and_what_is_not_listed() {
    let (_dir, context) = nowhere();
    two_remotes(&context);

    for (name, message) in [
        (
            "local",
            "rakitra: `local` cannot be removed; sign out of it with: rakitra logout --remote local\n",
        ),
        (
            "dev",
            "rakitra: there is no remote `dev`; see them with: rakitra remote list\n",
        ),
    ] {
        let outcome = rakitra(&["remote", "remove", name], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{name}");
        assert_eq!(outcome.stderr, message);
    }
    assert_eq!(load_config(&context).remotes().len(), 3);
}

#[test]
fn remote_use_and_remove_need_a_place_for_the_config() {
    let (_dir, context) = nowhere();
    let homeless = Context {
        config: None,
        ..context
    };

    for args in [["remote", "use", "local"], ["remote", "remove", "prod"]] {
        let outcome = rakitra(&args, &homeless, None, None);

        assert_eq!(outcome.code, EXIT_FAILURE, "{args:?}");
        assert!(
            outcome.stderr.starts_with("rakitra: "),
            "{}",
            outcome.stderr
        );
    }
}

#[test]
fn login_at_an_address_that_cannot_be_a_remote_is_a_usage_error() {
    let (_dir, context) = nowhere();
    two_remotes(&context);

    for (args, message) in [
        (
            &["--remote", "prod", "login", "ssh://prod.example"][..],
            "rakitra: give an address or --remote, not both\n",
        ),
        (
            &["login", "local", "--as", "home"][..],
            "rakitra: --as names an ssh:// remote; `local` keeps its name\n",
        ),
        (
            &["login", "ssh://10.0.0.1"][..],
            "rakitra: this address needs a name for the remote: add --as <name>\n",
        ),
        (
            &["login", "ssh://prod.example", "--as", "local"][..],
            "rakitra: `local` is this machine's socket; give the remote another name with --as\n",
        ),
        (
            &["login", "ssh://prod.example", "--as", "Prod"][..],
            "rakitra: --as: a remote name has",
        ),
        (
            &["login", "ssh://other.example", "--as", "prod"][..],
            "rakitra: the remote `prod` is at ssh://prod.example; remove it first with `rakitra remote remove prod`, or give this one another name with --as\n",
        ),
        (&["login", "https://prod.example"][..], "rakitra: "),
        (&["login", "--as", "prod"][..], ""),
    ] {
        let outcome = rakitra(args, &context, Some("pw\n"), None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(
            outcome.stderr.starts_with(message),
            "{args:?}: {}",
            outcome.stderr
        );
    }
    assert_eq!(load_config(&context).remotes().len(), 3);
}

#[test]
fn login_at_local_signs_in_to_the_socket() {
    let script = Script::new(&[("200 OK", &good())]);

    let outcome = rakitra(
        &["login", "local", "--username", "ana"],
        &script.context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Signed in to local as ana.\n");
    assert_eq!(script.kept().as_deref(), Some(TOKEN));
}

#[test]
fn login_again_at_the_same_address_replaces_the_token() {
    let (_dir, mut context) = nowhere();
    two_remotes(&context);
    context.ssh = answering("200 OK", &good());

    let outcome = rakitra(
        &[
            "login",
            "ssh://prod.example",
            "--as",
            "prod",
            "--username",
            "ana",
        ],
        &context,
        Some("pw\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Signed in to prod as ana.\n");
    let config = load_config(&context);
    assert_eq!(config.remotes().len(), 3);
    assert!(config.token("prod").is_some());
}

#[test]
fn version_at_local_does_not_need_the_config() {
    let (_dir, context) = nowhere();
    let path = context.config.as_deref().unwrap();
    config::save(path, &Config::default()).unwrap();
    fs::write(path, "not a config").unwrap();

    let local = rakitra(&["--remote", "local", "version"], &context, None, None);
    let default = rakitra(&["version"], &context, None, None);

    assert_eq!(local.code, EXIT_FAILURE);
    assert!(
        local.stderr.starts_with("rakitra: cannot connect"),
        "{}",
        local.stderr
    );
    assert_eq!(default.code, EXIT_FAILURE);
    assert!(
        default.stderr.contains("it is not a config"),
        "{}",
        default.stderr
    );
}

#[test]
fn a_run_that_changes_the_config_gives_up_on_another() {
    let (_dir, mut context) = nowhere();
    two_remotes(&context);
    context.ssh = fake_ssh("exit 255");
    context.config_wait = Duration::ZERO;
    let path = context.config.clone().unwrap();
    let held = config::lock(&path, Duration::ZERO, true).unwrap().unwrap();

    for args in [
        &["login", "--username", "ana"][..],
        &["logout"][..],
        &["remote", "use", "local"][..],
        &["remote", "remove", "staging"][..],
    ] {
        let outcome = rakitra(args, &context, Some("pw\n"), None);

        assert_eq!(outcome.code, EXIT_FAILURE, "{args:?}");
        assert_eq!(
            outcome.stderr,
            format!(
                "rakitra: another rakitra is changing {}; try again when it is done\n",
                path.display()
            ),
            "{args:?}"
        );
    }
    let outcome = rakitra(&["--json", "logout"], &context, None, None);
    assert!(
        outcome
            .stderr
            .starts_with(r#"{"error":{"code":"config_busy","#),
        "{}",
        outcome.stderr
    );
    assert_eq!(load_config(&context).remotes().len(), 3);

    drop(held);
    context.config_wait = crate::CONFIG_WAIT;
    let outcome = rakitra(&["remote", "use", "local"], &context, None, None);
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
}
