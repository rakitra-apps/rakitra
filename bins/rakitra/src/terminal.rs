//! `rakitra terminal SERVER ENGINE CONTAINER`: a shell inside a container of
//! a server (ADR 0050).
//!
//! The terminal of this side is put in raw mode, so that every key, `Ctrl-C`
//! included, goes to the container, and is put back when the session ends.
//! The size of the window is looked at twice a second and sent on when it
//! changed.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use clap::{Arg, ArgMatches, Command};
use rakitra_api::SERVER_CONTAINER_TERMINAL_PATH;
use rakitra_client::{Client, Error, Terminal, TerminalEvent};
use rakitra_core::ServerName;
use rustix::termios::{self, OptionalActions, Termios};
use tokio::sync::mpsc;

use crate::call::{parse, path};
use crate::server::lookup;
use crate::workloads::Run;
use crate::{Context, Failure, Io, Options, sanitize, usage};

/// How often the size of the window is looked at.
const RESIZE_CHECK: Duration = Duration::from_millis(500);

/// The most bytes of one message of what is typed.
const CHUNK: usize = 4 * 1024;

/// The longest name of a container.
const MAX_NAME: usize = 128;

/// Reasons that are how a terminal is meant to end: nothing to report.
const EXPECTED: [&str; 3] = ["", "the terminal ended", "closed by the client"];

/// `rakitra terminal`, as clap parses it.
pub(crate) fn command() -> Command {
    Command::new("terminal")
        .about("Open a shell inside a container of a server")
        .arg(Arg::new("server").value_name("SERVER").required(true))
        .arg(
            Arg::new("engine")
                .value_name("ENGINE")
                .value_parser(["docker", "podman"])
                .required(true),
        )
        .arg(Arg::new("container").value_name("CONTAINER").required(true))
}

/// The name of a container as an engine allows it, so that it is safe in a
/// path.
fn container_name(name: &str) -> Result<&str, Failure> {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
    let starts_well = name
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    if starts_well && name.len() <= MAX_NAME && name.bytes().all(allowed) {
        Ok(name)
    } else {
        Err(usage(
            "CONTAINER: letters, digits, `_`, `.` and `-`, starting with a letter or digit"
                .to_owned(),
        ))
    }
}

/// `rakitra terminal ...`.
pub(crate) fn terminal(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let value = |name: &str| matches.get_one::<String>(name).map_or("", String::as_str);
    let server: ServerName = parse(value("server"), "SERVER")?;
    let engine = value("engine");
    let container = container_name(value("container"))?;
    if io.prompt.is_none() || !io.stdout_terminal {
        return Err(usage("a terminal needs a terminal".to_owned()));
    }
    let mut run = Run::new(context, options, io)?;
    let reason = run.call(&async |client: &mut Client| {
        let id = lookup(client, &server).await?.id;
        let path = path(SERVER_CONTAINER_TERMINAL_PATH, &id)?
            .replacen("{engine}", engine, 1)
            .replacen("{name}", container, 1);
        attached(client, &path).await
    })?;
    if !EXPECTED.contains(&reason.as_str()) {
        // The message is lost with the terminal otherwise.
        let _ = writeln!(run.io.stderr, "{}", sanitize(&reason));
    }
    Ok(Vec::new())
}

/// The lines and columns of the terminal at `fd`, when it says.
fn size(fd: BorrowedFd<'_>) -> Option<(u16, u16)> {
    let size = termios::tcgetwinsize(fd).ok()?;
    (size.ws_row > 0 && size.ws_col > 0).then_some((size.ws_row, size.ws_col))
}

/// Opens the terminal at `path` and joins it to this one until it ends, and
/// returns why it did.
async fn attached(client: &mut Client, path: &str) -> Result<String, Error> {
    let stdin = io::stdin();
    let now = size(stdin.as_fd());
    let path = match now {
        Some((rows, cols)) => format!("{path}?rows={rows}&cols={cols}"),
        None => path.to_owned(),
    };
    let terminal = client.terminal(&path).await?;
    // A copy of fd 0, not `io::stdin()`, whose lock the prompt holds.
    let input = File::from(
        stdin
            .as_fd()
            .try_clone_to_owned()
            .map_err(Error::Terminal)?,
    );
    let _raw = Raw::new(stdin.as_fd()).map_err(Error::Terminal)?;
    let (typed, received) = mpsc::channel(4);
    // Not joined: it may be blocked reading, and the process ends soon.
    std::thread::spawn(move || read_typed(input, &typed));
    join(terminal, received, &mut io::stdout(), now, || {
        size(stdin.as_fd())
    })
    .await
}

/// Sends what `input` gives to `typed`, until either ends.
fn read_typed(mut input: impl Read, typed: &mpsc::Sender<Vec<u8>>) {
    let mut buffer = [0; CHUNK];
    loop {
        let read = match input.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        let bytes = buffer.get(..read).unwrap_or_default().to_vec();
        if typed.blocking_send(bytes).is_err() {
            return;
        }
    }
}

/// Carries what is typed to `terminal`, what it prints to `output`, and the
/// size of the window when it changes.
async fn join(
    mut terminal: Terminal,
    mut typed: mpsc::Receiver<Vec<u8>>,
    output: &mut dyn Write,
    mut known: Option<(u16, u16)>,
    size: impl Fn() -> Option<(u16, u16)>,
) -> Result<String, Error> {
    let mut check = tokio::time::interval(RESIZE_CHECK);
    loop {
        tokio::select! {
            event = terminal.next() => match event? {
                TerminalEvent::Output(bytes) => {
                    output
                        .write_all(&bytes)
                        .and_then(|()| output.flush())
                        .map_err(Error::Terminal)?;
                }
                TerminalEvent::Ended(reason) => return Ok(reason),
            },
            bytes = typed.recv() => match bytes {
                Some(bytes) => terminal.type_bytes(bytes).await?,
                // Nothing more can be typed.
                None => return Ok(String::new()),
            },
            _ = check.tick() => {
                let now = size();
                if let Some((rows, cols)) = now.filter(|_| now != known) {
                    terminal.resize(rows, cols).await?;
                    known = now;
                }
            }
        }
    }
}

/// Raw mode of a terminal, until dropped.
struct Raw<'a> {
    fd: BorrowedFd<'a>,
    before: Termios,
}

impl<'a> Raw<'a> {
    fn new(fd: BorrowedFd<'a>) -> io::Result<Self> {
        let before = termios::tcgetattr(fd)?;
        let mut raw = before.clone();
        raw.make_raw();
        termios::tcsetattr(fd, OptionalActions::Now, &raw)?;
        Ok(Self { fd, before })
    }
}

impl Drop for Raw<'_> {
    fn drop(&mut self) {
        // Nothing else can be done when the terminal refuses.
        let _ = termios::tcsetattr(self.fd, OptionalActions::Now, &self.before);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_container_name_is_safe_in_a_path() {
        for good in ["a", "web-1", "my_app.db"] {
            assert_eq!(container_name(good).ok(), Some(good));
        }
        let long = "a".repeat(MAX_NAME + 1);
        for bad in ["", "-a", ".a", "a/b", "a?b", "a%2f", "a b", "é", &long] {
            assert!(container_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_typed_is_passed_on_until_the_input_ends() {
        let (typed, mut received) = mpsc::channel(4);

        read_typed(&b"ls\r"[..], &typed);

        assert_eq!(received.try_recv().ok(), Some(b"ls\r".to_vec()));
        assert!(received.try_recv().is_err());
    }
}
