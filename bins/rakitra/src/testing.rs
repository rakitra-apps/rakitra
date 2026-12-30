//! A fake rakitrad and a fake terminal for the tests of the commands.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::thread::{self, JoinHandle};

use rakitra_client::SessionToken;
use rakitra_testkit::PrivateDir;
use secrecy::SecretString;

use crate::config::{self, Config};
use crate::prompt::{Answer, Prompt};
use crate::{Context, Io, run};

pub(crate) const TOKEN: &str =
    "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// What a prompt that was never used asked.
pub(crate) const NOT_ASKED: [(String, bool); 0] = [];
pub(crate) const OLD: &str =
    "rks1_ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

pub(crate) fn signed_in(username: &str, token: &str) -> String {
    format!(
        r#"{{"session":{{"id":"s1","user":{{"id":"u1","username":"{username}","role":"owner"}},"created_at_unix_ms":1,"last_seen_at_unix_ms":1,"expires_at_unix_ms":2,"sudo_until_unix_ms":null,"source":"socket:uid=1000","user_agent":null}},"token":{token},"csrf_token":null}}"#
    )
}

pub(crate) fn good() -> String {
    signed_in("ana", &format!("\"{TOKEN}\""))
}

/// A `200` answer with `body` as an event stream, which ends with it.
pub(crate) fn event_stream(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A JSON answer with `status` and `body`.
pub(crate) fn json_answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub(crate) fn error(code: &str) -> String {
    format!(r#"{{"error":{{"code":"{code}","message":"{code} said"}}}}"#)
}

/// One request as the fake rakitrad saw it.
#[derive(Debug)]
pub(crate) struct Seen {
    pub(crate) head: String,
    pub(crate) body: String,
    /// The body as it came, for one that is not text.
    pub(crate) bytes: Vec<u8>,
}

/// A fake rakitrad that answers each request with the next of its
/// replies, one request per connection as rakitrad does, and returns what
/// it was sent.
pub(crate) struct Script {
    pub(crate) dir: PrivateDir,
    pub(crate) context: Context,
    pub(crate) thread: JoinHandle<Vec<Seen>>,
}

impl Script {
    pub(crate) fn new(replies: &[(&str, &str)]) -> Self {
        Self::raw(
            replies
                .iter()
                .map(|(status, body)| json_answer(status, body))
                .collect(),
        )
    }

    /// As [`Script::new`], with each answer written as it is given.
    pub(crate) fn raw(answers: Vec<String>) -> Self {
        let dir = rakitra_testkit::private_dir().unwrap();
        let socket = dir.path().join("api.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let thread = thread::spawn(move || {
            let mut seen = Vec::new();
            for answer in answers {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let Some(request) = read_request(&mut reader) else {
                    // The knock of `seen`: nothing more is coming.
                    return seen;
                };
                reader.get_mut().write_all(answer.as_bytes()).unwrap();
                seen.push(request);
                // As rakitrad, one answer per connection, then it closes.
            }
            // A connection past the last answer is refused at once, rather
            // than left waiting out the deadline.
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
                bridge_input: None,
                log_reopen: std::time::Duration::ZERO,
                stdout_check: crate::STDOUT_CHECK,
                tls: crate::Tls::default(),
                api_token: None,
            },
            dir,
            thread,
        }
    }

    pub(crate) fn config(&self) -> &Path {
        self.context.config.as_deref().unwrap()
    }

    /// The token kept for `local`, if any.
    pub(crate) fn kept(&self) -> Option<String> {
        config::load(self.config())
            .unwrap()
            .token(config::LOCAL)
            .map(|token| token.expose().to_owned())
    }

    pub(crate) fn keep(&self, token: &str) {
        let mut kept = Config::default();
        kept.set_token(
            config::LOCAL,
            Some(SessionToken::new(SecretString::from(token)).unwrap()),
        );
        config::save(self.config(), &kept).unwrap();
    }

    /// What was sent. A run that made fewer requests than there are
    /// replies is let go with an empty connection, rather than waited for.
    pub(crate) fn seen(self) -> Vec<Seen> {
        if !self.thread.is_finished() {
            let _ = UnixStream::connect(&self.context.socket);
        }
        self.thread.join().unwrap()
    }
}

/// A prompt that gives its answers in order and records its questions.
#[derive(Default)]
pub(crate) struct FakePrompt {
    pub(crate) answers: VecDeque<io::Result<Answer>>,
    pub(crate) asked: Vec<(String, bool)>,
}

impl FakePrompt {
    pub(crate) fn lines(lines: &[&str]) -> Self {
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

pub(crate) struct Outcome {
    pub(crate) code: u8,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

pub(crate) fn rakitra(
    args: &[&str],
    context: &Context,
    stdin: Option<&str>,
    prompt: Option<&mut FakePrompt>,
) -> Outcome {
    run_with(args, context, stdin, prompt, false)
}

/// As [`rakitra`], with stdout a terminal.
pub(crate) fn rakitra_on_terminal(
    args: &[&str],
    context: &Context,
    stdin: Option<&str>,
    prompt: Option<&mut FakePrompt>,
) -> Outcome {
    run_with(args, context, stdin, prompt, true)
}

fn run_with(
    args: &[&str],
    context: &Context,
    stdin: Option<&str>,
    prompt: Option<&mut FakePrompt>,
    stdout_terminal: bool,
) -> Outcome {
    let mut input = stdin.map(|text| Cursor::new(text.as_bytes().to_vec()));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let io = Io {
        stdin: input.as_mut().map(|input| -> &mut dyn BufRead { input }),
        prompt: prompt.map(|prompt| -> &mut dyn Prompt { prompt }),
        stdout: &mut stdout,
        stdout_terminal,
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

/// A context whose socket and config are both missing from a private dir.
pub(crate) fn nowhere() -> (PrivateDir, Context) {
    let dir = rakitra_testkit::private_dir().unwrap();
    let context = Context {
        socket: dir.path().join("absent.sock"),
        config: Some(dir.path().join("rakitra").join("config.json")),
        ssh: crate::Ssh::default(),
        config_wait: crate::CONFIG_WAIT,
        bridge_input: None,
        log_reopen: std::time::Duration::ZERO,
        stdout_check: crate::STDOUT_CHECK,
        tls: crate::Tls::default(),
        api_token: None,
    };
    (dir, context)
}

/// One request from `reader`, or `None` when the connection closed first.
fn read_request(reader: &mut BufReader<UnixStream>) -> Option<Seen> {
    let mut head = String::new();
    let mut length = 0;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            return None;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let bytes = if chunked {
        read_chunks(reader)
    } else {
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        body
    };
    let head = head.to_ascii_lowercase();
    // JSON must be UTF-8; only an upload may hold other bytes.
    let body = if head.contains("content-type: application/gzip") {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        String::from_utf8(bytes.clone()).expect("a JSON body is UTF-8")
    };
    Some(Seen { head, body, bytes })
}

/// A body sent in chunks, to its last.
fn read_chunks(reader: &mut BufReader<UnixStream>) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let mut size = String::new();
        reader.read_line(&mut size).unwrap();
        let size = usize::from_str_radix(size.trim_end(), 16).unwrap();
        let mut chunk = vec![0; size.checked_add(2).unwrap()];
        reader.read_exact(&mut chunk).unwrap();
        if size == 0 {
            return body;
        }
        body.extend_from_slice(&chunk[..size]);
    }
}
