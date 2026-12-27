//! A terminal inside a container (ADR 0050).
//!
//! The engine client gets the other side of a pseudo terminal as its
//! standard streams, not as its controlling terminal, so a new window size
//! reaches it as `SIGWINCH`. A session lives here between requests:
//! `rakitrad` asks for what it printed and sends what was typed. Ending the
//! client leaves the process in the container running, so each session is
//! started with a random variable and the processes that carry it are
//! killed when it ends.

use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rakitra_core::{ManagementLevel, RequestId};
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{Engine, MAX_TERMINAL_CHUNK, ResourceName, TerminalData, TerminalSize};
use rustix::fs::OFlags;
use rustix::process::{Pid, Signal};
use rustix::pty::OpenptFlags;
use rustix::termios::Winsize;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::time::Instant;
use tracing::{info, warn};

use super::{allow, command, container, host_access, made_by_rakitra, protected};
use crate::runner::{Attached, Runner};
use crate::system::{Failure, System, blocking};

/// The most terminals open at once on a server.
pub(crate) const MAX_TERMINALS: usize = 4;

/// A terminal that nothing was typed into for this long ends.
const IDLE_LIMIT: Duration = Duration::from_mins(10);

/// A terminal that nobody read for this long ends: its reader is gone.
const UNREAD_LIMIT: Duration = Duration::from_secs(60);

/// How long one read waits for something to be printed.
const READ_WAIT: Duration = Duration::from_secs(1);

/// How long a write may take: a program that reads nothing blocks it.
const WRITE_LIMIT: Duration = Duration::from_secs(3);

/// How often a session is checked for being idle.
const CHECK_EVERY: Duration = Duration::from_secs(5);

/// The name of the variable each session is started with.
const MARKER: &str = "RAKITRA_TERMINAL";

/// What runs inside the container: `bash` when it has one, `sh` otherwise.
/// Nothing from a request is part of it.
const SHELL: &str = "if command -v bash >/dev/null 2>&1; then exec bash; fi; exec sh";

/// The open terminals of the server.
#[derive(Debug, Default)]
pub(crate) struct Terminals {
    open: Mutex<HashMap<RequestId, Arc<Session>>>,
}

#[derive(Debug)]
struct Session {
    /// The helper's side of the pseudo terminal, once for each use.
    reader: tokio::sync::Mutex<Receiver>,
    writer: tokio::sync::Mutex<Sender>,
    control: OwnedFd,
    client: Mutex<Box<dyn Attached>>,
    marker: String,
    /// The level it needs: `full` when the container reaches the host.
    needs: ManagementLevel,
    used: Mutex<Used>,
}

#[derive(Debug, Clone, Copy)]
struct Used {
    typed: Instant,
    read: Instant,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn broken(what: &str, error: impl std::fmt::Display) -> Failure {
    Failure::new(HelperFailure::Io, format!("{what}: {error}"))
}

fn gone() -> Failure {
    Failure::new(HelperFailure::NotFound, "no such terminal")
}

fn window(size: TerminalSize) -> Winsize {
    Winsize {
        ws_row: size.rows(),
        ws_col: size.cols(),
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// A pseudo terminal of `size`: the side the helper holds, not blocking,
/// and the side of the program.
fn pseudo_terminal(size: TerminalSize) -> io::Result<(OwnedFd, OwnedFd)> {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    let master = rustix::pty::openpt(flags)?;
    rustix::pty::grantpt(&master)?;
    rustix::pty::unlockpt(&master)?;
    let program = rustix::pty::ioctl_tiocgptpeer(&master, flags)?;
    rustix::termios::tcsetwinsize(&master, window(size))?;
    rustix::fs::fcntl_setfl(&master, OFlags::RDWR | OFlags::NONBLOCK)?;
    Ok((master, program))
}

/// The helper's side as something to read, to write and to resize. These
/// are pipe ends to tokio, which takes any descriptor that does not block.
fn sides(master: OwnedFd) -> io::Result<(Receiver, Sender, OwnedFd)> {
    let reader = Receiver::from_owned_fd_unchecked(master.try_clone()?)?;
    let writer = Sender::from_owned_fd_unchecked(master.try_clone()?)?;
    Ok((reader, writer, master))
}

/// Opens a terminal in the container `name`.
pub(crate) async fn open<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &ResourceName,
    size: TerminalSize,
    ceiling: ManagementLevel,
) -> Result<HelperResponse, Failure> {
    let level = allow(system, engine, ManagementLevel::Manage)
        .await?
        .min(ceiling);
    if level < ManagementLevel::Manage {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "the way in does not allow it",
        ));
    }
    let found = container(system, engine, name.as_str()).await?;
    if made_by_rakitra(&found) {
        return Err(protected());
    }
    let reasons = host_access(system, engine, &found).await?;
    if !reasons.is_empty() && level < ManagementLevel::Full {
        return Err(Failure::new(
            HelperFailure::ReachesHost,
            format!("it reaches the host: {}", reasons.join(", ")),
        ));
    }
    let needs = if reasons.is_empty() {
        ManagementLevel::Manage
    } else {
        ManagementLevel::Full
    };
    let marker = RequestId::generate().to_string();
    let variable = format!("{MARKER}={marker}");
    let exec = command(
        engine,
        &[
            "exec",
            "--interactive",
            "--tty",
            "--env",
            &variable,
            "--env",
            "TERM=xterm-256color",
            &found.id,
            "/bin/sh",
            "-c",
            SHELL,
        ],
    );
    let (master, program) =
        pseudo_terminal(size).map_err(|error| broken("opening a pseudo terminal", error))?;
    let (reader, writer, control) =
        sides(master).map_err(|error| broken("watching a terminal", error))?;
    let session = RequestId::generate();
    {
        // Held over the start, so two requests cannot take the last place.
        let mut open = locked(&system.terminals.open);
        if open.len() >= MAX_TERMINALS {
            return Err(Failure::new(
                HelperFailure::InUse,
                "too many terminals are open",
            ));
        }
        let client = system
            .runner
            .attach(&exec, program)
            .map_err(|error| Failure::run("opening a terminal", &error))?;
        let now = Instant::now();
        open.insert(
            session,
            Arc::new(Session {
                reader: tokio::sync::Mutex::new(reader),
                writer: tokio::sync::Mutex::new(writer),
                control,
                client: Mutex::new(client),
                marker,
                needs,
                used: Mutex::new(Used {
                    typed: now,
                    read: now,
                }),
            }),
        );
    }
    tokio::spawn(watch(
        Arc::clone(&system.terminals),
        session,
        system.paths.proc.clone(),
    ));
    info!(%session, container = %found.id, "opened a terminal");
    Ok(HelperResponse::Terminal { session })
}

/// Ends `session` once it is idle or unread for too long.
async fn watch(terminals: Arc<Terminals>, session: RequestId, proc: std::path::PathBuf) {
    loop {
        tokio::time::sleep(CHECK_EVERY).await;
        let Some(found) = locked(&terminals.open).get(&session).cloned() else {
            return;
        };
        let used = *locked(&found.used);
        if used.typed.elapsed() >= IDLE_LIMIT || used.read.elapsed() >= UNREAD_LIMIT {
            info!(%session, "ending an idle terminal");
            end(&terminals, session, &proc).await;
            return;
        }
    }
}

/// The session, when the server still allows it: a lowered level ends it.
async fn session<R: Runner>(system: &System<R>, id: RequestId) -> Result<Arc<Session>, Failure> {
    let found = locked(&system.terminals.open)
        .get(&id)
        .cloned()
        .ok_or_else(gone)?;
    if crate::inventory::state(system).await.level < found.needs {
        end(&system.terminals, id, &system.paths.proc).await;
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "the server management level does not allow it anymore",
        ));
    }
    Ok(found)
}

/// Waits briefly for what a terminal printed.
pub(crate) async fn read<R: Runner>(
    system: &System<R>,
    id: RequestId,
) -> Result<HelperResponse, Failure> {
    let found = session(system, id).await?;
    locked(&found.used).read = Instant::now();
    let mut buffer = vec![0; MAX_TERMINAL_CHUNK];
    let outcome = tokio::time::timeout(READ_WAIT, async {
        found.reader.lock().await.read(&mut buffer).await
    })
    .await;
    let (length, closed) = match outcome {
        Ok(Ok(length)) => (length, length == 0),
        // Reading fails with `EIO` once nothing has the other side open.
        Ok(Err(_)) => (0, true),
        Err(_) => (0, false),
    };
    buffer.truncate(length);
    let data = TerminalData::new(buffer).map_err(|error| broken("reading a terminal", error))?;
    if closed {
        end(&system.terminals, id, &system.paths.proc).await;
    }
    Ok(HelperResponse::TerminalOutput { data, closed })
}

/// Types into a terminal, and tells it a new size of its window.
pub(crate) async fn write<R: Runner>(
    system: &System<R>,
    id: RequestId,
    data: &TerminalData,
    size: Option<TerminalSize>,
) -> Result<(), Failure> {
    let found = session(system, id).await?;
    if let Some(size) = size {
        rustix::termios::tcsetwinsize(&found.control, window(size))
            .map_err(|error| broken("resizing a terminal", error))?;
        locked(&found.client).window_changed();
    }
    if !data.as_bytes().is_empty() {
        locked(&found.used).typed = Instant::now();
        tokio::time::timeout(WRITE_LIMIT, async {
            found.writer.lock().await.write_all(data.as_bytes()).await
        })
        .await
        .map_err(|_| Failure::new(HelperFailure::TimedOut, "the terminal takes no input"))?
        .map_err(|error| broken("writing to a terminal", error))?;
    }
    Ok(())
}

/// Ends a terminal; one that has already ended is not an error.
pub(crate) async fn close<R: Runner>(system: &System<R>, id: RequestId) {
    end(&system.terminals, id, &system.paths.proc).await;
}

/// Ends every terminal, when the helper stops.
pub(crate) async fn close_all<R: Runner>(system: &System<R>) {
    let ids: Vec<_> = locked(&system.terminals.open).keys().copied().collect();
    for id in ids {
        close(system, id).await;
    }
}

/// Kills the client and what it left running in the container.
async fn end(terminals: &Terminals, id: RequestId, proc: &Path) {
    let Some(session) = locked(&terminals.open).remove(&id) else {
        return;
    };
    locked(&session.client).kill();
    let (proc, entry) = (proc.to_owned(), format!("{MARKER}={}", session.marker));
    let killed = blocking(move || {
        for pid in marked(&proc, &entry) {
            if let Err(error) = rustix::process::kill_process(pid, Signal::KILL) {
                warn!(pid = pid.as_raw_pid(), %error, "killing a terminal's process failed");
            }
        }
        Ok(())
    })
    .await;
    if killed.is_err() {
        warn!(session = %id, "a terminal's processes may still run");
    }
}

/// The processes under `proc` whose environment holds `entry`. One that
/// cannot be read is gone or not ours.
fn marked(proc: &Path, entry: &str) -> Vec<Pid> {
    let Ok(listed) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    listed
        .filter_map(Result::ok)
        .filter_map(|process| {
            let pid: i32 = process.file_name().to_str()?.parse().ok()?;
            // Never the first process, whatever it carries.
            if pid <= 1 {
                return None;
            }
            let environment = std::fs::read(process.path().join("environ")).ok()?;
            environment
                .split(|byte| *byte == 0)
                .any(|variable| variable == entry.as_bytes())
                .then(|| Pid::from_raw(pid))?
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn only_the_processes_that_carry_the_marker_are_found() {
        let dir = tempfile::tempdir().unwrap();
        for (name, environment) in [
            ("1", "A=1\0RAKITRA_TERMINAL=x\0"),
            ("40", "A=1\0RAKITRA_TERMINAL=x\0"),
            ("41", "RAKITRA_TERMINAL=xy\0"),
            ("42", "OTHER_RAKITRA_TERMINAL=x\0"),
            ("self", "RAKITRA_TERMINAL=x\0"),
        ] {
            let process = dir.path().join(name);
            std::fs::create_dir(&process).unwrap();
            std::fs::write(process.join("environ"), environment).unwrap();
        }
        std::fs::create_dir(dir.path().join("43")).unwrap();
        let found = marked(dir.path(), "RAKITRA_TERMINAL=x");
        assert_eq!(
            found.iter().map(|pid| pid.as_raw_pid()).collect::<Vec<_>>(),
            [40]
        );
        assert_eq!(
            marked(&dir.path().join("missing"), "RAKITRA_TERMINAL=x").len(),
            0
        );
    }

    #[test]
    fn a_pseudo_terminal_has_the_size_asked_for() {
        let size = TerminalSize::new(30, 100).unwrap();
        let (master, program) = pseudo_terminal(size).unwrap();
        let seen = rustix::termios::tcgetwinsize(&program).unwrap();
        assert_eq!((seen.ws_row, seen.ws_col), (30, 100));
        drop(program);
        let mut buffer = [0; 8];
        // With the program's side closed, reading fails instead of waiting.
        assert_eq!(
            rustix::io::read(&master, &mut buffer),
            Err(rustix::io::Errno::IO)
        );
    }
}
