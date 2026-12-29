//! Runs `rakitra-budget` against a real helper process (its own
//! `serve-helper` fixture) and against processes that misbehave.

#[cfg(test)]
mod support {
    use std::io::{self, Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Output};

    /// The budget tool, which is also the helper fixture.
    pub(crate) const TOOL: &str = env!("CARGO_BIN_EXE_rakitra-budget");

    /// A budget no debug build of the fixture can exceed.
    pub(crate) const ROOMY: &str = "1000000";

    /// How long the tool waits for the fixture to be ready, and for each
    /// exchange of the load. The fixture starts in milliseconds, but under
    /// `just check` coverage instruments it while every other test runs:
    /// 3 seconds was too short for rakitrad to start and for the proxy to
    /// apply 1 MiB route tables. Still bounded, so a hang fails; the tests
    /// of a fixture that is never ready set their own short patience.
    pub(crate) const PATIENCE_MS: &str = "30000";

    /// What one run printed and how it exited.
    pub(crate) struct Run {
        pub(crate) code: Option<i32>,
        pub(crate) stdout: String,
        pub(crate) stderr: String,
    }

    pub(crate) fn run(args: &[&str]) -> Run {
        let Output {
            status,
            stdout,
            stderr,
        } = Command::new(TOOL).args(args).output().unwrap();
        Run {
            code: status.code(),
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
        }
    }

    /// The fixture's size as the tool reports it: KiB, rounded up.
    pub(crate) fn fixture_kib() -> u64 {
        std::fs::metadata(TOOL).unwrap().len().div_ceil(1024)
    }

    /// A stand-in for the helper's socket: it reads each request whole and
    /// answers with `reply`, which may be empty.
    pub(crate) fn fake_helper(reply: &'static [u8]) -> tempfile::TempDir {
        fake_ipc("helper.sock", reply)
    }

    /// A stand-in for the proxy's control socket, like [`fake_helper`].
    pub(crate) fn fake_proxy(reply: &'static [u8]) -> tempfile::TempDir {
        fake_ipc("proxy.sock", reply)
    }

    fn fake_ipc(socket: &str, reply: &'static [u8]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join(socket)).unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let mut prefix = [0; 4];
                // A client that gives up early is no concern of the fake.
                let _ = stream.read_exact(&mut prefix).and_then(|()| {
                    io::copy(
                        &mut (&stream).take(u64::from(u32::from_be_bytes(prefix))),
                        &mut io::sink(),
                    )
                });
                let _ = stream.write_all(reply);
            }
        });
        dir
    }

    /// A stand-in for rakitrad's socket: it reads each request's head and
    /// answers with `reply`, which may be empty.
    pub(crate) fn fake_rakitrad(reply: &'static [u8]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("api.sock")).unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let mut head = Vec::new();
                let mut byte = [0; 1];
                // A client that gives up early is no concern of the fake.
                while !head.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).is_ok() {
                    head.push(byte[0]);
                }
                let _ = stream.write_all(reply);
            }
        });
        dir
    }

    /// Measures a process that only claims to be rakitrad, against `fake`.
    pub(crate) fn run_against_rakitrad(fake: &tempfile::TempDir) -> Run {
        run(&[
            "rakitrad",
            "--patience-ms",
            PATIENCE_MS,
            "--socket-dir",
            fake.path().to_str().unwrap(),
            "/bin/sh",
            "-c",
            "echo 'rakitrad listening' >&2; exec tail -f /dev/null",
        ])
    }

    /// Measures a process that only claims to be rakitra-proxy, against
    /// `fake`.
    pub(crate) fn run_against_proxy(fake: &tempfile::TempDir) -> Run {
        run(&[
            "proxy",
            "--patience-ms",
            PATIENCE_MS,
            "--socket-dir",
            fake.path().to_str().unwrap(),
            "/bin/sh",
            "-c",
            "echo 'rakitra-proxy listening' >&2; exec tail -f /dev/null",
        ])
    }

    /// One frame holding `body` as the proxy's answer, kept for the whole run
    /// as the fake needs.
    pub(crate) fn proxy_answer(body: &str) -> &'static [u8] {
        let payload =
            format!(r#"{{"v":21,"id":"0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8c","body":{body}}}"#);
        let mut frame = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(payload.as_bytes());
        frame.leak()
    }

    /// Measures a process that only claims to be ready, against `fake`.
    pub(crate) fn run_against(fake: &tempfile::TempDir) -> Run {
        run(&[
            "helper",
            "--patience-ms",
            PATIENCE_MS,
            "--socket-dir",
            fake.path().to_str().unwrap(),
            "/bin/sh",
            "-c",
            "echo 'rakitra-helper listening' >&2; exec tail -f /dev/null",
        ])
    }

    /// The counts of the report's `load:` line.
    pub(crate) fn load<const N: usize>(report: &str) -> [u64; N] {
        let line = report
            .lines()
            .find_map(|line| line.strip_prefix("load: "))
            .unwrap();
        let numbers: Vec<u64> = line
            .split([' ', ','])
            .filter_map(|word| word.parse().ok())
            .collect();
        numbers.try_into().unwrap()
    }
}

use support::{
    PATIENCE_MS, ROOMY, TOOL, fake_helper, fake_proxy, fake_rakitrad, fixture_kib, load,
    proxy_answer, run, run_against, run_against_proxy, run_against_rakitrad,
};

#[test]
fn real_helper_within_a_roomy_budget_passes() {
    let result = run(&[
        "helper",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        ROOMY,
        TOOL,
        "serve-helper",
    ]);

    assert_eq!(result.code, Some(0), "{}{}", result.stdout, result.stderr);
    assert!(
        result.stdout.ends_with("within budget\n"),
        "{}",
        result.stdout
    );
    // 8 clients send 10 bad requests and then 990 pings each; some of
    // either kind may be closed over the connection cap.
    let [answered, rejected, refused] = load(&result.stdout);
    assert_eq!(answered + rejected + refused, 8 * 1000, "{}", result.stdout);
    assert!(answered > 0 && answered <= 8 * 990, "{}", result.stdout);
    assert!(rejected > 0 && rejected <= 8 * 10, "{}", result.stdout);
    assert!(answered + refused >= 8 * 990, "{}", result.stdout);
    assert!(rejected + refused >= 8 * 10, "{}", result.stdout);
}

#[test]
fn default_budgets_are_three_and_two_mib() {
    // A debug build of the fixture is far larger than 2.5 MiB.
    let result = run(&["helper", "--patience-ms", PATIENCE_MS, TOOL, "serve-helper"]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains(&format!(
            "over budget: binary size {} KiB > 2560 KiB",
            fixture_kib()
        )),
        "{}",
        result.stdout
    );
    let rss = result
        .stdout
        .lines()
        .find(|line| line.trim_start().starts_with("idle RSS"))
        .unwrap();
    assert!(rss.ends_with(" 3072"), "{rss}");
}

#[test]
fn size_exactly_at_the_budget_passes_and_one_kib_less_fails() {
    let at = fixture_kib().to_string();
    let below = (fixture_kib() - 1).to_string();

    let pass = run(&[
        "helper",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        &at,
        TOOL,
        "serve-helper",
    ]);
    let fail = run(&[
        "helper",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        &below,
        TOOL,
        "serve-helper",
    ]);

    assert_eq!(pass.code, Some(0), "{}", pass.stdout);
    assert_eq!(fail.code, Some(1), "{}", fail.stdout);
    assert!(
        fail.stdout.contains(&format!(
            "over budget: binary size {at} KiB > {below} KiB\n"
        )),
        "{}",
        fail.stdout
    );
}

#[test]
fn rss_over_the_budget_fails_with_both_figures() {
    let result = run(&[
        "helper",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        "1",
        "--max-size-kib",
        ROOMY,
        TOOL,
        "serve-helper",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    let verdict = result.stdout.lines().last().unwrap();
    assert!(verdict.starts_with("over budget: idle RSS "), "{verdict}");
    assert!(verdict.contains(" KiB > 1 KiB; peak RSS "), "{verdict}");
    assert!(!verdict.contains("binary size"), "{verdict}");
}

#[test]
fn process_that_exits_before_it_is_ready_fails_with_its_log() {
    let result = run(&[
        "helper",
        "/bin/sh",
        "-c",
        "echo booting >&2; echo boom >&2; exit 3",
    ]);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: the measured process exited before it was ready; its log:\nbooting\nboom\n\n"
    );
}

#[test]
fn process_that_never_gets_ready_fails_after_the_patience() {
    let result = run(&[
        "helper",
        "--patience-ms",
        "200",
        "/bin/sh",
        "-c",
        "exec tail -f /dev/null",
    ]);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: the measured process was not ready after 200ms\n"
    );
}

#[test]
fn process_that_is_ready_without_a_socket_fails() {
    let result = run(&[
        "helper",
        "/bin/sh",
        "-c",
        "echo 'rakitra-helper listening' >&2; exec tail -f /dev/null",
    ]);

    assert_eq!(result.code, Some(1));
    assert!(
        result
            .stdout
            .starts_with("measurement failed: connecting to ")
            && result
                .stdout
                .ends_with("helper.sock: No such file or directory (os error 2)\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn helper_that_closes_without_answering_fails() {
    for (reply, what) in [
        (&b""[..], "nothing"),
        (&b"\0\0\0\x05ab"[..], "a cut-off frame"),
    ] {
        let fake = fake_helper(reply);

        let result = run_against(&fake);

        assert_eq!(result.code, Some(1), "{what}");
        assert_eq!(
            result.stdout, "measurement failed: the helper answered none of the requests\n",
            "{what}"
        );
    }
}

#[test]
fn helper_that_answers_garbage_fails() {
    for (reply, error) in [
        (&b"\0\0\0\0"[..], "ipc frame is empty"),
        (&b"\0\0\0\x01x"[..], "ipc message is not a json object"),
    ] {
        let fake = fake_helper(reply);

        let result = run_against(&fake);

        assert_eq!(result.code, Some(1), "{error}");
        assert!(
            result.stdout.starts_with(&format!(
                "measurement failed: unexpected answer from the helper: {error}"
            )),
            "{}",
            result.stdout
        );
    }
}

#[test]
fn measured_process_is_stopped_when_the_tool_ends() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    // `exec` keeps the shell's pid, so the file names the process to stop.
    let script = format!(
        "echo $$ > {}; echo 'rakitra-helper listening' >&2; exec tail -f /dev/null",
        pid_file.display()
    );

    let result = run(&["helper", "/bin/sh", "-c", &script]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(
        !std::path::Path::new(&format!("/proc/{}", pid.trim())).exists(),
        "process {} is still running",
        pid.trim()
    );
}

#[test]
fn missing_program_fails() {
    let result = run(&["helper", "/nonexistent/rakitra-helper"]);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: reading /nonexistent/rakitra-helper: No such file or directory (os error 2)\n"
    );
}

#[test]
fn program_that_cannot_be_started_fails() {
    // Exists, but is a directory.
    let result = run(&["helper", "/"]);

    assert_eq!(result.code, Some(1));
    assert!(
        result
            .stdout
            .starts_with("measurement failed: starting /: "),
        "{}",
        result.stdout
    );
}

#[test]
fn usage_errors_exit_with_status_2() {
    for args in [
        &[][..],
        &["helper"][..],
        &["helper", "--max-rss-kib", "0", TOOL][..],
        &["helper", "--max-size-kib", "x", TOOL][..],
        &["helper", "--patience-ms", "-1", TOOL][..],
        &["measure"][..],
    ] {
        let result = run(args);
        assert_eq!(result.code, Some(2), "{args:?}: {}", result.stderr);
        assert!(result.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn help_shows_the_default_budgets_and_succeeds() {
    let result = run(&["helper", "--help"]);

    assert_eq!(result.code, Some(0));
    assert!(
        result.stdout.contains("[default: 3072]"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("[default: 2560]"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("[default: 10000]"),
        "{}",
        result.stdout
    );
}

#[test]
fn serve_helper_runs_the_helper_code() {
    let result = run(&["serve-helper", "--version"]);

    assert_eq!(result.code, Some(0));
    assert_eq!(
        result.stdout,
        format!("rakitra-helper {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn real_rakitrad_within_a_roomy_budget_passes() {
    let result = run(&[
        "rakitrad",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        ROOMY,
        TOOL,
        "serve-rakitrad",
    ]);

    assert_eq!(result.code, Some(0), "{}{}", result.stdout, result.stderr);
    assert!(
        result
            .stdout
            .starts_with("rakitrad            used  budget (KiB)\n")
    );
    assert!(
        result
            .stdout
            .contains(&format!("  binary size {:>8} {ROOMY:>7}\n", fixture_kib())),
        "{}",
        result.stdout
    );
    // 16 clients send 250 requests each; every tenth is for a missing path.
    let [answered, missing, closed] = load(&result.stdout);
    assert_eq!(answered + missing + closed, 16 * 250, "{}", result.stdout);
    assert!(answered > 0 && answered <= 16 * 225, "{}", result.stdout);
    assert!(missing > 0 && missing <= 16 * 25, "{}", result.stdout);
    assert!(
        result.stdout.ends_with("within budget\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn rakitrad_over_its_size_budget_fails() {
    let below = (fixture_kib() - 1).to_string();

    let result = run(&[
        "rakitrad",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        &below,
        TOOL,
        "serve-rakitrad",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.ends_with(&format!(
            "over budget: binary size {} KiB > {below} KiB\n",
            fixture_kib()
        )),
        "{}",
        result.stdout
    );
}

#[test]
fn rakitrad_default_budgets_are_30_and_20_mib() {
    let result = run(&["rakitrad", "--help"]);

    assert_eq!(result.code, Some(0));
    assert!(
        result.stdout.contains("[default: 30720]"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("[default: 20480]"),
        "{}",
        result.stdout
    );

    // A debug build of the fixture is far larger than 20 MiB.
    let result = run(&[
        "rakitrad",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        TOOL,
        "serve-rakitrad",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.ends_with(&format!(
            "over budget: binary size {} KiB > 20480 KiB\n",
            fixture_kib()
        )),
        "{}",
        result.stdout
    );
}

#[test]
fn rakitrad_that_closes_without_answering_fails() {
    let fake = fake_rakitrad(b"");

    let result = run_against_rakitrad(&fake);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: the API answered none of the requests\n"
    );
}

#[test]
fn rakitrad_that_answers_an_unexpected_status_fails() {
    let fake = fake_rakitrad(b"HTTP/1.1 500 Internal Server Error\r\n\r\n");

    let result = run_against_rakitrad(&fake);

    assert_eq!(result.code, Some(1));
    assert!(
        result
            .stdout
            .starts_with("measurement failed: unexpected answer from the API: status 500 for "),
        "{}",
        result.stdout
    );
}

#[test]
fn rakitrad_that_answers_garbage_counts_as_closed() {
    for reply in [&b"garbage"[..], b"HTTP/1.1 2", b"\xff\xfe\r\n"] {
        let fake = fake_rakitrad(reply);

        let result = run_against_rakitrad(&fake);

        assert_eq!(
            result.stdout, "measurement failed: the API answered none of the requests\n",
            "{reply:?}"
        );
    }
}

#[test]
fn missing_rakitrad_program_fails() {
    let result = run(&["rakitrad", "/nonexistent/rakitrad"]);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: reading /nonexistent/rakitrad: No such file or directory (os error 2)\n"
    );
}

#[test]
fn rakitrad_that_exits_before_it_is_ready_fails_with_its_log() {
    let result = run(&["rakitrad", "/bin/sh", "-c", "echo boom >&2; exit 3"]);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: the measured process exited before it was ready; its log:\nboom\n\n"
    );
}

#[test]
fn rakitrad_that_is_ready_without_a_socket_fails() {
    let result = run(&[
        "rakitrad",
        "/bin/sh",
        "-c",
        "echo 'rakitrad listening' >&2; exec tail -f /dev/null",
    ]);

    assert_eq!(result.code, Some(1));
    assert!(
        result
            .stdout
            .starts_with("measurement failed: connecting to ")
            && result
                .stdout
                .ends_with("api.sock: No such file or directory (os error 2)\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn serve_rakitrad_runs_the_rakitrad_code() {
    let result = run(&["serve-rakitrad", "--version"]);

    assert_eq!(result.code, Some(0));
    assert_eq!(
        result.stdout,
        format!("rakitrad {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn serve_proxy_runs_the_proxy_code() {
    let result = run(&["serve-proxy", "--version"]);

    assert_eq!(result.code, Some(0));
    assert_eq!(
        result.stdout,
        format!("rakitra-proxy {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn real_proxy_within_a_roomy_budget_passes() {
    let result = run(&[
        "proxy",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        ROOMY,
        TOOL,
        "serve-proxy",
    ]);

    assert_eq!(result.code, Some(0), "{}{}", result.stdout, result.stderr);
    assert!(
        result
            .stdout
            .starts_with("rakitra-proxy       used  budget (KiB)\n"),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains(&format!("  binary size {:>8} {ROOMY:>7}\n", fixture_kib())),
        "{}",
        result.stdout
    );
    // 4 clients send 24 requests each, one at a time: of each 8, one the
    // proxy refuses, 3 tables and 4 status requests. The proxy has no
    // connection cap, so none is closed. Then one more table routes to the
    // fake app, and 32 visitors send 64 requests and 16 WebSocket messages
    // each, once plain and once over TLS. There are 4 certificates for each
    // visitor and one for the app, and a visitor opens a connection for
    // each of its 4 and two to the app. Last, 32 visitors open 2 requests
    // at once over HTTP/2, 12 times.
    assert_eq!(
        load::<9>(&result.stdout),
        [
            4 * 9 + 1,
            4 * 12,
            4 * 3,
            0,
            2 * 32 * 64,
            2 * 32 * 16,
            32 * 4 + 1,
            32 * 6,
            32 * 2 * 12
        ],
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.ends_with("within budget\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn proxy_default_budgets_are_15_and_6_mib() {
    let result = run(&["proxy", "--help"]);

    assert_eq!(result.code, Some(0));
    assert!(
        result.stdout.contains("[default: 15360]"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("[default: 6144]"),
        "{}",
        result.stdout
    );

    // A debug build of the fixture is far larger than 6 MiB.
    let result = run(&[
        "proxy",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        TOOL,
        "serve-proxy",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.ends_with(&format!(
            "over budget: binary size {} KiB > 6144 KiB\n",
            fixture_kib()
        )),
        "{}",
        result.stdout
    );
}

#[test]
fn proxy_that_answers_the_wrong_thing_fails() {
    for (reply, detail) in [
        (proxy_answer(r#""failed""#), "Failed"),
        (
            proxy_answer(r#"{"applied":{"revision":1,"changed":false}}"#),
            "Applied { revision: 1, changed: false }",
        ),
        (
            proxy_answer(r#"{"status":{"revision":null,"routes":0}}"#),
            "Status { revision: None, routes: 0 }",
        ),
    ] {
        let fake = fake_proxy(reply);

        let result = run_against_proxy(&fake);

        assert_eq!(result.code, Some(1), "{detail}");
        assert_eq!(
            result.stdout,
            format!("measurement failed: unexpected answer from the proxy: {detail}\n"),
        );
    }
}

#[test]
fn proxy_that_refuses_or_closes_fails_as_unanswered() {
    for reply in [
        &b""[..],
        &b"\0\0\0\x05ab"[..],
        &b"\0\0\0\x25{\"v\":21,\"rejected\":\"invalid_message\"}"[..],
    ] {
        let fake = fake_proxy(reply);

        let result = run_against_proxy(&fake);

        assert_eq!(result.code, Some(1), "{reply:?}");
        assert_eq!(
            result.stdout, "measurement failed: the proxy answered none of the requests\n",
            "{reply:?}"
        );
    }
}

#[test]
fn proxy_that_answers_garbage_fails() {
    let fake = fake_proxy(b"\0\0\0\x01x");

    let result = run_against_proxy(&fake);

    assert_eq!(result.code, Some(1));
    assert!(
        result.stdout.starts_with(
            "measurement failed: unexpected answer from the proxy: ipc message is not a json object"
        ),
        "{}",
        result.stdout
    );
}

#[test]
fn missing_proxy_program_fails() {
    let result = run(&["proxy", "/nonexistent/rakitra-proxy"]);

    assert_eq!(result.code, Some(1));
    assert_eq!(
        result.stdout,
        "measurement failed: reading /nonexistent/rakitra-proxy: No such file or directory (os error 2)\n"
    );
}

#[test]
fn real_agent_answers_every_ping_within_a_roomy_budget() {
    let result = run(&[
        "agent",
        "--patience-ms",
        PATIENCE_MS,
        "--max-rss-kib",
        ROOMY,
        "--max-size-kib",
        ROOMY,
        TOOL,
        "serve-rakitrad",
    ]);

    assert_eq!(result.code, Some(0), "{}{}", result.stdout, result.stderr);
    assert!(
        result
            .stdout
            .starts_with("rakitrad agent      used  budget (KiB)\n"),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains("load: 2000 pings answered with a pong\n"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.ends_with("within budget\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn agent_without_credentials_fails_before_it_is_ready() {
    let empty = tempfile::tempdir().unwrap();
    let result = run(&[
        "agent",
        "--patience-ms",
        PATIENCE_MS,
        "--socket-dir",
        empty.path().to_str().unwrap(),
        TOOL,
        "serve-rakitrad",
    ]);

    assert_eq!(result.code, Some(1), "{}{}", result.stdout, result.stderr);
    assert!(
        result.stdout.starts_with("measurement failed: "),
        "{}",
        result.stdout
    );
}

#[test]
fn agent_that_starts_but_never_dials_fails_after_the_patience() {
    let result = run(&[
        "agent",
        "--patience-ms",
        "300",
        "/bin/sh",
        "-c",
        "echo 'rakitrad agent started' >&2; exec tail -f /dev/null",
    ]);

    assert_eq!(result.code, Some(1), "{}{}", result.stdout, result.stderr);
    assert!(
        result.stdout.starts_with("measurement failed: "),
        "{}",
        result.stdout
    );
}

#[test]
fn proxy_that_is_ready_without_saying_where_visitors_go_fails() {
    let socket = tempfile::tempdir().unwrap();
    let result = run(&[
        "proxy",
        "--patience-ms",
        "2000",
        "--socket-dir",
        socket.path().to_str().unwrap(),
        "/bin/sh",
        "-c",
        "echo 'rakitra-proxy listening' >&2; exec tail -f /dev/null",
    ]);

    assert_eq!(result.code, Some(1), "{}{}", result.stdout, result.stderr);
    assert!(
        result.stdout.starts_with("measurement failed: "),
        "{}",
        result.stdout
    );
}

#[test]
fn agent_whose_state_directory_cannot_be_made_fails() {
    let result = run(&[
        "agent",
        "--patience-ms",
        "2000",
        "--socket-dir",
        "/proc/no-such-parent/state",
        "/bin/sh",
        "-c",
        "exit 0",
    ]);

    assert_eq!(result.code, Some(1), "{}{}", result.stdout, result.stderr);
    assert!(
        result.stdout.contains("creating the state directory"),
        "{}",
        result.stdout
    );
}

#[test]
fn agent_that_dials_without_speaking_tls_fails_the_handshake() {
    // $4 is the state directory the tool passes after `--role agent --agent-state-dir`.
    let script = r#"echo 'rakitrad agent started' >&2
port=$(cut -d: -f2 "$4/main")
exec 3<>/dev/tcp/127.0.0.1/$port
echo 'not tls' >&3
exec 3>&-
exec tail -f /dev/null"#;
    let result = run(&[
        "agent",
        "--patience-ms",
        "5000",
        "/bin/bash",
        "-c",
        script,
        "bash",
    ]);

    assert_eq!(result.code, Some(1), "{}{}", result.stdout, result.stderr);
    assert!(
        result.stdout.starts_with("measurement failed: "),
        "{}",
        result.stdout
    );
}
