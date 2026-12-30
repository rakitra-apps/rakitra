//! Runs the few system programs the helper needs, without a shell.
//!
//! Each program is named by an absolute path fixed in this crate and gets
//! its arguments as separate strings. It starts with an empty environment,
//! no stdin and no output: nothing it prints reaches the helper's log, so a
//! value passed to it cannot leak there (ADR 0010). The one exception is
//! `journalctl`, whose output the helper reads line by line, within limits,
//! to answer with an app's log (ADR 0015); it never goes to the log either.

use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::io;
use std::ops::ControlFlow;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt as _, BufReader};
use tokio::net::unix::pipe::Receiver;
use zeroize::Zeroizing;

use crate::build_log;

/// `useradd`, from the `passwd` package on Debian and Ubuntu.
pub(crate) const USERADD: &str = "/usr/sbin/useradd";

/// `usermod`, from the same package.
pub(crate) const USERMOD: &str = "/usr/sbin/usermod";

/// `userdel`, from the same package.
pub(crate) const USERDEL: &str = "/usr/sbin/userdel";

/// `systemctl`.
pub(crate) const SYSTEMCTL: &str = "/usr/bin/systemctl";

/// `rc-service`, which starts and stops an `OpenRC` service.
pub(crate) const RC_SERVICE: &str = "/sbin/rc-service";

/// `rc-update`, which adds a service to a runlevel and takes it out.
pub(crate) const RC_UPDATE: &str = "/sbin/rc-update";

/// `systemd-run`, which starts a build step as a transient unit.
pub(crate) const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";

/// `podman`, which runs container apps (ADR 0045).
pub(crate) const PODMAN: &str = "/usr/bin/podman";
/// Docker's client, for the apps that run on it (ADR 0047).
pub(crate) const DOCKER: &str = "/usr/bin/docker";

/// `psql`, which makes native databases (ADR 0062).
pub(crate) const PSQL: &str = "/usr/bin/psql";

/// `cp`, which a build's first step runs as the app's user.
pub(crate) const CP: &str = "/bin/cp";

/// `git`, which fetches a repository as the app's user.
pub(crate) const GIT: &str = "/usr/bin/git";

/// `journalctl`, which reads an app's log from the journal.
pub(crate) const NFT: &str = "/usr/sbin/nft";

/// Loads kernel settings from a file.
pub(crate) const SYSCTL: &str = "/usr/sbin/sysctl";

/// Checks the `sshd` configuration.
pub(crate) const SSHD: &str = "/usr/sbin/sshd";

/// Reserves the blocks of the swap file.
pub(crate) const FALLOCATE: &str = "/usr/bin/fallocate";

/// Formats the swap file.
pub(crate) const MKSWAP: &str = "/usr/sbin/mkswap";

/// Turns the swap file on.
pub(crate) const SWAPON: &str = "/usr/sbin/swapon";

pub(crate) const JOURNALCTL: &str = "/usr/bin/journalctl";

/// How long the rest of a recorded program's output is read after it ended.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// How long one program may run. `systemctl stop` waits for the app to stop,
/// which its unit bounds at 30 seconds.
pub(crate) const RUN_TIMEOUT: Duration = Duration::from_secs(60);

/// One program to run, with its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SystemCommand {
    /// The program's absolute path, one of the constants above.
    pub(crate) program: &'static str,
    /// Its arguments, without the program name.
    pub(crate) args: Vec<OsString>,
    /// How long it may run, when not the runner's default.
    pub(crate) timeout: Option<Duration>,
    /// Whether [`Runner::read_lines`] also reads what it writes to stderr,
    /// in the order written.
    pub(crate) merge_stderr: bool,
    /// Its environment, which is otherwise empty.
    pub(crate) env: CommandEnv,
}

/// Environment variables of a program. Their values may be secrets, so
/// only the names are printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct CommandEnv(pub(crate) Vec<(String, Zeroizing<String>)>);

impl fmt::Debug for CommandEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| name))
            .finish()
    }
}

impl SystemCommand {
    /// A command for `program` with `args`.
    pub(crate) fn new<I, S>(program: &'static str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
            timeout: None,
            merge_stderr: false,
            env: CommandEnv::default(),
        }
    }

    /// The same command, with what it writes to stderr read as output.
    #[must_use]
    pub(crate) fn with_stderr(mut self) -> Self {
        self.merge_stderr = true;
        self
    }

    /// The same command with `name` set to `value` in its environment.
    #[must_use]
    pub(crate) fn with_env(mut self, name: &str, value: &str) -> Self {
        self.env
            .0
            .push((name.to_owned(), Zeroizing::new(value.to_owned())));
        self
    }

    /// The same command, allowed to run for `timeout`.
    #[must_use]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// Why a program did not succeed.
#[derive(Debug)]
pub(crate) enum RunError {
    /// It could not be started, or waiting for it failed.
    Spawn(io::Error),
    /// It exited with another code than 0, or was killed by a signal (`None`).
    Exit(Option<i32>),
    /// It ran longer than its timeout and was killed.
    TimedOut,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "running the program failed: {error}"),
            Self::Exit(Some(code)) => write!(f, "the program exited with code {code}"),
            Self::Exit(None) => f.write_str("the program was killed by a signal"),
            Self::TimedOut => f.write_str("the program did not finish in time"),
        }
    }
}

impl std::error::Error for RunError {}

/// How much of a program's output the helper reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputLimits {
    /// The most bytes read in all: reading stops there.
    pub(crate) total: usize,
    /// The longest line held, without its newline: a longer one is passed
    /// on in pieces, as [`Line::Long`], and never held whole.
    pub(crate) line: usize,
}

/// One line of a program's output, or a piece of one too long to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Line<'a> {
    /// The line, without its newline.
    Whole(&'a [u8]),
    /// The next piece of a line longer than [`OutputLimits::line`]. Its
    /// pieces come in order, none empty, and then [`Line::LongEnd`].
    Long(&'a [u8]),
    /// The end of a line passed on as [`Line::Long`] pieces.
    LongEnd,
}

/// Cuts a program's output into lines as it comes, holding at most one line
/// of [`OutputLimits::line`] bytes, never the whole output.
///
/// A line too long is still passed on, in pieces, and ended even when the
/// total limit cuts it: a reader that goes on from the last line it saw (a
/// journal cursor) then never stops in front of one entry too big to read.
#[derive(Debug)]
pub(crate) struct Lines {
    limits: OutputLimits,
    /// The line so far, while it is not too long.
    line: Vec<u8>,
    /// Whether the line so far is too long, and passed on in pieces.
    too_long: bool,
    /// The bytes read so far.
    read: usize,
}

impl Lines {
    pub(crate) fn new(limits: OutputLimits) -> Self {
        Self {
            limits,
            line: Vec::new(),
            too_long: false,
            read: 0,
        }
    }

    /// Takes the next bytes of output and calls `on_line` for each line
    /// they end, and each piece of a line too long. Breaks when `on_line`
    /// does, or when the output reaches [`OutputLimits::total`]: what is
    /// past it is not read, and the line it cuts is passed on only if it is
    /// already too long.
    pub(crate) fn feed<F>(&mut self, bytes: &[u8], on_line: &mut F) -> ControlFlow<()>
    where
        F: FnMut(Line<'_>) -> ControlFlow<()>,
    {
        let room = self.limits.total.saturating_sub(self.read);
        let (bytes, over) = match bytes.get(..room) {
            Some(within) if within.len() < bytes.len() => (within, true),
            Some(within) => (within, false),
            None => (bytes, false),
        };
        self.read = self.read.saturating_add(bytes.len());
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            match piece.strip_suffix(b"\n") {
                Some(text) => {
                    self.push(text, on_line)?;
                    self.end(on_line)?;
                }
                None => self.push(piece, on_line)?,
            }
        }
        if over {
            if self.too_long {
                // The line is cut anyway: its pieces so far are all a
                // reader gets.
                let _ = self.end(on_line);
            }
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    /// Ends the output: a last line without a newline is still a line.
    pub(crate) fn finish<F>(&mut self, on_line: &mut F) -> ControlFlow<()>
    where
        F: FnMut(Line<'_>) -> ControlFlow<()>,
    {
        if self.too_long || !self.line.is_empty() {
            self.end(on_line)
        } else {
            ControlFlow::Continue(())
        }
    }

    fn push<F>(&mut self, text: &[u8], on_line: &mut F) -> ControlFlow<()>
    where
        F: FnMut(Line<'_>) -> ControlFlow<()>,
    {
        if !self.too_long && self.line.len().saturating_add(text.len()) > self.limits.line {
            self.too_long = true;
            if !self.line.is_empty() {
                let flow = on_line(Line::Long(&self.line));
                self.line.clear();
                flow?;
            }
        }
        if self.too_long {
            if text.is_empty() {
                ControlFlow::Continue(())
            } else {
                on_line(Line::Long(text))
            }
        } else {
            self.line.extend_from_slice(text);
            ControlFlow::Continue(())
        }
    }

    fn end<F>(&mut self, on_line: &mut F) -> ControlFlow<()>
    where
        F: FnMut(Line<'_>) -> ControlFlow<()>,
    {
        let flow = if self.too_long {
            on_line(Line::LongEnd)
        } else {
            on_line(Line::Whole(&self.line))
        };
        self.line.clear();
        self.too_long = false;
        flow
    }
}

/// How many bytes of output are read at once.
const READ_CHUNK: usize = 16 * 1024;

/// A program left running with a pseudo terminal as its standard streams.
pub(crate) trait Attached: Send + std::fmt::Debug {
    /// Tells it that its terminal has a new size.
    fn window_changed(&mut self);

    /// Kills it.
    fn kill(&mut self);
}

impl Attached for tokio::process::Child {
    fn window_changed(&mut self) {
        // No ID: it has ended and was waited for.
        if let Some(pid) = self
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::WINCH);
        }
    }

    fn kill(&mut self) {
        // Fails only for one that has ended; dropping it reaps it.
        let _ = self.start_kill();
    }
}

/// Runs system programs. Tests use a fake that records what it is asked.
pub(crate) trait Runner: Send + Sync + 'static {
    /// Runs `command` to the end.
    fn run(&self, command: &SystemCommand) -> impl Future<Output = Result<(), RunError>> + Send;

    /// [`Runner::run`], writing what the program prints to the file `log`,
    /// as [`build_log`] does. A runner that cannot just runs it.
    fn record(
        &self,
        command: &SystemCommand,
        log: &Path,
    ) -> impl Future<Output = Result<(), RunError>> + Send {
        let _ = log;
        self.run(command)
    }

    /// Runs `command` and passes each line it prints to `on_line`, as
    /// [`Lines`] cuts them. When `on_line` breaks or the output reaches
    /// `limits.total`, the program is killed and the run counts as a
    /// success; otherwise it must exit with 0.
    fn read_lines<F>(
        &self,
        command: &SystemCommand,
        limits: OutputLimits,
        on_line: F,
    ) -> impl Future<Output = Result<(), RunError>> + Send
    where
        F: FnMut(Line<'_>) -> ControlFlow<()> + Send;

    /// Runs `from` with what it prints as the input of `to`, both to the end,
    /// within the time `from` may run. Both must exit with 0.
    fn pipe(
        &self,
        from: &SystemCommand,
        to: &SystemCommand,
    ) -> impl Future<Output = Result<(), RunError>> + Send;

    /// Starts `command` with `terminal` as its standard streams and leaves
    /// it running, with no time limit: who holds it ends it.
    fn attach(
        &self,
        command: &SystemCommand,
        terminal: OwnedFd,
    ) -> Result<Box<dyn Attached>, RunError>;
}

/// Runs programs for real.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ProcessRunner {
    /// How long a program may run before it is killed.
    pub(crate) timeout: Duration,
}

impl Default for ProcessRunner {
    fn default() -> Self {
        Self {
            timeout: RUN_TIMEOUT,
        }
    }
}

/// `command` with its arguments and no variable but its own.
fn prepare<'a>(
    process: &'a mut tokio::process::Command,
    command: &SystemCommand,
) -> &'a mut tokio::process::Command {
    process.args(&command.args).env_clear().envs(
        command
            .env
            .0
            .iter()
            .map(|(name, value)| (name, value.as_str())),
    )
}

fn builder(command: &SystemCommand) -> tokio::process::Command {
    let mut process = tokio::process::Command::new(command.program);
    prepare(&mut process, command);
    process
}

impl Runner for ProcessRunner {
    fn attach(
        &self,
        command: &SystemCommand,
        terminal: OwnedFd,
    ) -> Result<Box<dyn Attached>, RunError> {
        let again = || terminal.try_clone().map_err(RunError::Spawn);
        let (input, output) = (again()?, again()?);
        // The builder holds these sides of the terminal and is gone at the
        // end of this function, so reading ends when the program does.
        let child = builder(command)
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::from(terminal))
            .kill_on_drop(true)
            .spawn()
            .map_err(RunError::Spawn)?;
        Ok(Box::new(child))
    }

    async fn run(&self, command: &SystemCommand) -> Result<(), RunError> {
        let mut child = builder(command)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(RunError::Spawn)?;
        let timeout = command.timeout.unwrap_or(self.timeout);
        match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(RunError::Exit(status.code())),
            Ok(Err(error)) => Err(RunError::Spawn(error)),
            // Dropping the child kills it (kill_on_drop) and tokio reaps it.
            Err(_) => Err(RunError::TimedOut),
        }
    }

    async fn record(&self, command: &SystemCommand, log: &Path) -> Result<(), RunError> {
        let mut log = build_log::Writer::open(log).map_err(RunError::Spawn)?;
        let (read, write) = io::pipe().map_err(RunError::Spawn)?;
        let errors = write.try_clone().map_err(RunError::Spawn)?;
        let mut read = Receiver::from_owned_fd(read.into()).map_err(RunError::Spawn)?;
        // The builder, which holds the write ends, is gone after this block.
        let mut child = {
            let mut builder = tokio::process::Command::new(command.program);
            // systemd-run gives its own streams to the unit only when asked.
            if command.program == SYSTEMD_RUN {
                builder.arg("--pipe");
            }
            prepare(&mut builder, command)
                .stdin(Stdio::null())
                .stdout(write)
                .stderr(errors)
                .kill_on_drop(true)
                .spawn()
                .map_err(RunError::Spawn)?
        };
        let timeout = command.timeout.unwrap_or(self.timeout);
        let work = async {
            let mut chunk = vec![0; READ_CHUNK];
            let status = loop {
                tokio::select! {
                    taken = read.read(&mut chunk) => match taken {
                        Ok(0) | Err(_) => break child.wait().await,
                        Ok(len) => log.append(chunk.get(..len).unwrap_or_default()),
                    },
                    status = child.wait() => {
                        // What a program left running may hold the pipe
                        // open, so the rest is only waited for briefly.
                        let rest = async {
                            while let Ok(len @ 1..) = read.read(&mut chunk).await {
                                log.append(chunk.get(..len).unwrap_or_default());
                            }
                        };
                        let _ = tokio::time::timeout(DRAIN_TIMEOUT, rest).await;
                        break status;
                    }
                }
            };
            match status {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(RunError::Exit(status.code())),
                Err(error) => Err(RunError::Spawn(error)),
            }
        };
        let outcome = tokio::time::timeout(timeout, work)
            .await
            .unwrap_or(Err(RunError::TimedOut));
        log.finish();
        outcome
    }

    async fn pipe(&self, from: &SystemCommand, to: &SystemCommand) -> Result<(), RunError> {
        let mut source = builder(from)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(RunError::Spawn)?;
        let output = source
            .stdout
            .take()
            .ok_or_else(|| RunError::Spawn(std::io::ErrorKind::BrokenPipe.into()))?;
        let input = Stdio::from(output.into_owned_fd().map_err(RunError::Spawn)?);
        // The builder, which holds the read end, is gone after this line, so
        // the source sees a closed pipe once the sink ends.
        let mut sink = builder(to)
            .stdin(input)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(RunError::Spawn)?;
        let timeout = from.timeout.unwrap_or(self.timeout);
        let both = async { tokio::join!(source.wait(), sink.wait()) };
        let (sent, taken) = tokio::time::timeout(timeout, both)
            .await
            .map_err(|_| RunError::TimedOut)?;
        for status in [taken, sent] {
            let status = status.map_err(RunError::Spawn)?;
            if !status.success() {
                return Err(RunError::Exit(status.code()));
            }
        }
        Ok(())
    }

    async fn read_lines<F>(
        &self,
        command: &SystemCommand,
        limits: OutputLimits,
        mut on_line: F,
    ) -> Result<(), RunError>
    where
        F: FnMut(Line<'_>) -> ControlFlow<()> + Send,
    {
        // The builder, which holds the write ends, is gone after this block,
        // so the output ends when the program does.
        let (mut child, output) = {
            let mut builder = builder(command);
            builder.stdin(Stdio::null()).kill_on_drop(true);
            let read: Option<Box<dyn AsyncRead + Send + Unpin>> = if command.merge_stderr {
                let (read, write) = io::pipe().map_err(RunError::Spawn)?;
                let errors = write.try_clone().map_err(RunError::Spawn)?;
                builder.stdout(write).stderr(errors);
                let read = Receiver::from_owned_fd(read.into()).map_err(RunError::Spawn)?;
                Some(Box::new(read))
            } else {
                builder.stdout(Stdio::piped()).stderr(Stdio::null());
                None
            };
            let mut child = builder.spawn().map_err(RunError::Spawn)?;
            let read = read.or_else(|| {
                let stdout: Box<dyn AsyncRead + Send + Unpin> = Box::new(child.stdout.take()?);
                Some(stdout)
            });
            (child, read)
        };
        let timeout = command.timeout.unwrap_or(self.timeout);
        let work = async move {
            let output =
                output.ok_or_else(|| RunError::Spawn(io::Error::other("no output pipe")))?;
            let mut reader = BufReader::with_capacity(READ_CHUNK, output);
            let mut lines = Lines::new(limits);
            loop {
                let bytes = reader.fill_buf().await.map_err(RunError::Spawn)?;
                let len = bytes.len();
                if len == 0 {
                    break;
                }
                let flow = lines.feed(bytes, &mut on_line);
                reader.consume(len);
                if flow.is_break() {
                    // Dropping the child kills it (kill_on_drop).
                    return Ok(());
                }
            }
            if lines.finish(&mut on_line).is_break() {
                return Ok(());
            }
            match child.wait().await {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(RunError::Exit(status.code())),
                Err(error) => Err(RunError::Spawn(error)),
            }
        };
        tokio::time::timeout(timeout, work)
            .await
            .unwrap_or(Err(RunError::TimedOut))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

    use super::*;

    #[test]
    fn a_recorded_program_writes_both_streams_to_its_log() {
        while_forking(async {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("build.log");
            std::fs::write(&log, "before\n").unwrap();
            // The background sleep holds the pipe open past the shell's end.
            let script = "echo out; echo err >&2; sleep 5 & exit 3";
            let command = SystemCommand::new("/bin/sh", ["-c", script]);
            let outcome = ProcessRunner::default().record(&command, &log).await;
            assert!(matches!(outcome, Err(RunError::Exit(Some(3)))));
            let written = std::fs::read_to_string(&log).unwrap();
            assert_eq!(written, "before\nout\nerr\n");
        });
    }

    #[test]
    fn stderr_is_read_only_when_asked_for() {
        while_forking(async {
            for (merge, expected) in [(false, vec!["out"]), (true, vec!["err", "out"])] {
                let mut command = SystemCommand::new("/bin/sh", ["-c", "echo err >&2; echo out"]);
                if merge {
                    command = command.with_stderr();
                }
                let limits = OutputLimits {
                    total: 1024,
                    line: 64,
                };
                let mut lines = Vec::new();
                ProcessRunner::default()
                    .read_lines(&command, limits, |line| {
                        if let Line::Whole(bytes) = line {
                            lines.push(String::from_utf8_lossy(bytes).into_owned());
                        }
                        ControlFlow::Continue(())
                    })
                    .await
                    .unwrap();
                assert_eq!(lines, expected);
            }
        });
    }

    #[test]
    fn output_is_read_16_kib_at_a_time() {
        assert_eq!(READ_CHUNK, 16_384);
    }

    /// A test that starts a process forks this test binary, and the child
    /// holds a copy of every open socket until it execs. Tests that watch a
    /// peer hang up would then see the socket stay open, so they exclude
    /// the tests that start processes.
    static FORKING: RwLock<()> = RwLock::new(());

    /// Held by a test that starts processes.
    pub(crate) fn forking() -> RwLockReadGuard<'static, ()> {
        FORKING.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Held by a test that needs a closed socket to be closed at once.
    pub(crate) fn no_forking() -> RwLockWriteGuard<'static, ()> {
        FORKING.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `test` on its own runtime while holding [`forking`].
    pub(crate) fn while_forking<F: Future>(test: F) -> F::Output {
        let _forking = forking();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test)
    }

    /// Records each command and answers with the first scripted result for
    /// its program, or success.
    /// Something a test does while a fake program runs.
    pub(crate) type Hook = Box<dyn FnOnce() + Send>;

    #[derive(Default)]
    pub(crate) struct FakeRunner {
        pub(crate) ran: Mutex<Vec<SystemCommand>>,
        /// The line to match, how the run ends, and how many matching runs
        /// to let pass first.
        pub(crate) failures: Mutex<Vec<(&'static str, Option<i32>, usize)>>,
        /// Run as the next run of a program, to change the system under it.
        pub(crate) hooks: Mutex<Vec<(&'static str, Hook)>>,
        /// Runs that never finish, as a program that hangs.
        pub(crate) holds: Mutex<Vec<&'static str>>,
        /// What runs print, for [`Runner::read_lines`].
        pub(crate) outputs: Mutex<Vec<(&'static str, Vec<u8>)>>,
        /// The side of the program of each attached run, to print and read
        /// as the program would.
        pub(crate) attached: Mutex<Vec<std::fs::File>>,
        /// What was done to attached runs.
        pub(crate) signals: Arc<Mutex<Vec<&'static str>>>,
    }

    #[derive(Debug)]
    struct FakeAttached(Arc<Mutex<Vec<&'static str>>>);

    impl Attached for FakeAttached {
        fn window_changed(&mut self) {
            self.0.lock().unwrap().push("winch");
        }

        fn kill(&mut self) {
            self.0.lock().unwrap().push("kill");
        }
    }

    impl std::fmt::Debug for FakeRunner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("FakeRunner")
                .field("ran", &self.ran)
                .finish_non_exhaustive()
        }
    }

    impl FakeRunner {
        /// Runs `hook` during the next run whose line contains `matching`.
        pub(crate) fn during_next(
            &self,
            matching: &'static str,
            hook: impl FnOnce() + Send + 'static,
        ) {
            self.hooks.lock().unwrap().push((matching, Box::new(hook)));
        }

        /// Makes the next run whose line contains `matching` exit with
        /// `code` (`None`: time out; `Some(-1)`: fail to start).
        pub(crate) fn fail_next(&self, matching: &'static str, code: Option<i32>) {
            self.fail_after(matching, 0, code);
        }

        /// Like [`Self::fail_next`], after `skip` runs whose line contains
        /// `matching` went well: an `OpenRC` job names only its spec file, so
        /// the steps of one job are told apart by their order.
        pub(crate) fn fail_after(&self, matching: &'static str, skip: usize, code: Option<i32>) {
            self.failures.lock().unwrap().push((matching, code, skip));
        }

        /// Makes the run after `skip` others fail, whatever it is, also when
        /// other failures are waiting.
        pub(crate) fn fail_nth(&self, skip: usize, code: Option<i32>) {
            self.failures.lock().unwrap().insert(0, ("", code, skip));
        }

        /// Makes the next run whose line contains `matching` never finish.
        pub(crate) fn hold_next(&self, matching: &'static str) {
            self.holds.lock().unwrap().push(matching);
        }

        /// What ran, as "program arg arg …" lines.
        pub(crate) fn lines(&self) -> Vec<String> {
            self.ran.lock().unwrap().iter().map(line).collect()
        }
    }

    /// A command as "program arg arg …".
    fn line(command: &SystemCommand) -> String {
        let mut line = command.program.to_owned();
        for arg in &command.args {
            line.push(' ');
            line.push_str(&arg.to_string_lossy());
        }
        line
    }

    impl FakeRunner {
        /// Records `command` and works out how its run ends: the scripted
        /// outcome, and whether it hangs.
        fn begin(&self, command: &SystemCommand) -> (Result<(), RunError>, bool) {
            self.ran.lock().unwrap().push(command.clone());
            let text = line(command);
            let hook = {
                let mut hooks = self.hooks.lock().unwrap();
                hooks
                    .iter()
                    .position(|(matching, _)| text.contains(matching))
                    .map(|index| hooks.remove(index).1)
            };
            if let Some(hook) = hook {
                hook();
            }
            let mut failures = self.failures.lock().unwrap();
            let outcome = match failures.iter_mut().position(|(matching, _, skip)| {
                text.contains(*matching) && {
                    let due = *skip == 0;
                    *skip = skip.saturating_sub(1);
                    due
                }
            }) {
                None => Ok(()),
                Some(index) => match failures.remove(index).1 {
                    None => Err(RunError::TimedOut),
                    Some(-1) => Err(RunError::Spawn(io::Error::other("fake"))),
                    Some(code) => Err(RunError::Exit(Some(code))),
                },
            };
            let hold = {
                let mut holds = self.holds.lock().unwrap();
                holds
                    .iter()
                    .position(|matching| text.contains(matching))
                    .map(|index| holds.remove(index))
                    .is_some()
            };
            (outcome, hold)
        }

        /// Makes the next run whose line contains `matching` print `output`.
        pub(crate) fn print_next(&self, matching: &'static str, output: impl Into<Vec<u8>>) {
            self.outputs.lock().unwrap().push((matching, output.into()));
        }
    }

    impl Runner for FakeRunner {
        fn attach(
            &self,
            command: &SystemCommand,
            terminal: OwnedFd,
        ) -> Result<Box<dyn Attached>, RunError> {
            self.begin(command).0?;
            self.attached.lock().unwrap().push(terminal.into());
            Ok(Box::new(FakeAttached(Arc::clone(&self.signals))))
        }

        fn run(
            &self,
            command: &SystemCommand,
        ) -> impl Future<Output = Result<(), RunError>> + Send {
            let (outcome, hold) = self.begin(command);
            async move {
                if hold {
                    std::future::pending::<()>().await;
                }
                outcome
            }
        }

        fn pipe(
            &self,
            from: &SystemCommand,
            to: &SystemCommand,
        ) -> impl Future<Output = Result<(), RunError>> + Send {
            let (sent, first) = self.begin(from);
            let (taken, second) = self.begin(to);
            async move {
                if first || second {
                    std::future::pending::<()>().await;
                }
                taken.and(sent)
            }
        }

        fn read_lines<F>(
            &self,
            command: &SystemCommand,
            limits: OutputLimits,
            mut on_line: F,
        ) -> impl Future<Output = Result<(), RunError>> + Send
        where
            F: FnMut(Line<'_>) -> ControlFlow<()> + Send,
        {
            let (outcome, hold) = self.begin(command);
            let text = line(command);
            let output = {
                let mut outputs = self.outputs.lock().unwrap();
                outputs
                    .iter()
                    .position(|(matching, _)| text.contains(matching))
                    .map_or_else(Vec::new, |index| outputs.remove(index).1)
            };
            async move {
                if hold {
                    std::future::pending::<()>().await;
                }
                // Odd-sized pieces, as a pipe may hand them over.
                let mut lines = Lines::new(limits);
                for piece in output.chunks(7) {
                    if lines.feed(piece, &mut on_line).is_break() {
                        return Ok(());
                    }
                }
                if lines.finish(&mut on_line).is_break() {
                    return Ok(());
                }
                outcome
            }
        }
    }

    #[test]
    fn rakitrad_waits_longer_than_two_programs_run() {
        let two_runs = RUN_TIMEOUT.saturating_mul(2);
        assert!(rakitra_ipc::helper::HELPER_ANSWER_TIMEOUT > two_runs);
    }

    #[test]
    fn errors_say_what_happened() {
        let cases = [
            (RunError::Exit(Some(8)), "the program exited with code 8"),
            (RunError::Exit(None), "the program was killed by a signal"),
            (RunError::TimedOut, "the program did not finish in time"),
            (
                RunError::Spawn(io::Error::other("boom")),
                "running the program failed: boom",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
    }

    fn runner(timeout: Duration) -> ProcessRunner {
        ProcessRunner { timeout }
    }

    #[test]
    fn a_program_that_exits_0_succeeds() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/true", ["ignored"]);
            runner(RUN_TIMEOUT).run(&command).await.unwrap();
        });
    }

    #[test]
    fn an_exit_code_other_than_0_is_reported() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/false", Vec::<OsString>::new());
            let error = runner(RUN_TIMEOUT).run(&command).await.unwrap_err();
            assert!(matches!(error, RunError::Exit(Some(1))), "{error:?}");
        });
    }

    #[test]
    fn the_environment_is_empty() {
        while_forking(async {
            // `printenv PATH` exits 1 when PATH is unset. The test process has
            // PATH, so the program only lacks it if its environment was cleared.
            assert!(std::env::var_os("PATH").is_some());
            let command = SystemCommand::new("/usr/bin/printenv", ["PATH"]);
            let error = runner(RUN_TIMEOUT).run(&command).await.unwrap_err();
            assert!(matches!(error, RunError::Exit(Some(1))), "{error:?}");
        });
    }

    #[test]
    fn a_missing_program_cannot_start_however_it_is_run() {
        while_forking(async {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("build.log");
            std::fs::write(&log, "").unwrap();
            let real = runner(RUN_TIMEOUT);
            let missing = SystemCommand::new("/nonexistent", ["x"]);
            let fine = SystemCommand::new("/usr/bin/true", ["x"]);
            let limits = OutputLimits {
                line: 1024,
                total: 1024,
            };
            let terminal = std::fs::File::open("/dev/null").unwrap();

            let failed = [
                real.record(&missing, &log).await,
                real.record(&fine, &dir.path().join("none/build.log")).await,
                real.pipe(&missing, &fine).await,
                real.pipe(&fine, &missing).await,
                real.read_lines(&missing, limits, |_| ControlFlow::Continue(()))
                    .await,
                real.attach(&missing, terminal.into()).map(drop),
            ];

            for outcome in failed {
                assert!(matches!(outcome, Err(RunError::Spawn(_))), "{outcome:?}");
            }
        });
    }

    #[test]
    fn a_pipe_fails_when_either_side_does() {
        while_forking(async {
            let real = runner(RUN_TIMEOUT);
            let fine = SystemCommand::new("/usr/bin/true", ["x"]);
            let fails = SystemCommand::new("/usr/bin/false", ["x"]);
            let slow =
                SystemCommand::new("/usr/bin/sleep", ["5"]).with_timeout(Duration::from_millis(50));

            real.pipe(&fine, &fine).await.unwrap();
            for (from, to) in [(&fails, &fine), (&fine, &fails)] {
                let outcome = real.pipe(from, to).await;
                assert!(matches!(outcome, Err(RunError::Exit(Some(1)))));
            }
            let outcome = real.pipe(&slow, &fine).await;
            assert!(matches!(outcome, Err(RunError::TimedOut)), "{outcome:?}");
        });
    }

    #[test]
    fn a_recorded_program_is_bound_by_its_time_and_its_status() {
        while_forking(async {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("build.log");
            std::fs::write(&log, "").unwrap();
            let real = runner(RUN_TIMEOUT);
            let fine = SystemCommand::new("/usr/bin/true", ["x"]);
            let slow =
                SystemCommand::new("/usr/bin/sleep", ["5"]).with_timeout(Duration::from_millis(50));

            real.record(&fine, &log).await.unwrap();
            let outcome = real.record(&slow, &log).await;

            assert!(matches!(outcome, Err(RunError::TimedOut)), "{outcome:?}");
        });
    }

    #[test]
    fn a_missing_program_cannot_start() {
        while_forking(async {
            let command = SystemCommand::new("/nonexistent/rakitra-test", Vec::<OsString>::new());
            let error = runner(RUN_TIMEOUT).run(&command).await.unwrap_err();
            assert!(matches!(error, RunError::Spawn(_)), "{error:?}");
        });
    }

    #[test]
    fn a_program_that_runs_too_long_is_killed() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/sleep", ["60"]);
            let started = std::time::Instant::now();
            let error = runner(Duration::from_millis(100))
                .run(&command)
                .await
                .unwrap_err();
            assert!(matches!(error, RunError::TimedOut), "{error:?}");
            assert!(started.elapsed() < Duration::from_secs(10));
        });
    }

    #[test]
    fn a_command_with_its_own_timeout_overrides_the_runners() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/sleep", ["60"])
                .with_timeout(Duration::from_millis(100));
            let started = std::time::Instant::now();
            let error = runner(RUN_TIMEOUT).run(&command).await.unwrap_err();
            assert!(matches!(error, RunError::TimedOut), "{error:?}");
            assert!(started.elapsed() < Duration::from_secs(10));
            assert_eq!(command.timeout, Some(Duration::from_millis(100)));
            assert_eq!(SystemCommand::new(CP, ["x"]).timeout, None);
        });
    }

    #[tokio::test]
    async fn the_fake_records_and_answers_as_scripted() {
        let fake = FakeRunner::default();
        fake.fail_next(SYSTEMCTL, Some(5));
        fake.fail_next(USERADD, None);
        fake.fail_next(USERDEL, Some(-1));
        let systemctl = SystemCommand::new(SYSTEMCTL, ["daemon-reload"]);
        assert!(matches!(
            fake.run(&systemctl).await,
            Err(RunError::Exit(Some(5)))
        ));
        assert!(fake.run(&systemctl).await.is_ok());
        let useradd = SystemCommand::new(USERADD, ["x"]);
        assert!(matches!(fake.run(&useradd).await, Err(RunError::TimedOut)));
        let userdel = SystemCommand::new(USERDEL, ["x"]);
        assert!(matches!(fake.run(&userdel).await, Err(RunError::Spawn(_))));
        assert_eq!(
            fake.lines(),
            [
                "/usr/bin/systemctl daemon-reload",
                "/usr/bin/systemctl daemon-reload",
                "/usr/sbin/useradd x",
                "/usr/sbin/userdel x"
            ]
        );
    }

    /// A line [`cut`] saw: whole, or one too long, its pieces joined.
    #[derive(Debug, PartialEq, Eq)]
    enum Seen {
        Whole(Vec<u8>),
        Long(Vec<u8>),
    }

    /// The lines `output` cuts into, fed in pieces of `chunk` bytes.
    /// Checks that no piece of a line too long is empty, or larger than
    /// the line limit or the bytes fed at once.
    fn cut(output: &[u8], limits: OutputLimits, chunk: usize) -> (Vec<Seen>, bool) {
        let mut seen = Vec::new();
        let mut long = Vec::new();
        let mut on_line = |line: Line<'_>| {
            match line {
                Line::Whole(bytes) => {
                    assert!(long.is_empty(), "a whole line amid pieces");
                    seen.push(Seen::Whole(bytes.to_vec()));
                }
                Line::Long(piece) => {
                    assert!(!piece.is_empty(), "an empty piece");
                    assert!(piece.len() <= limits.line.max(chunk), "a piece too big");
                    long.extend_from_slice(piece);
                }
                Line::LongEnd => seen.push(Seen::Long(std::mem::take(&mut long))),
            }
            ControlFlow::Continue(())
        };
        let mut lines = Lines::new(limits);
        let mut stopped = false;
        for piece in output.chunks(chunk) {
            if lines.feed(piece, &mut on_line).is_break() {
                stopped = true;
                break;
            }
        }
        if !stopped {
            let _ = lines.finish(&mut on_line);
        }
        (seen, stopped)
    }

    fn whole(text: &str) -> Seen {
        Seen::Whole(text.as_bytes().to_vec())
    }

    fn long(text: &str) -> Seen {
        Seen::Long(text.as_bytes().to_vec())
    }

    const ROOMY: OutputLimits = OutputLimits {
        total: 1024,
        line: 8,
    };

    #[test]
    fn output_is_cut_into_lines_whatever_the_pieces() {
        for chunk in [1, 2, 3, 7, 1024] {
            let (seen, stopped) = cut(b"one\ntwo\n\nthree", ROOMY, chunk);
            assert_eq!(
                seen,
                [whole("one"), whole("two"), whole(""), whole("three")],
                "{chunk}"
            );
            assert!(!stopped);
        }
        assert_eq!(cut(b"", ROOMY, 3).0, Vec::<Seen>::new());
        assert_eq!(cut(b"\n", ROOMY, 3).0, [whole("")]);
        assert_eq!(cut(b"a\r\n", ROOMY, 3).0, [whole("a\r")]);
    }

    #[test]
    fn a_line_longer_than_the_limit_is_passed_on_in_pieces() {
        for chunk in [1, 4, 1024] {
            let (seen, _) = cut(b"12345678\n123456789\nok\nabcdefghi", ROOMY, chunk);
            assert_eq!(
                seen,
                [
                    whole("12345678"),
                    long("123456789"),
                    whole("ok"),
                    long("abcdefghi")
                ],
                "{chunk}"
            );
        }
    }

    #[test]
    fn reading_stops_at_the_total_limit() {
        let limits = OutputLimits { total: 6, line: 8 };
        for chunk in [1, 2, 1024] {
            // Six bytes: "ab\ncd" and nothing after, not even "cd" as a line.
            let (seen, stopped) = cut(b"ab\ncdef\ngh\n", limits, chunk);
            assert_eq!(seen, [whole("ab")], "{chunk}");
            assert!(stopped, "{chunk}");
        }
        // Exactly the limit is still read whole.
        let (seen, stopped) = cut(b"ab\ncd\n", OutputLimits { total: 6, line: 8 }, 6);
        assert_eq!(seen, [whole("ab"), whole("cd")]);
        assert!(!stopped);
        // A line already too long when the limit cuts it is passed on.
        let limits = OutputLimits { total: 7, line: 2 };
        for chunk in [1, 3, 1024] {
            let (seen, stopped) = cut(b"ab\ncdefgh\n", limits, chunk);
            assert_eq!(seen, [whole("ab"), long("cdef")], "{chunk}");
            assert!(stopped, "{chunk}");
        }
        // One that still fits is not: it is read whole next time.
        let limits = OutputLimits { total: 5, line: 8 };
        let (seen, stopped) = cut(b"ab\ncdef\n", limits, 1);
        assert_eq!(seen, [whole("ab")]);
        assert!(stopped);
    }

    #[test]
    fn a_long_line_comes_whole_in_pieces_without_being_held() {
        let limits = OutputLimits {
            total: 1 << 20,
            line: 4096,
        };
        let text: Vec<u8> = b"0123456789".iter().copied().cycle().take(50_000).collect();
        let mut output = text.clone();
        output.push(b'\n');
        output.extend_from_slice(b"next");
        for chunk in [1, 100, 4095, 4096, 4097, 1 << 20] {
            let (seen, _) = cut(&output, limits, chunk);
            assert_eq!(seen, [Seen::Long(text.clone()), whole("next")], "{chunk}");
        }
        // One byte over the limit, ended by the end of the output.
        let (seen, _) = cut(&text[..4097], limits, 4097);
        assert_eq!(seen, [Seen::Long(text[..4097].to_vec())]);
        let (seen, _) = cut(&text[..4096], limits, 4097);
        assert_eq!(seen, [Seen::Whole(text[..4096].to_vec())]);
    }

    #[test]
    fn a_line_handler_that_breaks_stops_the_feed() {
        let mut lines = Lines::new(ROOMY);
        let mut count = 0;
        let mut on_line = |_: Line<'_>| {
            count += 1;
            ControlFlow::Break(())
        };
        assert!(lines.feed(b"a\nb\nc\n", &mut on_line).is_break());
        assert_eq!(count, 1);
        // A piece of a line too long can stop it too, held or not.
        for (held, rest) in [(&b"abc"[..], &b"defghi\n"[..]), (b"", b"abcdefghi")] {
            let mut lines = Lines::new(ROOMY);
            let mut pieces = 0;
            let mut on_piece = |_: Line<'_>| {
                pieces += 1;
                ControlFlow::Break(())
            };
            assert!(lines.feed(held, &mut on_piece).is_continue());
            assert!(lines.feed(rest, &mut on_piece).is_break());
            assert_eq!(pieces, 1);
        }
        let mut lines = Lines::new(ROOMY);
        let mut never = |_: Line<'_>| ControlFlow::Break(());
        assert!(lines.finish(&mut never).is_continue());
        assert!(lines.feed(b"tail", &mut never).is_continue());
        assert!(lines.finish(&mut never).is_break());
    }

    /// The lines a real program prints, read with `limits`.
    async fn printed(
        command: &SystemCommand,
        limits: OutputLimits,
        stop_after: usize,
    ) -> (Result<(), RunError>, Vec<String>) {
        // Far below the mutation run's timeout: a reader that never stops
        // fails here instead of hanging the run.
        let mut seen = Vec::new();
        let result = runner(Duration::from_secs(5))
            .read_lines(command, limits, |line| {
                seen.push(match line {
                    Line::Whole(bytes) => String::from_utf8_lossy(bytes).into_owned(),
                    Line::Long(piece) => format!("<piece of {}>", piece.len()),
                    Line::LongEnd => "<end>".to_owned(),
                });
                if seen.len() >= stop_after {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .await;
        (result, seen)
    }

    const WIDE: OutputLimits = OutputLimits {
        total: 1 << 20,
        line: 1024,
    };

    #[test]
    fn a_programs_lines_are_read_as_it_prints_them() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/printf", ["one\\ntwo\\nthree"]);
            let (result, seen) = printed(&command, WIDE, usize::MAX).await;
            result.unwrap();
            assert_eq!(seen, ["one", "two", "three"]);
        });
    }

    #[test]
    fn a_program_that_fails_after_printing_fails() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/cat", ["/nonexistent/rakitra-test"]);
            let (result, seen) = printed(&command, WIDE, usize::MAX).await;
            assert!(matches!(result, Err(RunError::Exit(Some(1)))), "{result:?}");
            assert_eq!(seen, Vec::<String>::new());
            let missing = SystemCommand::new("/nonexistent/rakitra-test", Vec::<OsString>::new());
            let (result, _) = printed(&missing, WIDE, usize::MAX).await;
            assert!(matches!(result, Err(RunError::Spawn(_))), "{result:?}");
        });
    }

    #[test]
    fn a_program_that_prints_without_end_is_stopped_by_the_limits() {
        while_forking(async {
            // `yes` never stops by itself: the reader must stop it.
            let command = SystemCommand::new("/usr/bin/yes", ["line"]);
            let started = std::time::Instant::now();
            let (result, seen) = printed(&command, WIDE, 3).await;
            result.unwrap();
            assert_eq!(seen, ["line", "line", "line"]);
            let limits = OutputLimits {
                total: 100,
                line: 1024,
            };
            let (result, seen) = printed(&command, limits, usize::MAX).await;
            result.unwrap();
            assert_eq!(seen.len(), 20);
            assert!(started.elapsed() < Duration::from_secs(10));
        });
    }

    #[test]
    fn a_program_that_prints_too_slowly_times_out() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/sleep", ["60"])
                .with_timeout(Duration::from_millis(100));
            let (result, seen) = printed(&command, WIDE, usize::MAX).await;
            assert!(matches!(result, Err(RunError::TimedOut)), "{result:?}");
            assert_eq!(seen, Vec::<String>::new());
        });
    }

    #[test]
    fn a_programs_environment_is_empty_when_its_lines_are_read() {
        while_forking(async {
            let command = SystemCommand::new("/usr/bin/env", Vec::<OsString>::new());
            let (result, seen) = printed(&command, WIDE, usize::MAX).await;
            result.unwrap();
            assert!(seen.is_empty(), "{seen:?}");
        });
    }

    #[test]
    fn a_programs_own_variables_are_given_wherever_it_is_started() {
        while_forking(async {
            let env = || SystemCommand::new("/usr/bin/env", Vec::<OsString>::new());
            let (result, seen) = printed(&env().with_env("MARK", "x"), WIDE, usize::MAX).await;
            result.unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            let test = |script: &str| SystemCommand::new("/bin/sh", ["-c", script]);
            let from = test("echo \"$MARK\"").with_env("MARK", "from");
            let to = test("read -r got && [ \"$got$MARK\" = fromto ]").with_env("MARK", "to");
            ProcessRunner::default().pipe(&from, &to).await.unwrap();
        });
    }

    #[tokio::test]
    async fn the_fake_prints_as_scripted() {
        let fake = FakeRunner::default();
        fake.print_next(JOURNALCTL, "a\nb");
        fake.fail_next(JOURNALCTL, Some(1));
        let command = SystemCommand::new(JOURNALCTL, ["--quiet"]);
        let mut seen = Vec::new();
        let result = fake
            .read_lines(&command, WIDE, |line| {
                seen.push(format!("{line:?}"));
                ControlFlow::Continue(())
            })
            .await;
        assert!(matches!(result, Err(RunError::Exit(Some(1)))));
        assert_eq!(seen, ["Whole([97])", "Whole([98])"]);
        let result = fake
            .read_lines(&command, WIDE, |_| ControlFlow::Continue(()))
            .await;
        assert!(result.is_ok());
        assert_eq!(fake.lines(), ["/usr/bin/journalctl --quiet"; 2]);
    }

    #[tokio::test]
    async fn an_attached_run_that_ended_takes_a_resize_and_a_kill() {
        let mut child = tokio::process::Command::new("/bin/true").spawn().unwrap();
        Attached::window_changed(&mut child);
        child.wait().await.unwrap();

        Attached::window_changed(&mut child);
        Attached::kill(&mut child);
    }

    #[test]
    fn the_environment_of_a_command_is_printed_by_name_only() {
        let env = CommandEnv(vec![("TOKEN".to_owned(), "hunter2".to_owned().into())]);

        assert_eq!(format!("{env:?}"), "[\"TOKEN\"]");
    }
}
