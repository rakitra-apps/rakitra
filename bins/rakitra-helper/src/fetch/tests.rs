use std::os::unix::fs::PermissionsExt as _;

use rakitra_ipc::helper::{HelperRequest, HelperResponse};

use super::*;
use crate::system::tests::{Fixture, app, user_line};

const DEPLOYMENT: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";
const STOP: &str = "/usr/bin/systemctl stop --no-ask-password -- rakitra--build-*.service";
const URL: &str = "https://git.example.com/team/web.git";

/// A check of the tree that is never told to stop.
fn check_tree(fetch: &Path, limits: TreeLimits, done: bool) -> Result<(), Failure> {
    walk(fetch, limits, done, &AtomicBool::new(false))
}

/// Awaits a fetch whose clone is held, which only the watch can end: a
/// broken watch fails the test instead of hanging it.
async fn within<F: std::future::Future>(fetch: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), fetch)
        .await
        .expect("the watch never ended the fetch")
}

fn spec() -> FetchSpec {
    FetchSpec {
        app: app(),
        deployment: DEPLOYMENT.parse().unwrap(),
        url: URL.parse().unwrap(),
        branch: "release/1.2".parse().unwrap(),
        auth: None,
    }
}

/// A fixture with the app's user and the build cache in place.
fn ready() -> Fixture {
    let fixture = Fixture::new();
    fixture.passwd(&user_line("rakitra app web"));
    let cache = &fixture.system.paths.build_cache;
    std::fs::create_dir(cache).unwrap();
    // As root would make it, whatever the test's umask.
    std::fs::set_permissions(cache, std::fs::Permissions::from_mode(0o755)).unwrap();
    fixture
}

fn fetch_dir(fixture: &Fixture) -> PathBuf {
    fixture.system.paths.build_cache.join("web/fetch")
}

/// Makes the next clone leave what git leaves: a tree with `.git`.
fn clone_makes(fixture: &Fixture, files: &'static [(&'static str, &'static str)]) {
    clone_makes_on(fixture, " clone ", files);
}

/// The clone is the run whose line contains `matching`.
fn clone_makes_on(
    fixture: &Fixture,
    matching: &'static str,
    files: &'static [(&'static str, &'static str)],
) {
    let fetch = fetch_dir(fixture);
    fixture.runner().during_next(matching, move || {
        std::fs::create_dir_all(fetch.join(".git/objects")).unwrap();
        std::fs::write(fetch.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        for (name, text) in files {
            let path = fetch.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    });
}

async fn ask(fixture: &Fixture) -> HelperResponse {
    fixture.ask(HelperRequest::FetchGit { spec: spec() }).await
}

fn failed(reason: HelperFailure) -> HelperResponse {
    HelperResponse::Failed { reason }
}

/// The `systemd-run` lines that ran.
fn units_run(fixture: &Fixture) -> Vec<String> {
    fixture
        .ran()
        .into_iter()
        .filter(|line| line.starts_with("/usr/bin/systemd-run "))
        .collect()
}

#[tokio::test]
async fn a_fetch_clones_the_branch_as_the_app_user_and_drops_git() {
    let fixture = ready();
    clone_makes(&fixture, &[("package.json", "{}"), ("src/main.js", "")]);

    assert_eq!(ask(&fixture).await, HelperResponse::Done);

    let fetch = fetch_dir(&fixture);
    assert_eq!(
        std::fs::read_to_string(fetch.join("package.json")).unwrap(),
        "{}"
    );
    assert!(fetch.join("src/main.js").is_file());
    assert!(!fetch.join(".git").exists());
    let ran = fixture.ran();
    assert_eq!(ran.len(), 2);
    assert_eq!(ran[0], STOP);
    let cache = fixture.system.paths.build_cache.join("web");
    let clone = ran[1]
        .split(" -- ")
        .skip(1)
        .collect::<Vec<_>>()
        .join(" -- ");
    assert_eq!(
        clone,
        format!(
            "/usr/bin/git clone --depth=1 --single-branch --no-tags --branch=release/1.2 -- {URL} {}",
            fetch.display()
        )
    );
    assert!(
        ran[1].starts_with("/usr/bin/systemd-run --quiet --wait --collect --no-ask-password --service-type=exec --unit=rakitra--build-web "),
        "{}",
        ran[1]
    );
    let cache = cache.display();
    for property in [
        "User=rk-web".to_owned(),
        "Group=rk-web".to_owned(),
        "WorkingDirectory=/tmp".to_owned(),
        format!("ReadWritePaths={cache}"),
        "UMask=0022".to_owned(),
        "MemoryMax=512M".to_owned(),
        "TasksMax=256".to_owned(),
        "TimeoutStopSec=15".to_owned(),
        "NoNewPrivileges=yes".to_owned(),
        "ProtectSystem=strict".to_owned(),
        "Environment=HOME=/tmp".to_owned(),
        "PrivateTmp=yes".to_owned(),
        format!("Environment=PATH={SYSTEM_PATH}"),
        "Environment=GIT_CONFIG_NOSYSTEM=1".to_owned(),
        "Environment=GIT_CONFIG_GLOBAL=/dev/null".to_owned(),
        "Environment=GIT_TERMINAL_PROMPT=0".to_owned(),
        "Environment=GIT_CONFIG_COUNT=5".to_owned(),
        "Environment=GIT_CONFIG_KEY_0=protocol.allow".to_owned(),
        "Environment=GIT_CONFIG_VALUE_0=never".to_owned(),
        "Environment=GIT_CONFIG_KEY_1=protocol.https.allow".to_owned(),
        "Environment=GIT_CONFIG_VALUE_1=always".to_owned(),
        "Environment=GIT_CONFIG_KEY_2=http.followRedirects".to_owned(),
        "Environment=GIT_CONFIG_VALUE_2=false".to_owned(),
        "Environment=GIT_CONFIG_KEY_3=core.hooksPath".to_owned(),
        "Environment=GIT_CONFIG_VALUE_3=/dev/null".to_owned(),
        "Environment=GIT_CONFIG_KEY_4=transfer.fsckObjects".to_owned(),
        "Environment=GIT_CONFIG_VALUE_4=true".to_owned(),
    ] {
        assert!(
            ran[1].contains(&format!(" --property={property} ")),
            "{property}: {}",
            ran[1]
        );
    }
    assert!(
        !fixture
            .system
            .building
            .load(std::sync::atomic::Ordering::Acquire)
    );
}

#[test]
fn the_clone_is_waited_for_its_limit_and_a_grace() {
    let fixture = Fixture::new();
    let command = command(&fixture.system.paths, &spec(), Duration::from_secs(90));
    assert_eq!(command.program, "/usr/bin/systemd-run");
    assert_eq!(command.timeout, Some(Duration::from_secs(150)));
    let short = command_line(&fixture, Duration::from_millis(10));
    assert!(short.contains(" --property=RuntimeMaxSec=1 "), "{short}");
}

fn command_line(fixture: &Fixture, limit: Duration) -> String {
    command(&fixture.system.paths, &spec(), limit)
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn every_word_is_plain_text_for_systemd_run() {
    let fixture = Fixture::new();
    let command = command(&fixture.system.paths, &spec(), FETCH_TIME_LIMIT);
    for arg in &command.args {
        let arg = arg.to_str().unwrap();
        assert!(
            !arg.contains(['%', '$', '\\', '"', '\'', ' ', '\n']),
            "{arg}"
        );
    }
}

#[tokio::test]
async fn nothing_runs_for_a_user_rakitra_did_not_make() {
    let fixture = Fixture::new();
    fixture.passwd("rk-web:x:1500:1500:someone else:/nonexistent:/usr/sbin/nologin\n");
    assert_eq!(ask(&fixture).await, failed(HelperFailure::NotRakitra));
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[tokio::test]
async fn a_fetch_whose_directories_cannot_be_prepared_runs_nothing() {
    let fixture = ready();
    std::fs::write(fixture.system.paths.build_cache.join("web"), "").unwrap();
    assert_eq!(ask(&fixture).await, failed(HelperFailure::Io));
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[tokio::test]
async fn a_fetch_waits_for_a_running_build() {
    let fixture = ready();
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    assert_eq!(ask(&fixture).await, failed(HelperFailure::InUse));
    drop(slot);
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[tokio::test]
async fn builds_left_behind_are_stopped_before_anything_is_touched() {
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    std::fs::create_dir_all(&fetch).unwrap();
    fixture.runner().fail_next(" stop ", Some(1));
    assert_eq!(ask(&fixture).await, failed(HelperFailure::CommandFailed));
    assert_eq!(fixture.ran(), [STOP]);
    assert!(fetch.exists());
}

#[tokio::test]
async fn whatever_a_build_left_at_the_fetch_is_removed_without_following_links() {
    let outside_dir = |fixture: &Fixture| {
        let outside = fixture.dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "keep").unwrap();
        outside
    };
    // A tree with a link out, a link at its place, and a plain file.
    for kind in ["tree", "link", "file"] {
        let fixture = ready();
        let fetch = fetch_dir(&fixture);
        let outside = outside_dir(&fixture);
        std::fs::create_dir_all(fetch.parent().unwrap()).unwrap();
        match kind {
            "tree" => {
                std::fs::create_dir_all(fetch.join("old")).unwrap();
                std::os::unix::fs::symlink(&outside, fetch.join("old/link")).unwrap();
            }
            "link" => std::os::unix::fs::symlink(&outside, &fetch).unwrap(),
            _ => std::fs::write(&fetch, "stale").unwrap(),
        }
        clone_makes(&fixture, &[("new", "")]);
        // The fake clone makes its tree only if the old one is gone.
        let before = fetch.clone();
        fixture.runner().during_next(" stop ", move || {
            assert!(std::fs::symlink_metadata(&before).is_ok());
        });

        assert_eq!(ask(&fixture).await, HelperResponse::Done, "{kind}");

        assert!(!fetch.join("old").exists(), "{kind}");
        assert!(fetch.join("new").is_file(), "{kind}");
        assert_eq!(
            std::fs::read_to_string(outside.join("keep")).unwrap(),
            "keep",
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_previous_fetch_that_cannot_be_removed_runs_nothing() {
    let fixture = ready();
    let cache = fixture.system.paths.build_cache.join("web");
    std::fs::create_dir_all(cache.join("fetch/old")).unwrap();
    // A test does not run as root: a directory it cannot write keeps the
    // tree in it.
    let locked = cache.join("fetch");
    fixture.runner().during_next(" stop ", move || {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    });
    assert_eq!(ask(&fixture).await, failed(HelperFailure::Io));
    assert_eq!(fixture.ran(), [STOP]);
    std::fs::set_permissions(cache.join("fetch"), std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn a_failed_fetch_names_its_deployment_in_the_log() {
    let fixture = ready();
    fixture.runner().fail_next(" clone ", Some(128));
    let error = run(&fixture.system, &spec()).await.unwrap_err();
    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert_eq!(
        error.detail,
        format!(
            "the fetch for the deployment {DEPLOYMENT}: cloning the branch release/1.2 of {URL} failed: {}",
            RunError::Exit(Some(128))
        )
    );
}

#[tokio::test]
async fn a_clone_that_fails_is_a_fetch_failure() {
    for code in [Some(128), Some(1)] {
        let fixture = ready();
        fixture.runner().fail_next(" clone ", code);
        assert_eq!(ask(&fixture).await, failed(HelperFailure::FetchFailed));
        assert_eq!(units_run(&fixture).len(), 1);
    }
}

#[tokio::test]
async fn a_clone_systemd_run_cannot_start_or_outlives_is_the_helpers_failure() {
    for (code, reason) in [
        (Some(-1), HelperFailure::CommandFailed),
        (None, HelperFailure::TimedOut),
    ] {
        let fixture = ready();
        fixture.runner().fail_next(" clone ", code);
        assert_eq!(ask(&fixture).await, failed(reason));
    }
}

#[tokio::test]
async fn a_clone_that_left_no_tree_or_no_git_directory_is_refused() {
    // Nothing at all.
    let fixture = ready();
    assert_eq!(ask(&fixture).await, failed(HelperFailure::FetchFailed));

    // A tree without .git, and one whose .git is a file or a link.
    for git in ["none", "file", "link"] {
        let fixture = ready();
        let fetch = fetch_dir(&fixture);
        fixture.runner().during_next(" clone ", move || {
            std::fs::create_dir_all(&fetch).unwrap();
            match git {
                "file" => std::fs::write(fetch.join(".git"), "gitdir: /elsewhere").unwrap(),
                "link" => std::os::unix::fs::symlink("/", fetch.join(".git")).unwrap(),
                _ => {}
            }
        });
        assert_eq!(
            ask(&fixture).await,
            failed(HelperFailure::FetchFailed),
            "{git}"
        );
    }

    // The fetch itself a link to a tree with .git.
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    let elsewhere = fixture.dir.path().join("elsewhere");
    fixture.runner().during_next(" clone ", move || {
        std::fs::create_dir_all(elsewhere.join(".git")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &fetch).unwrap();
    });
    assert_eq!(ask(&fixture).await, failed(HelperFailure::FetchFailed));
    assert!(fixture.dir.path().join("elsewhere/.git").is_dir());
}

#[tokio::test]
async fn a_tree_over_a_gib_once_cloned_is_refused() {
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    fixture.runner().during_next(" clone ", move || {
        std::fs::create_dir_all(fetch.join(".git")).unwrap();
        // Sparse: no disk is used, but the length counts.
        let file = std::fs::File::create(fetch.join("big")).unwrap();
        file.set_len(TREE_LIMITS.bytes + 1).unwrap();
    });
    assert_eq!(ask(&fixture).await, failed(HelperFailure::FetchFailed));
}

#[tokio::test]
async fn a_tree_of_exactly_a_gib_is_kept() {
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    let tree = fetch.clone();
    fixture.runner().during_next(" clone ", move || {
        std::fs::create_dir_all(tree.join(".git")).unwrap();
        let half = TREE_LIMITS.bytes / 2;
        for name in ["a", "b"] {
            let file = std::fs::File::create(tree.join(name)).unwrap();
            file.set_len(half).unwrap();
        }
    });
    assert_eq!(ask(&fixture).await, HelperResponse::Done);
    assert!(fetch.join("b").is_file());
}

fn small(entries: u64) -> Fetch {
    Fetch {
        total: FETCH_TIME_LIMIT,
        limits: TreeLimits {
            bytes: 10,
            entries,
            depth: 2,
        },
        every: Duration::from_millis(1),
        settle: Duration::from_secs(60),
    }
}

#[tokio::test]
async fn a_tree_that_grows_over_its_limits_stops_the_clone() {
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    fixture.runner().hold_next(" clone ");
    fixture.runner().during_next(" clone ", move || {
        std::fs::create_dir_all(&fetch).unwrap();
        std::fs::write(fetch.join("big"), "more than ten bytes").unwrap();
    });
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    let error = within(small(100).run(&fixture.system, &spec(), &slot))
        .await
        .unwrap_err();
    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert_eq!(error.detail, "the fetched tree has more than 10 bytes");
    let ran = fixture.ran();
    assert_eq!(ran.len(), 3);
    assert_eq!(ran[0], STOP);
    assert!(ran[1].starts_with("/usr/bin/systemd-run "));
    assert_eq!(ran[2], STOP);
}

#[tokio::test]
async fn a_tree_over_its_limits_whose_stop_fails_still_says_why() {
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    fixture.runner().hold_next(" clone ");
    fixture.runner().during_next(" clone ", move || {
        std::fs::create_dir_all(&fetch).unwrap();
        std::fs::write(fetch.join("big"), "more than ten bytes").unwrap();
    });
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    let spec = spec();
    let mut run = std::pin::pin!(small(100).run(&fixture.system, &spec, &slot));
    // Until the clone runs: the stop before it passes, the one after fails.
    while units_run(&fixture).is_empty() {
        tokio::select! {
            biased;
            _ = &mut run => panic!("the fetch ended before its clone"),
            () = tokio::task::yield_now() => {}
        }
    }
    fixture.runner().fail_next(" stop ", None);
    let error = within(run).await.unwrap_err();
    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert_eq!(
        error.detail,
        format!(
            "the fetched tree has more than 10 bytes; stopping the clone failed too: {}",
            Failure::run("stopping the builds left behind", &RunError::TimedOut).detail
        )
    );
}

#[tokio::test]
async fn an_entry_the_watch_cannot_read_is_passed_over() {
    let fixture = ready();
    let fetch = fetch_dir(&fixture);
    fixture.runner().hold_next(" clone ");
    // A test does not run as root: it cannot read a 000 directory. The
    // watch passes it over and goes on to find the big file.
    let locked = fetch.join("locked");
    fixture.runner().during_next(" clone ", move || {
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::write(locked.with_file_name("big"), "more than ten bytes").unwrap();
    });
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    let error = within(small(100).run(&fixture.system, &spec(), &slot))
        .await
        .unwrap_err();
    std::fs::set_permissions(fetch.join("locked"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(error.detail, "the fetched tree has more than 10 bytes");
    assert_eq!(fixture.ran().last().unwrap(), STOP);
}

/// A start that leaves a short `total` whole: on a busy machine, the time
/// between here and the work alone may be longer than it.
fn no_time_spent() -> Instant {
    Instant::now().checked_add(Duration::from_secs(60)).unwrap()
}

#[tokio::test]
async fn file_work_out_of_time_is_told_to_stop_and_waited_for() {
    let fetch = Fetch {
        total: Duration::from_millis(20),
        ..small(100)
    };
    let stopped = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&stopped);
    let error = fetch
        .bounded(no_time_spent(), "checking the fetch", move |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            seen.store(true, Ordering::Relaxed);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(stopped.load(Ordering::Relaxed));
    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert_eq!(error.detail, "checking the fetch ran out of time");
}

#[tokio::test]
async fn file_work_that_will_not_stop_is_waited_for_only_a_while() {
    let fetch = Fetch {
        total: Duration::from_millis(10),
        settle: Duration::from_millis(10),
        ..small(100)
    };
    let (release, released) = std::sync::mpsc::channel::<()>();
    let error = fetch
        .bounded(no_time_spent(), "removing the previous fetch", move |_| {
            released.recv().unwrap();
            Ok(())
        })
        .await
        .unwrap_err();
    release.send(()).unwrap();
    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert_eq!(error.detail, "removing the previous fetch ran out of time");
}

#[tokio::test]
async fn file_work_out_of_time_keeps_the_failure_it_found() {
    let fetch = Fetch {
        total: Duration::from_millis(10),
        ..small(100)
    };
    let error = fetch
        .bounded(no_time_spent(), "checking the fetch", |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            Err(Failure::new(HelperFailure::Io, "found first"))
        })
        .await
        .unwrap_err();
    assert_eq!(error.reason, HelperFailure::Io);
    assert_eq!(error.detail, "found first");
}

#[tokio::test]
async fn file_work_in_time_gives_its_own_outcome() {
    let fetch = small(100);
    let outcome = fetch
        .bounded(Instant::now(), "x", |_| {
            Err(Failure::new(HelperFailure::Io, "its own"))
        })
        .await
        .unwrap_err();
    assert_eq!(outcome.detail, "its own");
}

#[test]
fn a_dropped_watch_tells_its_check_to_stop() {
    let stop = Arc::new(AtomicBool::new(false));
    drop(StopOnDrop(Arc::clone(&stop)));
    assert!(stop.load(Ordering::Relaxed));
}

#[test]
fn a_stopped_check_ends_and_passes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big"), "more than nothing").unwrap();
    assert!(walk(dir.path(), limits(0, 0, 0), true, &AtomicBool::new(true)).is_ok());
    assert!(walk(dir.path(), limits(0, 0, 0), true, &AtomicBool::new(false)).is_err());
}

#[test]
fn an_unreadable_entry_counts_only_once_the_clone_is_over() {
    let path = Path::new("/fetch/x");
    let error = |kind| std::io::Error::from(kind);
    for done in [false, true] {
        assert!(unreadable(done, "looking at", path, &error(ErrorKind::NotFound)).is_ok());
        // What git checked out is to blame, even while the clone runs.
        for kind in [ErrorKind::InvalidFilename, ErrorKind::NotADirectory] {
            let failure = unreadable(done, "looking at", path, &error(kind)).unwrap_err();
            assert_eq!(failure.reason, HelperFailure::FetchFailed);
            assert_eq!(
                failure.detail,
                format!(
                    "the fetched tree has an entry the helper cannot read: {}",
                    error(kind)
                )
            );
        }
    }
    assert!(
        unreadable(
            false,
            "looking at",
            path,
            &error(ErrorKind::PermissionDenied)
        )
        .is_ok()
    );
    let failure = unreadable(
        true,
        "looking at",
        path,
        &error(ErrorKind::PermissionDenied),
    )
    .unwrap_err();
    assert_eq!(failure.reason, HelperFailure::Io);
    assert!(failure.detail.starts_with("looking at /fetch/x: "));
}

#[test]
fn a_directory_that_cannot_be_looked_at_is_the_helpers_failure() {
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A test does not run as root: what is in a 000 directory cannot be
    // looked at.
    let failure = require_dir(&locked.join("fetch"), "the fetch");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    let failure = failure.unwrap_err();
    assert_eq!(failure.reason, HelperFailure::Io);
    assert!(
        failure.detail.starts_with("looking at "),
        "{}",
        failure.detail
    );
}

#[test]
fn an_unreadable_directory_fails_only_the_last_check() {
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let during = check_tree(dir.path(), TREE_LIMITS, false);
    let after = check_tree(dir.path(), TREE_LIMITS, true);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(during.is_ok());
    let after = after.unwrap_err();
    assert_eq!(after.reason, HelperFailure::Io);
    // The directory that could not be listed, not the top one.
    assert!(after.detail.contains("/locked"), "{}", after.detail);
}

#[tokio::test]
async fn a_fetch_out_of_time_clones_nothing() {
    let fixture = ready();
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    let fetch = Fetch {
        total: Duration::ZERO,
        ..small(100)
    };
    let error = fetch
        .run(&fixture.system, &spec(), &slot)
        .await
        .unwrap_err();
    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert_eq!(error.detail, "the fetch ran out of time");
    assert_eq!(fixture.ran(), [STOP]);
}

#[test]
fn the_time_left_counts_from_the_start() {
    let start = Instant::now();
    let left = time_left(Duration::from_secs(3600), start).unwrap();
    assert!(left > Duration::from_secs(3500) && left <= Duration::from_secs(3600));
}

#[test]
fn the_limits_are_a_gib_200_000_entries_and_32_levels() {
    assert_eq!(
        TREE_LIMITS,
        TreeLimits {
            bytes: 1_073_741_824,
            entries: 200_000,
            depth: 32,
        }
    );
    assert_eq!(WATCH_EVERY, Duration::from_secs(2));
    assert_eq!(SETTLE, Duration::from_secs(60));
}

fn limits(bytes: u64, entries: u64, depth: usize) -> TreeLimits {
    TreeLimits {
        bytes,
        entries,
        depth,
    }
}

fn detail(result: Result<(), Failure>) -> String {
    let failure = result.unwrap_err();
    assert_eq!(failure.reason, HelperFailure::FetchFailed);
    failure.detail
}

#[test]
fn a_tree_not_there_yet_passes_only_while_the_clone_runs() {
    let dir = tempfile::tempdir().unwrap();
    let fetch = dir.path().join("fetch");
    assert!(check_tree(&fetch, TREE_LIMITS, false).is_ok());
    assert_eq!(
        detail(check_tree(&fetch, TREE_LIMITS, true)),
        "the fetch is missing"
    );
    std::os::unix::fs::symlink(dir.path(), &fetch).unwrap();
    for done in [false, true] {
        assert_eq!(
            detail(check_tree(&fetch, TREE_LIMITS, done)),
            "the fetch is not a directory"
        );
    }
}

#[test]
fn the_check_counts_bytes_entries_and_depth_up_to_their_limits() {
    let dir = tempfile::tempdir().unwrap();
    let fetch = dir.path().join("fetch");
    std::fs::create_dir_all(fetch.join("a/b")).unwrap();
    std::fs::write(fetch.join("one"), "12345").unwrap();
    std::fs::write(fetch.join("a/b/two"), "12345").unwrap();
    // Entries: one, a, a/b, a/b/two. Bytes: 10. Depth: a/b is two down.
    assert!(check_tree(&fetch, limits(10, 4, 2), true).is_ok());
    assert_eq!(
        detail(check_tree(&fetch, limits(9, 4, 2), true)),
        "the fetched tree has more than 9 bytes"
    );
    assert_eq!(
        detail(check_tree(&fetch, limits(10, 3, 2), true)),
        "the fetched tree has more than 3 entries"
    );
    assert_eq!(
        detail(check_tree(&fetch, limits(10, 4, 1), true)),
        "the fetched tree has directories nested more than 1 deep"
    );
}

#[test]
fn the_check_never_follows_a_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(outside.join("deep/deeper")).unwrap();
    std::fs::write(outside.join("big"), "far more than ten bytes").unwrap();
    let fetch = dir.path().join("fetch");
    std::fs::create_dir(&fetch).unwrap();
    std::os::unix::fs::symlink(outside.join("big"), fetch.join("file")).unwrap();
    std::os::unix::fs::symlink(&outside, fetch.join("dir")).unwrap();
    // Two entries, no bytes, no depth.
    assert!(check_tree(&fetch, limits(0, 2, 0), true).is_ok());
}

#[test]
fn an_empty_tree_passes() {
    let dir = tempfile::tempdir().unwrap();
    assert!(check_tree(dir.path(), limits(0, 0, 0), true).is_ok());
}

fn private() -> FetchSpec {
    FetchSpec {
        auth: Some(rakitra_ipc::helper::GitAuth {
            username: "x-access-token".parse().unwrap(),
            token: "ghp_abc".parse().unwrap(),
        }),
        ..spec()
    }
}

fn credentials_file(fixture: &Fixture) -> PathBuf {
    fixture.system.paths.git_auth.join("web.env")
}

/// What the clone found in the credentials file, and the file's mode,
/// while it ran.
type Seen = std::sync::Arc<std::sync::Mutex<Option<(String, u32)>>>;

/// Makes the next clone note the credentials file and leave a tree.
fn clone_reads_credentials(fixture: &Fixture) -> Seen {
    let seen = Seen::default();
    let noted = seen.clone();
    let path = credentials_file(fixture);
    let fetch = fetch_dir(fixture);
    fixture.runner().during_next(" clone ", move || {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
            *noted.lock().unwrap() = Some((text, mode));
        }
        std::fs::create_dir_all(fetch.join(".git")).unwrap();
        std::fs::write(fetch.join("big"), "more than ten bytes").unwrap();
    });
    seen
}

#[tokio::test]
async fn a_private_clone_reads_its_credentials_from_a_root_file() {
    let fixture = ready();
    let seen = clone_reads_credentials(&fixture);

    assert_eq!(
        fixture
            .ask(HelperRequest::FetchGit { spec: private() })
            .await,
        HelperResponse::Done
    );

    let (text, mode) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(
        text,
        "GIT_CONFIG_KEY_5=http.extraHeader\n\
         GIT_CONFIG_VALUE_5=\"Authorization: Basic eC1hY2Nlc3MtdG9rZW46Z2hwX2FiYw==\"\n"
    );
    assert_eq!(mode, 0o600);
    assert!(!credentials_file(&fixture).exists());
    let clone = units_run(&fixture).pop().unwrap();
    let file = credentials_file(&fixture);
    for property in [
        format!("EnvironmentFile={}", file.display()),
        "Environment=GIT_CONFIG_COUNT=6".to_owned(),
    ] {
        assert!(
            clone.contains(&format!(" --property={property} ")),
            "{property}: {clone}"
        );
    }
    assert!(!clone.contains("GIT_CONFIG_COUNT=5"), "{clone}");
    assert!(!clone.contains("ghp_abc"), "{clone}");
    assert!(!clone.contains("eC1hY2Nlc3MtdG9rZW46Z2hwX2FiYw"), "{clone}");
}

#[tokio::test]
async fn a_public_clone_has_no_credentials_file() {
    let fixture = ready();
    let seen = clone_reads_credentials(&fixture);

    assert_eq!(ask(&fixture).await, HelperResponse::Done);

    assert_eq!(*seen.lock().unwrap(), None);
    assert!(!fixture.system.paths.git_auth.exists());
    let clone = units_run(&fixture).pop().unwrap();
    assert!(!clone.contains("EnvironmentFile="), "{clone}");
}

#[test]
fn a_private_clone_is_still_plain_text_for_systemd_run() {
    let fixture = Fixture::new();
    let command = command(&fixture.system.paths, &private(), FETCH_TIME_LIMIT);
    for arg in &command.args {
        let arg = arg.to_str().unwrap();
        assert!(
            !arg.contains(['%', '$', '\\', '"', '\'', ' ', '\n']),
            "{arg}"
        );
    }
}

#[tokio::test]
async fn the_credentials_are_removed_whatever_the_clone_did() {
    for code in [Some(128), Some(-1), None] {
        let fixture = ready();
        let seen = clone_reads_credentials(&fixture);
        fixture.runner().fail_next(" clone ", code);

        let response = fixture
            .ask(HelperRequest::FetchGit { spec: private() })
            .await;

        assert!(
            matches!(response, HelperResponse::Failed { .. }),
            "{code:?}"
        );
        assert!(seen.lock().unwrap().is_some(), "{code:?}");
        assert!(!credentials_file(&fixture).exists(), "{code:?}");
    }
}

#[tokio::test]
async fn the_credentials_are_removed_when_the_watch_stops_the_clone() {
    let fixture = ready();
    fixture.runner().hold_next(" clone ");
    let seen = clone_reads_credentials(&fixture);
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();

    let error = within(small(100).run(&fixture.system, &private(), &slot))
        .await
        .unwrap_err();

    assert_eq!(error.reason, HelperFailure::FetchFailed);
    assert!(seen.lock().unwrap().is_some());
    assert!(!credentials_file(&fixture).exists());
}

#[tokio::test]
async fn the_credentials_are_removed_when_the_fetch_is_dropped() {
    let fixture = ready();
    fixture.runner().hold_next(" clone ");
    let seen = clone_reads_credentials(&fixture);
    let slot = Slot::take(&fixture.system.building, "a test").unwrap();
    // A watch that never finds the tree too big, so only the drop ends it.
    let fetch = Fetch {
        limits: limits(u64::MAX, u64::MAX, 32),
        ..small(0)
    };
    let spec = private();
    let mut run = Box::pin(fetch.run(&fixture.system, &spec, &slot));

    while seen.lock().unwrap().is_none() {
        assert!(
            tokio::time::timeout(Duration::from_millis(10), run.as_mut())
                .await
                .is_err()
        );
    }
    assert!(credentials_file(&fixture).exists());
    drop(run);

    assert!(!credentials_file(&fixture).exists());
}

#[tokio::test]
async fn credentials_that_cannot_be_written_clone_nothing() {
    let fixture = ready();
    let parent = fixture.system.paths.git_auth.parent().unwrap().to_owned();
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        fixture
            .ask(HelperRequest::FetchGit { spec: private() })
            .await,
        failed(HelperFailure::Io)
    );
    assert_eq!(units_run(&fixture), Vec::<String>::new());
}

#[test]
fn a_clone_job_has_the_units_places_limits_and_the_credentials_file() {
    let fixture = ready();
    let paths = &fixture.system.paths;
    let cache = paths.build_cache.join("web").display().to_string();

    let plain = job(paths, &spec());
    assert_eq!(plain.program, "/usr/bin/git");
    assert_eq!(plain.workdir, "/tmp");
    assert_eq!(plain.writable, cache);
    assert_eq!(plain.env_file, None);
    assert_eq!(plain.memory, 512 << 20);
    assert_eq!(plain.pids, 256);
    assert_eq!(
        plain.args.last().map(String::as_str),
        Some(format!("{cache}/fetch").as_str())
    );
    assert!(plain.args.contains(&"--branch=release/1.2".to_owned()));
    let count = |job: &JobSpec| {
        job.env
            .iter()
            .find(|(name, _)| name == "GIT_CONFIG_COUNT")
            .map(|(_, value)| value.clone())
    };
    assert_eq!(count(&plain), Some(GIT_CONFIG.len().to_string()));

    let authed = job(paths, &private());
    assert_eq!(
        authed.env_file,
        Some(
            git_auth::file_path(&paths.git_auth, &app())
                .display()
                .to_string()
        )
    );
    assert_eq!(count(&authed), Some((GIT_CONFIG.len() + 1).to_string()));
}

#[tokio::test]
async fn on_openrc_the_clone_is_a_rakitra_run_job_and_its_cgroup_is_killed() {
    let mut fixture = ready();
    fixture.system.init = crate::manager::Init::OpenRc;
    let dir = fixture.system.paths.cgroup.join("build-web");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cgroup.kill"), "").unwrap();
    std::fs::write(dir.join("cgroup.procs"), "").unwrap();
    clone_makes_on(&fixture, "rakitra-run", &[("a.txt", "x")]);
    assert_eq!(
        fixture.ask(HelperRequest::FetchGit { spec: spec() }).await,
        HelperResponse::Done
    );
    let ran = fixture.ran();
    assert!(
        ran.iter().any(|line| line.contains("rakitra-run")),
        "{ran:?}"
    );
    assert!(
        ran.iter().all(|line| !line.contains("systemd-run")),
        "{ran:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("cgroup.kill")).unwrap(),
        "1"
    );
}

#[tokio::test]
async fn on_openrc_a_clone_that_runs_out_of_time_is_a_fetch_failure() {
    let mut fixture = ready();
    fixture.system.init = crate::manager::Init::OpenRc;
    fixture.runner().fail_next(" clone ", None);
    assert_eq!(
        fixture.ask(HelperRequest::FetchGit { spec: spec() }).await,
        HelperResponse::Failed {
            reason: HelperFailure::FetchFailed
        }
    );
}

#[test]
fn a_clone_that_timed_out_blames_the_fetch_only_without_systemd() {
    let own = clone_failed(&spec(), &RunError::TimedOut, true);
    assert_eq!(own.reason, HelperFailure::FetchFailed);
    assert_eq!(own.detail, "the fetch ran out of time");
    // With systemd a clone that outlived the limit is the host's problem.
    let host = clone_failed(&spec(), &RunError::TimedOut, false);
    assert_ne!(host.detail, "the fetch ran out of time");
}
