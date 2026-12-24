//! An instance's status on `OpenRC`, read with `rc-service <name> status`
//! (ADR 0040).
//!
//! Like `systemctl show`, reading a status needs no privilege, so
//! `rakitrad` asks `OpenRC` itself rather than the root helper. `OpenRC` has no
//! restart counter and no sub-state: `restarts` is always 0 and the
//! sub-state is `OpenRC`'s own word.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt as _;

use crate::{InstanceState, InstanceStatus, StatusError};

/// How long `rc-service status` may take.
const STATUS_TIMEOUT: Duration = Duration::from_secs(10);

/// The most read from each of its two outputs: one short line.
const MAX_OUTPUT: u64 = 4096;

/// The longest word `OpenRC` prints after `status:`.
const MAX_WORD_LEN: usize = 16;

/// The most a pid file is read: a pid is ten digits at most.
const MAX_PID_FILE: u64 = 32;

/// Runs `rc-service … status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcService {
    program: PathBuf,
    /// Where `OpenRC` keeps its scripts: a missing script is `not_found`.
    init_d: PathBuf,
    /// Where the supervisor writes `<name>.pid`.
    run: PathBuf,
    /// Where a live process shows as a directory named by its pid.
    proc: PathBuf,
}

impl Default for RcService {
    /// `/sbin/rc-service`, with `OpenRC`'s usual places.
    fn default() -> Self {
        Self {
            program: PathBuf::from("/sbin/rc-service"),
            init_d: PathBuf::from("/etc/init.d"),
            run: PathBuf::from("/run"),
            proc: PathBuf::from("/proc"),
        }
    }
}

impl RcService {
    /// Other programs and places in the real ones' stead. For tests.
    #[cfg(test)]
    pub(crate) const fn at(program: PathBuf, init_d: PathBuf, run: PathBuf, proc: PathBuf) -> Self {
        Self {
            program,
            init_d,
            run,
            proc,
        }
    }

    /// The status of the service named `service`.
    ///
    /// # Errors
    ///
    /// See [`StatusError`].
    pub async fn show(&self, service: &str) -> Result<InstanceStatus, StatusError> {
        match std::fs::symlink_metadata(self.init_d.join(service)) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(InstanceStatus {
                    state: InstanceState::NotFound,
                    sub_state: "not-found".to_owned(),
                    main_pid: None,
                    restarts: 0,
                });
            }
            Err(error) => return Err(StatusError::Io(error)),
        }
        let text = capture_text(&self.program, &[service, "status"]).await?;
        let word = parse(&text)?;
        let state = state_of(word);
        let main_pid = match state {
            InstanceState::Active => self.pid(service),
            _ => None,
        };
        Ok(InstanceStatus {
            state,
            sub_state: word.to_owned(),
            main_pid,
            restarts: 0,
        })
    }

    /// The pid in the service's pid file, if a process of that pid lives.
    fn pid(&self, service: &str) -> Option<u32> {
        // Two tiny reads of files in tmpfs: not worth a blocking-pool hop.
        let file = std::fs::File::open(self.run.join(format!("{service}.pid"))).ok()?;
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::Read::take(file, MAX_PID_FILE), &mut text)
            .ok()?;
        let pid: u32 = text.trim().parse().ok()?;
        (pid != 0 && Path::new(&self.proc).join(pid.to_string()).is_dir()).then_some(pid)
    }
}

/// What the word after `status:` means.
fn state_of(word: &str) -> InstanceState {
    match word {
        "started" => InstanceState::Active,
        "starting" => InstanceState::Activating,
        "stopping" => InstanceState::Deactivating,
        "stopped" | "inactive" => InstanceState::Inactive,
        "crashed" => InstanceState::Failed,
        _ => InstanceState::Other,
    }
}

/// The word after `status:` in what `rc-service` printed, from either of
/// its outputs: `OpenRC` writes `crashed` to stderr and the rest to stdout.
pub(crate) fn parse(text: &str) -> Result<&str, StatusError> {
    let word = text
        .lines()
        .find_map(|line| line.trim_start_matches([' ', '*']).strip_prefix("status:"))
        .ok_or(StatusError::Malformed("no status line"))?
        .trim();
    if word.is_empty()
        || word.len() > MAX_WORD_LEN
        || !word
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
    {
        return Err(StatusError::Malformed("the status word"));
    }
    Ok(word)
}

/// Runs `program` with `args`, without a shell, an environment or stdin,
/// and returns what it printed to stdout and stderr, whatever its exit
/// code: a stopped or crashed service makes `rc-service status` exit with
/// a code other than 0, which is an answer here, not a failure.
async fn capture_text(program: &Path, args: &[&str]) -> Result<String, StatusError> {
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(StatusError::Io)?;
    let broken = || StatusError::Io(std::io::ErrorKind::BrokenPipe.into());
    let stdout = child.stdout.take().ok_or_else(broken)?;
    let stderr = child.stderr.take().ok_or_else(broken)?;
    let run = async {
        let (out, err) = tokio::join!(read_capped(stdout), read_capped(stderr));
        let (mut out, err) = (out?, err?);
        out.push(b'\n');
        out.extend_from_slice(&err);
        child.wait().await.map_err(StatusError::Io)?;
        Ok(out)
    };
    // A program that runs too long is killed when `child` is dropped.
    let output = tokio::time::timeout(STATUS_TIMEOUT, run)
        .await
        .map_err(|_| StatusError::TimedOut)??;
    String::from_utf8(output).map_err(|_| StatusError::Malformed("output is not UTF-8"))
}

/// Reads all of `pipe`, or fails with [`StatusError::TooLarge`] past the cap.
async fn read_capped(pipe: impl tokio::io::AsyncRead + Unpin) -> Result<Vec<u8>, StatusError> {
    let mut output = Vec::new();
    pipe.take(MAX_OUTPUT.saturating_add(1))
        .read_to_end(&mut output)
        .await
        .map_err(StatusError::Io)?;
    if u64::try_from(output.len()).unwrap_or(u64::MAX) > MAX_OUTPUT {
        return Err(StatusError::TooLarge);
    }
    Ok(output)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {

    use super::*;

    #[test]
    fn the_status_word_is_read_from_either_output() {
        assert_eq!(parse(" * status: started\n\n").unwrap(), "started");
        assert_eq!(parse("\n * status: crashed\n").unwrap(), "crashed");
        assert_eq!(parse("status: stopped").unwrap(), "stopped");
    }

    #[test]
    fn text_without_a_usable_status_is_malformed() {
        for text in [
            "",
            "\n",
            " * the service does not exist\n",
            " * status:\n",
            " * status: Started\n",
            " * status: started now\n",
            " * status: an-awfully-long-word\n",
        ] {
            assert!(
                matches!(parse(text), Err(StatusError::Malformed(_))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn openrc_words_map_to_states() {
        for (word, state) in [
            ("started", InstanceState::Active),
            ("starting", InstanceState::Activating),
            ("stopping", InstanceState::Deactivating),
            ("stopped", InstanceState::Inactive),
            ("inactive", InstanceState::Inactive),
            ("crashed", InstanceState::Failed),
            ("scheduled", InstanceState::Other),
        ] {
            assert_eq!(state_of(word), state, "{word}");
        }
    }

    /// A directory with a script `web`, a fake `rc-service` printing `text`
    /// to stdout and exiting with `code`, a pid file and a fake `/proc`.
    struct Fake {
        dir: tempfile::TempDir,
    }

    impl Fake {
        fn new(text: &str, code: i32) -> Self {
            let dir = tempfile::tempdir().unwrap();
            for sub in ["init.d", "run", "proc/4242"] {
                std::fs::create_dir_all(dir.path().join(sub)).unwrap();
            }
            std::fs::write(dir.path().join("init.d/web"), "").unwrap();
            // The script is in the repository, not written here: a file
            // written by a test cannot be run while another thread forks.
            std::os::unix::fs::symlink(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/fake-rc-service"
                ),
                dir.path().join("rc-service"),
            )
            .unwrap();
            std::fs::write(dir.path().join("out"), format!("{text}\n")).unwrap();
            std::fs::write(dir.path().join("code"), format!("{code}\n")).unwrap();
            Self { dir }
        }

        fn service(&self) -> RcService {
            let root = self.dir.path();
            RcService::at(
                root.join("rc-service"),
                root.join("init.d"),
                root.join("run"),
                root.join("proc"),
            )
        }

        fn pid_file(&self, text: &str) {
            std::fs::write(self.dir.path().join("run/web.pid"), text).unwrap();
        }
    }

    #[tokio::test]
    async fn a_started_service_has_its_pid_while_the_process_lives() {
        let fake = Fake::new(" * status: started", 0);
        fake.pid_file("4242\n");
        let status = fake.service().show("web").await.unwrap();
        assert_eq!(
            status,
            InstanceStatus {
                state: InstanceState::Active,
                sub_state: "started".to_owned(),
                main_pid: Some(4242),
                restarts: 0,
            }
        );
    }

    #[tokio::test]
    async fn a_pid_that_is_not_alive_or_not_a_pid_is_no_pid() {
        for text in ["4243\n", "0\n", "abc\n", "", "99999999999\n"] {
            let fake = Fake::new(" * status: started", 0);
            fake.pid_file(text);
            let status = fake.service().show("web").await.unwrap();
            assert_eq!(status.main_pid, None, "{text:?}");
        }
        // No pid file at all.
        let fake = Fake::new(" * status: started", 0);
        assert_eq!(fake.service().show("web").await.unwrap().main_pid, None);
    }

    #[tokio::test]
    async fn a_service_that_is_not_started_has_no_pid_even_with_a_file() {
        let fake = Fake::new(" * status: stopped", 3);
        fake.pid_file("4242\n");
        let status = fake.service().show("web").await.unwrap();
        assert_eq!(status.state, InstanceState::Inactive);
        assert_eq!(status.main_pid, None);
    }

    #[tokio::test]
    async fn a_non_zero_exit_is_an_answer_not_a_failure() {
        let fake = Fake::new(" * status: crashed", 32);
        let status = fake.service().show("web").await.unwrap();
        assert_eq!(status.state, InstanceState::Failed);
        assert_eq!(status.sub_state, "crashed");
    }

    #[tokio::test]
    async fn a_missing_script_is_not_found_without_running_anything() {
        let fake = Fake::new(" * status: started", 0);
        let status = fake.service().show("other").await.unwrap();
        assert_eq!(status.state, InstanceState::NotFound);
        assert_eq!(status.main_pid, None);
    }

    #[tokio::test]
    async fn output_that_is_not_a_status_is_malformed() {
        let fake = Fake::new("hello", 0);
        let error = fake.service().show("web").await.unwrap_err();
        assert!(matches!(error, StatusError::Malformed(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_program_that_cannot_run_is_an_io_error() {
        let fake = Fake::new("", 0);
        let mut service = fake.service();
        service.program = fake.dir.path().join("absent");
        let error = service.show("web").await.unwrap_err();
        assert!(matches!(error, StatusError::Io(_)), "{error:?}");
    }

    #[test]
    fn a_word_of_exactly_the_longest_is_read_and_one_more_is_not() {
        let longest = "a".repeat(MAX_WORD_LEN);
        assert_eq!(parse(&format!("status: {longest}")).unwrap(), longest);
        assert!(matches!(
            parse(&format!("status: {longest}a")),
            Err(StatusError::Malformed(_))
        ));
    }

    #[tokio::test]
    async fn output_of_exactly_the_most_bytes_is_read_and_one_more_is_not() {
        // The fake adds a newline.
        let status = " * status: started";
        let pad = |total: usize| format!("{status}{}", " ".repeat(total - status.len() - 1));
        let fake = Fake::new(&pad(usize::try_from(MAX_OUTPUT).unwrap()), 0);
        assert_eq!(
            fake.service().show("web").await.unwrap().sub_state,
            "started"
        );
        let fake = Fake::new(&pad(usize::try_from(MAX_OUTPUT).unwrap() + 1), 0);
        let error = fake.service().show("web").await.unwrap_err();
        assert!(matches!(error, StatusError::TooLarge), "{error:?}");
    }

    #[tokio::test]
    async fn a_script_that_cannot_be_looked_at_is_an_error_not_a_missing_one() {
        let fake = Fake::new(" * status: started", 0);
        // `web` is a file, so nothing can be below it.
        let error = fake.service().show("web/status").await.unwrap_err();
        assert!(matches!(error, StatusError::Io(_)), "{error:?}");
    }

    #[tokio::test]
    async fn more_output_than_a_status_is_too_large() {
        let fake = Fake::new(&"x".repeat(5000), 0);
        let error = fake.service().show("web").await.unwrap_err();
        assert!(matches!(error, StatusError::TooLarge), "{error:?}");
    }
}
