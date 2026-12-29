//! Keeping the audit log within its retention (ADR 0007): a purge when
//! rakitrad starts and every 24 hours after, each logged. The same turn
//! deletes the sessions that ended (step 2.2) and forgets the webhook
//! deliveries older than 7 days (ADR 0014). Nothing here
//! stops rakitrad: a purge that fails leaves the events in place and runs
//! again at the next turn.

use std::future::Future;
use std::time::Duration;

use rakitra_db::{AuditRetention, Database, DbError};
use tracing::{info, warn};

use crate::now_unix_ms;

/// Time between two purges.
pub(crate) const PERIOD: Duration = Duration::from_hours(24);

/// Waits one [`PERIOD`], then asks for the next purge. This is the `next`
/// rakitrad gives [`keep`].
pub(crate) async fn after_a_period() -> bool {
    tokio::time::sleep(PERIOD).await;
    true
}

/// How far ahead of now the oldest event may be dated before it is worth a
/// warning: more than any clock skew a working server has.
const FUTURE_SLACK_MS: i64 = 24 * 60 * 60 * 1000;

/// Purges each time `next` completes with `true`, until it completes
/// with `false`. The purge at start is [`purge`], which rakitrad runs
/// itself before it says it is ready.
pub(crate) async fn keep<F, Fut>(database: Database, retention: AuditRetention, mut next: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    while next().await {
        purge(&database, retention).await;
    }
}

/// One purge: first the sessions that ended more than
/// [`SESSION_GRACE_MS`] ago, then the webhook deliveries older than 7 days,
/// then audit events past their retention, each logged, followed by a look
/// at the oldest event left.
pub(crate) async fn purge(database: &Database, retention: AuditRetention) {
    match database
        .purge_sessions(crate::session::time(
            now_unix_ms().saturating_sub(SESSION_GRACE_MS),
        ))
        .await
    {
        Ok(0) => {}
        Ok(removed) => info!(removed, "removed sessions that ended"),
        Err(error) => warn!(
            error = chain(&error),
            "removing sessions that ended failed; they wait for the next run"
        ),
    }
    match database.purge_webhook_deliveries().await {
        Ok(0) => {}
        Ok(removed) => info!(removed, "forgot webhook deliveries older than 7 days"),
        Err(error) => warn!(
            error = chain(&error),
            "forgetting old webhook deliveries stopped on an error; batches already done stay done, the rest waits for the next run"
        ),
    }
    match database.purge_audit(retention).await {
        Ok(0) => {}
        Ok(removed) => info!(removed, %retention, "removed audit events past their retention"),
        Err(error) => warn!(
            error = chain(&error),
            "audit retention stopped on an error; batches already done stay done, the rest waits for the next run"
        ),
    }
    match database.audit_events(0, 1).await {
        Ok(oldest) => {
            if let Some(event) = oldest.first()
                && dated_in_future(event.at_unix_ms, now_unix_ms())
            {
                warn!(
                    seq = event.seq,
                    at_unix_ms = event.at_unix_ms,
                    "the oldest audit event is dated in the future; no event can be removed before that date (was the clock ahead?)"
                );
            }
        }
        Err(error) => warn!(
            error = chain(&error),
            "reading the oldest audit event failed"
        ),
    }
}

/// How long after it ended a session is kept. A session that ended can
/// never be used again, so this only keeps the purge at start-up from
/// removing sessions that are still good when the clock ran ahead; such a
/// clock still makes them look ended to requests and sign-ins until it is
/// put right.
const SESSION_GRACE_MS: i64 = 24 * 60 * 60 * 1000;

/// Whether an event at `at_unix_ms` is dated further ahead of `now` than
/// clock skew explains.
fn dated_in_future(at_unix_ms: i64, now: i64) -> bool {
    at_unix_ms > now.saturating_add(FUTURE_SLACK_MS)
}

/// Logs each problem met removing old pre-migration copies
/// ([`Database::backup_problems`]).
pub(crate) fn report_backup_problems(problems: &[DbError]) {
    for problem in problems {
        warn!(
            error = chain(problem),
            "an old pre-migration copy of the database was not removed"
        );
    }
}

/// `error` and its sources, as `a: b: c`.
pub(crate) fn chain(error: &DbError) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Path;

    use rakitra_db::NewAuditEvent;

    use super::*;

    const DAY_MS: i64 = 24 * 60 * 60 * 1000;

    #[tokio::test(start_paused = true)]
    async fn the_next_purge_comes_a_full_day_later_not_sooner() {
        // A day, written out apart from PERIOD so a changed period fails.
        let day = Duration::from_hours(24);
        let start = tokio::time::Instant::now();
        let early = day.checked_sub(Duration::from_millis(1)).unwrap();

        let too_soon = tokio::time::timeout(early, after_a_period()).await;
        let next = after_a_period().await;

        assert!(
            too_soon.is_err(),
            "asked for a purge before a day had passed"
        );
        assert!(next);
        assert_eq!(start.elapsed(), early.checked_add(day).unwrap());
    }

    struct Fixture {
        _parent: tempfile::TempDir,
        database: Database,
    }

    fn fixture() -> Fixture {
        rakitra_testkit::log::init();
        let parent = tempfile::tempdir().unwrap();
        let database = Database::open(&parent.path().join("data")).unwrap();
        Fixture {
            _parent: parent,
            database,
        }
    }

    async fn event_at(database: &Database, at_unix_ms: i64) {
        let event = NewAuditEvent::new("owner", "settings.update", None, "socket").unwrap();
        database.append_audit_at(event, at_unix_ms).await.unwrap();
    }

    /// One turn; asking `next` again after it said stop fails the test.
    async fn once(database: &Database) {
        purge(database, AuditRetention::default()).await;
    }

    fn actions(events: &[rakitra_db::AuditEvent]) -> Vec<&str> {
        events.iter().map(|event| event.action.as_str()).collect()
    }

    #[tokio::test]
    async fn old_events_are_removed_and_the_removal_is_logged() {
        let f = fixture();
        let log = rakitra_testkit::log::capture();
        let now = now_unix_ms();
        event_at(&f.database, now - 400 * DAY_MS).await;
        event_at(&f.database, now - 366 * DAY_MS).await;
        event_at(&f.database, now - 364 * DAY_MS).await;

        once(&f.database).await;

        let events = f.database.audit_events(0, 10).await.unwrap();
        assert_eq!(actions(&events), ["settings.update", "audit.purge"]);
        assert!(
            log.text()
                .contains("removed audit events past their retention removed=2 retention=365 days"),
            "{}",
            log.text()
        );
        assert!(!log.text().contains("WARN"), "{}", log.text());
    }

    #[tokio::test]
    async fn nothing_to_remove_logs_nothing() {
        let f = fixture();
        let log = rakitra_testkit::log::capture();
        event_at(&f.database, now_unix_ms()).await;

        once(&f.database).await;

        assert_eq!(f.database.audit_events(0, 10).await.unwrap().len(), 1);
        assert_eq!(log.text(), "");
    }

    #[tokio::test]
    async fn an_empty_log_has_nothing_to_remove_or_report() {
        let f = fixture();
        let log = rakitra_testkit::log::capture();

        once(&f.database).await;

        assert_eq!(
            f.database.audit_events(0, 10).await.unwrap(),
            Vec::<rakitra_db::AuditEvent>::new()
        );
        assert_eq!(log.text(), "");
    }

    #[tokio::test]
    async fn an_oldest_event_dated_in_the_future_is_reported() {
        let f = fixture();
        let log = rakitra_testkit::log::capture();
        let at = now_unix_ms() + 2 * DAY_MS;
        event_at(&f.database, at).await;

        once(&f.database).await;

        assert!(
            log.text().contains(&format!(
                "the oldest audit event is dated in the future; no event can be removed before that date (was the clock ahead?) seq=1 at_unix_ms={at}"
            )),
            "{}",
            log.text()
        );
    }

    #[tokio::test]
    async fn an_oldest_event_within_a_day_ahead_is_clock_skew_not_a_warning() {
        let f = fixture();
        let log = rakitra_testkit::log::capture();
        event_at(&f.database, now_unix_ms() + DAY_MS - 60_000).await;

        once(&f.database).await;

        assert_eq!(log.text(), "");
    }

    #[tokio::test]
    async fn failures_are_logged_and_each_turn_that_goes_on_purges() {
        let f = fixture();
        let log = rakitra_testkit::log::capture();
        f.database.clone().close().await.unwrap();
        let mut turns = 0;

        keep(f.database.clone(), AuditRetention::default(), || {
            turns += 1;
            assert!(
                turns <= 3,
                "asked for another turn after being told to stop"
            );
            let again = turns < 3;
            async move { again }
        })
        .await;

        assert_eq!(turns, 3);
        let text = log.text();
        assert_eq!(
            text.matches("audit retention stopped on an error; batches already done stay done, the rest waits for the next run error=\"the database writer has stopped\"").count(),
            2,
            "{text}"
        );
        assert_eq!(
            text.matches("reading the oldest audit event failed error=\"the database is closed\"")
                .count(),
            2,
            "{text}"
        );
        assert_eq!(
            text.matches("removing sessions that ended failed; they wait for the next run error=\"the database writer has stopped\"").count(),
            2,
            "{text}"
        );
        assert_eq!(
            text.matches("forgetting old webhook deliveries stopped on an error; batches already done stay done, the rest waits for the next run error=\"the database writer has stopped\"").count(),
            2,
            "{text}"
        );
    }

    #[tokio::test]
    async fn webhook_deliveries_older_than_7_days_are_forgotten_and_counted() {
        use rakitra_core::WebhookProvider;
        use rakitra_db::{Actor, NewApp};

        let f = fixture();
        let actor = Actor::new("owner", "socket").unwrap();
        crate::workloads::register_main(&f.database).await.unwrap();
        let server = f.database.servers().await.unwrap()[0].id;
        let project = f
            .database
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = f
            .database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: server,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = f.database.create_app(&actor, &new).await.unwrap().id;
        let now = now_unix_ms();
        // 7 days written out, a minute either side.
        let week = 7 * DAY_MS;
        for (delivery, at) in [("old", now - week - 60_000), ("young", now - week + 60_000)] {
            f.database
                .record_webhook_delivery_at(
                    app,
                    WebhookProvider::Github,
                    &delivery.parse().unwrap(),
                    at,
                )
                .await
                .unwrap();
        }
        let log = rakitra_testkit::log::capture();

        once(&f.database).await;
        let first = log.text();
        once(&f.database).await;

        assert!(
            first.contains("forgot webhook deliveries older than 7 days removed=1"),
            "{first}"
        );
        assert_eq!(
            log.text().matches("forgot webhook deliveries").count(),
            1,
            "the young delivery is kept: {}",
            log.text()
        );
    }

    #[tokio::test]
    async fn sessions_that_ended_are_removed_and_counted() {
        use rakitra_auth::{PasswordHash, SessionToken};
        use rakitra_db::{Actor, NewSession, Role, SignInProof};

        let f = fixture();
        let log = rakitra_testkit::log::capture();
        let actor = Actor::new("owner", "socket").unwrap();
        let mut users = Vec::new();
        for name in ["ops", "dev"] {
            let name = name.parse().unwrap();
            let hash = PasswordHash::dummy();
            let user = f.database.create_user(&actor, &name, Role::Owner, &hash);
            users.push(user.await.unwrap());
        }
        let now = now_unix_ms();
        // One idle for two days, and another user's that ended within the
        // last day, kept for a clock that ran ahead (a sign-in drops its own
        // user's ended sessions, so they need two users).
        for (user, at) in [(&users[0], now - 2 * DAY_MS), (&users[1], now - DAY_MS)] {
            let session = NewSession {
                token: SessionToken::generate().unwrap().hash(),
                at_unix_ms: at,
                expires_at_unix_ms: at + DAY_MS,
                idle_timeout_ms: crate::session::IDLE_TIMEOUT_MS,
                sudo_until_unix_ms: None,
                user_agent: None,
            };
            f.database
                .sign_in_with(
                    &actor,
                    user.id,
                    &PasswordHash::dummy(),
                    SignInProof::Password,
                    session,
                )
                .await
                .unwrap()
                .unwrap();
        }

        once(&f.database).await;

        assert!(
            log.text().contains("removed sessions that ended removed=1"),
            "{}",
            log.text()
        );
        let then = crate::session::time(now - DAY_MS);
        assert_eq!(
            f.database.sessions(users[1].id, then).await.unwrap().len(),
            1
        );
        assert_eq!(f.database.sessions(users[0].id, then).await.unwrap(), []);
    }

    #[test]
    fn only_more_than_a_day_ahead_counts_as_the_future() {
        let now = 1_000 * DAY_MS;
        assert!(!dated_in_future(now, now));
        assert!(!dated_in_future(now + DAY_MS, now));
        assert!(dated_in_future(now + DAY_MS + 1, now));
        assert!(!dated_in_future(i64::MAX, i64::MAX));
        assert!(dated_in_future(i64::MIN + DAY_MS + 1, i64::MIN));
    }

    #[test]
    fn backup_problems_are_each_logged_with_their_causes() {
        let log = rakitra_testkit::log::capture();
        let parent = tempfile::tempdir().unwrap();
        let missing = parent.path().join("missing").join("data");
        let first = Database::open(&missing).unwrap_err();
        let second = Database::open(Path::new("relative")).unwrap_err();

        report_backup_problems(&[first, second]);
        report_backup_problems(&[]);

        let text = log.text();
        assert_eq!(
            text.matches("an old pre-migration copy of the database was not removed")
                .count(),
            2,
            "{text}"
        );
        assert!(text.contains(": No such file or directory"), "{text}");
    }

    #[test]
    fn a_chain_lists_every_cause() {
        let parent = tempfile::tempdir().unwrap();
        let error = Database::open(&parent.path().join("missing").join("data")).unwrap_err();

        let text = chain(&error);

        assert!(text.starts_with(&error.to_string()), "{text}");
        assert!(
            text.ends_with("No such file or directory (os error 2)"),
            "{text}"
        );
        assert_eq!(
            chain(&Database::open(Path::new("relative")).unwrap_err()),
            Database::open(Path::new("relative"))
                .unwrap_err()
                .to_string()
        );
    }
}
