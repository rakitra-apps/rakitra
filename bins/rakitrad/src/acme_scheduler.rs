//! The renewal scheduler (ADR 0019): finds the domains that need a
//! certificate, orders one at a time within the cap on new orders, stores
//! what comes back, and books what fails with the backoff of the ADR.
//!
//! What talks to the CA is behind [`Orderer`], so the scheduling is tested
//! without one.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rakitra_core::{CertificateId, DomainId, Hostname};
use rakitra_crypto::Keyring;
use rakitra_db::{Actor, Database, DbError, MAX_ATTEMPT_FAILURES, NewCertificate};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::acme::{Failure, IssueError, Issued};
use crate::proxy_routes::RoutesChanged;

/// How long before its end a certificate is renewed: 30 days.
pub(crate) const RENEW_BEFORE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// The most orders started in [`CAP_WINDOW_MS`], across the whole server.
pub(crate) const ORDER_CAP: u32 = 200;

/// The window of [`ORDER_CAP`]: 3 hours.
pub(crate) const CAP_WINDOW_MS: i64 = 3 * 60 * 60 * 1000;

/// How often the scheduler looks again when nothing wakes it.
pub(crate) const PERIOD: Duration = Duration::from_secs(300);

/// How many candidates one query asks for.
const BATCH: u32 = 16;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// The first wait and the longest wait after a failure of this kind.
const fn backoff(failure: Failure) -> (Duration, Duration) {
    let (first, longest) = match failure {
        // A CA that is down, or an account to make again, says nothing about
        // the name: look again soon.
        Failure::Unreachable | Failure::AccountGone => (5 * MINUTE, HOUR),
        Failure::Rejected => (HOUR, DAY),
        // `instant-acme` drops `Retry-After`, so the base wait stands in.
        Failure::RateLimited => (HOUR, 7 * DAY),
    };
    (Duration::from_secs(first), Duration::from_secs(longest))
}

/// How long to wait after the `failures`-th failure in a row (at least 1).
pub(crate) fn wait_after(failure: Failure, failures: u32) -> Duration {
    let (first, longest) = backoff(failure);
    // 2^20 times the first wait is past every cap, and keeps the shift small.
    let doublings = failures.saturating_sub(1).min(20);
    first.saturating_mul(1 << doublings).min(longest)
}

/// The time now, in Unix milliseconds.
pub(crate) fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// What asks the CA for one certificate.
pub(crate) trait Orderer: Sync {
    /// Orders a certificate for `host`, or for `*.host` with `wildcard`.
    fn order(
        &self,
        host: &Hostname,
        wildcard: bool,
    ) -> impl Future<Output = Result<Issued, IssueError>> + Send;

    /// Whether wildcards can be ordered: they need DNS-01 (ADR 0042).
    fn wildcards(&self) -> impl Future<Output = bool> + Send {
        async { false }
    }
}

/// Orders and renews the certificates of the domains.
pub(crate) struct Scheduler<O> {
    pub(crate) database: Database,
    pub(crate) keyring: Arc<Keyring>,
    pub(crate) orderer: O,
    pub(crate) routes: RoutesChanged,
    /// The time, in Unix milliseconds.
    pub(crate) clock: fn() -> i64,
}

impl<O: Orderer> Scheduler<O> {
    /// Looks for work now, and again when `changed` fires or `period` has
    /// passed. It only ends when cancelled.
    pub(crate) async fn run(self, mut changed: watch::Receiver<u64>, period: Duration) {
        loop {
            self.round().await;
            // A closed channel ends the early wake-up, not the pause.
            let closed = tokio::time::timeout(period, changed.changed())
                .await
                .is_ok_and(|woken| woken.is_err());
            tokio::time::sleep(period.saturating_mul(u32::from(closed))).await;
        }
    }

    /// Orders for every domain that needs it, until none is left or the cap
    /// on new orders is reached. A database error ends the round.
    pub(crate) async fn round(&self) {
        if let Err(error) = self.orders().await {
            warn!(%error, "the certificate scheduler could not go on");
        }
    }

    async fn orders(&self) -> Result<(), DbError> {
        // A domain is ordered once per round, whatever came of it: a
        // certificate that is already due again, or a failure that could not
        // be booked, must not make a loop of orders.
        let mut done = HashSet::new();
        loop {
            let now = (self.clock)();
            let used = self
                .database
                .acme_orders_since(now.saturating_sub(CAP_WINDOW_MS))
                .await?;
            let room = ORDER_CAP.saturating_sub(used);
            if room == 0 {
                info!(
                    cap = ORDER_CAP,
                    "the cap on new certificate orders is reached; the rest wait"
                );
                return Ok(());
            }
            let wildcards = self.orderer.wildcards().await;
            let list = self
                .database
                .acme_candidates(now, RENEW_BEFORE_MS, room.min(BATCH), wildcards)
                .await?;
            let fresh: Vec<_> = list
                .into_iter()
                .filter(|candidate| done.insert(candidate.domain_id))
                .collect();
            if fresh.is_empty() {
                return Ok(());
            }
            for candidate in fresh {
                // A wildcard is listed only when the orderer can do DNS-01.
                self.order(
                    candidate.domain_id,
                    candidate.host.hostname(),
                    candidate.host.is_wildcard(),
                )
                .await;
            }
        }
    }

    async fn order(&self, domain: DomainId, host: &Hostname, wildcard: bool) {
        let outcome = match self.orderer.order(host, wildcard).await {
            Ok(issued) => self
                .store(domain, issued)
                .await
                .map_err(|error| IssueError {
                    failure: Failure::Rejected,
                    weight: 1,
                    detail: format!("storing the certificate failed: {error}"),
                }),
            Err(error) => Err(error),
        };
        // A CA that could not be reached has not seen an order, so it does
        // not use up the cap.
        let reached = outcome
            .as_ref()
            .err()
            .is_none_or(|error| error.failure != Failure::Unreachable);
        if reached {
            let noted = (self.clock)();
            if let Err(error) = self.database.record_acme_order(noted, CAP_WINDOW_MS).await {
                warn!(%error, "an order could not be noted for the cap");
            }
        }
        match outcome {
            Ok(()) => info!(%host, "certificate stored"),
            Err(error) => {
                if let Err(error) = self.book(domain, host, &error).await {
                    warn!(%host, %error, "a failed order could not be booked");
                }
            }
        }
    }

    /// Stores the certificate, which also ends the failures booked for the
    /// domain, and tells the proxy.
    async fn store(&self, domain: DomainId, issued: Issued) -> Result<(), DbError> {
        let new = NewCertificate {
            id: CertificateId::generate(),
            chain: issued.chain,
            key: issued.key,
            not_before_unix_ms: issued.not_before_unix_ms,
            not_after_unix_ms: issued.not_after_unix_ms,
        };
        let actor = Actor::new("rakitrad", "acme")?;
        self.database
            .set_certificate(&actor, &self.keyring, domain, &new)
            .await?;
        self.routes.notify();
        Ok(())
    }

    /// Records a failure and when the next order for the domain may start.
    async fn book(
        &self,
        domain: DomainId,
        host: &Hostname,
        error: &IssueError,
    ) -> Result<(), DbError> {
        let before = self
            .database
            .certificate_attempt(domain)
            .await?
            .map_or(0, |attempt| attempt.failures);
        let failures = before
            .saturating_add(error.weight.max(1))
            .min(MAX_ATTEMPT_FAILURES);
        let wait = wait_after(error.failure, failures);
        let next =
            (self.clock)().saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX));
        self.database
            .record_certificate_failure(domain, failures, next, &error.detail)
            .await?;
        warn!(%host, failures, wait_secs = wait.as_secs(), failure = ?error.failure, "certificate order failed");
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use rakitra_core::{CertificateId, DomainHost};
    use rakitra_crypto::{KeyId, MasterKey};
    use rakitra_db::{NewApp, ServerRole};
    use tokio::sync::Notify;
    use zeroize::Zeroizing;

    use super::*;

    const START: i64 = 1_800_000_000_000;
    const MIN_MS: i64 = 60_000;
    const HOUR_MS: i64 = 60 * MIN_MS;
    const DAY_MS: i64 = 24 * HOUR_MS;

    thread_local! {
        static NOW: Cell<i64> = const { Cell::new(START) };
    }

    thread_local! {
        static LOOKS: Cell<u32> = const { Cell::new(0) };
    }

    fn clock() -> i64 {
        LOOKS.with(|looks| looks.set(looks.get().saturating_add(1)));
        NOW.with(Cell::get)
    }

    fn looks() -> u32 {
        LOOKS.with(Cell::get)
    }

    fn set_now(at: i64) {
        NOW.with(|now| now.set(at));
    }

    fn owner() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    fn ring() -> Arc<Keyring> {
        let id = KeyId::new(1).unwrap();
        Arc::new(Keyring::new([MasterKey::from_bytes(id, &[1; 32]).unwrap()]).unwrap())
    }

    fn issued(until: i64) -> Issued {
        Issued {
            chain: format!("new {until}"),
            key: Zeroizing::new("key".to_owned()),
            not_before_unix_ms: START,
            not_after_unix_ms: until,
        }
    }

    fn failure(kind: Failure, weight: u32) -> IssueError {
        IssueError {
            failure: kind,
            weight,
            detail: "the CA said no".to_owned(),
        }
    }

    /// Answers the orders from a script, and notes which hosts were asked.
    #[derive(Default)]
    struct Script {
        answers: Mutex<VecDeque<Result<Issued, IssueError>>>,
        asked: Mutex<Vec<String>>,
        ordered: Notify,
        wildcards: std::sync::atomic::AtomicBool,
    }

    impl Script {
        fn then(&self, answer: Result<Issued, IssueError>) {
            self.answers.lock().unwrap().push_back(answer);
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Orderer for Arc<Script> {
        fn wildcards(&self) -> impl Future<Output = bool> + Send {
            let on = self.wildcards.load(std::sync::atomic::Ordering::SeqCst);
            async move { on }
        }

        fn order(
            &self,
            host: &Hostname,
            wildcard: bool,
        ) -> impl Future<Output = Result<Issued, IssueError>> + Send {
            let name = if wildcard {
                format!("*.{host}")
            } else {
                host.to_string()
            };
            self.asked.lock().unwrap().push(name);
            let answer = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(failure(Failure::Unreachable, 1)));
            self.ordered.notify_one();
            std::future::ready(answer)
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        scheduler: Scheduler<Arc<Script>>,
        script: Arc<Script>,
        app: rakitra_core::AppId,
    }

    async fn fixture() -> Fixture {
        rakitra_testkit::log::init();
        set_now(START);
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let actor = owner();
        let server = database
            .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
            .await
            .unwrap();
        let project = database
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: server.id,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = database.create_app(&actor, &new).await.unwrap().id;
        let script = Arc::new(Script::default());
        Fixture {
            _dir: dir,
            scheduler: Scheduler {
                database,
                keyring: ring(),
                orderer: Arc::clone(&script),
                routes: RoutesChanged::default(),
                clock,
            },
            script,
            app,
        }
    }

    impl Fixture {
        async fn domain(&self, host: &str) -> DomainId {
            let host: DomainHost = host.parse().unwrap();
            self.scheduler
                .database
                .add_domain(&owner(), self.app, &host)
                .await
                .unwrap()
                .id
        }

        async fn certify(&self, domain: DomainId, until: i64) {
            let new = NewCertificate {
                id: CertificateId::generate(),
                chain: format!("old {until}"),
                key: Zeroizing::new("old key".to_owned()),
                not_before_unix_ms: START - DAY_MS,
                not_after_unix_ms: until,
            };
            self.scheduler
                .database
                .set_certificate(&owner(), &self.scheduler.keyring, domain, &new)
                .await
                .unwrap();
        }

        async fn attempt(&self, domain: DomainId) -> Option<rakitra_db::CertificateAttempt> {
            self.scheduler
                .database
                .certificate_attempt(domain)
                .await
                .unwrap()
        }

        /// The chain served for `host`, if it has a certificate.
        async fn served(&self, host: &str) -> Option<String> {
            let db = &self.scheduler.database;
            let all = db.certificates().await.unwrap();
            let found = all
                .iter()
                .find(|c| c.host.hostname().as_str() == host && !c.host.is_wildcard())?;
            let key = db
                .certificate_key(&self.scheduler.keyring, found)
                .await
                .unwrap();
            key.map(|stored| stored.chain)
        }

        async fn orders(&self) -> u32 {
            self.scheduler.database.acme_orders_since(0).await.unwrap()
        }
    }

    // --- The backoff ----------------------------------------------------------

    fn secs(failure: Failure, failures: u32) -> u64 {
        wait_after(failure, failures).as_secs()
    }

    #[test]
    fn an_unreachable_ca_is_tried_again_in_5_minutes_doubling_up_to_an_hour() {
        let waits: Vec<u64> = (1..=6).map(|n| secs(Failure::Unreachable, n)).collect();
        assert_eq!(waits, [300, 600, 1200, 2400, 3600, 3600]);
    }

    #[test]
    fn a_rejection_waits_an_hour_doubling_up_to_a_day() {
        let waits: Vec<u64> = (1..=7).map(|n| secs(Failure::Rejected, n)).collect();
        assert_eq!(waits, [3600, 7200, 14_400, 28_800, 57_600, 86_400, 86_400]);
    }

    #[test]
    fn a_rate_limit_waits_an_hour_doubling_up_to_seven_days() {
        assert_eq!(secs(Failure::RateLimited, 1), 3600);
        assert_eq!(secs(Failure::RateLimited, 2), 7200);
        assert_eq!(secs(Failure::RateLimited, 8), 460_800);
        assert_eq!(secs(Failure::RateLimited, 9), 7 * 86_400);
        assert_eq!(secs(Failure::RateLimited, 10), 7 * 86_400);
    }

    #[test]
    fn a_gone_account_waits_like_an_unreachable_ca() {
        assert_eq!(secs(Failure::AccountGone, 1), 300);
    }

    #[test]
    fn the_wait_never_overflows() {
        for failures in [0, 1, 21, 1_000_000, u32::MAX] {
            let wait = wait_after(Failure::RateLimited, failures);
            assert!(wait >= Duration::from_secs(HOUR));
            assert!(wait <= Duration::from_secs(7 * DAY));
        }
    }

    #[test]
    fn the_windows_are_3_hours_and_30_days() {
        assert_eq!(CAP_WINDOW_MS, 10_800_000);
        assert_eq!(RENEW_BEFORE_MS, 2_592_000_000);
    }

    #[test]
    fn the_clock_tells_a_recent_time() {
        // After 2026-01-01 and, with room to spare, before 2100.
        assert!((1_767_225_600_000..4_102_444_800_000).contains(&now_unix_ms()));
    }

    // --- A round --------------------------------------------------------------

    #[tokio::test]
    async fn a_domain_without_a_certificate_gets_one_and_the_proxy_is_told() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.script.then(Ok(issued(START + 90 * DAY_MS)));
        let mut changed = f.scheduler.routes.subscribe();
        changed.mark_unchanged();

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), ["shop.test"]);
        assert_eq!(
            f.served("shop.test").await,
            Some(format!("new {}", START + 90 * DAY_MS))
        );
        assert!(f.attempt(domain).await.is_none());
        assert!(
            changed.has_changed().unwrap(),
            "the route table is sent again"
        );
        assert_eq!(f.orders().await, 1);
    }

    #[tokio::test]
    async fn a_wildcard_is_never_ordered() {
        let f = fixture().await;
        f.domain("*.shop.test").await;

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), Vec::<String>::new());
        assert_eq!(f.orders().await, 0);
    }

    #[tokio::test]
    async fn a_wildcard_is_ordered_once_the_orderer_can_answer_dns_01() {
        let f = fixture().await;
        f.domain("*.shop.test").await;
        f.script
            .wildcards
            .store(true, std::sync::atomic::Ordering::SeqCst);
        f.script.then(Ok(issued(START + 90 * DAY_MS)));

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), ["*.shop.test"]);
        assert_eq!(f.orders().await, 1);
    }

    #[tokio::test]
    async fn a_certificate_is_renewed_within_30_days_of_its_end_and_not_before() {
        let f = fixture().await;
        let early = f.domain("early.test").await;
        let late = f.domain("late.test").await;
        f.certify(early, START + 31 * DAY_MS).await;
        f.certify(late, START + 29 * DAY_MS).await;
        f.script.then(Ok(issued(START + 90 * DAY_MS)));

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), ["late.test"]);
        assert_eq!(
            f.served("late.test").await,
            Some(format!("new {}", START + 90 * DAY_MS))
        );
        assert_eq!(
            f.served("early.test").await,
            Some(format!("old {}", START + 31 * DAY_MS))
        );
    }

    #[tokio::test]
    async fn an_unreachable_ca_is_booked_and_the_domain_waits() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.script.then(Err(failure(Failure::Unreachable, 1)));

        f.scheduler.round().await;

        let attempt = f.attempt(domain).await.unwrap();
        assert_eq!(attempt.failures, 1);
        assert_eq!(attempt.next_attempt_unix_ms, START + 5 * MIN_MS);
        assert_eq!(attempt.last_error, "the CA said no");
        assert_eq!(f.script.asked().len(), 1, "no second try in the same round");
        assert!(f.served("shop.test").await.is_none());
    }

    #[tokio::test]
    async fn a_domain_is_ordered_again_when_its_wait_is_over_and_failures_add_up() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.script.then(Err(failure(Failure::Unreachable, 1)));
        f.script.then(Err(failure(Failure::Unreachable, 1)));
        f.scheduler.round().await;

        set_now(START + 5 * MIN_MS - 1);
        f.scheduler.round().await;
        assert_eq!(f.script.asked().len(), 1, "still waiting");

        set_now(START + 5 * MIN_MS);
        f.scheduler.round().await;
        assert_eq!(f.script.asked().len(), 2);
        let attempt = f.attempt(domain).await.unwrap();
        assert_eq!(attempt.failures, 2);
        assert_eq!(attempt.next_attempt_unix_ms, START + 15 * MIN_MS);
    }

    #[tokio::test]
    async fn two_failed_validations_count_twice() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.script.then(Err(failure(Failure::Rejected, 2)));

        f.scheduler.round().await;

        let attempt = f.attempt(domain).await.unwrap();
        assert_eq!(attempt.failures, 2);
        assert_eq!(attempt.next_attempt_unix_ms, START + 2 * HOUR_MS);
    }

    #[tokio::test]
    async fn a_weight_of_zero_still_counts_once() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.script.then(Err(failure(Failure::Unreachable, 0)));

        f.scheduler.round().await;

        assert_eq!(f.attempt(domain).await.unwrap().failures, 1);
    }

    #[tokio::test]
    async fn the_failures_in_a_row_stop_at_the_most_the_database_keeps() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.scheduler
            .database
            .record_certificate_failure(domain, MAX_ATTEMPT_FAILURES, START - 1, "old")
            .await
            .unwrap();
        f.script.then(Err(failure(Failure::Rejected, 2)));

        f.scheduler.round().await;

        let attempt = f.attempt(domain).await.unwrap();
        assert_eq!(attempt.failures, MAX_ATTEMPT_FAILURES);
        assert_eq!(attempt.next_attempt_unix_ms, START + DAY_MS);
    }

    #[tokio::test]
    async fn a_success_forgets_the_failures_and_keeps_the_old_certificate_until_then() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.certify(domain, START + DAY_MS).await;
        f.script.then(Err(failure(Failure::Rejected, 1)));
        f.scheduler.round().await;
        assert_eq!(
            f.served("shop.test").await,
            Some(format!("old {}", START + DAY_MS)),
            "the old one is still served"
        );

        set_now(START + HOUR_MS);
        f.script.then(Ok(issued(START + 90 * DAY_MS)));
        f.scheduler.round().await;

        assert_eq!(
            f.served("shop.test").await,
            Some(format!("new {}", START + 90 * DAY_MS))
        );
        assert!(f.attempt(domain).await.is_none());
    }

    #[tokio::test]
    async fn a_certificate_that_cannot_be_stored_is_booked_as_a_failure() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        let mut bad = issued(START + 90 * DAY_MS);
        bad.chain = String::new();
        f.script.then(Ok(bad));

        f.scheduler.round().await;

        let attempt = f.attempt(domain).await.unwrap();
        assert_eq!(attempt.failures, 1);
        assert_eq!(attempt.next_attempt_unix_ms, START + HOUR_MS);
        assert!(
            attempt
                .last_error
                .starts_with("storing the certificate failed"),
            "{}",
            attempt.last_error
        );
        assert!(f.served("shop.test").await.is_none());
    }

    #[tokio::test]
    async fn a_domain_removed_during_the_order_ends_the_round_without_a_panic() {
        let f = fixture().await;
        let domain = f.domain("shop.test").await;
        f.domain("other.test").await;
        f.script.then(Ok(issued(START + 90 * DAY_MS)));
        f.scheduler
            .database
            .remove_domain(&owner(), domain)
            .await
            .unwrap();

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), ["other.test"]);
    }

    // --- The cap ----------------------------------------------------------------

    async fn fill_cap(f: &Fixture, used: u32, at: i64) {
        for _ in 0..used {
            f.scheduler
                .database
                .record_acme_order(at, CAP_WINDOW_MS)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn no_order_starts_when_the_cap_is_reached() {
        let f = fixture().await;
        f.domain("shop.test").await;
        fill_cap(&f, ORDER_CAP, START - HOUR_MS).await;

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn only_the_room_left_under_the_cap_is_used() {
        let f = fixture().await;
        for host in ["a.test", "b.test", "c.test"] {
            f.domain(host).await;
        }
        fill_cap(&f, ORDER_CAP - 2, START - HOUR_MS).await;
        for _ in 0..3 {
            f.script.then(Err(failure(Failure::Rejected, 1)));
        }

        f.scheduler.round().await;

        assert_eq!(
            f.script.asked().len(),
            2,
            "the third waits for the next round"
        );
    }

    #[tokio::test]
    async fn orders_older_than_the_window_do_not_count() {
        let f = fixture().await;
        f.domain("shop.test").await;
        fill_cap(&f, ORDER_CAP, START - CAP_WINDOW_MS - 1).await;

        f.scheduler.round().await;

        assert_eq!(f.script.asked().len(), 1);
    }

    #[tokio::test]
    async fn an_order_exactly_at_the_edge_of_the_window_still_counts() {
        let f = fixture().await;
        f.domain("shop.test").await;
        fill_cap(&f, ORDER_CAP, START - CAP_WINDOW_MS).await;

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn more_domains_than_one_batch_are_all_ordered_in_one_round() {
        let f = fixture().await;
        let count = usize::try_from(BATCH).unwrap() + 3;
        for n in 0..count {
            f.domain(&format!("d{n}.test")).await;
            f.script.then(Ok(issued(START + 90 * DAY_MS)));
        }

        f.scheduler.round().await;

        assert_eq!(f.script.asked().len(), count);
    }

    // --- Running ------------------------------------------------------------------

    #[tokio::test]
    async fn the_scheduler_looks_at_once_and_again_when_woken() {
        let f = fixture().await;
        f.domain("first.test").await;
        f.script.then(Ok(issued(START + 90 * DAY_MS)));
        let routes = f.scheduler.routes.clone();
        let script = Arc::clone(&f.script);
        let changed = routes.subscribe();
        let database = f.scheduler.database.clone();
        let task = tokio::spawn(f.scheduler.run(changed, Duration::from_secs(3600)));
        let bounded = Duration::from_secs(30);

        tokio::time::timeout(bounded, script.ordered.notified())
            .await
            .unwrap();
        assert_eq!(script.asked(), ["first.test"]);

        let host: DomainHost = "second.test".parse().unwrap();
        let app = f.app;
        database.add_domain(&owner(), app, &host).await.unwrap();
        script.then(Ok(issued(START + 90 * DAY_MS)));
        routes.notify();
        tokio::time::timeout(bounded, script.ordered.notified())
            .await
            .unwrap();
        assert_eq!(script.asked(), ["first.test", "second.test"]);

        task.abort();
    }

    // --- What the review found ---------------------------------------------------

    #[tokio::test]
    async fn a_certificate_that_is_already_due_again_is_not_ordered_twice_in_a_round() {
        let f = fixture().await;
        f.domain("shop.test").await;
        // Valid for a day: inside the renewal window as soon as it is stored.
        f.script.then(Ok(issued(START + DAY_MS)));
        f.script.then(Ok(issued(START + DAY_MS)));

        f.scheduler.round().await;

        assert_eq!(f.script.asked(), ["shop.test"]);
    }

    #[tokio::test]
    async fn only_an_order_that_reached_the_ca_uses_up_the_cap() {
        let f = fixture().await;
        f.domain("down.test").await;
        f.script.then(Err(failure(Failure::Unreachable, 1)));
        f.scheduler.round().await;
        assert_eq!(f.orders().await, 0, "the CA never saw it");

        let f = fixture().await;
        f.domain("no.test").await;
        f.script.then(Err(failure(Failure::Rejected, 1)));
        f.scheduler.round().await;
        assert_eq!(f.orders().await, 1, "a refusal is an order");

        let f = fixture().await;
        f.domain("yes.test").await;
        f.script.then(Ok(issued(START + 90 * DAY_MS)));
        f.scheduler.round().await;
        assert_eq!(f.orders().await, 1);
    }

    /// Closes the database when asked, as a disk that fails would.
    struct Closing(Database, Mutex<u32>);

    impl Orderer for Closing {
        fn order(
            &self,
            _: &Hostname,
            _: bool,
        ) -> impl Future<Output = Result<Issued, IssueError>> + Send {
            let mut count = self.1.lock().unwrap();
            *count = count.saturating_add(1);
            let database = self.0.clone();
            async move {
                database.close().await.unwrap();
                Err(failure(Failure::Rejected, 1))
            }
        }
    }

    #[tokio::test]
    async fn a_database_that_fails_ends_the_round_and_does_not_order_again() {
        let f = fixture().await;
        f.domain("shop.test").await;
        let asked = Mutex::new(0);
        let closing = Scheduler {
            database: f.scheduler.database.clone(),
            keyring: ring(),
            orderer: Closing(f.scheduler.database.clone(), asked),
            routes: RoutesChanged::default(),
            clock,
        };

        closing.round().await;

        assert_eq!(*closing.orderer.1.lock().unwrap(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_wake_up_channel_does_not_make_the_scheduler_spin() {
        let f = fixture().await;
        f.domain("shop.test").await;
        f.script.then(Ok(issued(START + 90 * DAY_MS)));
        let (sender, changed) = watch::channel(0_u64);
        drop(sender);
        let script = Arc::clone(&f.script);
        let task = tokio::spawn(f.scheduler.run(changed, Duration::from_secs(3600)));
        tokio::time::timeout(Duration::from_secs(30), script.ordered.notified())
            .await
            .unwrap();

        tokio::time::advance(Duration::from_secs(10)).await;
        let first = looks();
        tokio::time::advance(Duration::from_secs(10)).await;

        assert_eq!(looks(), first, "no round while the pause lasts");
        task.abort();
    }
}
