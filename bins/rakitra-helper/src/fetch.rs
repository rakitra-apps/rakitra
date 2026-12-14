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
use std::time::Duration;

use rakitra_ipc::helper::{FETCH_TIME_LIMIT, FetchSpec, HelperFailure};
use tokio::time::Instant;

use crate::app_dirs;
use crate::build::{Slot, stop_builds, unit_name};
use crate::runner::{GIT, RunError, Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, user_name};
use crate::unit::{SANDBOX, SYSTEM_PATH};
use crate::users;

/// The most memory a clone may use.
const MEMORY_MAX: &str = "512M";

/// The most processes and threads a clone may have: `git` starts a few
/// helpers, and `index-pack` a thread per CPU.
const TASKS_MAX: u32 = 256;

/// How long `systemd-run` may take beyond the clone's own limit, which
/// systemd enforces, to stop it and report.
const GRACE: Duration = Duration::from_secs(60);

/// How long systemd gives the clone to stop once its time is up.
const STOP_TIMEOUT_SEC: u32 = 15;

/// How often the tree is checked while the clone runs.
const WATCH_EVERY: Duration = Duration::from_secs(2);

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
const GIT_CONFIG: [(&str, &str); 4] = [
    ("protocol.allow", "never"),
    ("protocol.https.allow", "always"),
    ("core.hooksPath", "/dev/null"),
    ("transfer.fsckObjects", "true"),
];

/// The `systemd-run` command that clones `spec` for at most `limit`.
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
    let mut environment = vec![
        ("HOME".to_owned(), "/tmp".to_owned()),
        ("PATH".to_owned(), SYSTEM_PATH.to_owned()),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
        ("GIT_CONFIG_COUNT".to_owned(), GIT_CONFIG.len().to_string()),
    ];
    for (index, (key, value)) in GIT_CONFIG.iter().enumerate() {
        environment.push((format!("GIT_CONFIG_KEY_{index}"), (*key).to_owned()));
        environment.push((format!("GIT_CONFIG_VALUE_{index}"), (*value).to_owned()));
    }
    properties.extend(
        environment
            .into_iter()
            .map(|(name, value)| format!("Environment={name}={value}")),
    );
    args.extend(
        properties
            .into_iter()
            .map(|property| format!("--property={property}")),
    );
    args.extend([
        "--".to_owned(),
        GIT.to_owned(),
        "clone".to_owned(),
        "--depth=1".to_owned(),
        "--single-branch".to_owned(),
        "--no-tags".to_owned(),
        format!("--branch={}", spec.branch),
        "--".to_owned(),
        spec.url.to_string(),
        fetch,
    ]);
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
    };
    fetch.run(system, spec, &slot).await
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
        self.bounded(start, "removing the previous fetch", move || {
            remove_tree(&previous, "removing the previous fetch")
        })
        .await?;
        let command = command(&system.paths, spec, time_left(self.total, start)?);
        tokio::select! {
            outcome = system.runner.run(&command) => outcome.map_err(|error| clone_failed(spec, &error))?,
            failure = watch(fetch.clone(), self.limits, self.every) => {
                // Dropping the run stops `systemd-run`, not the unit.
                stop_builds(system, slot).await?;
                return Err(failure);
            }
        }
        let limits = self.limits;
        self.bounded(start, "checking the fetch", move || {
            remove_git_dir(&fetch)?;
            check_tree(&fetch, limits, true)
        })
        .await
    }

    /// Runs the file work `work` off the async threads, within the time
    /// left.
    async fn bounded<F>(self, start: Instant, what: &str, work: F) -> Result<(), Failure>
    where
        F: FnOnce() -> Result<(), Failure> + Send + 'static,
    {
        tokio::time::timeout(time_left(self.total, start)?, blocking(work))
            .await
            .map_err(|_| Failure::run(what, &RunError::TimedOut))?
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
fn clone_failed(spec: &FetchSpec, error: &RunError) -> Failure {
    match error {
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
    loop {
        tokio::time::sleep(every).await;
        let tree = fetch.clone();
        if let Err(failure) = blocking(move || check_tree(&tree, limits, false)).await {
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
/// it breaks. While the clone runs (`done` false) the tree may not be there
/// yet, and entries may go away under the check.
pub(crate) fn check_tree(fetch: &Path, limits: TreeLimits, done: bool) -> Result<(), Failure> {
    match std::fs::symlink_metadata(fetch) {
        Err(error) if error.kind() == ErrorKind::NotFound && !done => return Ok(()),
        _ => require_dir(fetch, "the fetch")?,
    }
    let mut tree = Tree {
        limits,
        bytes: 0,
        entries: 0,
        open: Vec::new(),
    };
    tree.enter(fetch)?;
    while let Some(entries) = tree.open.last_mut() {
        match entries.next() {
            None => {
                tree.open.pop();
            }
            Some(Ok(entry)) => tree.entry(&entry.path())?,
            Some(Err(error)) if error.kind() == ErrorKind::NotFound => {}
            Some(Err(error)) => return Err(Failure::io("listing in", fetch, &error)),
        }
    }
    Ok(())
}

/// A check of a tree under way.
struct Tree {
    limits: TreeLimits,
    bytes: u64,
    entries: u64,
    /// The directories being listed, the top one first.
    open: Vec<ReadDir>,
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
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(Failure::io("looking at", path, &error)),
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
            Ok(entries) => self.open.push(entries),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(Failure::io("listing", path, &error)),
        }
        Ok(())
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
