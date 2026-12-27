//! The Linux user `rk-<app>` each app runs as.
//!
//! The helper only deletes users it made: it marks them with the comment
//! `rakitra app <app>` and reads that mark back from `/etc/passwd` first.
//! A user of the same name without the mark belongs to someone else.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use rakitra_core::AppName;
use rakitra_ipc::helper::HelperFailure;

use crate::app_dirs::Ids;
use crate::runner::{RunError, Runner, SystemCommand, USERADD, USERDEL};
use crate::system::{Failure, System, blocking, user_name};

/// The most of `/etc/passwd` read: far more than any real one.
const MAX_PASSWD_LEN: u64 = 8 * 1024 * 1024;

/// `userdel`'s exit code when the user still has processes.
const USERDEL_IN_USE: i32 = 8;

/// `useradd`'s exit code when the user name is already taken.
const USERADD_EXISTS: i32 = 9;

/// The mark the helper puts in the comment field of the users it makes.
pub(crate) fn comment(app: &AppName) -> String {
    format!("rakitra app {app}")
}

/// Whether a user exists, and whether the helper made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Account {
    Missing,
    /// Made by the helper, with its uid and primary gid.
    Ours(Ids),
    Theirs,
}

/// A uid or gid field of a passwd line. Root's id is refused: a user that
/// claims it is never one the helper made.
fn id(field: Option<&[u8]>) -> Option<u32> {
    let id: u32 = std::str::from_utf8(field?).ok()?.parse().ok()?;
    (id != 0).then_some(id)
}

/// What one passwd line says about `user`, if it is that user's line.
fn entry(line: &[u8], user: &str, mark: &str) -> Option<Account> {
    let mut fields = line.split(|&byte| byte == b':');
    if fields.next() != Some(user.as_bytes()) {
        return None;
    }
    // name:password:uid:gid:comment:home:shell
    let _password = fields.next();
    let uid = id(fields.next());
    let gid = id(fields.next());
    Some(match (uid, gid, fields.next() == Some(mark.as_bytes())) {
        (Some(uid), Some(gid), true) => Account::Ours(Ids { uid, gid }),
        _ => Account::Theirs,
    })
}

/// Looks `rk-<app>` up in the user database, a line at a time: the search
/// stops at the user's line, and a file past 8 MiB before it is refused.
/// The file is read as bytes: another user's comment need not be UTF-8.
async fn account(passwd: &Path, app: &AppName) -> Result<Account, Failure> {
    let path = passwd.to_owned();
    let user = user_name(app);
    let mark = comment(app);
    blocking(move || {
        let file = std::fs::File::open(&path).map_err(Failure::io_with("reading", &path))?;
        let mut reader = BufReader::new(file.take(MAX_PASSWD_LEN + 1));
        let mut line = Vec::new();
        let mut read: u64 = 0;
        loop {
            line.clear();
            reader
                .read_until(b'\n', &mut line)
                .map_err(Failure::io_with("reading", &path))?;
            if line.is_empty() {
                return Ok(Account::Missing);
            }
            read = read.saturating_add(u64::try_from(line.len()).unwrap_or(u64::MAX));
            if read > MAX_PASSWD_LEN {
                return Err(Failure::new(
                    HelperFailure::Io,
                    format!("{} is larger than 8 MiB", path.display()),
                ));
            }
            let text = line.strip_suffix(b"\n").unwrap_or(&line);
            if let Some(account) = entry(text, &user, &mark) {
                return Ok(account);
            }
        }
    })
    .await
}

/// The uids of the users of `apps` that the helper made, and of the system
/// users called `others`, in one pass over the user database. A user that
/// is missing, or has an app's name without the mark, is left out.
pub(crate) async fn uids(
    passwd: &Path,
    apps: Vec<AppName>,
    others: &'static [&'static str],
) -> Result<(BTreeMap<AppName, u32>, BTreeSet<u32>), Failure> {
    let path = passwd.to_owned();
    blocking(move || {
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|file| file.take(MAX_PASSWD_LEN + 1).read_to_end(&mut bytes))
            .map_err(Failure::io_with("reading", &path))?;
        if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_PASSWD_LEN) {
            return Err(Failure::new(
                HelperFailure::Io,
                format!("{} is larger than 8 MiB", path.display()),
            ));
        }
        let wanted: BTreeMap<String, (AppName, String)> = apps
            .into_iter()
            .map(|app| (user_name(&app), (app.clone(), comment(&app))))
            .collect();
        let mut found = BTreeMap::new();
        let mut system = BTreeSet::new();
        for line in bytes.split(|&byte| byte == b'\n') {
            let mut fields = line.split(|&byte| byte == b':');
            let Some(Ok(user)) = fields.next().map(std::str::from_utf8) else {
                continue;
            };
            let _password = fields.next();
            let Some(uid) = id(fields.next()) else {
                continue;
            };
            if others.contains(&user) {
                system.insert(uid);
            }
            let _gid = fields.next();
            if let Some((app, mark)) = wanted.get(user)
                && fields.next() == Some(mark.as_bytes())
            {
                found.insert(app.clone(), uid);
            }
        }
        Ok((found, system))
    })
    .await
}

/// Makes the system user `rk-<app>`, without a home or a login shell, and
/// returns its ids. A user the helper made before counts as done.
pub(crate) async fn create<R: Runner>(system: &System<R>, app: &AppName) -> Result<Ids, Failure> {
    match account(&system.paths.passwd, app).await? {
        Account::Ours(ids) => return Ok(ids),
        Account::Theirs => return Err(not_ours(app)),
        Account::Missing => {}
    }
    let command = SystemCommand::new(
        USERADD,
        [
            "--system".to_owned(),
            "--no-create-home".to_owned(),
            "--home-dir".to_owned(),
            "/nonexistent".to_owned(),
            "--shell".to_owned(),
            "/usr/sbin/nologin".to_owned(),
            "--user-group".to_owned(),
            "--comment".to_owned(),
            comment(app),
            user_name(app),
        ],
    );
    let ran = system.runner.run(&command).await;
    // "The user exists": another request for the same app may have made it
    // meanwhile. Any other failure, such as a useradd killed half-way, stays
    // a failure even if the passwd line is there.
    if let Err(error) = &ran
        && !matches!(error, RunError::Exit(Some(USERADD_EXISTS)))
    {
        return Err(Failure::run("useradd", error));
    }
    match (account(&system.paths.passwd, app).await, ran) {
        (Ok(Account::Ours(ids)), _) => Ok(ids),
        (Ok(Account::Theirs), _) => Err(not_ours(app)),
        (Ok(Account::Missing) | Err(_), Err(error)) => Err(Failure::run("useradd", &error)),
        (Ok(Account::Missing), Ok(())) => Err(Failure::new(
            HelperFailure::CommandFailed,
            format!("useradd left no user {}", user_name(app)),
        )),
        (Err(failure), Ok(())) => Err(failure),
    }
}

/// The ids of `rk-<app>`, if it exists; a user of that name the helper did
/// not make is a failure.
pub(crate) async fn find_ours<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Option<Ids>, Failure> {
    match account(&system.paths.passwd, app).await? {
        Account::Ours(ids) => Ok(Some(ids)),
        Account::Theirs => Err(not_ours(app)),
        Account::Missing => Ok(None),
    }
}

/// Checks that `rk-<app>` exists and is the helper's own, before anything
/// runs as it, and returns its ids.
pub(crate) async fn require_ours<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Ids, Failure> {
    find_ours(system, app).await?.ok_or_else(|| {
        Failure::new(
            HelperFailure::NotRakitra,
            format!("{} does not exist", user_name(app)),
        )
    })
}

/// The failure for a user of the app's name that Rakitra did not make.
fn not_ours(app: &AppName) -> Failure {
    Failure::new(
        HelperFailure::NotRakitra,
        format!("user {} exists without Rakitra's mark", user_name(app)),
    )
}

/// Deletes `rk-<app>` and its group, if the helper made it. A user that is
/// already gone counts as done.
pub(crate) async fn delete<R: Runner>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    match account(&system.paths.passwd, app).await? {
        Account::Missing => return Ok(()),
        Account::Theirs => return Err(not_ours(app)),
        Account::Ours(_) => {}
    }
    let command = SystemCommand::new(USERDEL, [user_name(app)]);
    match system.runner.run(&command).await {
        Ok(()) => Ok(()),
        Err(RunError::Exit(Some(USERDEL_IN_USE))) => Err(Failure::new(
            HelperFailure::InUse,
            format!("user {} still has processes", user_name(app)),
        )),
        Err(error) => Err(Failure::run("userdel", &error)),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_ipc::helper::{HelperRequest, HelperResponse};

    use super::*;
    use crate::system::tests::{Fixture, app, user_line};

    const USERADD_WEB: &str = "/usr/sbin/useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --user-group --comment rakitra app web rk-web";

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    /// Makes the next `useradd` add `line` to the passwd file, as the real
    /// one does.
    fn useradd_adds(fixture: &Fixture, line: String) {
        let passwd = fixture.system.paths.passwd.clone();
        fixture.runner().during_next(USERADD, move || {
            let mut text = std::fs::read_to_string(&passwd).unwrap();
            text.push_str(&line);
            std::fs::write(passwd, text).unwrap();
        });
    }

    #[tokio::test]
    async fn create_runs_useradd_for_a_new_user() {
        let fixture = Fixture::new();
        fixture.passwd("root:x:0:0:root:/root:/bin/bash\n");
        useradd_adds(&fixture, user_line("rakitra app web"));

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), [USERADD_WEB]);
    }

    #[tokio::test]
    async fn create_is_done_when_the_helper_made_the_user_before() {
        let fixture = Fixture::new();
        fixture.passwd(&user_line("rakitra app web"));

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_user_without_the_mark_is_left_alone() {
        for comment in ["", "rakitra app web2", "Rakitra app web", "rakitra app"] {
            let fixture = Fixture::new();
            fixture.passwd(&format!(
                "rk-web:x:1001:1001:{comment}:/home/rk-web:/bin/bash\n"
            ));

            for request in [
                HelperRequest::CreateAppUser { app: app() },
                HelperRequest::DeleteAppUser { app: app() },
            ] {
                let response = fixture.ask(request).await;
                assert_eq!(response, failed(HelperFailure::NotRakitra), "{comment:?}");
            }
            assert_eq!(fixture.ran(), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn only_the_whole_user_name_matches() {
        let fixture = Fixture::new();
        // rk-web2 and a comment field that mentions rk-web are other users.
        fixture.passwd(concat!(
            "rk-web2:x:1:1:rakitra app web:/:/x\n",
            "rk-we:x:1:1:rakitra app web:/:/x\n",
            "other:x:1:1:rk-web:/:/x\n",
        ));
        useradd_adds(&fixture, user_line("rakitra app web"));

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), [USERADD_WEB]);
    }

    #[tokio::test]
    async fn a_user_whose_ids_are_not_plain_numbers_or_root_is_not_ours() {
        for (uid, gid) in [
            ("0", "998"),
            ("998", "0"),
            ("x", "998"),
            ("998", ""),
            ("-1", "998"),
        ] {
            let fixture = Fixture::new();
            fixture.passwd(&format!(
                "rk-web:x:{uid}:{gid}:rakitra app web:/nonexistent:/usr/sbin/nologin\n"
            ));

            let response = fixture
                .ask(HelperRequest::CreateAppUser { app: app() })
                .await;

            assert_eq!(response, failed(HelperFailure::NotRakitra), "{uid}:{gid}");
            assert_eq!(fixture.ran(), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn useradd_that_leaves_no_user_has_failed() {
        let fixture = Fixture::new();
        fixture.passwd("");

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert_eq!(fixture.ran(), [USERADD_WEB]);
    }

    #[tokio::test]
    async fn an_unreadable_passwd_after_a_useradd_that_worked_is_an_io_failure() {
        let fixture = Fixture::new();
        fixture.passwd("");
        let passwd = fixture.system.paths.passwd.clone();
        fixture
            .runner()
            .during_next(USERADD, move || std::fs::remove_file(passwd).unwrap());

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn a_line_of_the_user_name_alone_is_not_ours() {
        let fixture = Fixture::new();
        fixture.passwd("root:x:0:0::/root:/bin/sh\nrk-web\nother:x:5:5::/:/bin/sh\n");

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::NotRakitra));
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_search_stops_at_the_users_line() {
        let fixture = Fixture::new();
        let rest = "x".repeat(usize::try_from(MAX_PASSWD_LEN).unwrap());
        fixture.passwd(&format!("{}{rest}", user_line("rakitra app web")));

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_short_passwd_line_is_not_ours() {
        let fixture = Fixture::new();
        fixture.passwd("rk-web:x:1\n");

        let response = fixture
            .ask(HelperRequest::DeleteAppUser { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::NotRakitra));
    }

    #[tokio::test]
    async fn failures_of_useradd_are_reported() {
        for (code, reason) in [
            (Some(9), HelperFailure::CommandFailed),
            (Some(-1), HelperFailure::CommandFailed),
            (None, HelperFailure::TimedOut),
        ] {
            let fixture = Fixture::new();
            fixture.passwd("");
            fixture.runner().fail_next(USERADD, code);

            let response = fixture
                .ask(HelperRequest::CreateAppUser { app: app() })
                .await;

            assert_eq!(response, failed(reason));
        }
    }

    #[tokio::test]
    async fn useradd_failing_because_the_user_just_appeared_is_judged_again() {
        for (comment, expected) in [
            ("rakitra app web", HelperResponse::Done),
            ("someone", failed(HelperFailure::NotRakitra)),
        ] {
            let fixture = Fixture::new();
            fixture.passwd("");
            fixture.runner().fail_next(USERADD, Some(9));
            // Another request, or someone else, made the user meanwhile.
            useradd_adds(&fixture, user_line(comment));

            let response = fixture
                .ask(HelperRequest::CreateAppUser { app: app() })
                .await;

            assert_eq!(response, expected, "{comment}");
            assert_eq!(fixture.ran(), [USERADD_WEB]);
        }
    }

    #[tokio::test]
    async fn other_useradd_failures_are_not_judged_again() {
        for code in [Some(1), None, Some(-1)] {
            let fixture = Fixture::new();
            fixture.passwd("");
            fixture.runner().fail_next(USERADD, code);
            // useradd wrote the passwd line, then failed or was killed.
            let passwd = fixture.system.paths.passwd.clone();
            fixture.runner().during_next(USERADD, move || {
                std::fs::write(
                    passwd,
                    "rk-web:x:998:998:rakitra app web:/nonexistent:/usr/sbin/nologin\n",
                )
                .unwrap();
            });

            let response = fixture
                .ask(HelperRequest::CreateAppUser { app: app() })
                .await;

            assert_ne!(response, HelperResponse::Done, "{code:?}");
        }
    }

    #[tokio::test]
    async fn an_unreadable_passwd_after_useradd_keeps_the_useradd_failure() {
        let fixture = Fixture::new();
        fixture.passwd("");
        fixture.runner().fail_next(USERADD, Some(USERADD_EXISTS));
        let passwd = fixture.system.paths.passwd.clone();
        fixture
            .runner()
            .during_next(USERADD, move || std::fs::remove_file(passwd).unwrap());

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
    }

    #[tokio::test]
    async fn another_users_comment_need_not_be_utf8() {
        let fixture = Fixture::new();
        let mut passwd = b"jose:x:1000:1000:Jos\xe9:/home/jose:/bin/bash\n".to_vec();
        passwd.extend_from_slice(
            b"rk-web:x:998:998:rakitra app web:/nonexistent:/usr/sbin/nologin\n",
        );
        std::fs::write(&fixture.system.paths.passwd, passwd).unwrap();

        let response = fixture
            .ask(HelperRequest::DeleteAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), ["/usr/sbin/userdel rk-web"]);
    }

    #[tokio::test]
    async fn delete_runs_userdel_for_a_user_the_helper_made() {
        let fixture = Fixture::new();
        fixture.passwd("rk-web:x:998:998:rakitra app web:/nonexistent:/usr/sbin/nologin\n");

        let response = fixture
            .ask(HelperRequest::DeleteAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), ["/usr/sbin/userdel rk-web"]);
    }

    #[tokio::test]
    async fn delete_is_done_when_the_user_is_gone() {
        let fixture = Fixture::new();
        fixture.passwd("root:x:0:0:root:/root:/bin/bash\n");

        let response = fixture
            .ask(HelperRequest::DeleteAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_user_with_processes_is_in_use() {
        for (code, reason) in [
            (Some(USERDEL_IN_USE), HelperFailure::InUse),
            (Some(1), HelperFailure::CommandFailed),
            (None, HelperFailure::TimedOut),
        ] {
            let fixture = Fixture::new();
            fixture.passwd("rk-web:x:998:998:rakitra app web:/nonexistent:/usr/sbin/nologin\n");
            fixture.runner().fail_next(USERDEL, code);

            let response = fixture
                .ask(HelperRequest::DeleteAppUser { app: app() })
                .await;

            assert_eq!(response, failed(reason));
        }
    }

    #[tokio::test]
    async fn an_unreadable_or_huge_passwd_is_an_io_failure() {
        let fixture = Fixture::new();
        // No passwd file at all.
        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;
        assert_eq!(response, failed(HelperFailure::Io));

        let huge = "x".repeat(usize::try_from(MAX_PASSWD_LEN).unwrap() + 1);
        fixture.passwd(&huge);
        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;
        assert_eq!(response, failed(HelperFailure::Io));
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[test]
    fn passwd_is_read_up_to_8_mib() {
        assert_eq!(MAX_PASSWD_LEN, 8_388_608);
    }

    #[tokio::test]
    async fn passwd_of_exactly_the_limit_is_read() {
        let fixture = Fixture::new();
        let line = user_line("rakitra app web");
        let filler = "#".repeat(usize::try_from(MAX_PASSWD_LEN).unwrap() - line.len() - 1);
        fixture.passwd(&format!("{filler}\n{line}"));

        let response = fixture
            .ask(HelperRequest::CreateAppUser { app: app() })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_uids_skip_lines_that_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let passwd = dir.path().join("passwd");
        let mut bytes = b"\xff:x:1:1::\nnoid:x:none:1::\nwww-data:x:33:33::\n".to_vec();
        bytes.extend(b"rk-web:x:997:997:someone else:/:/bin/sh\n");
        std::fs::write(&passwd, bytes).unwrap();

        let (apps, others) = uids(&passwd, vec![app()], &["www-data"]).await.unwrap();

        assert!(apps.is_empty());
        assert_eq!(others.into_iter().collect::<Vec<_>>(), [33]);
    }

    #[tokio::test]
    async fn a_passwd_over_the_limit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let passwd = dir.path().join("passwd");
        let file = std::fs::File::create(&passwd).unwrap();
        file.set_len(MAX_PASSWD_LEN + 1).unwrap();

        assert!(uids(&passwd, vec![app()], &[]).await.is_err());
    }
}
