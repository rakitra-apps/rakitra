//! How a request reaches rakitrad ([ADR 0016]): its socket on this
//! machine, or `ssh <host> rakitra bridge` for an `ssh://` remote.
//!
//! - `ssh` is the one on `PATH`, run without a shell, with the arguments
//!   of [`SshAddress::ssh_args`], and `-o BatchMode=yes` with
//!   `--no-input`. Its stderr is the CLI's, so its prompts and host key
//!   warnings are seen; host keys, agents and sign-in are left to `ssh`
//!   and the person's own config.
//! - HTTP goes through its stdin and stdout, with the client's deadline.
//! - When the request is done, `ssh` gets the end of its stdin and a grace
//!   period to end; after it, `ssh` is killed. When it was killed in the
//!   middle of a prompt with echo off, the mode of the controlling
//!   terminal, saved before it started, is put back.
//! - When `ssh` (exit status 255) or `rakitra bridge` on the server failed,
//!   the failure says which, with the exit status: their own message is
//!   already on stderr.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use rakitra_client::{Client, SessionToken};
use rustix::termios::{self, OptionalActions, Termios};
use tokio::process::Command;

use crate::remote::{Address, SshAddress};
use crate::{Context, EXIT_FAILURE, Failure};

/// How long `ssh` may take to end after the request is done.
const SSH_GRACE: Duration = Duration::from_secs(5);

/// The `ssh` that is run: the program, and arguments that go before
/// those of the address. Tests put a fake one in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ssh {
    /// The program, looked up on `PATH` when it has no `/`.
    pub program: OsString,
    /// Arguments before those of the address.
    pub args: Vec<OsString>,
    /// How long `ssh` may take to end after the request is done.
    pub grace: Duration,
    /// Never ask: `--no-input`.
    pub batch: bool,
}

impl Default for Ssh {
    fn default() -> Self {
        Self {
            program: OsString::from("ssh"),
            args: Vec::new(),
            grace: SSH_GRACE,
            batch: false,
        }
    }
}

/// Connects to rakitrad at `address`, with `token` when given, and runs
/// `call` on a runtime of its own.
pub(crate) fn request<T>(
    context: &Context,
    address: &Address,
    token: Option<SessionToken>,
    call: impl AsyncFnOnce(&mut Client) -> Result<T, rakitra_client::Error>,
) -> Result<T, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| transport(format!("cannot start the async runtime: {error}")))?;
    runtime.block_on(async {
        match address {
            Address::Local => {
                let mut client = Client::connect(&context.socket)
                    .await
                    .map_err(|error| Failure::from(&error))?;
                if let Some(token) = token {
                    client.set_token(token);
                }
                call(&mut client)
                    .await
                    .map_err(|error| Failure::from(&error))
            }
            Address::Ssh(ssh) => over_ssh(&context.ssh, ssh, token, call).await,
        }
    })
}

/// Runs `call` over `ssh <host> rakitra bridge`.
async fn over_ssh<T>(
    command: &Ssh,
    address: &SshAddress,
    token: Option<SessionToken>,
    call: impl AsyncFnOnce(&mut Client) -> Result<T, rakitra_client::Error>,
) -> Result<T, Failure> {
    let terminal = open_terminal(Path::new(CONTROLLING_TERMINAL)).map(SavedTerminal::save);
    let batch = command.batch.then_some(["-o", "BatchMode=yes"]);
    let mut child = Command::new(&command.program)
        .args(&command.args)
        .args(batch.into_iter().flatten())
        .args(address.ssh_args())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| transport(format!("cannot run ssh: {error}")))?;
    // Both were asked as pipes, so both are there.
    let pipes = child.stdin.take().zip(child.stdout.take());
    let outcome = match pipes {
        Some((stdin, stdout)) => {
            async {
                let mut client = Client::over(tokio::io::join(stdout, stdin)).await?;
                if let Some(token) = token {
                    client.set_token(token);
                }
                call(&mut client).await
            }
            .await
        }
        None => Err(rakitra_client::Error::Connect(io::Error::other(
            "ssh has no pipes",
        ))),
    };
    // The client is gone with its end of the pipes: ssh sees the end of
    // its stdin and ends the session.
    let exited = if let Ok(Ok(status)) = tokio::time::timeout(command.grace, child.wait()).await {
        Some(status)
    } else {
        let _ = child.kill().await;
        if let Some(terminal) = &terminal {
            terminal.restore();
        }
        None
    };
    outcome.map_err(|error| {
        let failure = Failure::from(&error);
        match exited {
            Some(status) if failure.code == "transport_failed" && !status.success() => {
                ssh_failed(status, failure)
            }
            _ => failure,
        }
    })
}

/// `failure`, saying what ended with `status`: `ssh` itself exits with
/// 255, and with the status of `rakitra bridge` on the server otherwise.
fn ssh_failed(status: ExitStatus, failure: Failure) -> Failure {
    let what = match status.code() {
        Some(SSH_ERROR) | None => format!("ssh failed ({status})"),
        Some(SHELL_NOT_FOUND) => format!(
            "the server could not run `rakitra bridge` ({status}): is rakitra installed there?"
        ),
        Some(_) => format!("`rakitra bridge` on the server failed ({status})"),
    };
    Failure {
        message: format!(
            "{what}, with its message above if it gave one: {}",
            failure.message
        ),
        ..failure
    }
}

/// The exit status of `ssh` for its own errors.
const SSH_ERROR: i32 = 255;
/// The exit status of a shell that did not find the command.
const SHELL_NOT_FOUND: i32 = 127;

fn transport(message: String) -> Failure {
    Failure {
        exit: EXIT_FAILURE,
        code: "transport_failed".to_owned(),
        message,
    }
}

/// The controlling terminal, where `ssh` asks for passwords and
/// passphrases.
const CONTROLLING_TERMINAL: &str = "/dev/tty";

/// The terminal at `path`, if it can be opened: a run without a
/// controlling terminal has none.
fn open_terminal(path: &Path) -> Option<File> {
    File::options().read(true).write(true).open(path).ok()
}

/// The mode of a terminal before `ssh` ran.
struct SavedTerminal<Fd: AsFd> {
    fd: Fd,
    mode: Option<Termios>,
}

impl<Fd: AsFd> SavedTerminal<Fd> {
    fn save(fd: Fd) -> Self {
        let mode = termios::tcgetattr(&fd).ok();
        Self { fd, mode }
    }

    /// Puts the mode back: `ssh` was killed, maybe in the middle of a
    /// passphrase prompt with echo off.
    /// Only a mode that changed is put back: setting it from a run in the
    /// background would stop that run with `SIGTTOU`.
    fn restore(&self) {
        let Some(mode) = &self.mode else {
            return;
        };
        if termios::tcgetattr(&self.fd).is_ok_and(|now| same_mode(&now, mode)) {
            return;
        }
        // Nothing else can be done when the terminal refuses.
        let _ = termios::tcsetattr(&self.fd, OptionalActions::Now, mode);
    }
}

/// Whether `a` and `b` have the same modes: those a prompt changes.
fn same_mode(a: &Termios, b: &Termios) -> bool {
    a.input_modes == b.input_modes
        && a.output_modes == b.output_modes
        && a.control_modes == b.control_modes
        && a.local_modes == b.local_modes
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
