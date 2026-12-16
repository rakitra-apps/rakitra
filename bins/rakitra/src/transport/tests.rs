use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, Cursor};
use std::path::{Path, PathBuf};

use rakitra_testkit::PrivateDir;
use rustix::termios::LocalModes;

use super::*;
use crate::config::{self, Config};
use crate::remote::RemoteName;
use crate::{EXIT_NOT_FOUND, EXIT_OK, Io, run};

const VERSION_BODY: &str = r#"{"version":"0.1.0","api":1,"ipc":3,"schema":7}"#;
const TOKEN: &str = "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OLD: &str = "rks1_ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

fn token(text: &str) -> SessionToken {
    SessionToken::new(secrecy::SecretString::from(text)).unwrap()
}

fn ssh_address(text: &str) -> SshAddress {
    let Ok(Address::Ssh(address)) = text.parse() else {
        panic!("{text} is no ssh address");
    };
    address
}

fn signed_in_body() -> String {
    format!(
        r#"{{"session":{{"id":"s1","user":{{"id":"u1","username":"ana","role":"owner"}},"created_at_unix_ms":1,"last_seen_at_unix_ms":1,"expires_at_unix_ms":2,"sudo_until_unix_ms":null,"source":"socket:uid=1000","user_agent":null}},"token":"{TOKEN}","csrf_token":null}}"#
    )
}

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
[ -e "$d/swap/config.json" ] && mv "$d/swap/config.json" '{config}'
first=
while IFS= read -r line; do
  [ -z "$first" ] && first="$line" && printf '%s\n' "$line" > "$d/request"
  [ ${{#line}} -le 1 ] && break
done
cat "$d/answer"
{after}
"#,
            dir = path.display(),
            config = path
                .join("config")
                .join("rakitra")
                .join("config.json")
                .display()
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
        };
        Self { dir, context }
    }

    /// With `prod` at `address` in the config, signed in or not.
    fn with_prod(self, address: &str, token: Option<&str>) -> Self {
        let mut config = Config::default();
        let Ok(Address::Ssh(address)) = address.parse() else {
            panic!("{address} is no ssh address");
        };
        config.add("prod".parse::<RemoteName>().unwrap(), address);
        config.set_token(
            "prod",
            token.map(|token| SessionToken::new(secrecy::SecretString::from(token)).unwrap()),
        );
        config::save(self.config(), &config).unwrap();
        self
    }

    /// Has the first `ssh` that runs put `config` in place of the config
    /// file, as another run of the CLI saving in the meantime.
    fn swap(&self, config: &Config) {
        config::save(&self.dir.path().join("swap").join("config.json"), config).unwrap();
        if let Some(parent) = self.config().parent() {
            std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
                .create(parent)
                .unwrap();
        }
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
        stderr: &mut stderr,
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
fn login_keeps_what_another_run_saved_in_the_meantime() {
    let ssh = FakeSsh::new(&reply("200 OK", &signed_in_body()), "exec cat >/dev/null")
        .with_prod("ssh://prod.example", None);
    let mut other = config::load(ssh.config()).unwrap();
    other.add(
        "staging".parse().unwrap(),
        ssh_address("ssh://staging.example"),
    );
    ssh.swap(&other);

    let outcome = rakitra(
        &["login", "ssh://host.example", "--username", "ana"],
        &ssh.context,
        Some("pw\n"),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let config = config::load(ssh.config()).unwrap();
    let names: Vec<String> = config
        .remotes()
        .iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(names, ["local", "host.example", "prod", "staging"]);
    assert!(config.token("host.example").is_some());
}

#[test]
fn login_ends_the_session_another_run_kept_under_the_name_meanwhile() {
    let ssh = FakeSsh::new(&reply("200 OK", &signed_in_body()), "exec cat >/dev/null");
    let mut other = Config::default();
    other.add(
        "host.example".parse().unwrap(),
        ssh_address("ssh://ana@host.example:2222"),
    );
    other.set_token("host.example", Some(token(OLD)));
    ssh.swap(&other);

    let outcome = rakitra(
        &["login", "ssh://host.example", "--username", "ana"],
        &ssh.context,
        Some("pw\n"),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    // The last ssh ended the old session, at the address it was kept at.
    assert_eq!(ssh.file("request"), "DELETE /v1/session HTTP/1.1\r\n");
    assert!(
        ssh.file("args").contains("-l\nana\n-p\n2222\n"),
        "{}",
        ssh.file("args")
    );
    let config = config::load(ssh.config()).unwrap();
    let remote = config.remote("host.example").unwrap();
    assert_eq!(remote.address.to_string(), "ssh://host.example");
    assert_eq!(remote.token.as_ref().map(SessionToken::expose), Some(TOKEN));
}

#[test]
fn logout_keeps_a_token_another_run_kept_in_the_meantime() {
    let ssh = FakeSsh::new(&reply("204 No Content", ""), "exec cat >/dev/null")
        .with_prod("ssh://prod.example", Some(TOKEN));
    let mut other = config::load(ssh.config()).unwrap();
    other.set_token("prod", Some(token(OLD)));
    ssh.swap(&other);

    let outcome = rakitra(&["--remote", "prod", "logout"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let config = config::load(ssh.config()).unwrap();
    assert_eq!(config.token("prod").map(SessionToken::expose), Some(OLD));
}

#[test]
fn remote_remove_keeps_what_another_run_saved_in_the_meantime() {
    let ssh = FakeSsh::new(&reply("204 No Content", ""), "exec cat >/dev/null")
        .with_prod("ssh://prod.example", Some(TOKEN));
    let mut other = config::load(ssh.config()).unwrap();
    other.add(
        "staging".parse().unwrap(),
        ssh_address("ssh://staging.example"),
    );
    ssh.swap(&other);

    let outcome = rakitra(&["remote", "remove", "prod"], &ssh.context, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let config = config::load(ssh.config()).unwrap();
    assert!(config.remote("prod").is_none());
    assert!(config.remote("staging").is_some());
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
