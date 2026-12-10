//! Runs the host programs the harness needs (QEMU, OpenSSH, curl,
//! sha512sum): never through a shell, by absolute path, with an empty
//! environment and a deadline (docs/dev/coding-standards.md).
//!
//! [`Runner`] is the seam the tests use: [`System`] runs real programs,
//! and the tests of the code above it use a fake that answers in process.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;

/// How often a running program is checked for its exit.
const POLL: Duration = Duration::from_millis(20);

/// The most output kept from one stream of one program: 1 MiB. The rest is
/// read and dropped, so the program never blocks on a full pipe.
const MAX_OUTPUT: u64 = 1 << 20;

/// A program and its arguments, run without a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    program: PathBuf,
    args: Vec<OsString>,
    stdin: Option<PathBuf>,
}

impl Cmd {
    /// A command for `program`, which must be an absolute path.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            stdin: None,
        }
    }

    /// Adds one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    /// Adds arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    /// Feeds the file at `path` to the program's stdin.
    #[must_use]
    pub fn stdin(mut self, path: impl Into<PathBuf>) -> Self {
        self.stdin = Some(path.into());
        self
    }

    /// The program.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The arguments.
    #[must_use]
    pub fn argv(&self) -> &[OsString] {
        &self.args
    }

    /// The file fed to stdin, if any.
    #[must_use]
    pub fn stdin_file(&self) -> Option<&Path> {
        self.stdin.as_deref()
    }

    /// The command as one line for logs: arguments separated by spaces,
    /// not quoted. Never run it.
    #[must_use]
    pub fn display(&self) -> String {
        let mut line = self.program.to_string_lossy().into_owned();
        for arg in &self.args {
            line.push(' ');
            line.push_str(&arg.to_string_lossy());
        }
        line
    }

    /// A [`Command`] with nothing inherited: no environment, stdin from the
    /// chosen file or nothing.
    fn command(&self) -> Result<Command, ExecError> {
        if !self.program.is_absolute() {
            return Err(ExecError::NotAbsolute {
                program: self.program.clone(),
            });
        }
        let stdin = match &self.stdin {
            Some(path) => Stdio::from(File::open(path).map_err(|source| ExecError::Stdin {
                path: path.clone(),
                source,
            })?),
            None => Stdio::null(),
        };
        let mut command = Command::new(&self.program);
        command.args(&self.args).env_clear().stdin(stdin);
        Ok(command)
    }
}

/// How a program that ran to its end finished.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Output {
    /// Its exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    /// What it wrote to stdout, up to 1 MiB.
    pub stdout: Vec<u8>,
    /// What it wrote to stderr, up to 1 MiB.
    pub stderr: Vec<u8>,
}

impl Output {
    /// Whether it exited with code 0.
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Stdout as text, with invalid UTF-8 replaced.
    #[must_use]
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Stderr as text, with invalid UTF-8 replaced.
    #[must_use]
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Why a program could not be run to its end.
#[derive(Debug, Error)]
pub enum ExecError {
    /// The program is not an absolute path.
    #[error("{} is not an absolute path", program.display())]
    NotAbsolute {
        /// The program.
        program: PathBuf,
    },
    /// The file for stdin cannot be opened.
    #[error("cannot open {} for stdin", path.display())]
    Stdin {
        /// The file.
        path: PathBuf,
        /// What opening it failed with.
        #[source]
        source: io::Error,
    },
    /// The file for the program's log cannot be created.
    #[error("cannot create the log {}", path.display())]
    Log {
        /// The file.
        path: PathBuf,
        /// What creating it failed with.
        #[source]
        source: io::Error,
    },
    /// The program cannot be started, waited for or stopped.
    #[error("cannot run {}", program.display())]
    Io {
        /// The program.
        program: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// The program did not finish in time and was killed.
    #[error("{} did not finish within {} s and was killed", program.display(), after.as_secs())]
    TimedOut {
        /// The program.
        program: PathBuf,
        /// The deadline it missed.
        after: Duration,
    },
}

/// A program running in the background, killed when dropped.
pub trait Process {
    /// Whether it has exited, without waiting.
    ///
    /// # Errors
    ///
    /// When its state cannot be read.
    fn has_exited(&mut self) -> Result<bool, ExecError>;

    /// Waits up to `timeout` for it to exit; whether it did.
    ///
    /// # Errors
    ///
    /// When its state cannot be read.
    fn wait(&mut self, timeout: Duration) -> Result<bool, ExecError>;

    /// Kills it and reaps it.
    ///
    /// # Errors
    ///
    /// When it cannot be killed or reaped.
    fn kill(&mut self) -> Result<(), ExecError>;
}

/// Runs programs and passes time: real ones in [`System`], scripted ones
/// in the tests.
pub trait Runner {
    /// Runs `cmd` to its end, killing it after `timeout`.
    ///
    /// # Errors
    ///
    /// [`ExecError`] when it cannot be started or misses its deadline. A
    /// program that runs and fails is an [`Output`], not an error.
    fn run(&mut self, cmd: &Cmd, timeout: Duration) -> Result<Output, ExecError>;

    /// Starts `cmd` in the background with stdout and stderr in `log`.
    ///
    /// # Errors
    ///
    /// [`ExecError`] when the log cannot be created or the program started.
    fn start(&mut self, cmd: &Cmd, log: &Path) -> Result<Box<dyn Process>, ExecError>;

    /// Lets `pause` pass, between two attempts at something.
    fn pause(&mut self, pause: Duration);
}

/// The real [`Runner`].
#[derive(Debug, Default, Clone, Copy)]
pub struct System;

impl Runner for System {
    fn run(&mut self, cmd: &Cmd, timeout: Duration) -> Result<Output, ExecError> {
        let mut child = io(
            &cmd.program,
            cmd.command()?
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn(),
        )?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout = thread::spawn(move || read_capped(stdout));
        let stderr = thread::spawn(move || read_capped(stderr));
        let status = wait_for(&mut child, timeout, &cmd.program);
        // The readers end when the program's end of the pipes closes. It has
        // once the program exited or was killed, which `wait_for` saw to
        // unless it failed. Make sure either way rather than wait forever:
        // neither call signals a child that was already reaped.
        let _ = child.kill();
        let _ = child.wait();
        let stdout = io(&cmd.program, joined(stdout))?;
        let stderr = io(&cmd.program, joined(stderr))?;
        Ok(Output {
            code: status?.code(),
            stdout,
            stderr,
        })
    }

    fn start(&mut self, cmd: &Cmd, log: &Path) -> Result<Box<dyn Process>, ExecError> {
        let log_error = |source| ExecError::Log {
            path: log.to_owned(),
            source,
        };
        let out = File::create(log).map_err(log_error)?;
        let err = out.try_clone().map_err(log_error)?;
        let child = cmd
            .command()?
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|source| ExecError::Io {
                program: cmd.program.clone(),
                source,
            })?;
        Ok(Box::new(Background {
            child,
            program: cmd.program.clone(),
        }))
    }

    fn pause(&mut self, pause: Duration) {
        thread::sleep(pause);
    }
}

/// `result` with an I/O error turned into [`ExecError::Io`] for `program`.
fn io<T>(program: &Path, result: io::Result<T>) -> Result<T, ExecError> {
    match result {
        Ok(value) => Ok(value),
        Err(source) => Err(ExecError::Io {
            program: program.to_owned(),
            source,
        }),
    }
}

/// The output a reader thread collected. Reading never panics, so a
/// panicked reader is a bug, reported as an error instead of propagated.
fn joined(reader: thread::JoinHandle<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    match reader.join() {
        Ok(read) => read,
        Err(_) => Err(io::Error::other("output reader panicked")),
    }
}

/// Reads a child's stream to its end, keeping the first [`MAX_OUTPUT`]
/// bytes.
fn read_capped<R: Read>(stream: Option<R>) -> io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    if let Some(stream) = stream {
        let mut limited = stream.take(MAX_OUTPUT);
        limited.read_to_end(&mut kept)?;
        io::copy(&mut limited.into_inner(), &mut io::sink())?;
    }
    Ok(kept)
}

/// Waits for `child` until `timeout`, then kills it.
fn wait_for(child: &mut Child, timeout: Duration, program: &Path) -> Result<ExitStatus, ExecError> {
    let start = Instant::now();
    loop {
        if let Some(status) = io(program, child.try_wait())? {
            return Ok(status);
        }
        if start.elapsed() >= timeout {
            io(program, child.kill())?;
            io(program, child.wait())?;
            return Err(ExecError::TimedOut {
                program: program.to_owned(),
                after: timeout,
            });
        }
        thread::sleep(POLL);
    }
}

/// A [`Process`] started by [`System`].
struct Background {
    child: Child,
    program: PathBuf,
}

impl Process for Background {
    fn has_exited(&mut self) -> Result<bool, ExecError> {
        Ok(io(&self.program, self.child.try_wait())?.is_some())
    }

    fn wait(&mut self, timeout: Duration) -> Result<bool, ExecError> {
        let start = Instant::now();
        loop {
            if self.has_exited()? {
                return Ok(true);
            }
            if start.elapsed() >= timeout {
                return Ok(false);
            }
            thread::sleep(POLL);
        }
    }

    fn kill(&mut self) -> Result<(), ExecError> {
        io(&self.program, self.child.kill())?;
        io(&self.program, self.child.wait())?;
        Ok(())
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        // Already gone, or nothing more can be done: either way it is not
        // left running past its owner.
        let _ = self.kill();
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const TRUE: &str = "/usr/bin/true";
    const FALSE: &str = "/usr/bin/false";
    const CAT: &str = "/usr/bin/cat";
    const TAIL: &str = "/usr/bin/tail";
    const ENV: &str = "/usr/bin/env";
    const HEAD: &str = "/usr/bin/head";

    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn run_true_succeeds_with_no_output() {
        let output = System.run(&Cmd::new(TRUE), LONG).unwrap();
        assert_eq!(
            output,
            Output {
                code: Some(0),
                stdout: vec![],
                stderr: vec![]
            }
        );
        assert!(output.success());
    }

    #[test]
    fn run_false_is_an_output_with_code_one() {
        let output = System.run(&Cmd::new(FALSE), LONG).unwrap();
        assert_eq!(output.code, Some(1));
        assert!(!output.success());
    }

    #[test]
    fn run_feeds_the_stdin_file_and_keeps_stdout() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let input = dir.path().join("in");
        std::fs::write(&input, "hello\n").unwrap();
        let output = System.run(&Cmd::new(CAT).stdin(&input), LONG).unwrap();
        assert_eq!(output.stdout_text(), "hello\n");
    }

    #[test]
    fn run_keeps_stderr_apart_from_stdout() {
        let output = System
            .run(&Cmd::new(CAT).arg("/nonexistent/rakitra-vm"), LONG)
            .unwrap();
        assert_eq!(output.stdout, b"");
        assert!(output.stderr_text().contains("/nonexistent/rakitra-vm"));
    }

    #[test]
    fn run_clears_the_environment() {
        let output = System.run(&Cmd::new(ENV), LONG).unwrap();
        assert!(output.success());
        assert_eq!(output.stdout_text(), "");
    }

    #[test]
    fn run_keeps_only_the_first_mebibyte_and_drains_the_rest() {
        // 3 MiB of zeros; the program must not block on a full pipe.
        let output = System
            .run(&Cmd::new(HEAD).args(["-c", "3145728", "/dev/zero"]), LONG)
            .unwrap();
        assert!(output.success());
        assert_eq!(output.stdout.len(), 1 << 20);
    }

    #[test]
    fn run_kills_a_program_that_misses_its_deadline() {
        let start = Instant::now();
        let error = System
            .run(
                &Cmd::new(TAIL).args(["-f", "/dev/null"]),
                Duration::from_millis(100),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            ExecError::TimedOut { ref program, after } if program == Path::new(TAIL) && after == Duration::from_millis(100)
        ));
        assert!(start.elapsed() < LONG);
    }

    #[test]
    fn run_refuses_a_relative_program() {
        let error = System.run(&Cmd::new("true"), LONG).unwrap_err();
        assert!(
            matches!(error, ExecError::NotAbsolute { ref program } if program == Path::new("true"))
        );
    }

    #[test]
    fn run_reports_a_missing_program() {
        let error = System
            .run(&Cmd::new("/nonexistent/program"), LONG)
            .unwrap_err();
        assert!(
            matches!(error, ExecError::Io { ref program, .. } if program == Path::new("/nonexistent/program"))
        );
    }

    #[test]
    fn run_reports_a_missing_stdin_file() {
        let error = System
            .run(&Cmd::new(CAT).stdin("/nonexistent/input"), LONG)
            .unwrap_err();
        assert!(
            matches!(error, ExecError::Stdin { ref path, .. } if path == Path::new("/nonexistent/input"))
        );
    }

    #[test]
    fn start_logs_output_and_reports_the_exit() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let input = dir.path().join("in");
        std::fs::write(&input, "logged\n").unwrap();
        let log = dir.path().join("log");
        let mut process = System.start(&Cmd::new(CAT).stdin(&input), &log).unwrap();
        assert!(process.wait(LONG).unwrap());
        assert!(process.has_exited().unwrap());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "logged\n");
    }

    #[test]
    fn start_wait_gives_up_on_a_running_program_and_kill_stops_it() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let mut process = System
            .start(
                &Cmd::new(TAIL).args(["-f", "/dev/null"]),
                &dir.path().join("log"),
            )
            .unwrap();
        assert!(!process.has_exited().unwrap());
        assert!(!process.wait(Duration::from_millis(60)).unwrap());
        process.kill().unwrap();
        assert!(process.has_exited().unwrap());
    }

    #[test]
    fn start_reports_a_log_that_cannot_be_created() {
        let error = System
            .start(&Cmd::new(TRUE), Path::new("/nonexistent/dir/log"))
            .err()
            .unwrap();
        assert!(
            matches!(error, ExecError::Log { ref path, .. } if path == Path::new("/nonexistent/dir/log"))
        );
    }

    #[test]
    fn start_reports_a_missing_program() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let error = System
            .start(&Cmd::new("/nonexistent/program"), &dir.path().join("log"))
            .err()
            .unwrap();
        assert!(matches!(error, ExecError::Io { .. }));
    }

    #[test]
    fn start_refuses_a_relative_program() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let error = System
            .start(&Cmd::new("true"), &dir.path().join("log"))
            .err()
            .unwrap();
        assert!(matches!(error, ExecError::NotAbsolute { .. }));
    }

    #[test]
    fn dropping_a_background_process_kills_and_reaps_it() {
        let child = Command::new(TAIL)
            .args(["-f", "/dev/null"])
            .spawn()
            .unwrap();
        let proc_entry = PathBuf::from(format!("/proc/{}", child.id()));
        let process = Background {
            child,
            program: PathBuf::from(TAIL),
        };
        assert!(proc_entry.exists());
        drop(process);
        // A killed but unreaped child would still have its /proc entry.
        assert!(!proc_entry.exists());
    }

    #[test]
    fn pause_lets_the_time_pass() {
        let start = Instant::now();
        System.pause(Duration::from_millis(30));
        assert!(start.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn display_joins_program_and_arguments() {
        let cmd = Cmd::new("/usr/bin/ssh")
            .args(["-p", "2222"])
            .arg("root@host");
        assert_eq!(cmd.display(), "/usr/bin/ssh -p 2222 root@host");
        assert_eq!(cmd.program(), Path::new("/usr/bin/ssh"));
        assert_eq!(cmd.argv(), ["-p", "2222", "root@host"]);
        assert_eq!(cmd.stdin_file(), None);
        assert_eq!(cmd.clone().stdin("/x").stdin_file(), Some(Path::new("/x")));
    }

    #[test]
    fn output_text_replaces_invalid_utf8() {
        let output = Output {
            code: Some(0),
            stdout: vec![b'a', 0xff],
            stderr: vec![0xfe],
        };
        assert_eq!(output.stdout_text(), "a\u{fffd}");
        assert_eq!(output.stderr_text(), "\u{fffd}");
    }

    #[test]
    fn output_without_a_code_is_no_success() {
        assert!(
            !Output {
                code: None,
                ..Output::default()
            }
            .success()
        );
    }
}
