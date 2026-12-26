//! Downloads with the system's `curl` (ADR 0012).
//!
//! `rakitrad` carries no HTTPS client of its own: it would not fit its
//! binary budget, and it is not needed for integrity, which the pinned
//! SHA-256 gives. `curl` runs from an absolute path, without a shell, with
//! an empty environment (no proxy or config from it), `--disable` so that
//! no `.curlrc` is read, HTTPS only (redirects are not followed), and with
//! a size limit and a time limit.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

/// Where `curl` is on every tier 1 distro.
pub const CURL: &str = "/usr/bin/curl";

/// The most of `curl`'s error output kept for the message.
const MAX_STDERR: u64 = 2048;

/// How much longer than `curl`'s own limit it may take to exit.
const GRACE: Duration = Duration::from_secs(10);

/// Why a download failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FetchError {
    /// The URL is not `https://`.
    #[error("only https:// URLs are downloaded")]
    NotHttps,
    /// `curl` could not be started.
    #[error("starting curl failed")]
    Start(#[source] std::io::Error),
    /// `curl` failed: an HTTP error, TLS, the size limit or its time limit.
    #[error("curl failed with exit code {code:?}: {message}")]
    Failed {
        /// Its exit code, or `None` when a signal ended it.
        code: Option<i32>,
        /// The first line of its error output.
        message: String,
    },
    /// `curl` did not exit in time, and was killed.
    #[error("curl did not finish in time")]
    TimedOut,
}

/// The system's `curl`.
#[derive(Debug, Clone)]
pub struct Curl {
    program: PathBuf,
    timeout: Duration,
}

impl Curl {
    /// `curl` at `program`, given `timeout` for each download.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            program: program.into(),
            timeout,
        }
    }

    /// The arguments for one download.
    fn args(&self, url: &str, max_bytes: u64, dest: &Path) -> Vec<std::ffi::OsString> {
        let mut args: Vec<std::ffi::OsString> = [
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--max-filesize",
        ]
        .iter()
        .map(Into::into)
        .collect();
        args.push(max_bytes.to_string().into());
        args.push("--max-time".into());
        args.push(self.timeout.as_secs().max(1).to_string().into());
        args.push("--output".into());
        args.push(dest.into());
        args.push(url.into());
        args
    }

    /// Downloads `url` into the file `dest`, at most `max_bytes` of it.
    ///
    /// # Errors
    ///
    /// [`FetchError`]: the URL is not HTTPS, `curl` could not start, failed
    /// or took too long. What it wrote to `dest` stays for the caller.
    pub async fn download(&self, url: &str, max_bytes: u64, dest: &Path) -> Result<(), FetchError> {
        if !url.starts_with("https://") {
            return Err(FetchError::NotHttps);
        }
        let mut child = Command::new(&self.program)
            .args(self.args(url, max_bytes, dest))
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(FetchError::Start)?;
        let stderr = child.stderr.take();
        let waited = tokio::time::timeout(self.timeout.saturating_add(GRACE), async {
            let mut text = Vec::new();
            if let Some(stderr) = stderr {
                // What does not fit is left unread; curl exits either way.
                let _ = stderr.take(MAX_STDERR).read_to_end(&mut text).await;
            }
            (child.wait().await, text)
        })
        .await;
        let Ok((status, text)) = waited else {
            return Err(FetchError::TimedOut);
        };
        let status = status.map_err(FetchError::Start)?;
        if status.success() {
            return Ok(());
        }
        let message = String::from_utf8_lossy(&text)
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        Err(FetchError::Failed {
            code: status.code(),
            message,
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::fs;

    use super::*;

    /// The fake `curl` in `testdata/`, made to run `body` for a test whose
    /// directory is `dir`: the download must go two levels below it (see
    /// [`dest`]). It logs its arguments and environment to `<dir>/args`.
    pub(crate) fn fake_curl(dir: &Path, body: &str) -> PathBuf {
        fs::write(dir.join("behavior"), body).unwrap();
        PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/fake-curl"))
    }

    /// A download path two levels below `dir`.
    fn dest(dir: &Path) -> PathBuf {
        let below = dir.join("a/b");
        fs::create_dir_all(&below).unwrap();
        below.join("file")
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[tokio::test]
    async fn curl_gets_fixed_arguments_and_no_environment() {
        let dir = dir();
        let curl = Curl::new(
            fake_curl(dir.path(), "printf data > \"$out\""),
            Duration::from_secs(30),
        );
        let dest = dest(dir.path());
        curl.download("https://example.org/a.tar.gz", 1234, &dest)
            .await
            .unwrap();
        assert_eq!(fs::read(&dest).ok().as_deref(), Some(&b"data"[..]));
        let log = fs::read_to_string(dir.path().join("args")).unwrap_or_default();
        let expected = format!(
            "--disable\n--silent\n--show-error\n--fail\n--proto\n=https\n--tlsv1.2\n\
             --max-filesize\n1234\n--max-time\n30\n--output\n{}\nhttps://example.org/a.tar.gz\n",
            dest.display()
        );
        assert!(log.starts_with(&expected), "{log}");
        // Only what the shell itself sets: nothing from rakitrad.
        assert!(
            !log.contains("HOME=") && !log.contains("https_proxy"),
            "{log}"
        );
    }

    #[tokio::test]
    async fn only_https_is_downloaded() {
        let curl = Curl::new("/nonexistent", Duration::from_secs(1));
        for url in ["http://example.org/x", "file:///etc/passwd", "ftp://x"] {
            let result = curl.download(url, 1, Path::new("/nonexistent")).await;
            assert!(matches!(result, Err(FetchError::NotHttps)), "{url}");
        }
    }

    #[tokio::test]
    async fn failures_carry_the_exit_code_and_first_line() {
        let dir = dir();
        let curl = Curl::new(
            fake_curl(
                dir.path(),
                "printf 'curl: (22) 404\\033\\nmore\\n' >&2; exit 22",
            ),
            Duration::from_secs(5),
        );
        let result = curl.download("https://x", 1, &dest(dir.path())).await;
        match result {
            Err(error @ FetchError::Failed { code: Some(22), .. }) => {
                assert_eq!(
                    error.to_string(),
                    "curl failed with exit code Some(22): curl: (22) 404"
                );
            }
            other => panic!("{other:?}"),
        }
        let curl = Curl::new(fake_curl(dir.path(), "kill -9 $$"), Duration::from_secs(5));
        let result = curl.download("https://x", 1, &dest(dir.path())).await;
        assert!(matches!(result, Err(FetchError::Failed { code: None, .. })));
    }

    #[tokio::test]
    async fn a_missing_curl_cannot_start() {
        let curl = Curl::new("/nonexistent/curl", Duration::from_secs(1));
        let result = curl
            .download("https://x", 1, Path::new("/nonexistent"))
            .await;
        assert!(matches!(result, Err(FetchError::Start(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_curl_that_hangs_is_killed() {
        let dir = dir();
        let curl = Curl::new(fake_curl(dir.path(), "exec sleep 600"), Duration::ZERO);
        let result = curl.download("https://x", 1, &dest(dir.path())).await;
        assert!(matches!(result, Err(FetchError::TimedOut)));
    }

    #[test]
    fn curl_gets_at_least_one_second() {
        let curl = Curl::new("/c", Duration::from_millis(10));
        let args = curl.args("https://x", 1, Path::new("/d"));
        let at = args.iter().position(|a| a == "--max-time").map(|i| i + 1);
        assert_eq!(
            at.and_then(|i| args.get(i)).and_then(|a| a.to_str()),
            Some("1")
        );
    }
}
