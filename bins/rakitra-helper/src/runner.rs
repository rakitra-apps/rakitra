//! Runs the few system programs the helper needs, without a shell.
//!
//! Each program is named by an absolute path fixed in this crate and gets
//! its arguments as separate strings. It starts with an empty environment,
//! no stdin and no output: nothing it prints reaches the helper's log, so a
//! value passed to it cannot leak there (ADR 0010).

use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::io;
use std::process::Stdio;
use std::time::Duration;

/// `useradd`, from the `passwd` package on Debian and Ubuntu.
pub(crate) const USERADD: &str = "/usr/sbin/useradd";

/// `userdel`, from the same package.
pub(crate) const USERDEL: &str = "/usr/sbin/userdel";

/// `systemctl`.
pub(crate) const SYSTEMCTL: &str = "/usr/bin/systemctl";

/// `systemd-run`, which starts a build step as a transient unit.
pub(crate) const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";

/// `cp`, which a build's first step runs as the app's user.
pub(crate) const CP: &str = "/bin/cp";

/// `git`, which fetches a repository as the app's user.
pub(crate) const GIT: &str = "/usr/bin/git";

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
        }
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

/// Runs system programs. Tests use a fake that records what it is asked.
pub(crate) trait Runner: Send + Sync + 'static {
    /// Runs `command` to the end.
    fn run(&self, command: &SystemCommand) -> impl Future<Output = Result<(), RunError>> + Send;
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

impl Runner for ProcessRunner {
    async fn run(&self, command: &SystemCommand) -> Result<(), RunError> {
        let mut child = tokio::process::Command::new(command.program)
            .args(&command.args)
            .env_clear()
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
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

    use super::*;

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
        pub(crate) failures: Mutex<Vec<(&'static str, Option<i32>)>>,
        /// Run as the next run of a program, to change the system under it.
        pub(crate) hooks: Mutex<Vec<(&'static str, Hook)>>,
        /// Runs that never finish, as a program that hangs.
        pub(crate) holds: Mutex<Vec<&'static str>>,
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
            self.failures.lock().unwrap().push((matching, code));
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

    impl Runner for FakeRunner {
        fn run(
            &self,
            command: &SystemCommand,
        ) -> impl Future<Output = Result<(), RunError>> + Send {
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
            let outcome = match failures
                .iter()
                .position(|(matching, _)| text.contains(matching))
            {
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
            async move {
                if hold {
                    std::future::pending::<()>().await;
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
}
