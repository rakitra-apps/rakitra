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
        attached(client, &path, io::stdin().as_fd()).await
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

/// Opens the terminal at `path` and joins it to the one at `stdin` until it
/// ends, and returns why it did.
async fn attached(client: &mut Client, path: &str, stdin: BorrowedFd<'_>) -> Result<String, Error> {
    let now = size(stdin);
    let path = match now {
        Some((rows, cols)) => format!("{path}?rows={rows}&cols={cols}"),
        None => path.to_owned(),
    };
    let terminal = client.terminal(&path).await?;
    // A copy of fd 0, not `io::stdin()`, whose lock the prompt holds.
    let input = File::from(stdin.try_clone_to_owned().map_err(Error::Terminal)?);
    let _raw = Raw::new(stdin).map_err(Error::Terminal)?;
    let (typed, received) = mpsc::channel(4);
    // Not joined: it may be blocked reading, and the process ends soon.
    std::thread::spawn(move || read_typed(input, &typed));
    join(terminal, received, &mut io::stdout(), now, || size(stdin)).await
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

/// The other end of a terminal: the shell inside the container.
trait Shell {
    async fn next(&mut self) -> Result<TerminalEvent, Error>;
    async fn type_bytes(&mut self, typed: Vec<u8>) -> Result<(), Error>;
    async fn resize(&mut self, rows: u16, cols: u16) -> Result<(), Error>;
}

impl Shell for Terminal {
    async fn next(&mut self) -> Result<TerminalEvent, Error> {
        Terminal::next(self).await
    }

    async fn type_bytes(&mut self, typed: Vec<u8>) -> Result<(), Error> {
        Terminal::type_bytes(self, typed).await
    }

    async fn resize(&mut self, rows: u16, cols: u16) -> Result<(), Error> {
        Terminal::resize(self, rows, cols).await
    }
}

/// Carries what is typed to `terminal`, what it prints to `output`, and the
/// size of the window when it changes.
async fn join(
    mut terminal: impl Shell,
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
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::net::UnixListener;
    use std::rc::Rc;

    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
    use tokio_tungstenite::tungstenite::{Message, accept};

    use super::*;
    use crate::testing::{FakePrompt, Script, TOKEN, error, rakitra, rakitra_on_terminal};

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

    /// Gives each read its own outcome.
    struct Reads(Vec<io::Result<&'static [u8]>>);

    impl Read for Reads {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let mut bytes = self.0.pop().unwrap_or(Ok(b""))?;
            bytes.read(buffer)
        }
    }

    #[test]
    fn an_interrupted_read_is_tried_again_and_a_broken_one_ends() {
        let (typed, mut received) = mpsc::channel(4);
        // Last first.
        let reads = Reads(vec![
            Ok(b"never"),
            Err(io::ErrorKind::BrokenPipe.into()),
            Ok(b"a"),
            Err(io::ErrorKind::Interrupted.into()),
        ]);

        read_typed(reads, &typed);

        assert_eq!(received.try_recv().ok(), Some(b"a".to_vec()));
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn reading_stops_once_nobody_takes_what_is_typed() {
        let (typed, received) = mpsc::channel(4);
        drop(received);
        let reads = Reads(vec![Ok(b"b"), Ok(b"a")]);

        read_typed(reads, &typed);
    }

    /// A shell that plays its events and keeps what it was sent.
    #[derive(Default)]
    struct Played {
        events: VecDeque<Result<TerminalEvent, Error>>,
        /// How long it says nothing before its next event.
        quiet: Duration,
        /// Whether what is sent to it gets lost.
        deaf: bool,
        sent: Rc<RefCell<Vec<String>>>,
    }

    impl Played {
        fn take(&self, sent: String) -> Result<(), Error> {
            if self.deaf {
                return Err(Error::Timeout);
            }
            self.sent.borrow_mut().push(sent);
            Ok(())
        }
    }

    impl Shell for Played {
        async fn next(&mut self) -> Result<TerminalEvent, Error> {
            tokio::time::sleep(self.quiet).await;
            match self.events.pop_front() {
                Some(event) => event,
                None => std::future::pending().await,
            }
        }

        fn type_bytes(&mut self, typed: Vec<u8>) -> impl Future<Output = Result<(), Error>> {
            std::future::ready(self.take(String::from_utf8_lossy(&typed).into_owned()))
        }

        fn resize(&mut self, rows: u16, cols: u16) -> impl Future<Output = Result<(), Error>> {
            std::future::ready(self.take(format!("{rows}x{cols}")))
        }
    }

    /// An output that takes nothing.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn output(text: &'static str) -> TerminalEvent {
        TerminalEvent::Output(text.as_bytes().to_vec().into())
    }

    #[tokio::test]
    async fn output_is_written_and_a_new_size_is_sent_once() {
        let sent = Rc::default();
        let shell = Played {
            events: [Ok(output("$ ")), Ok(TerminalEvent::Ended("bye".to_owned()))].into(),
            quiet: Duration::from_millis(20),
            sent: Rc::clone(&sent),
            ..Played::default()
        };
        let (_typed, received) = mpsc::channel(4);
        let mut written = Vec::new();

        let reason = join(shell, received, &mut written, None, || Some((40, 100))).await;

        assert_eq!(reason.unwrap(), "bye");
        assert_eq!(written, b"$ ");
        assert_eq!(*sent.borrow(), ["40x100"]);
    }

    #[tokio::test]
    async fn what_is_typed_goes_to_the_shell_until_the_input_ends() {
        let sent = Rc::default();
        let shell = Played {
            sent: Rc::clone(&sent),
            ..Played::default()
        };
        let (typed, received) = mpsc::channel(4);
        typed.send(b"ls".to_vec()).await.unwrap();
        drop(typed);

        let reason = join(shell, received, &mut Vec::new(), None, || None).await;

        assert_eq!(reason.unwrap(), "");
        assert_eq!(*sent.borrow(), ["ls"]);
    }

    #[tokio::test]
    async fn a_broken_terminal_ends_with_its_error() {
        let deaf = || Played {
            deaf: true,
            quiet: Duration::from_millis(20),
            ..Played::default()
        };
        let (typed, received) = mpsc::channel(4);
        typed.send(b"a".to_vec()).await.unwrap();
        let typing = join(deaf(), received, &mut Vec::new(), None, || None).await;
        assert!(typing.is_err());

        let (_typed, received) = mpsc::channel(4);
        let resizing = join(deaf(), received, &mut Vec::new(), None, || Some((1, 1))).await;
        assert!(resizing.is_err());

        for event in [Ok(output("x")), Err(Error::Timeout)] {
            let shell = Played {
                events: [event].into(),
                ..Played::default()
            };
            let (_typed, received) = mpsc::channel(4);
            assert!(
                join(shell, received, &mut Full, None, || None)
                    .await
                    .is_err()
            );
        }
    }

    #[test]
    fn what_is_no_terminal_has_no_size_and_takes_no_raw_mode() {
        let file = File::open("/dev/null").unwrap();

        assert_eq!(size(file.as_fd()), None);
        assert!(Raw::new(file.as_fd()).is_err());
    }

    #[test]
    fn the_command_needs_a_terminal_and_says_what_refused_it() {
        let servers = r#"{"servers":[{"id":"0190b0e0-0000-7000-8000-000000000002","name":"web1","role":"main","created_at_unix_ms":0,"certificate_expires_at_unix_ms":null,"token_expires_at_unix_ms":null}]}"#;
        let args = ["terminal", "web1", "docker", "db"];
        let script = Script::new(&[]);
        script.keep(TOKEN);
        let mut prompt = FakePrompt::lines(&[]);

        let piped = rakitra(&args, &script.context, None, Some(&mut prompt));
        assert!(
            piped.stderr.contains("needs a terminal"),
            "{}",
            piped.stderr
        );
        let unasked = rakitra_on_terminal(&args, &script.context, None, None);
        assert!(
            unasked.stderr.contains("needs a terminal"),
            "{}",
            unasked.stderr
        );
        assert!(script.seen().is_empty());

        let refused = error("management_off");
        let script = Script::new(&[("200 OK", servers), ("409 Conflict", &refused)]);
        script.keep(TOKEN);
        let out = rakitra_on_terminal(&args, &script.context, None, Some(&mut prompt));
        assert!(out.stderr.contains("management_off said"), "{}", out.stderr);
        let seen = script.seen();
        assert!(
            seen[1].head.contains("/containers/docker/db/terminal"),
            "{}",
            seen[1].head
        );
    }

    #[tokio::test]
    async fn a_terminal_is_joined_to_the_container_until_it_ends() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let socket = dir.path().join("rakitrad.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let stdin = File::options()
            .read(true)
            .write(true)
            .open(OsStr::from_bytes(name.as_bytes()))
            .unwrap();
        termios::tcsetwinsize(&stdin, winsize(24, 100)).unwrap();
        let before = termios::tcgetattr(&stdin).unwrap().local_modes;
        let window = stdin.try_clone().unwrap();
        let shell = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = accept(stream).unwrap();
            socket.send(Message::Binary(Vec::new().into())).unwrap();
            termios::tcsetwinsize(&window, winsize(30, 90)).unwrap();
            let resized = socket.read().unwrap().into_text().unwrap().to_string();
            File::from(master.try_clone().unwrap())
                .write_all(b"x")
                .unwrap();
            let typed = socket.read().unwrap().into_data().to_vec();
            socket
                .close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "bye".into(),
                }))
                .unwrap();
            while socket.read().is_ok() {}
            (resized, typed, master)
        });
        let mut client = Client::connect(&socket).await.unwrap();

        let reason = attached(&mut client, "/terminal", stdin.as_fd()).await;

        assert_eq!(reason.unwrap(), "bye");
        let (resized, typed, _master) = shell.join().unwrap();
        assert_eq!(resized, r#"{"rows":30,"cols":90}"#);
        assert_eq!(typed, b"x");
        // Raw mode is over.
        assert_eq!(termios::tcgetattr(&stdin).unwrap().local_modes, before);
    }

    fn winsize(rows: u16, cols: u16) -> termios::Winsize {
        termios::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}
