//! The subordinate user and group IDs a container app's user owns (ADR 0045).
//!
//! Rootless Podman maps the users inside a container onto the ranges listed
//! for `rk-<app>` in `/etc/subuid` and `/etc/subgid`. Two users with ranges
//! that overlap could reach each other's container files, so the helper only
//! hands out a range nobody else holds, one request at a time, and reads the
//! files back after `usermod` wrote them.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rakitra_core::AppName;
use rakitra_ipc::helper::HelperFailure;

use crate::runner::{Runner, SystemCommand, USERMOD};
use crate::system::{Failure, System, blocking, user_name};
use crate::users;

/// How many IDs a container app's user gets.
const COUNT: u64 = 65_536;

/// The first ID handed out: `SUB_UID_MIN` of shadow.
const FIRST: u64 = 100_000;

/// The last ID handed out: `SUB_UID_MAX` of shadow.
const LAST: u64 = 600_100_000;

/// The most of one file read: room for tens of thousands of users.
const MAX_LEN: u64 = 1024 * 1024;

/// The IDs `start..end` of one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    start: u64,
    end: u64,
}

impl Range {
    const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    const fn len(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// The ranges of one file, split into the app's and everyone else's.
#[derive(Debug, Default)]
struct Table {
    own: Vec<Range>,
    others: Vec<Range>,
}

/// What one file says about the app's user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holding {
    Nothing,
    /// Enough IDs, none of them anyone else's.
    Enough,
    /// Ranges the helper would never have given: too small, or shared.
    Unusable,
}

impl Table {
    fn holding(&self) -> Holding {
        if self.own.is_empty() {
            return Holding::Nothing;
        }
        let shared = self
            .own
            .iter()
            .any(|own| self.others.iter().any(|other| own.overlaps(*other)));
        if !shared && self.own.iter().any(|own| own.len() >= COUNT) {
            Holding::Enough
        } else {
            Holding::Unusable
        }
    }
}

/// A number of a line.
fn number(field: Option<&[u8]>) -> Option<u64> {
    let number: u32 = std::str::from_utf8(field?).ok()?.parse().ok()?;
    Some(u64::from(number))
}

/// Parses a file of `owner:start:count` lines, where the owner is a user
/// name or a uid. A line of any other shape fails the whole file: it could
/// hide a range that is taken.
fn parse(text: &[u8], owners: &[&str]) -> Option<Table> {
    let mut table = Table::default();
    for line in text.split(|&byte| byte == b'\n') {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let mut fields = line.split(|&byte| byte == b':');
        let owner = fields.next().filter(|owner| !owner.is_empty())?;
        let start = number(fields.next())?;
        let count = number(fields.next())?;
        if fields.next().is_some() {
            return None;
        }
        let range = Range {
            start,
            end: start.saturating_add(count),
        };
        if owners.iter().any(|name| name.as_bytes() == owner) {
            table.own.push(range);
        } else if count > 0 {
            table.others.push(range);
        }
    }
    Some(table)
}

/// The lowest start of [`COUNT`] IDs none of `taken` touches.
fn free_start(mut taken: Vec<Range>) -> Option<u64> {
    taken.sort_unstable_by_key(|range| range.start);
    let mut start = FIRST;
    for range in taken {
        let wanted = Range {
            start,
            end: start.saturating_add(COUNT),
        };
        if range.overlaps(wanted) {
            start = range.end;
        }
    }
    (start.saturating_add(COUNT - 1) <= LAST).then_some(start)
}

/// Creates `path` empty if it is missing, as Alpine leaves it: `usermod`
/// refuses to add to a file that is not there.
fn create_missing(path: &Path) -> Result<(), Failure> {
    let file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(Failure::io("creating", path, &error)),
    };
    // Podman reads it as the app's user, whatever the helper's umask.
    file.set_permissions(std::fs::Permissions::from_mode(0o644))
        .map_err(Failure::io_with("changing the mode of", path))
}

/// Reads and parses one file.
fn read(path: &Path, owners: &[&str]) -> Result<Table, Failure> {
    let mut text = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_LEN + 1).read_to_end(&mut text))
        .map_err(Failure::io_with("reading", path))?;
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_LEN {
        return Err(Failure::new(
            HelperFailure::Io,
            format!("{} is larger than 1 MiB", path.display()),
        ));
    }
    parse(&text, owners).ok_or_else(|| {
        Failure::new(
            HelperFailure::Io,
            format!("{} has a line that cannot be read", path.display()),
        )
    })
}

/// Both files, `/etc/subuid` first.
async fn read_both<R: Runner>(
    system: &System<R>,
    user: &str,
    uid: u32,
) -> Result<[Table; 2], Failure> {
    let subuid = system.paths.subuid.clone();
    let group_ids = system.paths.subgid.clone();
    let user = user.to_owned();
    blocking(move || {
        create_missing(&subuid)?;
        create_missing(&group_ids)?;
        let uid = uid.to_string();
        let owners = [user.as_str(), uid.as_str()];
        Ok([read(&subuid, &owners)?, read(&group_ids, &owners)?])
    })
    .await
}

/// The one allocation that may run, released when dropped.
struct Slot<'a>(&'a AtomicBool);

impl<'a> Slot<'a> {
    fn take(allocating: &'a AtomicBool) -> Result<Self, Failure> {
        allocating
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self(allocating))
            .map_err(|_| Failure::new(HelperFailure::InUse, "another allocation is running"))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The failure for ranges of the app's user that the helper would not give.
fn unusable(user: &str) -> Failure {
    Failure::new(
        HelperFailure::NotRakitra,
        format!("{user} holds subordinate IDs that are too few or shared"),
    )
}

/// Runs `usermod` with `flags`, each with the range that starts at `start`.
async fn usermod<R: Runner>(
    system: &System<R>,
    flags: &[&str],
    start: u64,
    user: &str,
) -> Result<(), Failure> {
    let range = format!("{start}-{}", start.saturating_add(COUNT - 1));
    let mut args: Vec<String> = Vec::with_capacity(flags.len().saturating_mul(2).saturating_add(1));
    for flag in flags {
        args.push((*flag).to_owned());
        args.push(range.clone());
    }
    args.push(user.to_owned());
    system
        .runner
        .run(&SystemCommand::new(USERMOD, args))
        .await
        .map_err(|error| Failure::run("usermod", &error))
}

/// Gives `rk-<app>` [`COUNT`] subordinate user and group IDs. A user that
/// has them already counts as done, and a file that lacks them gets them.
pub(crate) async fn allocate<R: Runner>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    let _slot = Slot::take(&system.allocating)?;
    let uid = users::require_ours(system, app).await?.uid;
    let user = user_name(app);
    let [uids, gids] = read_both(system, &user, uid).await?;

    let mut add = Vec::new();
    let mut remove = Vec::new();
    for (table, add_flag, remove_flag) in [
        (&uids, "--add-subuids", "--del-subuids"),
        (&gids, "--add-subgids", "--del-subgids"),
    ] {
        match table.holding() {
            Holding::Nothing => {
                add.push(add_flag);
                remove.push(remove_flag);
            }
            Holding::Enough => {}
            Holding::Unusable => return Err(unusable(&user)),
        }
    }
    if add.is_empty() {
        return Ok(());
    }

    // One start for both files, free in both.
    let taken = [uids.others, gids.others].concat();
    let start = free_start(taken)
        .ok_or_else(|| Failure::new(HelperFailure::Io, "no subordinate IDs are left"))?;
    usermod(system, &add, start, &user).await?;

    // Someone else may have written the files meanwhile.
    let [uids, gids] = read_both(system, &user, uid).await?;
    match (uids.holding(), gids.holding()) {
        (Holding::Enough, Holding::Enough) => Ok(()),
        (Holding::Unusable, _) | (_, Holding::Unusable) => {
            usermod(system, &remove, start, &user).await?;
            Err(unusable(&user))
        }
        _ => Err(Failure::new(
            HelperFailure::CommandFailed,
            format!("usermod left {user} without subordinate IDs"),
        )),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Path;

    use rakitra_ipc::helper::{HelperRequest, HelperResponse};

    use super::*;
    use crate::system::tests::{Fixture, app};

    const WEB: &str = "rk-web:x:998:997:rakitra app web:/nonexistent:/usr/sbin/nologin\n";

    fn request() -> HelperRequest {
        HelperRequest::AllocateSubIds { app: app() }
    }

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    fn with(users: &str, groups: &str) -> Fixture {
        let fixture = Fixture::new();
        fixture.passwd(WEB);
        std::fs::write(&fixture.system.paths.subuid, users).unwrap();
        std::fs::write(&fixture.system.paths.subgid, groups).unwrap();
        fixture
    }

    fn append(path: &Path, line: &str) {
        let mut text = std::fs::read_to_string(path).unwrap();
        text.push_str(line);
        std::fs::write(path, text).unwrap();
    }

    /// Makes the next `usermod` add `line` to both files, as the real one does.
    fn usermod_adds(fixture: &Fixture, line: &'static str) {
        let subuid = fixture.system.paths.subuid.clone();
        let group_ids = fixture.system.paths.subgid.clone();
        fixture.runner().during_next(USERMOD, move || {
            append(&subuid, line);
            append(&group_ids, line);
        });
    }

    fn adds(start: u64) -> String {
        let range = format!("{start}-{}", start.saturating_add(65_535));
        format!("/usr/sbin/usermod --add-subuids {range} --add-subgids {range} rk-web")
    }

    #[tokio::test]
    async fn a_new_user_gets_the_first_range() {
        let fixture = with("", "");
        usermod_adds(&fixture, "rk-web:100000:65536\n");

        assert_eq!(fixture.ask(request()).await, HelperResponse::Done);
        assert_eq!(fixture.ran(), [adds(100_000)]);
    }

    #[tokio::test]
    async fn missing_files_are_made_readable_by_everyone() {
        let fixture = Fixture::new();
        fixture.passwd(WEB);
        usermod_adds(&fixture, "rk-web:100000:65536\n");

        assert_eq!(fixture.ask(request()).await, HelperResponse::Done);
        for path in [&fixture.system.paths.subuid, &fixture.system.paths.subgid] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644, "{}", path.display());
        }
    }

    #[tokio::test]
    async fn the_range_is_the_lowest_that_is_free_in_both_files() {
        for (subuid, subgid, start) in [
            ("alice:100000:65536\n", "", 165_536),
            ("", "alice:100000:65536\n", 165_536),
            // Ends where the first range would begin.
            ("alice:34464:65536\n", "", 100_000),
            // One ID into the first range.
            ("alice:34465:65536\n", "", 100_001),
            // A gap of exactly one range, and one that is one ID short.
            ("alice:165536:1\n", "", 100_000),
            ("alice:165535:1\n", "", 165_536),
            // Unsorted, nested and overlapping ranges of others.
            (
                "b:300000:65536\na:100000:200000\nc:100000:10\n",
                "",
                365_536,
            ),
            // Comments, empty lines and empty ranges take nothing.
            ("# x\n\nalice:100000:0\n", "", 100_000),
            // A number as the owner is another user's uid.
            ("999:100000:65536\n", "", 165_536),
        ] {
            let fixture = with(subuid, subgid);
            fixture.ask(request()).await;

            assert_eq!(fixture.ran(), [adds(start)], "{subuid:?} {subgid:?}");
        }
    }

    #[tokio::test]
    async fn a_user_that_has_its_range_needs_nothing() {
        for owner in ["rk-web", "998"] {
            let line = format!("{owner}:200000:65536\n");
            let fixture = with(&line, &line);

            assert_eq!(fixture.ask(request()).await, HelperResponse::Done);
            assert_eq!(fixture.ran(), Vec::<String>::new(), "{owner}");
        }
    }

    #[tokio::test]
    async fn only_the_file_without_the_range_is_written() {
        let fixture = with("rk-web:100000:65536\n", "");
        let subgid = fixture.system.paths.subgid.clone();
        fixture.runner().during_next(USERMOD, move || {
            append(&subgid, "rk-web:100000:65536\n");
        });

        assert_eq!(fixture.ask(request()).await, HelperResponse::Done);
        assert_eq!(
            fixture.ran(),
            ["/usr/sbin/usermod --add-subgids 100000-165535 rk-web"]
        );
    }

    #[tokio::test]
    async fn too_few_or_shared_ids_are_left_alone() {
        for subuid in [
            "rk-web:100000:65535\n",
            "rk-web:100000:0\n",
            "rk-web:100000:65536\nalice:165535:1\n",
            "alice:100000:65536\nrk-web:100000:65536\n",
        ] {
            let fixture = with(subuid, "");

            assert_eq!(
                fixture.ask(request()).await,
                failed(HelperFailure::NotRakitra),
                "{subuid:?}"
            );
            assert_eq!(fixture.ran(), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_as_ranges_stops_the_allocation() {
        for text in [
            "alice\n",
            "alice:100000\n",
            "alice:100000:65536:x\n",
            ":100000:65536\n",
            "alice:-1:65536\n",
            "alice:100000:lots\n",
            "alice:4294967296:1\n",
            " \n",
        ] {
            for fixture in [with(text, ""), with("", text)] {
                assert_eq!(
                    fixture.ask(request()).await,
                    failed(HelperFailure::Io),
                    "{text:?}"
                );
                assert_eq!(fixture.ran(), Vec::<String>::new());
            }
        }
    }

    #[tokio::test]
    async fn a_file_over_one_mebibyte_is_refused() {
        let fixture = with(&"#".repeat(1024 * 1024 + 1), "");

        assert_eq!(fixture.ask(request()).await, failed(HelperFailure::Io));
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn nothing_is_given_once_the_ids_run_out() {
        // Free up to the last ID but for one too many.
        let fixture = with("alice:100000:599934466\n", "");

        assert_eq!(fixture.ask(request()).await, failed(HelperFailure::Io));
        assert_eq!(fixture.ran(), Vec::<String>::new());

        let last = with("alice:100000:599934465\n", "");
        last.ask(request()).await;
        assert_eq!(last.ran(), [adds(600_034_465)]);
    }

    #[tokio::test]
    async fn only_a_user_of_rakitra_gets_ids() {
        for passwd in ["", "rk-web:x:998:997::/home/rk-web:/bin/sh\n"] {
            let fixture = with("", "");
            fixture.passwd(passwd);

            assert_eq!(
                fixture.ask(request()).await,
                failed(HelperFailure::NotRakitra),
                "{passwd:?}"
            );
            assert_eq!(fixture.ran(), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn one_allocation_runs_at_a_time() {
        let fixture = with("", "");
        fixture.system.allocating.store(true, Ordering::Release);

        assert_eq!(fixture.ask(request()).await, failed(HelperFailure::InUse));
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_usermod_that_fails_releases_the_slot() {
        for (code, reason) in [
            (Some(1), HelperFailure::CommandFailed),
            (Some(-1), HelperFailure::CommandFailed),
            (None, HelperFailure::TimedOut),
        ] {
            let fixture = with("", "");
            fixture.runner().fail_next(USERMOD, code);

            assert_eq!(fixture.ask(request()).await, failed(reason), "{code:?}");
            assert!(!fixture.system.allocating.load(Ordering::Acquire));
        }
    }

    #[tokio::test]
    async fn a_usermod_that_writes_nothing_has_failed() {
        let fixture = with("", "");

        assert_eq!(
            fixture.ask(request()).await,
            failed(HelperFailure::CommandFailed)
        );
    }

    #[tokio::test]
    async fn a_range_taken_meanwhile_is_given_back() {
        let fixture = with("", "");
        usermod_adds(&fixture, "alice:100000:65536\nrk-web:100000:65536\n");

        assert_eq!(
            fixture.ask(request()).await,
            failed(HelperFailure::NotRakitra)
        );
        assert_eq!(
            fixture.ran(),
            [
                adds(100_000),
                "/usr/sbin/usermod --del-subuids 100000-165535 --del-subgids 100000-165535 rk-web"
                    .to_owned(),
            ]
        );
    }
}
