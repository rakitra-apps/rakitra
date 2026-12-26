//! Fetches a Git repository as the app's user (ADR 0011, amendment 3.5b).
//!
//! The repository is the app's own content, chosen by whoever may deploy
//! it, so `git clone` runs as `rk-<app>` in the same kind of transient unit
//! as a build step: the same sandbox, the same unit name, the same build
//! slot. Git reads no configuration but what the helper gives it: `https`
//! only, no hooks, every object checked. The only place it can write is the
//! app's build cache, `/var/cache/rakitra-build/<app>`, and its private
//! `/tmp`.
//!
//! The steps, in order, within [`FETCH_TIME_LIMIT`]:
//!
//! 0. with the build slot held, the helper makes or fixes the app's
//!    directories, as it does for a build;
//! 1. it stops every build unit left behind;
//! 2. it removes `<cache>/fetch`, the previous fetch, with `remove_dir_all`,
//!    which never follows a symlink;
//! 3. `git clone --depth=1` of the branch into `<cache>/fetch`; meanwhile,
//!    every [`WATCH_EVERY`], the helper checks the tree against
//!    [`TREE_LIMITS`] and stops the unit once it is over;
//! 4. it removes `<cache>/fetch/.git`, then checks the tree once more.
//!
//! Checking the tree keeps one open directory per level and never follows a
//! symlink it finds. The app's user can swap a directory for a symlink while
//! the clone runs: the check then counts what the symlink points at, which
//! at worst stops the clone. Once the unit is over, no process of the user
//! can write the cache, so steps 4 and the last check see what is there.

use std::fs::ReadDir;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rakitra_ipc::helper::{FETCH_TIME_LIMIT, FetchSpec, HelperFailure, JobSpec};
use tokio::time::Instant;

use crate::app_dirs;
use crate::build::{Slot, stop_builds, unit_name};
use crate::runner::{GIT, RunError, Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name};
use crate::unit::{SANDBOX, SYSTEM_PATH};
use crate::{git_auth, users};

/// The most memory a clone may use.
const MEMORY_MAX: &str = "512M";

/// The most processes and threads a clone may have: `git` starts a few
/// helpers, and `index-pack` a thread per CPU.
const TASKS_MAX: u32 = 256;

/// [`MEMORY_MAX`] in bytes, for `memory.max`.
const JOB_MEMORY_BYTES: u64 = 512 << 20;

/// How long `systemd-run` may take beyond the clone's own limit, which
/// systemd enforces, to stop it and report.
const GRACE: Duration = Duration::from_secs(60);

/// How long systemd gives the clone to stop once its time is up.
const STOP_TIMEOUT_SEC: u32 = 15;

/// How often the tree is checked while the clone runs.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// How long file work that ran out of time is waited for once told to
/// stop: the answer still comes within `rakitrad`'s wait.
const SETTLE: Duration = Duration::from_secs(60);

/// What a fetched tree may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TreeLimits {
    /// The most bytes of its files together.
    pub(crate) bytes: u64,
    /// The most entries of every kind.
    pub(crate) entries: u64,
    /// The most directories nested below its top one: each level keeps a
    /// directory open while the tree is checked.
    pub(crate) depth: usize,
}

/// The limits of a fetched tree: 1 GiB, 200 000 entries, 32 levels.
pub(crate) const TREE_LIMITS: TreeLimits = TreeLimits {
    bytes: 1 << 30,
    entries: 200_000,
    depth: 32,
};

/// The configuration git gets, and no other: through `GIT_CONFIG_*`, which
/// it reads as if from the command line.
pub(crate) const GIT_CONFIG: [(&str, &str); 5] = [
    ("protocol.allow", "never"),
    ("protocol.https.allow", "always"),
    // A redirect could lead to a host the URL itself may not name.
    ("http.followRedirects", "false"),
    ("core.hooksPath", "/dev/null"),
    ("transfer.fsckObjects", "true"),
];

/// The environment of the clone. With credentials, one more `GIT_CONFIG_*`
/// pair comes from the file [`git_auth::write`] wrote, so the count is one
/// higher.
fn environment(spec: &FetchSpec) -> Vec<(String, String)> {
    let count = GIT_CONFIG
        .len()
        .saturating_add(usize::from(spec.auth.is_some()));
    let mut environment = vec![
        ("HOME".to_owned(), "/tmp".to_owned()),
        ("PATH".to_owned(), SYSTEM_PATH.to_owned()),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
        ("GIT_CONFIG_COUNT".to_owned(), count.to_string()),
    ];
    for (index, (key, value)) in GIT_CONFIG.iter().enumerate() {
        environment.push((format!("GIT_CONFIG_KEY_{index}"), (*key).to_owned()));
        environment.push((format!("GIT_CONFIG_VALUE_{index}"), (*value).to_owned()));
    }
    environment
}

/// The program and arguments that clone `spec` into `fetch`.
fn clone_argv(spec: &FetchSpec, fetch: String) -> Vec<String> {
    vec![
        GIT.to_owned(),
        "clone".to_owned(),
        "--depth=1".to_owned(),
        "--single-branch".to_owned(),
        "--no-tags".to_owned(),
        format!("--branch={}", spec.branch),
        "--".to_owned(),
        spec.url.to_string(),
        fetch,
    ]
}

/// The job that clones `spec` under `rakitra-run` on `OpenRC`: the same user,
/// places, limits and environment as [`command`] gives the transient unit.
/// The credentials stay in their root-owned file, which `rakitra-run`
/// reads as the unit's `EnvironmentFile=`.
pub(crate) fn job(system_paths: &crate::system::Paths, spec: &FetchSpec) -> JobSpec {
    let app = &spec.app;
    let cache = system_paths.build_cache.join(app.as_str());
    let fetch = cache.join("fetch").display().to_string();
    let cache = cache.display().to_string();
    let mut words = clone_argv(spec, fetch).into_iter();
    let program = words.next().unwrap_or_default();
    JobSpec {
        app: app.clone(),
        program,
        args: words.collect(),
        workdir: "/tmp".to_owned(),
        readable: Vec::new(),
        writable: cache,
        env: environment(spec),
        env_file: spec.auth.as_ref().map(|_| {
            git_auth::file_path(&system_paths.git_auth, app)
                .display()
                .to_string()
        }),
        memory: JOB_MEMORY_BYTES,
        cpu_percent: 100,
        pids: TASKS_MAX,
    }
}

/// The `systemd-run` command that clones `spec` for at most `limit`. With
/// credentials, systemd reads one more `GIT_CONFIG_*` pair from the file
/// [`git_auth::write`] wrote: a unit missing that file does not start, and
/// git refuses to run when `GIT_CONFIG_COUNT` names a pair that is not set,
/// so a clone never runs with half its configuration.
pub(crate) fn command(
    system_paths: &crate::system::Paths,
    spec: &FetchSpec,
    limit: Duration,
) -> SystemCommand {
    let app = &spec.app;
    let user = user_name(app);
    let cache = system_paths.build_cache.join(app.as_str());
    let fetch = cache.join("fetch").display().to_string();
    let cache = cache.display().to_string();
    let mut args: Vec<String> = [
        "--quiet",
        "--wait",
        "--collect",
        "--no-ask-password",
        "--service-type=exec",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.push(format!("--unit={}", unit_name(app)));
    let mut properties = vec![
        format!("User={user}"),
        format!("Group={user}"),
        // The unit's own empty /tmp: git never reads a `.git` or `.netrc`
        // a build of the app left in its cache.
        "WorkingDirectory=/tmp".to_owned(),
        format!("ReadWritePaths={cache}"),
        // rakitrad reads the tree through the directory's group.
        "UMask=0022".to_owned(),
        format!("MemoryMax={MEMORY_MAX}"),
        format!("TasksMax={TASKS_MAX}"),
        format!("RuntimeMaxSec={}", limit.as_secs().max(1)),
        format!("TimeoutStopSec={STOP_TIMEOUT_SEC}"),
    ];
    properties.extend(SANDBOX.iter().map(|line| (*line).to_owned()));
    if spec.auth.is_some() {
        let file = git_auth::file_path(&system_paths.git_auth, app);
        properties.push(format!("EnvironmentFile={}", file.display()));
    }
    properties.extend(
        environment(spec)
            .into_iter()
            .map(|(name, value)| format!("Environment={name}={value}")),
    );
    args.extend(
        properties
            .into_iter()
            .map(|property| format!("--property={property}")),
    );
    args.push("--".to_owned());
    args.extend(clone_argv(spec, fetch));
    SystemCommand::new(SYSTEMD_RUN, args).with_timeout(limit.saturating_add(GRACE))
}

/// Fetches `spec` to the end, or to its first failure.
pub(crate) async fn run<R: Runner>(system: &System<R>, spec: &FetchSpec) -> Result<(), Failure> {
    let user = users::require_ours(system, &spec.app).await?;
    let slot = Slot::take(&system.building, &format!("the fetch for {}", spec.app))?;
    // With the slot held, so an app's data being removed is never made again.
    app_dirs::prepare(system, &spec.app, user).await?;
    let fetch = Fetch {
        total: FETCH_TIME_LIMIT,
        limits: TREE_LIMITS,
        every: WATCH_EVERY,
        settle: SETTLE,
    };
    fetch.run(system, spec, &slot).await.map_err(|failure| {
        Failure::new(
            failure.reason,
            format!(
                "the fetch for the deployment {}: {}",
                spec.deployment, failure.detail
            ),
        )
    })
}

/// How one fetch is bounded: tests shrink it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fetch {
    /// The time for every step together.
    pub(crate) total: Duration,
    /// What the tree may hold.
    pub(crate) limits: TreeLimits,
    /// How often the tree is checked while the clone runs.
    pub(crate) every: Duration,
    /// How long file work out of time is waited for once told to stop.
    pub(crate) settle: Duration,
}

impl Fetch {
    /// Runs the steps once the slot is held.
    pub(crate) async fn run<R: Runner>(
        self,
        system: &System<R>,
        spec: &FetchSpec,
        slot: &Slot<'_>,
    ) -> Result<(), Failure> {
        let start = Instant::now();
        stop_builds(system, slot).await?;
        let fetch = system
            .paths
            .build_cache
            .join(spec.app.as_str())
            .join("fetch");
        let previous = fetch.clone();
        self.bounded(start, "removing the previous fetch", move |_| {
            remove_tree(&previous, "removing the previous fetch")
        })
        .await?;
        let credentials = match &spec.auth {
            Some(auth) => Some(git_auth::write(system, &spec.app, auth).await?),
            None => None,
        };
        let left = time_left(self.total, start)?;
        let openrc = system.init == crate::manager::Init::OpenRc;
        let command = if openrc {
            crate::job::prepare(system, &job(&system.paths, spec), left).await?
        } else {
            command(&system.paths, spec, left)
        };
        tokio::select! {
            outcome = system.runner.run(&command) => {
                if openrc {
                    // Whatever git left running goes with it.
                    crate::job::kill(system, &spec.app).await?;
                }
                outcome.map_err(|error| clone_failed(spec, &error, openrc))?;
            }
            failure = watch(fetch.clone(), self.limits, self.every) => {
                // Dropping the run stops `systemd-run`, not the unit.
                return match stop_builds(system, slot).await {
                    Ok(()) => Err(failure),
                    Err(stop) => Err(Failure::new(
                        failure.reason,
                        format!("{}; stopping the clone failed too: {}", failure.detail, stop.detail),
                    )),
                };
            }
        }
        // The unit is over: git has read what it needed.
        drop(credentials);
        let limits = self.limits;
        self.bounded(start, "checking the fetch", move |stop| {
            remove_git_dir(&fetch)?;
            walk(&fetch, limits, true, stop)
        })
        .await
    }

    /// Runs the file work `work` off the async threads, within the time
    /// left. File work cannot be cut short: once the time is up, `work` is
    /// told to stop and waited for, at most [`Fetch::settle`]. A check stops
    /// at its next entry; a removal goes on, past that, only on a tree it
    /// holds open, which no later fetch uses.
    pub(crate) async fn bounded<F>(self, start: Instant, what: &str, work: F) -> Result<(), Failure>
    where
        F: FnOnce(&AtomicBool) -> Result<(), Failure> + Send + 'static,
    {
        let left = time_left(self.total, start)?;
        let stop = Arc::new(AtomicBool::new(false));
        let told = Arc::clone(&stop);
        let mut work = std::pin::pin!(blocking(move || work(&told)));
        if let Ok(outcome) = tokio::time::timeout(left, &mut work).await {
            return outcome;
        }
        stop.store(true, Ordering::Relaxed);
        // A failure the work found is the better reason.
        if let Ok(Err(failure)) = tokio::time::timeout(self.settle, work).await {
            return Err(failure);
        }
        Err(Failure::new(
            HelperFailure::FetchFailed,
            format!("{what} ran out of time"),
        ))
    }
}

/// Tells file work to stop once dropped: the watch is dropped when the clone
/// ends, and the check it may have running then stops at its next entry.
pub(crate) struct StopOnDrop(pub(crate) Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The time left of `total` since `start`, or a fetch failure once none is.
fn time_left(total: Duration, start: Instant) -> Result<Duration, Failure> {
    let left = total.saturating_sub(start.elapsed());
    if left.is_zero() {
        return Err(Failure::new(
            HelperFailure::FetchFailed,
            "the fetch ran out of time",
        ));
    }
    Ok(left)
}

/// What a failed `systemd-run` of the clone means.
fn clone_failed(spec: &FetchSpec, error: &RunError, openrc: bool) -> Failure {
    match error {
        // Without systemd the helper's own timeout is the limit.
        RunError::TimedOut if openrc => {
            Failure::new(HelperFailure::FetchFailed, "the fetch ran out of time")
        }
        // git failed, or systemd stopped it at its limits: the repository,
        // the branch, the network or the size of what came.
        RunError::Exit(_) => Failure::new(
            HelperFailure::FetchFailed,
            format!(
                "cloning the branch {} of {} failed: {error}",
                spec.branch, spec.url
            ),
        ),
        // systemd-run could not start, or outlived the limit: the host's
        // problem. A unit left running is stopped before the next build.
        RunError::Spawn(_) | RunError::TimedOut => Failure::run("running git clone", error),
    }
}

/// Checks the tree every `every` until it breaks `limits`, then says why.
async fn watch(fetch: PathBuf, limits: TreeLimits, every: Duration) -> Failure {
    let stop = Arc::new(AtomicBool::new(false));
    let _stop = StopOnDrop(Arc::clone(&stop));
    loop {
        tokio::time::sleep(every).await;
        let tree = fetch.clone();
        let told = Arc::clone(&stop);
        if let Err(failure) = blocking(move || walk(&tree, limits, false, &told)).await {
            return failure;
        }
    }
}

/// Removes what is at `path`, if anything: a directory and everything in
/// it, or any other entry itself. A symlink is never followed. A build of
/// the app could have left anything there.
fn remove_tree(path: &Path, what: &str) -> Result<(), Failure> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(Failure::io(what, path, &error)),
        _ => Ok(()),
    }
}

/// Removes `fetch/.git`, which a clone always makes, as a directory.
fn remove_git_dir(fetch: &Path) -> Result<(), Failure> {
    require_dir(fetch, "the fetch")?;
    let git = fetch.join(".git");
    require_dir(&git, "the fetch's .git")?;
    remove_tree(&git, "removing the fetch's .git")
}

/// Refuses `path` unless it is a directory itself, not a symlink to one.
fn require_dir(path: &Path, what: &str) -> Result<(), Failure> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(Failure::new(
            HelperFailure::FetchFailed,
            format!("{what} is not a directory"),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(Failure::new(
            HelperFailure::FetchFailed,
            format!("{what} is missing"),
        )),
        Err(error) => Err(Failure::io("looking at", path, &error)),
    }
}

/// Checks the tree at `fetch` against `limits`, stopping at the first one
/// it breaks, or passing once `stop` is set. While the clone runs (`done`
/// false) the tree may not be there yet, entries may go away under the
/// check, and an entry the check cannot read is passed over: the last
/// check, once the clone is over, judges it.
pub(crate) fn walk(
    fetch: &Path,
    limits: TreeLimits,
    done: bool,
    stop: &AtomicBool,
) -> Result<(), Failure> {
    match std::fs::symlink_metadata(fetch) {
        Err(error) if error.kind() == ErrorKind::NotFound && !done => return Ok(()),
        _ => require_dir(fetch, "the fetch")?,
    }
    let mut tree = Tree {
        limits,
        done,
        bytes: 0,
        entries: 0,
        open: Vec::new(),
    };
    tree.enter(fetch)?;
    while let Some(entries) = tree.open.last_mut() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let (dir, entries) = entries;
        match entries.next() {
            None => {
                tree.open.pop();
            }
            Some(Ok(entry)) => tree.entry(&entry.path())?,
            Some(Err(error)) => {
                let dir = dir.clone();
                tree.unreadable("listing in", &dir, &error)?;
            }
        }
    }
    Ok(())
}

/// A check of a tree under way.
struct Tree {
    limits: TreeLimits,
    /// Whether the clone is over.
    done: bool,
    bytes: u64,
    entries: u64,
    /// The directories being listed, the top one first.
    open: Vec<(PathBuf, ReadDir)>,
}

impl Tree {
    /// Counts the entry at `path`, and enters it if it is a directory.
    fn entry(&mut self, path: &Path) -> Result<(), Failure> {
        self.entries = self.entries.saturating_add(1);
        if self.entries > self.limits.entries {
            return Err(too_big(&format!(
                "more than {} entries",
                self.limits.entries
            )));
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) => return self.unreadable("looking at", path, &error),
        };
        let kind = meta.file_type();
        if kind.is_file() {
            self.bytes = self.bytes.saturating_add(meta.len());
            if self.bytes > self.limits.bytes {
                return Err(too_big(&format!("more than {} bytes", self.limits.bytes)));
            }
        } else if kind.is_dir() {
            if self.open.len() > self.limits.depth {
                return Err(too_big(&format!(
                    "directories nested more than {} deep",
                    self.limits.depth
                )));
            }
            self.enter(path)?;
        }
        Ok(())
    }

    /// Starts listing the directory at `path`.
    fn enter(&mut self, path: &Path) -> Result<(), Failure> {
        match std::fs::read_dir(path) {
            Ok(entries) => {
                self.open.push((path.to_owned(), entries));
                Ok(())
            }
            Err(error) => self.unreadable("listing", path, &error),
        }
    }

    /// What `error`, met `what` the entry at `path`, means: nothing once
    /// the entry is gone, a fetch failure if the tree's own paths are to
    /// blame, nothing else while the clone runs, the helper's failure after.
    fn unreadable(&self, what: &str, path: &Path, error: &std::io::Error) -> Result<(), Failure> {
        unreadable(self.done, what, path, error)
    }
}

/// [`Tree::unreadable`], on its own for tests.
pub(crate) fn unreadable(
    done: bool,
    what: &str,
    path: &Path,
    error: &std::io::Error,
) -> Result<(), Failure> {
    match error.kind() {
        ErrorKind::NotFound => Ok(()),
        // A path too long for the kernel, or one whose directory was
        // swapped for a file: what git checked out, not the host. Even
        // while the clone runs, or what is under it would go uncounted.
        ErrorKind::InvalidFilename | ErrorKind::NotADirectory => Err(too_big(&format!(
            "an entry the helper cannot read: {error}"
        ))),
        _ if !done => Ok(()),
        _ => Err(Failure::io(what, path, error)),
    }
}

/// A tree over its limits.
fn too_big(what: &str) -> Failure {
    Failure::new(
        HelperFailure::FetchFailed,
        format!("the fetched tree has {what}"),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
