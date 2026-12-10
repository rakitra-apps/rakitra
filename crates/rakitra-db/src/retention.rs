//! How long `audit_log` keeps its events, and the purge that removes older
//! ones (ADR 0007).
//!
//! Migration 0003's triggers are the floor: no event younger than 90 days
//! can be deleted, and only the oldest event left can go. The purge works
//! inside that floor, in batches, each one transaction with the
//! `audit.purge` event that records it.

use std::fmt;
use std::str::FromStr;

use rakitra_core::AuditEventId;
use rusqlite::{Connection, params};

use crate::database::now_unix_ms;
use crate::{Database, DbError, sql};

/// The most events one purge transaction removes, so other writes can run
/// between batches.
pub(crate) const PURGE_BATCH: u32 = 5000;

/// The most batches one purge runs (5 million events); the rest waits for
/// the next run, so a purge always ends.
pub(crate) const MAX_PURGE_BATCHES: u32 = 1000;

/// Milliseconds in a day.
const DAY_MS: i64 = 86_400_000;

/// How many days `audit_log` keeps an event: 90 to 3650, 365 by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuditRetention(u16);

/// A retention outside 90 to 3650 whole days.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("audit retention must be a whole number of days from 90 to 3650")]
pub struct ParseAuditRetentionError;

impl AuditRetention {
    /// The shortest retention; migration 0003 refuses to delete younger
    /// events whatever this says.
    pub const MIN_DAYS: u16 = 90;
    /// The longest retention.
    pub const MAX_DAYS: u16 = 3650;
    /// The retention when none is given.
    pub const DEFAULT_DAYS: u16 = 365;

    /// The number of days.
    #[must_use]
    pub const fn days(self) -> u16 {
        self.0
    }

    /// The retention in milliseconds.
    fn as_ms(self) -> i64 {
        i64::from(self.0).saturating_mul(DAY_MS)
    }
}

impl Default for AuditRetention {
    fn default() -> Self {
        Self(Self::DEFAULT_DAYS)
    }
}

impl TryFrom<u16> for AuditRetention {
    type Error = ParseAuditRetentionError;

    fn try_from(days: u16) -> Result<Self, Self::Error> {
        if (Self::MIN_DAYS..=Self::MAX_DAYS).contains(&days) {
            Ok(Self(days))
        } else {
            Err(ParseAuditRetentionError)
        }
    }
}

impl FromStr for AuditRetention {
    type Err = ParseAuditRetentionError;

    /// ASCII digits only: no sign, space or unit.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // Empty text passes this and fails to parse.
        if !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ParseAuditRetentionError);
        }
        let days: u16 = text.parse().map_err(|_| ParseAuditRetentionError)?;
        Self::try_from(days)
    }
}

impl fmt::Display for AuditRetention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} days", self.0)
    }
}

impl Database {
    /// Removes the audit events older than `retention`, oldest first, and
    /// returns how many went. Each batch of up to 5000 is one transaction
    /// with an `audit.purge` event (actor `rakitrad`, source `retention`)
    /// whose target names how many and which numbers, such as
    /// `1234 events, seq 1-1234`. Nothing to remove writes nothing.
    ///
    /// Stops at the first event that is still too young, so a clock that
    /// once went back delays removal instead of leaving a hole. Age is
    /// measured with the database's clock, the one migration 0003's
    /// 90-day floor uses. One call runs at most 1000 batches; the rest
    /// waits for the next call.
    ///
    /// # Errors
    ///
    /// The errors of writing. Batches already done stay done.
    pub async fn purge_audit(&self, retention: AuditRetention) -> Result<u64, DbError> {
        let (removed, _) = self
            .purge_audit_in(retention, PURGE_BATCH, MAX_PURGE_BATCHES)
            .await?;
        Ok(removed)
    }

    /// [`Database::purge_audit`] with batches of `batch` (0 counts as 1),
    /// at most `max_batches` of them. Returns the events removed and the
    /// batches run, the last one included even when it removed nothing.
    pub(crate) async fn purge_audit_in(
        &self,
        retention: AuditRetention,
        batch: u32,
        max_batches: u32,
    ) -> Result<(u64, u32), DbError> {
        let batch = batch.max(1);
        let mut total: u64 = 0;
        let mut batches: u32 = 0;
        while batches < max_batches {
            let removed = self
                .write(move |conn| purge_batch(conn, retention, batch))
                .await?;
            batches = batches.saturating_add(1);
            total = total.saturating_add(removed);
            if removed < u64::from(batch) {
                break;
            }
        }
        Ok((total, batches))
    }
}

/// One purge transaction: up to `batch` of the oldest events older than
/// `retention`, and the event that records it.
fn purge_batch(
    conn: &mut Connection,
    retention: AuditRetention,
    batch: u32,
) -> Result<u64, DbError> {
    let now = now_unix_ms();
    let tx = conn.transaction()?;
    let (count, first, last): (i64, Option<i64>, Option<i64>) = tx.query_row(
        sql::AUDIT_PURGE_RANGE,
        params![retention.as_ms(), batch],
        |row| row.try_into(),
    )?;
    let (Some(first), Some(last)) = (first, last) else {
        // Nothing old enough: the transaction only read.
        return Ok(0);
    };
    tx.execute(sql::AUDIT_PURGE, [first, last])?;
    let noun = if count == 1 { "event" } else { "events" };
    let target = format!("{count} {noun}, seq {first}-{last}");
    tx.execute(
        sql::APPEND_AUDIT,
        params![
            AuditEventId::generate().to_string(),
            now,
            "rakitrad",
            "audit.purge",
            target,
            "retention"
        ],
    )?;
    tx.commit()?;
    Ok(count.unsigned_abs())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rusqlite::Connection;

    use super::*;
    use crate::{AuditEvent, MAX_AUDIT_PAGE, connection, files, migrate};

    const INSERT: &str = "INSERT INTO audit_log (id, at, actor, action, target, source) \
         VALUES (?1, ?2, 'owner', 'settings.update', NULL, 'socket')";

    fn days_ago(days: i64) -> i64 {
        now_unix_ms()
            .checked_sub(days.checked_mul(DAY_MS).unwrap())
            .unwrap()
    }

    fn insert(conn: &Connection, at: i64) {
        conn.execute(INSERT, params![AuditEventId::generate().to_string(), at])
            .unwrap();
    }

    fn seqs(conn: &Connection) -> Vec<i64> {
        conn.prepare("SELECT seq FROM audit_log ORDER BY seq")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// A migrated writer connection.
    fn migrated() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = files::prepare(&dir.path().join("data"), files::own_uid().unwrap())
            .unwrap()
            .database;
        let mut conn = connection::open_writer(&path).unwrap();
        migrate::run(&mut conn, migrate::MIGRATIONS, |_, _| Ok(())).unwrap();
        (dir, conn)
    }

    fn refusal(conn: &Connection, sql: &str) -> String {
        conn.execute(sql, []).unwrap_err().to_string()
    }

    struct Fixture {
        _parent: tempfile::TempDir,
        db: Database,
    }

    fn fixture() -> Fixture {
        let parent = tempfile::tempdir().unwrap();
        let db = Database::open(&parent.path().join("data")).unwrap();
        Fixture {
            _parent: parent,
            db,
        }
    }

    async fn events_at(db: &Database, ats: &[i64]) {
        let ats = ats.to_vec();
        db.write(move |conn| {
            for at in ats {
                insert(conn, at);
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    async fn events(db: &Database) -> Vec<AuditEvent> {
        db.audit_events(0, MAX_AUDIT_PAGE).await.unwrap()
    }

    fn purges(events: &[AuditEvent]) -> Vec<&str> {
        events
            .iter()
            .filter(|event| event.action == "audit.purge")
            .map(|event| {
                assert_eq!(event.actor, "rakitrad");
                assert_eq!(event.source, "retention");
                event.target.as_deref().unwrap()
            })
            .collect()
    }

    fn days(n: u16) -> AuditRetention {
        AuditRetention::try_from(n).unwrap()
    }

    #[test]
    fn retention_is_90_to_3650_days_and_365_by_default() {
        assert_eq!(AuditRetention::default().days(), 365);
        for n in [90, 91, 365, 3649, 3650] {
            assert_eq!(days(n).days(), n);
        }
        for n in [0, 1, 89, 3651, u16::MAX] {
            assert_eq!(
                AuditRetention::try_from(n),
                Err(ParseAuditRetentionError),
                "{n}"
            );
        }
        assert_eq!(days(365).to_string(), "365 days");
        assert_eq!(
            ParseAuditRetentionError.to_string(),
            "audit retention must be a whole number of days from 90 to 3650"
        );
    }

    #[test]
    fn retention_parses_from_plain_digits_only() {
        for (text, n) in [("90", 90), ("365", 365), ("0365", 365), ("3650", 3650)] {
            assert_eq!(text.parse::<AuditRetention>().unwrap().days(), n, "{text}");
        }
        for text in [
            "",
            "89",
            "3651",
            "+90",
            "-90",
            " 90",
            "90 ",
            "90d",
            "1e3",
            "365.0",
            "٣٦٥",
            "３６５",
            "65536",
            "99999999999999999999",
        ] {
            assert_eq!(
                text.parse::<AuditRetention>(),
                Err(ParseAuditRetentionError),
                "{text:?}"
            );
        }
    }

    #[test]
    fn retention_is_counted_in_whole_days() {
        assert_eq!(days(90).as_ms(), 90 * DAY_MS);
        assert_eq!(days(3650).as_ms(), 315_360_000_000);
    }

    #[test]
    fn the_database_lets_old_events_go_only_from_the_start() {
        let (_dir, conn) = migrated();
        for at in [
            days_ago(400),
            days_ago(300),
            days_ago(200),
            days_ago(100),
            now_unix_ms(),
        ] {
            insert(&conn, at);
        }

        assert!(refusal(&conn, "DELETE FROM audit_log WHERE seq = 2").contains("oldest event"));
        assert!(refusal(&conn, "DELETE FROM audit_log WHERE seq >= 2").contains("oldest event"));
        assert!(refusal(&conn, "DELETE FROM audit_log").contains("at least 90 days"));
        assert_eq!(seqs(&conn), [1, 2, 3, 4, 5]);

        assert_eq!(
            conn.execute("DELETE FROM audit_log WHERE seq <= 2", [])
                .unwrap(),
            2
        );
        assert_eq!(
            conn.execute("DELETE FROM audit_log WHERE seq = 3", [])
                .unwrap(),
            1
        );
        assert_eq!(
            conn.execute("DELETE FROM audit_log WHERE at < ?1", [days_ago(90)])
                .unwrap(),
            1
        );
        assert!(refusal(&conn, "DELETE FROM audit_log WHERE seq = 5").contains("at least 90 days"));
        assert_eq!(seqs(&conn), [5]);
    }

    #[test]
    fn the_90_day_floor_holds_to_the_minute() {
        let (_dir, conn) = migrated();
        let minute = 60_000;
        insert(&conn, days_ago(90) + minute);

        assert!(refusal(&conn, "DELETE FROM audit_log").contains("at least 90 days"));

        insert(&conn, days_ago(90) - minute);
        // The young one is first, so the old one behind it waits too.
        assert!(refusal(&conn, "DELETE FROM audit_log WHERE seq = 2").contains("oldest event"));

        let (_other, conn) = migrated();
        insert(&conn, days_ago(90) - minute);
        assert_eq!(conn.execute("DELETE FROM audit_log", []).unwrap(), 1);
    }

    #[test]
    fn an_old_event_cannot_be_replaced_by_a_forged_one() {
        let (_dir, conn) = migrated();
        insert(&conn, days_ago(400));
        let id: String = conn
            .query_row("SELECT id FROM audit_log", [], |row| row.get(0))
            .unwrap();
        let forged = AuditEventId::generate().to_string();

        for (sql, values) in [
            (
                "INSERT OR REPLACE INTO audit_log (seq, id, at, actor, action, source) \
                 VALUES (1, ?1, 0, 'forged', 'x', 'x')",
                forged.clone(),
            ),
            (
                "REPLACE INTO audit_log (id, at, actor, action, source) \
                 VALUES (?1, 0, 'forged', 'x', 'x')",
                id.clone(),
            ),
            (
                "INSERT INTO audit_log (seq, id, at, actor, action, source) \
                 VALUES (1, ?1, 0, 'forged', 'x', 'x') ON CONFLICT DO NOTHING",
                forged.clone(),
            ),
        ] {
            let error = conn.execute(sql, [&values]).unwrap_err().to_string();
            assert!(error.contains("append-only"), "{sql}: {error}");
        }

        let (seq, kept, actor): (i64, String, String) = conn
            .query_row("SELECT seq, id, actor FROM audit_log", [], |row| {
                row.try_into()
            })
            .unwrap();
        assert_eq!((seq, kept, actor), (1, id, "owner".to_owned()));
        assert!(refusal(&conn, "UPDATE audit_log SET actor = 'forged'").contains("append-only"));
    }

    #[test]
    fn new_events_still_go_in() {
        let (_dir, conn) = migrated();
        insert(&conn, now_unix_ms());
        insert(&conn, now_unix_ms());
        conn.execute("DELETE FROM audit_log WHERE 0", []).unwrap();

        assert_eq!(seqs(&conn), [1, 2]);
    }

    #[tokio::test]
    async fn a_purge_removes_the_old_events_and_records_how_many() {
        let f = fixture();
        events_at(
            &f.db,
            &[
                days_ago(500),
                days_ago(400),
                days_ago(366),
                days_ago(100),
                days_ago(1),
            ],
        )
        .await;

        assert_eq!(
            f.db.purge_audit(AuditRetention::default()).await.unwrap(),
            3
        );

        let after = events(&f.db).await;
        let seqs: Vec<i64> = after.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, [4, 5, 6]);
        assert_eq!(purges(&after), ["3 events, seq 1-3"]);
        let recorded = after.last().unwrap();
        assert!(recorded.at_unix_ms >= days_ago(0) - 60_000);

        assert_eq!(f.db.purge_audit(days(90)).await.unwrap(), 1);
        assert_eq!(
            purges(&events(&f.db).await),
            ["3 events, seq 1-3", "1 event, seq 4-4"]
        );
    }

    #[tokio::test]
    async fn nothing_to_purge_writes_nothing() {
        let f = fixture();
        assert_eq!(f.db.purge_audit(days(90)).await.unwrap(), 0);
        events_at(&f.db, &[days_ago(89), days_ago(0)]).await;

        assert_eq!(f.db.purge_audit(days(90)).await.unwrap(), 0);

        assert_eq!(events(&f.db).await.len(), 2);
    }

    #[tokio::test]
    async fn a_purge_stops_at_the_first_young_event() {
        let f = fixture();
        // The clock went back after event 2: event 3 looks old, but
        // removing it would leave a hole.
        events_at(&f.db, &[days_ago(400), days_ago(10), days_ago(400)]).await;

        assert_eq!(f.db.purge_audit(days(90)).await.unwrap(), 1);

        let after = events(&f.db).await;
        let seqs: Vec<i64> = after.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, [2, 3, 4]);
    }

    #[tokio::test]
    async fn a_purge_runs_in_batches_each_with_its_own_event() {
        let f = fixture();
        events_at(&f.db, &[days_ago(400); 7]).await;

        assert_eq!(f.db.purge_audit_in(days(90), 3, 10).await.unwrap(), (7, 3));

        assert_eq!(
            purges(&events(&f.db).await),
            ["3 events, seq 1-3", "3 events, seq 4-6", "1 event, seq 7-7"]
        );
    }

    #[tokio::test]
    async fn a_batch_of_zero_counts_as_one() {
        let f = fixture();
        events_at(&f.db, &[days_ago(400), days_ago(400)]).await;

        assert_eq!(f.db.purge_audit_in(days(90), 0, 10).await.unwrap(), (2, 3));

        assert_eq!(
            purges(&events(&f.db).await),
            ["1 event, seq 1-1", "1 event, seq 2-2"]
        );
    }

    #[tokio::test]
    async fn a_young_event_inside_the_batch_ends_it_there() {
        let f = fixture();
        events_at(
            &f.db,
            &[
                days_ago(400),
                days_ago(400),
                days_ago(10),
                days_ago(400),
                days_ago(400),
            ],
        )
        .await;

        assert_eq!(f.db.purge_audit_in(days(90), 4, 10).await.unwrap(), (2, 1));

        let seqs: Vec<i64> = events(&f.db).await.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, [3, 4, 5, 6]);
    }

    #[tokio::test]
    async fn a_last_full_batch_is_followed_by_an_empty_one() {
        let f = fixture();
        events_at(&f.db, &[days_ago(400); 6]).await;

        assert_eq!(f.db.purge_audit_in(days(90), 3, 10).await.unwrap(), (6, 3));

        assert_eq!(
            purges(&events(&f.db).await),
            ["3 events, seq 1-3", "3 events, seq 4-6"]
        );
    }

    #[tokio::test]
    async fn a_purge_ends_after_its_last_allowed_batch() {
        let f = fixture();
        events_at(&f.db, &[days_ago(400); 7]).await;

        assert_eq!(f.db.purge_audit_in(days(90), 3, 0).await.unwrap(), (0, 0));
        assert_eq!(f.db.purge_audit_in(days(90), 3, 2).await.unwrap(), (6, 2));
        assert_eq!(f.db.purge_audit_in(days(90), 3, 2).await.unwrap(), (1, 1));

        assert_eq!(
            purges(&events(&f.db).await),
            ["3 events, seq 1-3", "3 events, seq 4-6", "1 event, seq 7-7"]
        );
    }

    #[tokio::test]
    async fn an_empty_purge_is_one_batch() {
        let f = fixture();
        events_at(&f.db, &[days_ago(10)]).await;

        assert_eq!(f.db.purge_audit_in(days(90), 3, 10).await.unwrap(), (0, 1));
    }

    #[tokio::test]
    async fn the_default_batch_is_5000() {
        let f = fixture();
        events_at(&f.db, &vec![days_ago(400); 5001]).await;

        assert_eq!(f.db.purge_audit(days(90)).await.unwrap(), 5001);

        assert_eq!(
            purges(&events(&f.db).await),
            ["5000 events, seq 1-5000", "1 event, seq 5001-5001"]
        );
    }

    #[tokio::test]
    async fn a_purge_whose_event_cannot_be_written_removes_nothing() {
        let f = fixture();
        events_at(&f.db, &[days_ago(400), days_ago(400)]).await;
        f.db.write(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER refuse BEFORE INSERT ON main.audit_log \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let error = f.db.purge_audit(days(90)).await.unwrap_err();

        assert!(matches!(error, DbError::Sqlite(_)), "{error:?}");
        assert_eq!(events(&f.db).await.len(), 2);
    }

    #[tokio::test]
    async fn a_purge_the_database_refuses_removes_nothing() {
        let f = fixture();
        events_at(&f.db, &[days_ago(400), days_ago(400)]).await;
        f.db.write(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER refuse BEFORE DELETE ON main.audit_log \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let error = f.db.purge_audit(days(90)).await.unwrap_err();

        assert!(matches!(error, DbError::Sqlite(_)), "{error:?}");
        assert_eq!(events(&f.db).await.len(), 2);
    }
}
