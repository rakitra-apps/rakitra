use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, Cursor};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rakitra_testkit::PrivateDir;
use rustix::termios::LocalModes;

use super::*;
use crate::config::{self, Config};
use crate::remote::RemoteName;
use crate::{EXIT_NOT_FOUND, EXIT_OK, Io, run};

const VERSION_BODY: &str = r#"{"version":"0.1.0","api":1,"ipc":3,"schema":7}"#;
const TOKEN: &str = "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn reply(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A fake `ssh`: a script run by `/bin/sh`, so nothing is executed from
/// a file that was just written. It keeps its arguments, its pid and the
/// request line, reads the head of the request, answers, and then does
/// `after`.
struct FakeSsh {
    dir: PrivateDir,
    context: Context,
}

impl FakeSsh {
    fn new(answer: &str, after: &str) -> Self {
        let dir = rakitra_testkit::private_dir().unwrap();
        let path = dir.path();
        fs::write(path.join("answer"), answer).unwrap();
        let script = format!(
            r#"d='{dir}'
printf '%s\n' "$@" > "$d/args"
echo $$ > "$d/pid"
first=
while IFS= read -r line; do
  [ -z "$first" ] && first="$line" && printf '%s\n' "$line" > "$d/request"
  [ ${{#line}} -le 1 ] && break
done
cat "$d/answer"
{after}
"#,
            dir = path.display()
        );
        fs::write(path.join("ssh.sh"), script).unwrap();
        let context = Context {
            socket: path.join("absent.sock"),
            config: Some(path.join("config").join("rakitra").join("config.json")),
            ssh: Ssh {
                program: OsString::from("/bin/sh"),
                args: vec![path.join("ssh.sh").into_os_string()],
                grace: Duration::from_secs(30),
                batch: false,
            },
            config_wait: crate::CONFIG_WAIT,
            bridge_input: None,
            log_reopen: crate::LOG_REOPEN,
            stdout_check: crate::STDOUT_CHECK,
            tls: crate::Tls::default(),
            api_token: None,
        };
        Self { dir, context }
    }

    /// With `prod` at `address` in the config, signed in or not.
    fn with_prod(self, address: &str, token: Option<&str>) -> Self {
        let mut config = Config::default();
        config.add(
            "prod".parse::<RemoteName>().unwrap(),
            address.parse().unwrap(),
        );
        config.set_token(
            "prod",
            token.map(|token| SessionToken::new(secrecy::SecretString::from(token)).unwrap()),
        );
        config::save(self.config(), &config).unwrap();
        self
    }

    fn config(&self) -> &Path {
        self.context.config.as_deref().unwrap()
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.dir.path().join(name)).unwrap()
    }

    fn pid(&self) -> PathBuf {
        PathBuf::from("/proc").join(self.file("pid").trim())
    }
}

struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
}

fn rakitra(args: &[&str], context: &Context, stdin: Option<&str>) -> Outcome {
    let mut input = stdin.map(|text| Cursor::new(text.as_bytes().to_vec()));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let io = Io {
        stdin: input.as_mut().map(|input| -> &mut dyn BufRead { input }),
        prompt: None,
        stdout: &mut stdout,
        stdout_terminal: false,
        stderr: &mut stderr,
        stdout_gone: &|| false,
    };
    let code = run(args.iter().map(OsString::from), context, io);
    Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

#[test]
fn a_request_goes_through_ssh_with_the_arguments_of_the_address() {
    let ssh = FakeSsh::new(&reply("200 OK", VERSION_BODY), "exec cat >/dev/null")
        .with_prod("ssh://deploy@host.example:2222", None);

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "version  0.1.0\napi      v1\nipc      3\nschema   7\n"
    );
    assert_eq!(
        ssh.file("args"),
        "-T\n-x\n-a\n-o\nClearAllForwardings=yes\n-l\ndeploy\n-p\n2222\n--\nhost.example\nrakitra\nbridge\n"
    );
    assert_eq!(ssh.file("request"), "GET /v1/version HTTP/1.1\r\n");
}

#[test]
fn the_token_of_the_remote_goes_through_ssh() {
    let body = r#"{"error":{"code":"not_found","message":"no such thing"}}"#;
    let ssh = FakeSsh::new(&reply("404 Not Found", body), "exec cat >/dev/null")
        .with_prod("ssh://host.example", Some(TOKEN));

    // `logout` sends the token; an error that is not 401 keeps it.
    let outcome = rakitra(&["--remote", "prod", "logout"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    assert_eq!(ssh.file("request"), "DELETE /v1/session HTTP/1.1\r\n");
    assert!(!outcome.stderr.contains("ssh failed"), "{}", outcome.stderr);
}

#[test]
fn login_at_an_address_keeps_the_remote_and_its_token() {
    let body = format!(
        r#"{{"session":{{"id":"s1","user":{{"id":"u1","username":"ana","role":"owner"}},"created_at_unix_ms":1,"last_seen_at_unix_ms":1,"expires_at_unix_ms":2,"sudo_until_unix_ms":null,"source":"socket:uid=1000","user_agent":null}},"token":"{TOKEN}","csrf_token":null}}"#
    );
    let ssh = FakeSsh::new(&reply("200 OK", &body), "exec cat >/dev/null");

    let outcome = rakitra(
        &["login", "ssh://host.example", "--username", "ana"],
        &ssh.context,
        Some("pw\n"),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Signed in to host.example as ana.\nUse it with --remote host.example, or make it the default with: rakitra remote use host.example\n"
    );
    assert_eq!(ssh.file("request"), "POST /v1/session HTTP/1.1\r\n");
    let config = config::load(ssh.config()).unwrap();
    let remote = config.remote("host.example").unwrap();
    assert_eq!(remote.address.to_string(), "ssh://host.example");
    assert_eq!(
        config.token("host.example").map(SessionToken::expose),
        Some(TOKEN)
    );
    assert!(config.current().is_local());
}

#[test]
fn a_failed_ssh_says_so_with_its_exit_status() {
    let ssh = FakeSsh::new("", "exit 255").with_prod("ssh://host.example", None);

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.starts_with(
            "rakitra: ssh failed (exit status: 255), with its message above if it gave one: "
        ),
        "{}",
        outcome.stderr
    );
}

#[test]
fn a_failed_rakitra_bridge_is_not_an_ssh_failure() {
    for (status, message) in [
        (
            "1",
            "rakitra: `rakitra bridge` on the server failed (exit status: 1), with its message above if it gave one: ",
        ),
        (
            "127",
            "rakitra: the server could not run `rakitra bridge` (exit status: 127): is rakitra installed there?, with its message above if it gave one: ",
        ),
    ] {
        let ssh = FakeSsh::new("", &format!("exit {status}")).with_prod("ssh://host.example", None);

        let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

        assert_eq!(outcome.code, EXIT_FAILURE);
        assert!(outcome.stderr.starts_with(message), "{}", outcome.stderr);
    }
}

#[test]
fn a_killed_ssh_is_an_ssh_failure() {
    let ssh = FakeSsh::new("", "kill -9 $$").with_prod("ssh://host.example", None);

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome
            .stderr
            .starts_with("rakitra: ssh failed (signal: 9 (SIGKILL)), "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn no_input_tells_ssh_not_to_ask() {
    let ssh = FakeSsh::new(&reply("200 OK", VERSION_BODY), "exec cat >/dev/null")
        .with_prod("ssh://host.example", None);

    let outcome = rakitra(
        &["--no-input", "--remote", "prod", "version"],
        &ssh.context,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        ssh.file("args"),
        "-o\nBatchMode=yes\n-T\n-x\n-a\n-o\nClearAllForwardings=yes\n--\nhost.example\nrakitra\nbridge\n"
    );
}

#[test]
fn an_ssh_that_ended_well_without_an_answer_is_no_ssh_failure() {
    let ssh = FakeSsh::new("", "exit 0").with_prod("ssh://host.example", None);

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.starts_with("rakitra: "),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("ssh failed"), "{}", outcome.stderr);
}

#[test]
fn an_ssh_that_failed_after_an_error_answer_keeps_the_answer() {
    let body = r#"{"error":{"code":"not_found","message":"no such thing"}}"#;
    let ssh = FakeSsh::new(&reply("404 Not Found", body), "cat >/dev/null; exit 1")
        .with_prod("ssh://host.example", None);

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(outcome.stderr, "rakitra: no such thing\n");
}

#[test]
fn an_ssh_that_does_not_end_is_killed_after_the_grace() {
    let mut ssh = FakeSsh::new(&reply("200 OK", VERSION_BODY), "exec tail -f /dev/null")
        .with_prod("ssh://host.example", None);
    ssh.context.ssh.grace = Duration::ZERO;

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    // Killed and reaped: not even a zombie is left.
    assert!(
        !ssh.pid().exists(),
        "{} is still there",
        ssh.pid().display()
    );
}

#[test]
fn an_ssh_that_cannot_run_is_a_failure() {
    let mut ssh = FakeSsh::new("", "").with_prod("ssh://host.example", None);
    ssh.context.ssh.program = ssh.dir.path().join("no-ssh").into_os_string();

    let outcome = rakitra(&["--remote", "prod", "version"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert!(
        outcome.stderr.starts_with("rakitra: cannot run ssh: "),
        "{}",
        outcome.stderr
    );
}

#[test]
fn the_default_ssh_is_the_one_on_path() {
    let ssh = Ssh::default();

    assert_eq!(ssh.program, OsString::from("ssh"));
    assert_eq!(ssh.args, Vec::<OsString>::new());
    assert_eq!(ssh.grace, Duration::from_secs(5));
}

/// A new pseudo-terminal's master side; on Linux its termios calls act
/// on the pair.
fn pty() -> File {
    File::options()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap()
}

#[test]
fn a_terminal_is_opened_when_there_is_one() {
    let dir = rakitra_testkit::private_dir().unwrap();

    let opened = open_terminal(Path::new("/dev/ptmx"));
    let missing = open_terminal(&dir.path().join("tty"));

    assert!(opened.is_some_and(|tty| termios::tcgetattr(&tty).is_ok()));
    assert!(missing.is_none());
}

#[test]
fn a_saved_terminal_gets_its_mode_back() {
    let tty = pty();
    let echo = termios::tcgetattr(&tty).unwrap().local_modes & LocalModes::ECHO;
    assert_eq!(echo, LocalModes::ECHO);
    let saved = SavedTerminal::save(&tty);
    let mut quiet = termios::tcgetattr(&tty).unwrap();
    quiet.local_modes.remove(LocalModes::ECHO);
    termios::tcsetattr(&tty, OptionalActions::Now, &quiet).unwrap();

    saved.restore();

    let now = termios::tcgetattr(&tty).unwrap().local_modes;
    assert!(now.contains(LocalModes::ECHO));
}

#[test]
fn what_is_not_a_terminal_has_no_mode_to_restore() {
    let file = File::open("/dev/null").unwrap();

    let saved = SavedTerminal::save(&file);

    assert!(saved.mode.is_none());
    saved.restore();
}

#[test]
fn modes_differ_in_any_of_the_flags_a_prompt_changes() {
    let tty = pty();
    let mode = termios::tcgetattr(&tty).unwrap();
    assert!(same_mode(&mode, &mode.clone()));
    let changes: [fn(&mut Termios); 4] = [
        |mode| mode.input_modes.toggle(termios::InputModes::ICRNL),
        |mode| mode.output_modes.toggle(termios::OutputModes::OPOST),
        |mode| mode.control_modes.toggle(termios::ControlModes::CREAD),
        |mode| mode.local_modes.toggle(LocalModes::ECHO),
    ];
    for change in changes {
        let mut other = mode.clone();
        change(&mut other);
        assert!(!same_mode(&mode, &other));
    }
}

/// A TLS server on this machine with a certificate of its own for
/// `localhost`: answers `answers`, one per connection, and keeps what
/// each request looked like up to the end of its head.
struct TlsServer {
    port: u16,
    root: Vec<u8>,
    seen: std::thread::JoinHandle<Vec<String>>,
}

impl TlsServer {
    fn start(answers: Vec<String>) -> Self {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let root = cert.der().to_vec();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let mut seen = Vec::new();
                for answer in answers {
                    let accepted =
                        tokio::time::timeout(Duration::from_secs(10), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else { break };
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        seen.push(String::new());
                        continue;
                    };
                    let mut head = Vec::new();
                    let mut byte = [0_u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if tls.read_exact(&mut byte).await.is_err() {
                            break;
                        }
                        head.push(byte[0]);
                    }
                    let _ = tls.write_all(answer.as_bytes()).await;
                    let _ = tls.shutdown().await;
                    seen.push(String::from_utf8_lossy(&head).into_owned());
                }
                seen
            })
        });
        Self { port, root, seen }
    }

    /// A context in a private directory, with `prod` signed in at the
    /// server, and the server's certificate trusted when `trusted`.
    fn context(&self, trusted: bool) -> (PrivateDir, Context) {
        let (dir, mut context) = crate::testing::nowhere();
        let path = dir
            .path()
            .join("config")
            .join("rakitra")
            .join("config.json");
        let mut config = Config::default();
        let address = format!("https://localhost:{}", self.port).parse().unwrap();
        config.add("prod".parse::<RemoteName>().unwrap(), address);
        config.set_token(
            "prod",
            Some(SessionToken::new(secrecy::SecretString::from(TOKEN)).unwrap()),
        );
        config::save(&path, &config).unwrap();
        context.config = Some(path);
        if trusted {
            context.tls.roots = vec![self.root.clone()];
        }
        (dir, context)
    }
}

#[test]
fn a_request_goes_over_tls_to_a_server_whose_certificate_is_trusted() {
    let server = TlsServer::start(vec![reply("200 OK", VERSION_BODY)]);
    let (_dir, context) = server.context(true);

    let outcome = rakitra(&["--remote", "prod", "version"], &context, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "version  0.1.0\napi      v1\nipc      3\nschema   7\n"
    );
    let seen = server.seen.join().unwrap();
    assert_eq!(seen.len(), 1);
    let head = seen[0].to_lowercase();
    assert!(head.starts_with("get /v1/version http/1.1\r\n"), "{head}");
    assert!(
        head.contains(&format!("host: localhost:{}\r\n", server.port)),
        "{head}"
    );
}

#[test]
fn the_token_of_the_remote_goes_over_tls() {
    let body = r#"{"error":{"code":"not_found","message":"no such thing"}}"#;
    let server = TlsServer::start(vec![reply("404 Not Found", body)]);
    let (_dir, context) = server.context(true);

    let outcome = rakitra(&["--remote", "prod", "logout"], &context, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    let seen = server.seen.join().unwrap();
    let head = seen[0].to_lowercase();
    assert!(
        head.starts_with("delete /v1/session http/1.1\r\n"),
        "{head}"
    );
    assert!(
        head.contains(&format!("authorization: bearer {}", TOKEN.to_lowercase())),
        "{head}"
    );
}

#[test]
fn a_certificate_nobody_trusts_is_refused_and_no_request_is_sent() {
    let server = TlsServer::start(vec![reply("200 OK", VERSION_BODY)]);
    let (_dir, context) = server.context(false);

    let outcome = rakitra(&["--remote", "prod", "version"], &context, None);

    assert_ne!(outcome.code, EXIT_OK);
    assert!(outcome.stdout.is_empty(), "{}", outcome.stdout);
    assert!(
        outcome.stderr.to_lowercase().contains("certificate"),
        "{}",
        outcome.stderr
    );
    let seen = server.seen.join().unwrap();
    assert!(seen.iter().all(String::is_empty), "{seen:?}");
}

#[test]
fn every_request_over_tls_has_its_own_connection() {
    let server = TlsServer::start(vec![
        reply("200 OK", VERSION_BODY),
        reply("200 OK", VERSION_BODY),
    ]);
    let (_dir, context) = server.context(true);

    for _ in 0..2 {
        let outcome = rakitra(&["--remote", "prod", "version"], &context, None);
        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    }

    assert_eq!(server.seen.join().unwrap().len(), 2);
}

#[test]
fn login_at_an_https_address_keeps_the_remote_and_its_token() {
    let body = format!(
        r#"{{"session":{{"id":"s1","user":{{"id":"u1","username":"ana","role":"owner"}},"created_at_unix_ms":1,"last_seen_at_unix_ms":1,"expires_at_unix_ms":2,"sudo_until_unix_ms":null,"source":"proxy:ip=203.0.113.9","user_agent":null}},"token":"{TOKEN}","csrf_token":null}}"#
    );
    let server = TlsServer::start(vec![reply("200 OK", &body)]);
    let (_dir, context) = server.context(true);
    let address = format!("https://localhost:{}", server.port);

    let outcome = rakitra(
        &["login", &address, "--as", "panel", "--username", "ana"],
        &context,
        Some("pw\n"),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let config = config::load(context.config.as_deref().unwrap()).unwrap();
    let remote = config.remote("panel").unwrap();
    assert_eq!(remote.address.to_string(), address);
    assert_eq!(config.token("panel").map(SessionToken::expose), Some(TOKEN));
    let seen = server.seen.join().unwrap();
    assert!(
        seen[0].starts_with("POST /v1/session HTTP/1.1\r\n"),
        "{}",
        seen[0]
    );
}

#[test]
fn login_at_an_http_address_is_refused_before_anything_is_asked() {
    let (_dir, context) = crate::testing::nowhere();

    let outcome = rakitra(
        &["login", "http://panel.example.com", "--username", "ana"],
        &context,
        Some("pw\n"),
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(outcome.stderr.contains("unencrypted"), "{}", outcome.stderr);
}

#[test]
fn an_address_trusted_nowhere_has_no_root_to_check_against() {
    let tls = Tls {
        roots: vec![vec![1, 2, 3]],
    };
    let address = match "https://localhost:1".parse::<Address>().unwrap() {
        Address::Https(address) => address,
        other => panic!("{other}"),
    };

    let refused = tls_connector(&tls, &address);

    let Err(failure) = refused else {
        panic!("a certificate that is not one was trusted");
    };
    assert!(failure.message.contains("not valid"), "{}", failure.message);
}

#[test]
fn the_host_of_a_request_names_the_port_only_when_it_is_not_the_default() {
    let server = TlsServer::start(Vec::new());
    let (_dir, context) = server.context(true);
    for (address, host) in [
        ("https://localhost", "localhost"),
        ("https://localhost:8443", "localhost:8443"),
        ("https://[::1]:8443", "[::1]:8443"),
    ] {
        let Ok(Address::Https(address)) = address.parse::<Address>() else {
            panic!("{address}");
        };
        let connector = tls_connector(&context.tls, &address).unwrap();
        assert_eq!(connector.host(), host);
    }
}
