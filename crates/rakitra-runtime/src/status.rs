//! An instance's status, read with `systemctl show`.
//!
//! Reading a unit's status needs no privilege, so `rakitrad` asks systemd
//! itself rather than going through the root helper (ADR 0010).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt as _;

/// The properties read, in the order `systemctl show` prints them.
const PROPERTIES: &str = "--property=LoadState,ActiveState,SubState,MainPID,NRestarts";

/// How long `systemctl show` may take.
const SHOW_TIMEOUT: Duration = Duration::from_secs(10);

/// The most output read from `systemctl show`: five short lines.
const MAX_SHOW_OUTPUT: u64 = 4096;

/// What an instance is doing, as systemd's `ActiveState` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InstanceState {
    /// Running.
    Active,
    /// Starting.
    Activating,
    /// Stopping.
    Deactivating,
    /// Reloading its configuration.
    Reloading,
    /// Not running.
    Inactive,
    /// Stopped after a failure, such as a crash or a failed start.
    Failed,
    /// systemd knows no unit of this name.
    NotFound,
    /// systemd could not load the unit, or it is masked
    /// (`LoadState` such as `bad-setting`, `error` or `masked`).
    Broken,
    /// A state this build does not know.
    Other,
}

impl InstanceState {
    /// The name carried between servers (ADR 0035).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Activating => "activating",
            Self::Deactivating => "deactivating",
            Self::Reloading => "reloading",
            Self::Inactive => "inactive",
            Self::Failed => "failed",
            Self::NotFound => "not_found",
            Self::Broken => "broken",
            Self::Other => "other",
        }
    }

    /// The state called `name`; [`Self::Other`] for any other text.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "active" => Self::Active,
            "activating" => Self::Activating,
            "deactivating" => Self::Deactivating,
            "reloading" => Self::Reloading,
            "inactive" => Self::Inactive,
            "failed" => Self::Failed,
            "not_found" => Self::NotFound,
            "broken" => Self::Broken,
            _ => Self::Other,
        }
    }
}

/// What `systemctl show` says about an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceStatus {
    /// Its state.
    pub state: InstanceState,
    /// systemd's finer state, such as `running` or `auto-restart`.
    pub sub_state: String,
    /// The process id of its main process, while it has one.
    pub main_pid: Option<u32>,
    /// How often systemd restarted it since it was last started by hand.
    pub restarts: u32,
}

/// Why reading a status failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StatusError {
    /// `systemctl` could not be run, or reading its output failed.
    #[error("running systemctl failed")]
    Io(#[source] std::io::Error),
    /// `systemctl` exited with another code than 0 (`None`: a signal).
    #[error("systemctl exited with {0:?}")]
    Exit(Option<i32>),
    /// `systemctl` did not finish in time.
    #[error("systemctl did not finish in time")]
    TimedOut,
    /// The output was longer than any real answer.
    #[error("systemctl printed more than 4 KiB")]
    TooLarge,
    /// The output was not the five properties asked for.
    #[error("systemctl printed something unexpected: {0}")]
    Malformed(&'static str),
}

/// Runs `systemctl show` for status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Systemctl {
    program: PathBuf,
}

impl Default for Systemctl {
    /// `/usr/bin/systemctl`.
    fn default() -> Self {
        Self {
            program: PathBuf::from("/usr/bin/systemctl"),
        }
    }
}

impl Systemctl {
    /// Another program in `systemctl`'s place. For tests.
    #[cfg(test)]
    pub(crate) const fn at(program: PathBuf) -> Self {
        Self { program }
    }

    /// The status of the unit named `unit`.
    ///
    /// # Errors
    ///
    /// See [`StatusError`].
    pub async fn show(&self, unit: &str) -> Result<InstanceStatus, StatusError> {
        let text = capture(
            &self.program,
            &["--no-pager", "show", PROPERTIES, unit],
            SHOW_TIMEOUT,
            MAX_SHOW_OUTPUT,
        )
        .await?;
        parse(&text)
    }
}

/// Runs `program` with `args`, without a shell, an environment or stdin,
/// and returns what it printed: at most `cap` bytes, within `timeout`.
pub(crate) async fn capture(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    cap: u64,
) -> Result<String, StatusError> {
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(StatusError::Io)?;
    // Piped above, so it is there; a missing pipe reads as a broken one.
    let stdout = child
        .stdout
        .take()
        .ok_or(StatusError::Io(std::io::ErrorKind::BrokenPipe.into()))?;
    let run = async {
        let mut output = Vec::new();
        stdout
            .take(cap.saturating_add(1))
            .read_to_end(&mut output)
            .await
            .map_err(StatusError::Io)?;
        if u64::try_from(output.len()).unwrap_or(u64::MAX) > cap {
            return Err(StatusError::TooLarge);
        }
        let status = child.wait().await.map_err(StatusError::Io)?;
        Ok((status, output))
    };
    // A program that runs too long is killed when `child` is dropped.
    let (status, output) = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| StatusError::TimedOut)??;
    if !status.success() {
        return Err(StatusError::Exit(status.code()));
    }
    String::from_utf8(output).map_err(|_| StatusError::Malformed("output is not UTF-8"))
}

/// Reads the five `key=value` lines asked for, each exactly once.
///
/// Their order is systemd's: newer versions print them as asked, older
/// ones (252, in Debian 12) in D-Bus order.
pub(crate) fn parse(text: &str) -> Result<InstanceStatus, StatusError> {
    let mut slots: [(&'static str, Option<&str>); 5] = [
        ("LoadState", None),
        ("ActiveState", None),
        ("SubState", None),
        ("MainPID", None),
        ("NRestarts", None),
    ];
    for line in text.lines() {
        let (key, rest) = line
            .split_once('=')
            .ok_or(StatusError::Malformed("a line without '='"))?;
        let slot = slots
            .iter_mut()
            .find(|(name, _)| *name == key)
            .ok_or(StatusError::Malformed("a property not asked for"))?;
        if slot.1.replace(rest).is_some() {
            return Err(StatusError::Malformed("a property twice"));
        }
    }
    let [load, active, sub_state, main_pid, restarts] =
        slots.map(|(name, value)| value.ok_or(StatusError::Malformed(name)));
    let (load, active) = (load?, active?);
    let sub_state = sub_state?.to_owned();
    let main_pid: u32 = main_pid?
        .parse()
        .map_err(|_| StatusError::Malformed("MainPID"))?;
    let restarts: u32 = restarts?
        .parse()
        .map_err(|_| StatusError::Malformed("NRestarts"))?;
    let state = match load {
        "not-found" => InstanceState::NotFound,
        "loaded" => match active {
            "active" => InstanceState::Active,
            "activating" => InstanceState::Activating,
            "deactivating" => InstanceState::Deactivating,
            "reloading" => InstanceState::Reloading,
            "inactive" => InstanceState::Inactive,
            "failed" => InstanceState::Failed,
            _ => InstanceState::Other,
        },
        _ => InstanceState::Broken,
    };
    Ok(InstanceStatus {
        state,
        sub_state,
        main_pid: (main_pid != 0).then_some(main_pid),
        restarts,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn show(load: &str, active: &str, pid: &str, restarts: &str) -> String {
        format!(
            "LoadState={load}\nActiveState={active}\nSubState=running\nMainPID={pid}\nNRestarts={restarts}\n"
        )
    }

    #[test]
    fn state_names_round_trip_and_unknown_ones_are_other() {
        for state in [
            InstanceState::Active,
            InstanceState::Activating,
            InstanceState::Deactivating,
            InstanceState::Reloading,
            InstanceState::Inactive,
            InstanceState::Failed,
            InstanceState::NotFound,
            InstanceState::Broken,
            InstanceState::Other,
        ] {
            assert_eq!(InstanceState::from_name(state.name()), state);
        }
        assert_eq!(InstanceState::from_name("exploded"), InstanceState::Other);
        assert_eq!(InstanceState::from_name(""), InstanceState::Other);
    }

    #[test]
    fn a_running_instance_has_its_pid() {
        let status = parse(&show("loaded", "active", "4242", "3")).unwrap();

        assert_eq!(
            status,
            InstanceStatus {
                state: InstanceState::Active,
                sub_state: "running".to_owned(),
                main_pid: Some(4242),
                restarts: 3,
            }
        );
    }

    #[test]
    fn every_active_state_has_its_meaning() {
        for (active, state) in [
            ("active", InstanceState::Active),
            ("activating", InstanceState::Activating),
            ("deactivating", InstanceState::Deactivating),
            ("reloading", InstanceState::Reloading),
            ("inactive", InstanceState::Inactive),
            ("failed", InstanceState::Failed),
            ("maintenance", InstanceState::Other),
            ("", InstanceState::Other),
        ] {
            let status = parse(&show("loaded", active, "0", "0")).unwrap();
            assert_eq!(status.state, state, "{active}");
            assert_eq!(status.main_pid, None);
        }
    }

    #[test]
    fn an_unknown_unit_is_not_found_whatever_its_state() {
        let status = parse(&show("not-found", "inactive", "0", "0")).unwrap();
        assert_eq!(status.state, InstanceState::NotFound);
    }

    #[test]
    fn a_unit_systemd_cannot_load_is_broken_whatever_its_state() {
        for load in ["bad-setting", "error", "masked", "merged", ""] {
            let status = parse(&show(load, "inactive", "0", "0")).unwrap();
            assert_eq!(status.state, InstanceState::Broken, "{load}");
        }
    }

    #[test]
    fn the_properties_are_read_in_any_order() {
        // systemd 252 (Debian 12) prints them in D-Bus order, not as asked.
        let text =
            "MainPID=812\nNRestarts=2\nLoadState=loaded\nActiveState=active\nSubState=running\n";

        assert_eq!(
            parse(text).unwrap(),
            InstanceStatus {
                state: InstanceState::Active,
                sub_state: "running".to_owned(),
                main_pid: Some(812),
                restarts: 2,
            }
        );
    }

    #[test]
    fn output_other_than_the_five_properties_is_refused() {
        let good = show("loaded", "active", "1", "0");
        let cases = [
            String::new(),
            good.replace("LoadState=", "LoadState:"),
            good.replace("ActiveState", "Active"),
            good.replace("MainPID=1", "MainPID=-1"),
            good.replace("MainPID=1", "MainPID="),
            good.replace("NRestarts=0", "NRestarts=x"),
            good.replace("SubState=running\n", ""),
            format!("{good}Extra=1\n"),
            format!("{good}MainPID=2\n"),
            good.replace("SubState=running", "LoadState=loaded"),
            good.replace("NRestarts=0\n", "NRestarts=0\n\n"),
            good.replace("SubState=running", "SubState"),
        ];
        for text in cases {
            let result = parse(&text);
            assert!(
                matches!(result, Err(StatusError::Malformed(_))),
                "{text:?}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn capture_returns_what_the_program_printed() {
        let text = capture(Path::new("/usr/bin/echo"), &["a", "b"], SHOW_TIMEOUT, 64)
            .await
            .unwrap();
        assert_eq!(text, "a b\n");
    }

    #[tokio::test]
    async fn capture_runs_without_an_environment() {
        let error = capture(Path::new("/usr/bin/printenv"), &["PATH"], SHOW_TIMEOUT, 64)
            .await
            .unwrap_err();
        assert!(matches!(error, StatusError::Exit(Some(1))), "{error:?}");
    }

    #[tokio::test]
    async fn capture_stops_at_its_cap() {
        let exact = capture(Path::new("/usr/bin/printf"), &["1234"], SHOW_TIMEOUT, 4).await;
        assert_eq!(exact.unwrap(), "1234");
        let error = capture(Path::new("/usr/bin/yes"), &[], SHOW_TIMEOUT, 4096)
            .await
            .unwrap_err();
        assert!(matches!(error, StatusError::TooLarge), "{error:?}");
    }

    #[tokio::test]
    async fn capture_gives_up_on_a_slow_program() {
        let started = std::time::Instant::now();
        let error = capture(
            Path::new("/usr/bin/sleep"),
            &["60"],
            Duration::from_millis(100),
            64,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, StatusError::TimedOut), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn capture_reports_a_missing_program_and_bad_output() {
        let missing = capture(Path::new("/nonexistent/x"), &[], SHOW_TIMEOUT, 64).await;
        assert!(matches!(missing, Err(StatusError::Io(_))), "{missing:?}");
        let bytes = capture(Path::new("/usr/bin/printf"), &["\\377"], SHOW_TIMEOUT, 64).await;
        assert!(matches!(bytes, Err(StatusError::Malformed(_))), "{bytes:?}");
    }

    #[tokio::test]
    async fn show_asks_systemctl_for_the_five_properties() {
        // echo prints back the arguments systemctl would get.
        let systemctl = Systemctl::at(PathBuf::from("/usr/bin/echo"));
        let error = systemctl
            .show("rakitra-web--20001.service")
            .await
            .unwrap_err();
        assert!(
            matches!(error, StatusError::Malformed("a property not asked for")),
            "{error:?}"
        );
        assert_eq!(
            capture(
                Path::new("/usr/bin/echo"),
                &["--no-pager", "show", PROPERTIES, "u"],
                SHOW_TIMEOUT,
                MAX_SHOW_OUTPUT
            )
            .await
            .unwrap(),
            "--no-pager show --property=LoadState,ActiveState,SubState,MainPID,NRestarts u\n"
        );
        assert_eq!(
            Systemctl::default(),
            Systemctl::at(PathBuf::from("/usr/bin/systemctl"))
        );
    }
}
