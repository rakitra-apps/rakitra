//! Runs a binary under test and reads its log (stderr) with deadlines.

use std::fmt;
use std::io::{self, BufRead, BufReader};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Log lines kept for the test before the forwarding thread waits for it
/// to read them: far more than any test logs.
const LOG_LINES: usize = 4096;

/// A running process whose stderr is read line by line on a thread, so
/// waiting for a line can time out. Dropping it kills the process, so a
/// failed test leaves nothing behind.
#[derive(Debug)]
pub struct Process {
    child: Child,
    lines: Option<Receiver<String>>,
    /// Disconnects when the forwarding thread ends: when the process
    /// closes stderr, or writes a line once nobody reads the log.
    reader_done: Receiver<()>,
}

/// Why waiting on the log stopped without what was asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum Waited {
    /// The patience ran out; holds the log read meanwhile.
    Timeout(String),
    /// The log ended: the process closed stderr or exited. Holds the log.
    Ended(String),
    /// [`Process::stop_reading_the_log`] was called before.
    NotReading,
}

impl fmt::Display for Waited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout(log) => write!(f, "no answer within the patience; the log:\n{log}"),
            Self::Ended(log) => write!(f, "the log ended; it was:\n{log}"),
            Self::NotReading => f.write_str("the log is no longer read"),
        }
    }
}

impl std::error::Error for Waited {}

impl Process {
    /// Starts `command` with its stderr piped to this harness. Its stdin
    /// and stdout stay as the command sets them.
    ///
    /// # Errors
    ///
    /// When the process cannot be started.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut child = command.stderr(Stdio::piped()).spawn()?;
        let stderr = child.stderr.take().map(BufReader::new);
        let (send, lines) = mpsc::sync_channel(LOG_LINES);
        let (done, reader_done) = mpsc::sync_channel::<()>(0);
        std::thread::spawn(move || {
            // Dropped when the thread ends, which `reader_done` sees.
            let _done = done;
            for line in stderr.into_iter().flat_map(BufRead::lines) {
                // A line that is not UTF-8 ends the log like a closed pipe.
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            lines: Some(lines),
            reader_done,
        })
    }

    /// The process id.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Reads the log until a line contains `needle`, and returns the log
    /// up to and including that line, one `\n` after each line.
    ///
    /// # Errors
    ///
    /// [`Waited`] when `patience` runs out, the log ends first, or the log
    /// is no longer read.
    pub fn wait_for(&self, needle: &str, patience: Duration) -> Result<String, Waited> {
        self.read(Some(needle), patience)
    }

    /// Reads the log until it ends and returns all of it.
    ///
    /// # Errors
    ///
    /// [`Waited::Timeout`] when `patience` runs out first, and
    /// [`Waited::NotReading`] when the log is no longer read.
    pub fn read_to_end(&self, patience: Duration) -> Result<String, Waited> {
        match self.read(None, patience) {
            Err(Waited::Ended(log)) => Ok(log),
            other => other,
        }
    }

    fn read(&self, needle: Option<&str>, patience: Duration) -> Result<String, Waited> {
        let lines = self.lines.as_ref().ok_or(Waited::NotReading)?;
        let start = Instant::now();
        let mut log = String::new();
        loop {
            match lines.recv_timeout(patience.saturating_sub(start.elapsed())) {
                Ok(line) => {
                    log.push_str(&line);
                    log.push('\n');
                    if needle.is_some_and(|needle| line.contains(needle)) {
                        return Ok(log);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Err(Waited::Timeout(log)),
                Err(RecvTimeoutError::Disconnected) => return Err(Waited::Ended(log)),
            }
        }
    }

    /// Stops reading the log. The next line the process writes ends the
    /// forwarding thread, which closes the read end of its stderr pipe.
    pub fn stop_reading_the_log(&mut self) {
        self.lines = None;
    }

    /// Waits up to `patience` for the forwarding thread to end, and
    /// returns whether it did: after that, writing to stderr fails with
    /// `EPIPE` in the process.
    #[must_use]
    pub fn wait_for_the_log_to_close(&self, patience: Duration) -> bool {
        self.reader_done.recv_timeout(patience) == Err(RecvTimeoutError::Disconnected)
    }

    /// Sends the signal `name` (such as `TERM`) with the system's `kill`.
    ///
    /// # Errors
    ///
    /// When `kill` cannot run or fails, for example because the process
    /// has exited or the name is unknown.
    pub fn signal(&self, name: &str) -> io::Result<()> {
        // From the child itself, so the signal can only reach this process.
        let status = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.child.id().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("kill -{name} failed: {status}")))
        }
    }

    /// Waits up to `patience` for the process to exit. When it does not,
    /// kills it and returns `None`.
    ///
    /// # Errors
    ///
    /// When waiting for the process fails.
    pub fn exit_status(&mut self, patience: Duration) -> io::Result<Option<ExitStatus>> {
        // From the child itself: the kill below must reach this process.
        let pid = self.child.id().to_string();
        let child = &mut self.child;
        std::thread::scope(|scope| {
            let (send, exited) = mpsc::sync_channel(1);
            scope.spawn(move || {
                // The channel has room for this one message.
                let _ = send.send(child.wait());
            });
            if let Ok(status) = exited.recv_timeout(patience) {
                status.map(Some)
            } else {
                // Ends the wait above, so the scope can close.
                let _ = Command::new("kill").args(["-KILL", &pid]).status();
                Ok(None)
            }
        })
    }

    /// Reads the rest of the log and waits for the process to exit, both
    /// within `patience`, and returns its status and that log.
    ///
    /// # Errors
    ///
    /// [`Waited::Timeout`] when the log does not end or the process does
    /// not exit in time (it is then killed), and [`Waited::NotReading`]
    /// when the log is no longer read.
    pub fn finish(&mut self, patience: Duration) -> Result<(ExitStatus, String), Waited> {
        let start = Instant::now();
        let log = self.read_to_end(patience)?;
        match self.exit_status(patience.saturating_sub(start.elapsed())) {
            Ok(Some(status)) => Ok((status, log)),
            _ => Err(Waited::Timeout(log)),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Fails only when the process has exited already, which is fine.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;

    use super::*;
    use crate::PATIENCE;

    /// Long enough for a line already written to arrive, short enough to
    /// keep the tests that expect a timeout quick.
    const SHORT: Duration = Duration::from_millis(200);

    fn sh(script: &str) -> Process {
        Process::spawn(Command::new("/bin/sh").args(["-c", script])).unwrap()
    }

    /// Logs `ready`, then each line it reads from stdin, until stdin closes.
    fn echo() -> Process {
        Process::spawn(
            Command::new("/bin/sh")
                .args([
                    "-c",
                    "echo ready >&2; while read -r line; do echo \"$line\" >&2; done; exec tail -f /dev/null",
                ])
                .stdin(Stdio::piped()),
        )
        .unwrap()
    }

    fn say(process: &mut Process, line: &str) {
        let stdin = process.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    #[test]
    fn wait_for_returns_the_log_up_to_the_line() {
        let mut process = echo();
        assert_eq!(process.wait_for("ready", PATIENCE).unwrap(), "ready\n");

        say(&mut process, "one");
        say(&mut process, "two words");
        say(&mut process, "three");

        assert_eq!(
            process.wait_for("words", PATIENCE).unwrap(),
            "one\ntwo words\n"
        );
        assert_eq!(process.wait_for("three", PATIENCE).unwrap(), "three\n");
    }

    #[test]
    fn wait_for_times_out_with_the_log_read_meanwhile() {
        let process = echo();

        assert_eq!(
            process.wait_for("never", SHORT),
            Err(Waited::Timeout("ready\n".into()))
        );
    }

    #[test]
    fn wait_for_reports_a_log_that_ends_first() {
        let mut process = sh("echo booting >&2; echo boom >&2; exit 3");

        assert_eq!(
            process.wait_for("ready", PATIENCE),
            Err(Waited::Ended("booting\nboom\n".into()))
        );
        assert_eq!(
            process.exit_status(PATIENCE).unwrap().unwrap().code(),
            Some(3)
        );
    }

    #[test]
    fn a_line_that_is_not_utf8_ends_the_log() {
        let process = sh("echo before >&2; printf '\\377\\n' >&2; echo after >&2");

        assert_eq!(process.read_to_end(PATIENCE), Ok("before\n".into()));
    }

    #[test]
    fn a_log_no_longer_read_cannot_be_waited_on() {
        let mut process = echo();
        process.stop_reading_the_log();

        assert_eq!(process.wait_for("ready", PATIENCE), Err(Waited::NotReading));
        assert_eq!(process.read_to_end(PATIENCE), Err(Waited::NotReading));
        assert_eq!(process.finish(PATIENCE), Err(Waited::NotReading));
    }

    #[test]
    fn the_log_closes_at_the_first_line_nobody_reads() {
        let mut process = echo();
        process.wait_for("ready", PATIENCE).unwrap();
        process.stop_reading_the_log();
        assert!(!process.wait_for_the_log_to_close(SHORT));

        say(&mut process, "unread");

        assert!(process.wait_for_the_log_to_close(PATIENCE));
        // The process itself goes on.
        assert!(process.child.try_wait().unwrap().is_none());
    }

    #[test]
    fn a_signal_reaches_the_process() {
        let mut process = echo();
        process.wait_for("ready", PATIENCE).unwrap();

        process.signal("TERM").unwrap();

        let status = process.exit_status(PATIENCE).unwrap().unwrap();
        assert_eq!(status.signal(), Some(15));
    }

    #[test]
    fn a_failed_signal_is_an_error() {
        let mut process = sh("exit 0");
        assert!(process.exit_status(PATIENCE).unwrap().unwrap().success());

        // Exited and reaped, so `kill` finds nothing.
        let error = process.signal("TERM").unwrap_err();
        assert!(
            error.to_string().starts_with("kill -TERM failed: "),
            "{error}"
        );

        let running = echo();
        let error = running.signal("NOSUCHSIGNAL").unwrap_err();
        assert!(
            error.to_string().starts_with("kill -NOSUCHSIGNAL failed: "),
            "{error}"
        );
    }

    #[test]
    fn a_process_that_does_not_exit_in_time_is_killed() {
        let mut process = echo();

        assert_eq!(process.exit_status(SHORT).unwrap(), None);

        let status = process.child.try_wait().unwrap().unwrap();
        assert_eq!(status.signal(), Some(9));
    }

    #[test]
    fn finish_returns_the_status_and_the_rest_of_the_log() {
        let mut process = sh("echo first >&2; echo second >&2; exit 4");
        process.wait_for("first", PATIENCE).unwrap();

        let (status, log) = process.finish(PATIENCE).unwrap();

        assert_eq!(status.code(), Some(4));
        assert_eq!(log, "second\n");
    }

    #[test]
    fn finish_times_out_when_the_log_stays_open() {
        let mut process = echo();

        assert_eq!(
            process.finish(SHORT),
            Err(Waited::Timeout("ready\n".into()))
        );
    }

    #[test]
    fn finish_times_out_when_the_process_outlives_its_log() {
        let mut process = sh("echo closing >&2; exec 2>&-; exec tail -f /dev/null");

        assert_eq!(
            process.finish(SHORT),
            Err(Waited::Timeout("closing\n".into()))
        );
        // It was killed on the way out.
        assert_eq!(process.child.try_wait().unwrap().unwrap().signal(), Some(9));
    }

    #[test]
    fn dropping_a_process_kills_it() {
        let process = echo();
        process.wait_for("ready", PATIENCE).unwrap();
        let entry = format!("/proc/{}", process.id());
        assert!(Path::new(&entry).exists());

        drop(process);

        assert!(!Path::new(&entry).exists());
    }

    #[test]
    fn a_program_that_does_not_exist_is_an_error() {
        let error = Process::spawn(&mut Command::new("/nonexistent/program")).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn waited_says_what_happened() {
        assert_eq!(
            Waited::Timeout("a\n".into()).to_string(),
            "no answer within the patience; the log:\na\n"
        );
        assert_eq!(
            Waited::Ended("b\n".into()).to_string(),
            "the log ended; it was:\nb\n"
        );
        assert_eq!(Waited::NotReading.to_string(), "the log is no longer read");
    }
}
