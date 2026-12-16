//! How a request reaches rakitrad ([ADR 0016]): its socket on this
//! machine, or `ssh <host> rakitra bridge` for an `ssh://` remote.
//!
//! - `ssh` is the one on `PATH`, run without a shell, with the arguments
//!   of [`SshAddress::ssh_args`]. Its stderr is the CLI's, so its prompts
//!   and host key warnings are seen; host keys, agents and sign-in are
//!   left to `ssh` and the person's own config.
//! - HTTP goes through its stdin and stdout, with the client's deadline.
//! - When the request is done, `ssh` gets the end of its stdin and a grace
//!   period to end; after it, `ssh` is killed. When it was killed in the
//!   middle of a prompt with echo off, the terminal mode saved before it
//!   started is put back.
//! - When `ssh` failed, the failure says so with its exit status: its own
//!   message is already on stderr.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport

use std::ffi::OsString;
use std::io;
use std::os::fd::AsFd;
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
}

impl Default for Ssh {
    fn default() -> Self {
        Self {
            program: OsString::from("ssh"),
            args: Vec::new(),
            grace: SSH_GRACE,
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
    let terminal = SavedTerminal::save(io::stdin());
    let mut child = Command::new(&command.program)
        .args(&command.args)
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
        terminal.restore();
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

/// `failure`, saying that `ssh` ended with `status`.
fn ssh_failed(status: ExitStatus, failure: Failure) -> Failure {
    Failure {
        message: format!(
            "ssh failed ({status}), with its message above if it gave one: {}",
            failure.message
        ),
        ..failure
    }
}

fn transport(message: String) -> Failure {
    Failure {
        exit: EXIT_FAILURE,
        code: "transport_failed".to_owned(),
        message,
    }
}

/// The mode of a terminal before `ssh` ran: stdin's, if it is one.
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
    fn restore(&self) {
        if let Some(mode) = &self.mode {
            // Nothing else can be done when the terminal refuses.
            let _ = termios::tcsetattr(&self.fd, OptionalActions::Now, mode);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
