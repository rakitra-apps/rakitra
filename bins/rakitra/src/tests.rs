use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixListener;
use std::thread::{self, JoinHandle};

use rakitra_testkit::PrivateDir;

use super::*;

const VERSION_BODY: &str = r#"{"version":"0.1.0","api":1,"ipc":3,"schema":7}"#;

/// A fake rakitrad that answers one request with `status` and `body`, and
/// returns the request line.
struct Server {
    _dir: PrivateDir,
    context: Context,
    thread: JoinHandle<String>,
}

impl Server {
    fn answer(status: &str, body: &str) -> Self {
        let dir = rakitra_testkit::private_dir().unwrap();
        let socket = dir.path().join("api.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let thread = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut line = String::new();
            while line != "\r\n" {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            let mut stream = reader.into_inner();
            stream.write_all(answer.as_bytes()).unwrap();
            let _ = stream.read_to_end(&mut Vec::new());
            first
        });
        Self {
            _dir: dir,
            context: Context {
                socket,
                config: None,
                ssh: crate::Ssh::default(),
                config_wait: crate::CONFIG_WAIT,
                bridge_input: None,
                log_reopen: crate::LOG_REOPEN,
                stdout_check: crate::STDOUT_CHECK,
                tls: crate::Tls::default(),
                api_token: None,
            },
            thread,
        }
    }

    fn request_line(self) -> String {
        self.thread.join().unwrap()
    }
}

/// What one run printed, and its exit code.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
}

/// Runs with no stdin and no terminal, writing to `stdout` and `stderr`.
fn run_io(args: &[&str], context: &Context, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    let io = Io {
        stdin: None,
        prompt: None,
        stdout,
        stdout_terminal: false,
        stderr,
        stdout_gone: &|| false,
    };
    run(args.iter().map(OsString::from), context, io)
}

fn rakitra(args: &[&str], context: &Context) -> Outcome {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_io(args, context, &mut stdout, &mut stderr);
    Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

fn missing_socket() -> (PrivateDir, Context) {
    let dir = rakitra_testkit::private_dir().unwrap();
    let socket = dir.path().join("absent.sock");
    (
        dir,
        Context {
            socket,
            config: None,
            ssh: crate::Ssh::default(),
            config_wait: crate::CONFIG_WAIT,
            bridge_input: None,
            log_reopen: crate::LOG_REOPEN,
            stdout_check: crate::STDOUT_CHECK,
            tls: crate::Tls::default(),
            api_token: None,
        },
    )
}

#[test]
fn version_shows_what_rakitrad_reports() {
    let server = Server::answer("200 OK", VERSION_BODY);

    let outcome = rakitra(&["version"], &server.context);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "version  0.1.0\napi      v1\nipc      3\nschema   7\n"
    );
    assert_eq!(outcome.stderr, "");
    assert_eq!(server.request_line(), "GET /v1/version HTTP/1.1\r\n");
}

#[test]
fn version_with_json_prints_the_answer_as_sent() {
    let body = r#"{"schema":7,"later":{"a":1},"version":"0.1.0","api":1,"ipc":3}"#;
    for args in [["--json", "version"], ["version", "--json"]] {
        let server = Server::answer("200 OK", body);

        let outcome = rakitra(&args, &server.context);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout, format!("{body}\n"));
    }
}

#[test]
fn text_from_the_server_cannot_steer_the_terminal() {
    let body = r#"{"version":"0.1.0\u001b[2J\u202e","api":1,"ipc":3,"schema":7}"#;
    let server = Server::answer("200 OK", body);

    let outcome = rakitra(&["version"], &server.context);

    assert_eq!(outcome.code, EXIT_OK);
    assert!(
        outcome
            .stdout
            .starts_with("version  0.1.0\u{fffd}[2J\u{fffd}\n"),
        "{:?}",
        outcome.stdout
    );
}

#[test]
fn an_answer_that_is_not_version_info_fails() {
    let server = Server::answer("200 OK", r#"{"version":1}"#);

    let outcome = rakitra(&["version"], &server.context);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: the answer of rakitrad is not what this client expects: "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn an_error_answer_maps_to_its_exit_code() {
    let cases = [
        ("400 Bad Request", "bad_request", EXIT_USAGE),
        ("401 Unauthorized", "unauthenticated", EXIT_UNAUTHENTICATED),
        ("403 Forbidden", "forbidden", EXIT_FORBIDDEN),
        ("404 Not Found", "not_found", EXIT_NOT_FOUND),
        ("409 Conflict", "conflict", EXIT_FAILURE),
        ("500 Internal Server Error", "internal", EXIT_FAILURE),
    ];
    for (status, code, exit) in cases {
        let body = format!(r#"{{"error":{{"code":"{code}","message":"said {code}"}}}}"#);
        let server = Server::answer(status, &body);

        let outcome = rakitra(&["version"], &server.context);

        assert_eq!(outcome.code, exit, "{status}");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("rakitra: said {code}\n"));
    }
}

#[test]
fn an_error_with_json_goes_to_stderr_as_an_error_body() {
    let body = r#"{"error":{"code":"not_found","message":"no such thing"}}"#;
    let server = Server::answer("404 Not Found", body);

    let outcome = rakitra(&["--json", "version"], &server.context);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, format!("{body}\n"));
}

#[test]
fn an_error_code_this_build_does_not_know_is_reported_as_unknown() {
    let body = r#"{"error":{"code":"from_later","message":"m"}}"#;
    let server = Server::answer("418 I'm a teapot", body);

    let outcome = rakitra(&["--json", "version"], &server.context);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(
        outcome.stderr,
        "{\"error\":{\"code\":\"unknown\",\"message\":\"m\"}}\n"
    );
}

#[test]
fn a_json_error_escapes_what_could_steer_a_terminal() {
    let body = "{\"error\":{\"code\":\"conflict\",\"message\":\"a\u{7f}b\u{9b}c\u{202e}d\"}}";
    let server = Server::answer("409 Conflict", body);

    let outcome = rakitra(&["--json", "version"], &server.context);

    assert_eq!(
        outcome.stderr,
        "{\"error\":{\"code\":\"conflict\",\"message\":\"a\\u007fb\\u009bc\\u202ed\"}}\n"
    );
}

#[test]
fn an_error_message_from_the_server_is_sanitized() {
    let body = r#"{"error":{"code":"conflict","message":"a\u001b]0;x\u0007b\nc"}}"#;
    let server = Server::answer("409 Conflict", body);

    let outcome = rakitra(&["version"], &server.context);

    assert_eq!(outcome.stderr, "rakitra: a\u{fffd}]0;x\u{fffd}b\u{fffd}c\n");
}

#[test]
fn a_missing_socket_is_a_transport_failure() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&["version"], &context);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: cannot connect to rakitrad: "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn bridge_without_a_socket_fails_on_stderr_and_writes_nothing_to_stdout() {
    let (_dir, mut context) = missing_socket();
    context.bridge_input = Some(b"GET / HTTP/1.1\r\n\r\n".to_vec());

    let outcome = rakitra(&["bridge"], &context);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: cannot connect to rakitrad: "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn bridge_passes_on_what_rakitrad_sends_until_it_closes() {
    // Not an HTTP answer: `version` would fail on it, the bridge does not
    // read it.
    let dir = rakitra_testkit::private_dir().unwrap();
    let socket = dir.path().join("api.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // A bridge that sends nothing fails the test instead of holding it.
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut head = [0; 18];
        stream.read_exact(&mut head).unwrap();
        stream.write_all(b"not http").unwrap();
        head
    });
    let context = Context {
        socket,
        config: None,
        ssh: crate::Ssh::default(),
        config_wait: crate::CONFIG_WAIT,
        bridge_input: Some(b"GET / HTTP/1.1\r\n\r\n".to_vec()),
        log_reopen: crate::LOG_REOPEN,
        stdout_check: crate::STDOUT_CHECK,
        tls: crate::Tls::default(),
        api_token: None,
    };

    let outcome = rakitra(&["bridge"], &context);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "not http");
    assert_eq!(outcome.stderr, "");
    assert_eq!(&server.join().unwrap(), b"GET / HTTP/1.1\r\n\r\n");
}

#[test]
fn bridge_takes_no_socket_path() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&["bridge", "/tmp/elsewhere.sock"], &context);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn a_missing_socket_with_json_has_the_cli_code() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&["version", "--json"], &context);

    assert_eq!(outcome.code, EXIT_FAILURE);
    let body: serde_json::Value = serde_json::from_str(&outcome.stderr).unwrap();
    assert_eq!(body["error"]["code"], "transport_failed");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("cannot connect to rakitrad: ")
    );
}

#[test]
fn no_arguments_is_a_usage_error_with_the_help() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&[], &context);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.contains("Usage: rakitra"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn an_unknown_subcommand_is_a_usage_error() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&["nope"], &context);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(
        outcome
            .stderr
            .starts_with("error: unrecognized subcommand 'nope'"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn a_usage_error_with_json_is_an_error_body() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&["--json", "nope"], &context);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "{\"error\":{\"code\":\"invalid_argument\",\"message\":\"unrecognized subcommand 'nope'\"}}\n"
    );
}

#[test]
fn json_after_a_double_dash_is_not_the_flag() {
    let (_dir, context) = missing_socket();

    let outcome = rakitra(&["version", "--", "--json"], &context);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.starts_with("error: "), "{}", outcome.stderr);
}

#[test]
fn help_and_version_go_to_stdout() {
    let (_dir, context) = missing_socket();

    let help = rakitra(&["--help"], &context);
    let version = rakitra(&["--version"], &context);

    assert_eq!(help.code, EXIT_OK);
    assert!(help.stdout.contains("Usage: rakitra"), "{}", help.stdout);
    assert_eq!(help.stderr, "");
    assert_eq!(version.code, EXIT_OK);
    assert_eq!(
        version.stdout,
        format!("rakitra {}\n", env!("CARGO_PKG_VERSION"))
    );
}

/// A reader that has gone away.
struct Closed;

impl Write for Closed {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn output_that_cannot_be_written_fails() {
    let server = Server::answer("200 OK", VERSION_BODY);

    let code = run_io(&["version"], &server.context, &mut Closed, &mut Vec::new());

    assert_eq!(code, EXIT_FAILURE);
}

#[test]
fn help_that_cannot_be_written_fails() {
    let (_dir, context) = missing_socket();

    let code = run_io(&["--help"], &context, &mut Closed, &mut Vec::new());

    assert_eq!(code, EXIT_FAILURE);
}

#[test]
fn an_error_that_cannot_be_written_keeps_its_exit_code() {
    let (_dir, context) = missing_socket();

    let code = run_io(&["version"], &context, &mut Vec::new(), &mut Closed);

    assert_eq!(code, EXIT_FAILURE);
}

#[test]
fn exit_codes_follow_the_status() {
    let cases = [
        (400, EXIT_USAGE),
        (401, EXIT_UNAUTHENTICATED),
        (402, EXIT_FAILURE),
        (403, EXIT_FORBIDDEN),
        (404, EXIT_NOT_FOUND),
        (405, EXIT_FAILURE),
        (409, EXIT_FAILURE),
        (412, EXIT_FAILURE),
        (413, EXIT_USAGE),
        (414, EXIT_FAILURE),
        (421, EXIT_FAILURE),
        (422, EXIT_USAGE),
        (423, EXIT_FAILURE),
        (429, EXIT_FAILURE),
        (500, EXIT_FAILURE),
        (503, EXIT_FAILURE),
        (0, EXIT_FAILURE),
        (u16::MAX, EXIT_FAILURE),
    ];
    for (status, exit) in cases {
        assert_eq!(exit_code(status), exit, "{status}");
    }
}

#[test]
fn the_exit_codes_are_the_documented_numbers() {
    assert_eq!(
        [
            EXIT_OK,
            EXIT_FAILURE,
            EXIT_USAGE,
            EXIT_UNAUTHENTICATED,
            EXIT_FORBIDDEN,
            EXIT_NOT_FOUND,
            EXIT_INTERRUPTED
        ],
        [0, 1, 2, 3, 4, 5, 130]
    );
}

#[test]
fn sanitize_replaces_controls_and_bidi_marks() {
    let cases = [
        ("plain", "plain"),
        ("", ""),
        ("ünïcödé 名前 🚀", "ünïcödé 名前 🚀"),
        ("a\tb", "a\u{fffd}b"),
        ("a\r\nb", "a\u{fffd}\u{fffd}b"),
        ("\u{0}\u{1b}\u{7f}", "\u{fffd}\u{fffd}\u{fffd}"),
        ("\u{80}\u{9b}\u{9f}", "\u{fffd}\u{fffd}\u{fffd}"),
        ("\u{061c}\u{200e}\u{200f}", "\u{fffd}\u{fffd}\u{fffd}"),
        (
            "\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}",
            "\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
        ),
        (
            "\u{2066}\u{2067}\u{2068}\u{2069}",
            "\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
        ),
        // The neighbours of the ranges stay.
        (
            "\u{200d}\u{2029}\u{202f}\u{2065}\u{206a}",
            "\u{200d}\u{2029}\u{202f}\u{2065}\u{206a}",
        ),
        ("\u{a0}~", "\u{a0}~"),
    ];
    for (text, shown) in cases {
        assert_eq!(sanitize(text), shown, "{text:?}");
    }
}

#[test]
fn the_default_context_is_the_server_socket() {
    assert_eq!(
        Context::default().socket,
        PathBuf::from("/run/rakitra/rakitrad/api.sock")
    );
}

/// `rakitra` with `input` as stdin, a terminal or not as `ttys` say, and
/// a config path that has no file yet; also returns what was asked.
fn attached(args: &[&str], ttys: Ttys, input: &[u8]) -> (Outcome, String) {
    let dir = rakitra_testkit::private_dir().unwrap();
    let context = Context {
        socket: dir.path().join("absent.sock"),
        config: Some(dir.path().join("config.json")),
        ssh: crate::Ssh::default(),
        config_wait: crate::CONFIG_WAIT,
        bridge_input: None,
        log_reopen: crate::LOG_REOPEN,
        stdout_check: crate::STDOUT_CHECK,
        tls: crate::Tls::default(),
        api_token: None,
    };
    attached_to(args, &context, ttys, input)
}

/// As [`attached`], reaching rakitrad at `context`.
fn attached_to(args: &[&str], context: &Context, ttys: Ttys, input: &[u8]) -> (Outcome, String) {
    let dir = rakitra_testkit::private_dir().unwrap();
    // Not a terminal: a hidden question cannot be made quiet on it.
    let tty = std::fs::File::open(dir.path()).unwrap();
    let mut asked = Vec::new();
    let mut terminal = Terminal::new(input, tty, &mut asked);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_attached(
        args.iter().map(OsString::from),
        context,
        ttys,
        &mut terminal,
        &mut stdout,
        &mut stderr,
        &|| false,
    );
    drop(terminal);
    let outcome = Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    };
    (outcome, String::from_utf8(asked).unwrap())
}

#[test]
fn a_terminal_on_stdin_and_stderr_asks_on_it() {
    let ttys = Ttys {
        stdin: true,
        stdout: false,
        stderr: true,
    };

    let (outcome, asked) = attached(&["login"], ttys, b"ana\npw\n");

    // The username was read from the terminal; the password needed it
    // quiet, which a directory cannot be.
    assert_eq!(asked, "Username: Password: ");
    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: cannot read the answer: "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn a_terminal_on_stdin_alone_asks_nothing_and_reads_nothing() {
    let ttys = Ttys {
        stdin: true,
        stdout: false,
        stderr: false,
    };

    let (outcome, asked) = attached(&["login", "--username", "ana"], ttys, b"pw\n");

    assert_eq!(asked, "");
    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(
        outcome.stderr,
        "rakitra: the password cannot be asked without a terminal on stderr; pipe it to stdin\n"
    );
}

#[test]
fn a_piped_stdin_is_read_as_lines() {
    for stderr in [false, true] {
        let ttys = Ttys {
            stdin: false,
            stdout: false,
            stderr,
        };

        let (outcome, asked) = attached(&["login", "--username", "ana"], ttys, b"pw\n");

        // The password was read from the pipe and sent: rakitrad is absent.
        assert_eq!(asked, "");
        assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
        assert!(
            outcome
                .stderr
                .starts_with("rakitra: cannot connect to rakitrad: "),
            "{}",
            outcome.stderr
        );
    }
}

#[test]
fn a_terminal_on_stdout_gets_a_value_cleaned_and_a_pipe_gets_it_exactly() {
    let listings = r#"{"apps":[{"id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03","name":"web","project_id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01","project_name":"shop","environment_id":"01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02","environment_name":"prod"}]}"#;
    let value = r#"{"name":"KEY","value":"a\u001b"}"#;
    for (stdin, stdout, printed) in [
        (false, false, "a\u{1b}"),
        (true, false, "a\u{1b}"),
        (false, true, "a\u{fffd}\n"),
        (true, true, "a\u{fffd}\n"),
    ] {
        let script = crate::testing::Script::new(&[("200 OK", listings), ("200 OK", value)]);
        let ttys = Ttys {
            stdin,
            stdout,
            stderr: false,
        };

        let (outcome, _) = attached_to(&["env", "get", "web", "KEY"], &script.context, ttys, b"");

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout, printed, "stdin {stdin}, stdout {stdout}");
        script.seen();
    }
}

#[test]
fn a_failure_without_a_message_is_still_reported() {
    let failure = Failure {
        exit: EXIT_FAILURE,
        code: "internal".to_owned(),
        message: String::new(),
    };
    let mut human = Vec::new();
    report(&failure, false, &mut human);
    let mut json = Vec::new();
    report(&failure, true, &mut json);

    assert_eq!(String::from_utf8(human).unwrap(), "rakitra: \n");
    assert_eq!(
        String::from_utf8(json).unwrap(),
        "{\"error\":{\"code\":\"internal\",\"message\":\"\"}}\n"
    );
}

#[test]
fn a_command_whose_stdout_was_closed_says_nothing() {
    let failure = Failure {
        exit: EXIT_FAILURE,
        code: STDOUT_CLOSED.to_owned(),
        message: "stdout was closed".to_owned(),
    };
    for json in [false, true] {
        let mut stderr = Vec::new();
        report(&failure, json, &mut stderr);
        assert_eq!(String::from_utf8(stderr).unwrap(), "");
    }
}

#[test]
fn a_pipe_whose_reader_is_closed_is_gone_and_one_still_read_is_not() {
    let (reader, writer) = std::io::pipe().unwrap();

    assert!(!reader_gone(&writer));
    drop(reader);
    assert!(reader_gone(&writer));
}

#[test]
fn a_file_is_never_gone() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let file = std::fs::File::create(dir.path().join("out")).unwrap();

    assert!(!reader_gone(&file));
}
