//! Brute-force protection for signing in (step 2.3, `docs/04-security.md`).
//!
//! Three limits stand in front of Argon2id, checked before any password is
//! hashed:
//!
//! - **Per account**: from the 5th failure on a username, each new try
//!   waits a delay that doubles from 1 second up to 15 minutes. A username
//!   is tracked whether or not it is an account, so the answer tells
//!   nothing about which names exist. A sign-in that succeeds clears it.
//! - **Per source**: from the 10th failure from one source (an IPv4
//!   address, an IPv6 /64, or a socket peer's uid), the same doubling up to
//!   1 hour. Success does not clear it: one known password must not buy
//!   guesses at the other accounts.
//! - **Global**: a token bucket of 10 sign-ins that refills one every 500
//!   milliseconds, so a flood from many sources cannot keep Argon2id busy,
//!   and a password change by an admin still gets its turn.
//!
//! A failure is forgotten 15 minutes after the last one for its key. The
//! tables are bounded: when one is full, the entry with the fewest failures
//! (the oldest among equals) makes room, so pushing out a heavily throttled
//! name takes as many failures on each of the others. Time is passed in,
//! so tests move the clock. A clock that goes back never makes a key wait
//! longer than the delay its failures earned, nor the bucket longer than
//! one refill.
//!
//! The per-account delay also slows the account's owner while someone
//! guesses at it: at most 15 minutes at a time, and root's emergency path
//! on the server never signs in.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

/// Failures on one username before it is delayed.
const ACCOUNT_FREE: u32 = 5;
/// Failures from one source before it is delayed.
const SOURCE_FREE: u32 = 10;
/// The first delay.
const BASE_DELAY_MS: i64 = 1_000;
/// The longest delay for a username.
const ACCOUNT_MAX_DELAY_MS: i64 = 15 * 60_000;
/// The longest delay for a source.
const SOURCE_MAX_DELAY_MS: i64 = 60 * 60_000;
/// A key's failures are forgotten this long after its last one.
const FORGET_AFTER_MS: i64 = 15 * 60_000;
/// Usernames tracked at once.
const MAX_ACCOUNTS: usize = 1_024;
/// Sources tracked at once.
const MAX_SOURCES: usize = 4_096;
/// Sign-ins the global bucket holds.
const BUCKET_SIZE: u32 = 10;
/// One sign-in is added to the bucket this often.
const REFILL_EVERY_MS: i64 = 500;

/// How long to wait before trying again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAfter {
    /// Milliseconds from now, at least 1.
    pub ms: i64,
}

impl RetryAfter {
    /// Whole seconds, rounded up, for a `Retry-After` header.
    #[must_use]
    pub fn secs(self) -> i64 {
        self.ms.saturating_add(999).div_euclid(1000)
    }
}

/// One key's failures.
#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    last_failure_ms: i64,
    blocked_until_ms: i64,
}

impl Entry {
    fn first(now: i64) -> Self {
        Self {
            failures: 1,
            last_failure_ms: now,
            blocked_until_ms: now,
        }
    }

    /// Whether it can be forgotten at `now`: its delay is over and its
    /// last failure long enough ago.
    fn stale(&self, now: i64) -> bool {
        now >= self.blocked_until_ms && now.saturating_sub(self.last_failure_ms) >= FORGET_AFTER_MS
    }
}

/// Failures per key, with its own rules.
#[derive(Debug)]
struct Table {
    entries: HashMap<String, Entry>,
    max: usize,
    free: u32,
    max_delay_ms: i64,
}

impl Table {
    fn new(max: usize, free: u32, max_delay_ms: i64) -> Self {
        Self {
            entries: HashMap::new(),
            max,
            free,
            max_delay_ms,
        }
    }

    /// How long `key` must still wait at `now`, if at all: never longer
    /// than the delay its failures earned, whatever the clock did.
    fn wait(&self, key: &str, now: i64) -> Option<i64> {
        let entry = self.entries.get(key)?;
        let left = entry.blocked_until_ms.saturating_sub(now);
        (left > 0).then(|| left.min(self.delay(entry.failures)))
    }

    /// Counts a failure for `key` at `now`.
    fn fail(&mut self, key: &str, now: i64) {
        let (free, max_delay_ms) = (self.free, self.max_delay_ms);
        if let Some(entry) = self.entries.get_mut(key) {
            if entry.stale(now) {
                *entry = Entry::first(now);
            } else {
                entry.failures = entry.failures.saturating_add(1);
                entry.last_failure_ms = entry.last_failure_ms.max(now);
            }
            entry.blocked_until_ms = now.saturating_add(delay(entry.failures, free, max_delay_ms));
            return;
        }
        if self.entries.len() >= self.max {
            self.make_room(now);
        }
        let mut entry = Entry::first(now);
        entry.blocked_until_ms = now.saturating_add(self.delay(entry.failures));
        self.entries.insert(key.to_owned(), entry);
    }

    /// The delay after `failures` failures.
    fn delay(&self, failures: u32) -> i64 {
        delay(failures, self.free, self.max_delay_ms)
    }

    /// Drops every stale entry, or else the one with the fewest failures,
    /// the oldest among equals.
    fn make_room(&mut self, now: i64) {
        self.entries.retain(|_, entry| !entry.stale(now));
        if self.entries.len() < self.max {
            return;
        }
        let weakest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| (entry.failures, entry.last_failure_ms))
            .map(|(key, _)| key.clone());
        if let Some(key) = weakest {
            self.entries.remove(&key);
        }
    }

    fn clear(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

/// The delay after `failures` failures when `free` cost nothing: 2^n
/// seconds for the n-th past them, up to `max_delay_ms`.
fn delay(failures: u32, free: u32, max_delay_ms: i64) -> i64 {
    let Some(over) = failures.checked_sub(free) else {
        return 0;
    };
    // 2^30 seconds is past any cap.
    let factor = 1_i64.checked_shl(over.min(30)).unwrap_or(i64::MAX);
    BASE_DELAY_MS.saturating_mul(factor).min(max_delay_ms)
}

/// The global token bucket.
#[derive(Debug)]
struct Bucket {
    tokens: u32,
    refilled_at_ms: i64,
}

impl Bucket {
    /// Takes one sign-in at `now`, or says how long until the next.
    fn take(&mut self, now: i64) -> Result<(), i64> {
        if now < self.refilled_at_ms {
            // The clock went back: start counting from here.
            self.refilled_at_ms = now;
        }
        let earned = now
            .saturating_sub(self.refilled_at_ms)
            .div_euclid(REFILL_EVERY_MS);
        let earned = u32::try_from(earned).unwrap_or(u32::MAX);
        if earned > 0 {
            self.tokens = self.tokens.saturating_add(earned).min(BUCKET_SIZE);
            let spent = i64::from(earned).saturating_mul(REFILL_EVERY_MS);
            self.refilled_at_ms = if self.tokens == BUCKET_SIZE {
                now
            } else {
                self.refilled_at_ms.saturating_add(spent)
            };
        }
        match self.tokens.checked_sub(1) {
            Some(left) => {
                self.tokens = left;
                Ok(())
            }
            None => Err(self
                .refilled_at_ms
                .saturating_add(REFILL_EVERY_MS)
                .saturating_sub(now)
                .max(1)),
        }
    }
}

#[derive(Debug)]
struct State {
    accounts: Table,
    sources: Table,
    bucket: Bucket,
}

/// The sign-in limits of one `rakitrad`.
#[derive(Debug)]
pub struct Throttle {
    state: Mutex<State>,
}

impl Throttle {
    /// Empty tables and a full bucket, at `now_unix_ms`.
    #[must_use]
    pub fn new(now_unix_ms: i64) -> Self {
        Self {
            state: Mutex::new(State {
                accounts: Table::new(MAX_ACCOUNTS, ACCOUNT_FREE, ACCOUNT_MAX_DELAY_MS),
                sources: Table::new(MAX_SOURCES, SOURCE_FREE, SOURCE_MAX_DELAY_MS),
                bucket: Bucket {
                    tokens: BUCKET_SIZE,
                    refilled_at_ms: now_unix_ms,
                },
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Lets a sign-in for `account` from `source` go on at `now`, or says
    /// how long to wait. A try that waits is not a failure and takes
    /// nothing from the bucket.
    ///
    /// # Errors
    ///
    /// [`RetryAfter`] while the account or the source is delayed, or the
    /// bucket is empty.
    pub fn admit(&self, account: &str, source: &str, now: i64) -> Result<(), RetryAfter> {
        let (account, source) = (account_key(account), source_key(source));
        let mut state = self.state();
        let wait = state
            .accounts
            .wait(&account, now)
            .max(state.sources.wait(&source, now));
        if let Some(ms) = wait {
            return Err(RetryAfter { ms });
        }
        state.bucket.take(now).map_err(|ms| RetryAfter { ms })
    }

    /// Counts a failed sign-in for `account` from `source` at `now`.
    pub fn failed(&self, account: &str, source: &str, now: i64) {
        let (account, source) = (account_key(account), source_key(source));
        let mut state = self.state();
        state.accounts.fail(&account, now);
        state.sources.fail(&source, now);
    }

    /// Clears `account`'s failures after it signed in. Its source keeps
    /// its own.
    pub fn succeeded(&self, account: &str) {
        let account = account_key(account);
        self.state().accounts.clear(&account);
    }
}

/// The key of a username as typed: lowercase, as sign-in reads it, and one
/// shared key for every name too long to be one.
fn account_key(typed: &str) -> String {
    if typed.len() <= rakitra_core::Username::MAX_LEN {
        typed.to_ascii_lowercase()
    } else {
        String::new()
    }
}

/// The key of a source: an IPv4 address, the /64 of an IPv6 address (one
/// host usually holds a whole /64), an IPv4-mapped IPv6 address as IPv4,
/// and any other source as it is.
fn source_key(source: &str) -> String {
    match source.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.to_string(),
        Ok(IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.to_string()
            } else {
                let [a, b, c, d, ..] = v6.segments();
                format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
            }
        }
        Err(_) => source.to_owned(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const T: i64 = 1_796_947_200_000;

    /// Fails `account` from `source` `n` times at `now`, each admitted.
    fn fail_n(throttle: &Throttle, account: &str, source: &str, n: u32, now: i64) {
        for _ in 0..n {
            throttle.failed(account, source, now);
        }
    }

    fn wait(throttle: &Throttle, account: &str, source: &str, now: i64) -> Option<i64> {
        throttle
            .admit(account, source, now)
            .err()
            .map(|retry| retry.ms)
    }

    #[test]
    fn an_account_is_delayed_from_its_fifth_failure_doubling_up_to_15_minutes() {
        let throttle = Throttle::new(T);
        // Spread over sources so only the account counts.
        for n in 1..=4 {
            throttle.failed("ops", &format!("198.51.100.{n}"), T);
            assert_eq!(wait(&throttle, "ops", "203.0.113.1", T), None, "{n}");
        }
        let mut expected = 1_000;
        for n in 5..=16 {
            throttle.failed("ops", &format!("198.51.100.{n}"), T);
            assert_eq!(
                wait(&throttle, "ops", "203.0.113.1", T),
                Some(expected),
                "{n}"
            );
            assert_eq!(
                wait(&throttle, "ops", "203.0.113.1", T + expected - 1),
                Some(1)
            );
            expected = (expected * 2).min(15 * 60_000);
        }
        assert_eq!(expected, 15 * 60_000);
    }

    #[test]
    fn a_source_is_delayed_from_its_tenth_failure_doubling_up_to_an_hour() {
        let throttle = Throttle::new(T);
        for n in 1..=9 {
            throttle.failed(&format!("user{n}"), "203.0.113.9", T);
        }
        assert_eq!(wait(&throttle, "other", "203.0.113.9", T), None);
        throttle.failed("user10", "203.0.113.9", T);
        assert_eq!(wait(&throttle, "other", "203.0.113.9", T), Some(1_000));
        for n in 11..=40 {
            throttle.failed(&format!("user{n}"), "203.0.113.9", T);
        }
        assert_eq!(
            wait(&throttle, "other", "203.0.113.9", T),
            Some(60 * 60_000)
        );
        // Another source is not delayed.
        assert_eq!(wait(&throttle, "other", "203.0.113.10", T), None);
    }

    #[test]
    fn a_wait_is_the_longer_of_the_two() {
        let throttle = Throttle::new(T);
        fail_n(&throttle, "ops", "203.0.113.9", 12, T);

        // Account: 12 failures → 2^7 s; source: 12 failures → 2^2 s.
        assert_eq!(wait(&throttle, "ops", "203.0.113.9", T), Some(128_000));
        assert_eq!(wait(&throttle, "dev", "203.0.113.9", T), Some(4_000));
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T), Some(128_000));
    }

    #[test]
    fn success_clears_the_account_but_not_the_source() {
        let throttle = Throttle::new(T);
        fail_n(&throttle, "ops", "203.0.113.9", 10, T);

        throttle.succeeded("OPS");

        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T), None);
        assert_eq!(wait(&throttle, "dev", "203.0.113.9", T), Some(1_000));
    }

    #[test]
    fn failures_are_forgotten_15_minutes_after_the_last_once_the_delay_is_over() {
        let throttle = Throttle::new(T);
        fail_n(&throttle, "ops", "203.0.113.9", 6, T);
        let later = T + 15 * 60_000;

        // One more failure a little before: still counted, 7 → 4 s.
        throttle.failed("ops", "198.51.100.1", later - 1);
        assert_eq!(wait(&throttle, "ops", "198.51.100.2", later), Some(3_999));
        // 15 minutes after that one, it starts over: 1 failure, no delay.
        throttle.failed("ops", "198.51.100.1", later - 1 + 15 * 60_000);
        assert_eq!(
            wait(&throttle, "ops", "198.51.100.2", later + 15 * 60_000),
            None
        );
    }

    #[test]
    fn a_long_delay_outlives_the_forgetting() {
        let mut table = Table::new(4, 0, 60 * 60_000);
        for _ in 0..13 {
            table.fail("x", T);
        }
        // 13 failures with none free → 2^12 s, capped at an hour.
        assert_eq!(table.wait("x", T), Some(60 * 60_000));
        // 15 minutes on, still delayed, so still remembered.
        assert!(!table.entries["x"].stale(T + 15 * 60_000));
        table.fail("x", T + 15 * 60_000);
        assert_eq!(table.entries["x"].failures, 14);
        // After the delay and 15 quiet minutes it is forgotten.
        assert!(table.entries["x"].stale(T + 75 * 60_000 + 15 * 60_000));
    }

    #[test]
    fn the_bucket_lets_ten_through_then_one_every_half_second() {
        let throttle = Throttle::new(T);
        for n in 0..10 {
            assert_eq!(wait(&throttle, &format!("u{n}"), "s", T), None, "{n}");
        }
        assert_eq!(wait(&throttle, "u", "s", T), Some(500));
        assert_eq!(wait(&throttle, "u", "s", T + 499), Some(1));
        assert_eq!(wait(&throttle, "u", "s", T + 500), None);
        assert_eq!(wait(&throttle, "u", "s", T + 500), Some(500));
        // A long pause refills it, but never past ten.
        for n in 0..10 {
            assert_eq!(wait(&throttle, "u", "s", T + 60_000), None, "{n}");
        }
        assert_eq!(wait(&throttle, "u", "s", T + 60_000), Some(500));
    }

    #[test]
    fn a_partial_refill_keeps_the_remainder() {
        let mut bucket = Bucket {
            tokens: 0,
            refilled_at_ms: T,
        };

        assert_eq!(bucket.take(T + 1_250), Ok(()));
        // Two earned at T + 1000; one is left, and the next is due at T + 1500.
        assert_eq!(bucket.take(T + 1_250), Ok(()));
        assert_eq!(bucket.take(T + 1_250), Err(250));
        assert_eq!(bucket.take(T + 1_500), Ok(()));
    }

    #[test]
    fn a_clock_that_goes_back_never_lengthens_a_wait() {
        let throttle = Throttle::new(T);
        for n in 0..10 {
            throttle.admit(&format!("u{n}"), "s", T).unwrap();
        }
        assert_eq!(wait(&throttle, "u", "s", T - 60_000), Some(500));
        assert_eq!(wait(&throttle, "u", "s", T - 59_500), None);
    }

    #[test]
    fn a_clock_that_goes_back_never_lengthens_a_delay() {
        let throttle = Throttle::new(T);
        fail_n(&throttle, "ops", "203.0.113.9", 6, T);

        assert_eq!(
            wait(&throttle, "ops", "198.51.100.1", T - 60 * 60_000),
            Some(2_000)
        );
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T + 1_999), Some(1));
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T + 2_000), None);
    }

    #[test]
    fn a_delayed_try_takes_nothing_from_the_bucket() {
        let throttle = Throttle::new(T);
        fail_n(&throttle, "ops", "203.0.113.9", 5, T);

        for _ in 0..50 {
            assert!(wait(&throttle, "ops", "198.51.100.1", T).is_some());
        }

        for n in 0..10 {
            assert_eq!(wait(&throttle, &format!("u{n}"), "s", T), None, "{n}");
        }
    }

    #[test]
    fn a_full_table_drops_stale_entries_first() {
        let mut table = Table::new(3, 5, 60_000);
        table.fail("old", T);
        table.fail("a", T + FORGET_AFTER_MS);
        table.fail("b", T + FORGET_AFTER_MS);

        table.fail("new", T + FORGET_AFTER_MS);

        let mut keys: Vec<&str> = table.entries.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["a", "b", "new"]);
    }

    #[test]
    fn a_full_table_drops_the_entry_with_fewest_failures_oldest_first() {
        let mut table = Table::new(3, 5, 60_000);
        for _ in 0..7 {
            table.fail("heavy", T);
        }
        table.fail("light-old", T);
        table.fail("light-new", T + 1);

        table.fail("new", T + 2);

        assert!(table.entries.contains_key("heavy"));
        assert!(!table.entries.contains_key("light-old"));
        assert!(table.entries.contains_key("light-new"));
        assert_eq!(table.entries.len(), 3);
        // A name pushed out starts over.
        table.fail("light-old", T + 3);
        assert_eq!(table.entries["light-old"].failures, 1);
    }

    #[test]
    fn the_tables_hold_their_documented_sizes() {
        let throttle = Throttle::new(T);
        for n in 0..5_000 {
            throttle.failed(
                &format!("u{n}"),
                &format!("10.0.{}.{}", n / 256, n % 256),
                T,
            );
        }
        let state = throttle.state();
        assert_eq!(state.accounts.entries.len(), MAX_ACCOUNTS);
        assert_eq!(state.sources.entries.len(), MAX_SOURCES);
    }

    #[test]
    fn usernames_are_keyed_as_sign_in_reads_them() {
        assert_eq!(account_key("Ops"), "ops");
        assert_eq!(account_key(&"a".repeat(32)), "a".repeat(32));
        assert_eq!(account_key(&"a".repeat(33)), "");
        assert_eq!(account_key(&"b".repeat(300)), "");
    }

    #[test]
    fn sources_are_keyed_by_address_and_ipv6_by_its_64() {
        assert_eq!(source_key("203.0.113.9"), "203.0.113.9");
        assert_eq!(source_key("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::/64");
        assert_eq!(source_key("2001:db8:1:2::ffff"), "2001:db8:1:2::/64");
        assert_eq!(source_key("::ffff:203.0.113.9"), "203.0.113.9");
        assert_eq!(source_key("socket:uid=1000"), "socket:uid=1000");
        let throttle = Throttle::new(T);
        fail_n(&throttle, "x", "2001:db8:1:2::1", 10, T);
        assert!(wait(&throttle, "y", "2001:db8:1:2::99", T).is_some());
        assert!(wait(&throttle, "y", "2001:db8:1:3::1", T).is_none());
    }

    #[test]
    fn retry_after_rounds_up_to_whole_seconds() {
        assert_eq!(RetryAfter { ms: 1 }.secs(), 1);
        assert_eq!(RetryAfter { ms: 1_000 }.secs(), 1);
        assert_eq!(RetryAfter { ms: 1_001 }.secs(), 2);
        assert_eq!(RetryAfter { ms: i64::MAX }.secs(), i64::MAX / 1000);
    }
}
