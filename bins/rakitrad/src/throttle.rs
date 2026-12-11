//! Brute-force protection for signing in and re-authenticating (step 2.3,
//! `docs/04-security.md`).
//!
//! Three limits stand in front of Argon2id, checked before any password is
//! hashed:
//!
//! - **Per account**: from the 5th wrong try on a username, each new try
//!   waits a delay that doubles from 1 second up to 15 minutes. A username
//!   is tracked whether or not it is an account, so the answer tells
//!   nothing about which names exist. A sign-in that succeeds clears it.
//! - **Per source**: from the 10th try from one source (an IPv4 address,
//!   an IPv6 /64, or a socket peer's uid), right or wrong, the same
//!   doubling up to 1 hour. Counting every try keeps one source from
//!   holding the global bucket, and success does not clear it: one known
//!   password must not buy guesses at the other accounts.
//! - **Global**: a token bucket of 10 tries that refills one every 500
//!   milliseconds, so a flood from many sources cannot keep Argon2id busy.
//!
//! A try is charged to its account and its source the moment it is let in,
//! under one lock, so tries sent together see each other: a delay holds
//! however many arrive at once. [`Throttle::settle`] then takes the
//! account's charge back when the try showed no wrong input.
//!
//! A key is forgotten 15 minutes after its last try, once its delay is
//! over. The tables are bounded: when one is full, the entry with the
//! fewest tries (the oldest among equals) makes room, so pushing out a
//! heavily delayed name takes as many tries on each of the others. Time is
//! passed in, so tests move the clock. A clock that goes back never holds
//! a key longer than the delay its tries earned, nor the bucket longer than
//! one refill, and one that ran ahead and came back does not keep old
//! tries from being forgotten.
//!
//! The per-account delay also slows the account's owner while someone
//! guesses at it: at most 15 minutes at a time, and root's emergency path
//! on the server never signs in.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Wrong tries on one username before it is delayed.
const ACCOUNT_FREE: u32 = 5;
/// Tries from one source before it is delayed.
const SOURCE_FREE: u32 = 10;
/// The first delay.
const BASE_DELAY_MS: i64 = 1_000;
/// The longest delay for a username.
const ACCOUNT_MAX_DELAY_MS: i64 = 15 * 60_000;
/// The longest delay for a source.
const SOURCE_MAX_DELAY_MS: i64 = 60 * 60_000;
/// A key's tries are forgotten this long after its last one.
const FORGET_AFTER_MS: i64 = 15 * 60_000;
/// Usernames tracked at once.
const MAX_ACCOUNTS: usize = 1_024;
/// Sources tracked at once.
const MAX_SOURCES: usize = 4_096;
/// Tries the global bucket holds.
const BUCKET_SIZE: u32 = 10;
/// One try is added to the bucket this often.
const REFILL_EVERY_MS: i64 = 500;

/// How long to wait before trying again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAfter {
    ms: i64,
}

impl RetryAfter {
    /// A wait of `ms` milliseconds, at least 1.
    pub(crate) fn new(ms: i64) -> Self {
        Self { ms: ms.max(1) }
    }

    /// Milliseconds from now, at least 1.
    #[must_use]
    pub fn ms(self) -> i64 {
        self.ms
    }

    /// Whole seconds, rounded up, for a `Retry-After` header.
    #[must_use]
    pub fn secs(self) -> i64 {
        self.ms.saturating_add(999).div_euclid(1000)
    }
}

/// What a try that was let in showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A wrong username, password or code: the charge stays.
    Wrong,
    /// It signed in: the account starts over.
    Right,
    /// Neither, such as a second factor still needed, a busy queue or a
    /// breakdown: the account's charge is taken back.
    Neither,
}

/// One key's tries.
#[derive(Debug, Clone, Copy)]
struct Entry {
    tries: u32,
    last_ms: i64,
    blocked_until_ms: i64,
}

impl Entry {
    fn first(now: i64) -> Self {
        Self {
            tries: 1,
            last_ms: now,
            blocked_until_ms: now,
        }
    }

    /// Whether it can be forgotten at `now`: its delay is over and its
    /// last try long enough ago.
    fn stale(&self, now: i64) -> bool {
        now >= self.blocked_until_ms && now.saturating_sub(self.last_ms) >= FORGET_AFTER_MS
    }
}

/// The delay after `tries` tries when the first `free` cost nothing: 2^n
/// seconds for the n-th past them, up to `max_delay_ms`.
fn delay(tries: u32, free: u32, max_delay_ms: i64) -> i64 {
    let Some(over) = tries.checked_sub(free) else {
        return 0;
    };
    // 2^30 seconds is past any cap.
    let factor = 1_i64.checked_shl(over.min(30)).unwrap_or(i64::MAX);
    BASE_DELAY_MS.saturating_mul(factor).min(max_delay_ms)
}

/// Tries per key, with its own rules.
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

    /// `key`'s entry, with times past `now` brought back to it: a clock
    /// that went back never holds a key longer than its tries earned.
    fn entry_at(&mut self, key: &str, now: i64) -> Option<&mut Entry> {
        let (free, max_delay_ms) = (self.free, self.max_delay_ms);
        let entry = self.entries.get_mut(key)?;
        entry.last_ms = entry.last_ms.min(now);
        let longest = now.saturating_add(delay(entry.tries, free, max_delay_ms));
        entry.blocked_until_ms = entry.blocked_until_ms.min(longest);
        Some(entry)
    }

    /// How long `key` must still wait at `now`, if at all.
    fn wait(&mut self, key: &str, now: i64) -> Option<i64> {
        let entry = self.entry_at(key, now)?;
        let left = entry.blocked_until_ms.saturating_sub(now);
        (left > 0).then_some(left)
    }

    /// Charges a try to `key` at `now`.
    fn charge(&mut self, key: &str, now: i64) {
        let (free, max_delay_ms) = (self.free, self.max_delay_ms);
        if let Some(entry) = self.entry_at(key, now) {
            if entry.stale(now) {
                *entry = Entry::first(now);
            } else {
                entry.tries = entry.tries.saturating_add(1);
                entry.last_ms = now;
            }
            entry.blocked_until_ms = now.saturating_add(delay(entry.tries, free, max_delay_ms));
            return;
        }
        if self.entries.len() >= self.max {
            self.make_room(now);
        }
        let mut entry = Entry::first(now);
        entry.blocked_until_ms = now.saturating_add(delay(1, free, max_delay_ms));
        self.entries.insert(key.to_owned(), entry);
    }

    /// Takes one try back from `key`, and the delay with it.
    fn refund(&mut self, key: &str) {
        let (free, max_delay_ms) = (self.free, self.max_delay_ms);
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        match entry.tries.checked_sub(1).filter(|&tries| tries > 0) {
            Some(tries) => {
                entry.tries = tries;
                let earned = entry
                    .last_ms
                    .saturating_add(delay(tries, free, max_delay_ms));
                entry.blocked_until_ms = entry.blocked_until_ms.min(earned);
            }
            None => {
                self.entries.remove(key);
            }
        }
    }

    /// Drops every stale entry, or else the one with the fewest tries, the
    /// oldest among equals.
    fn make_room(&mut self, now: i64) {
        self.entries.retain(|_, entry| !entry.stale(now));
        if self.entries.len() < self.max {
            return;
        }
        let weakest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| (entry.tries, entry.last_ms))
            .map(|(key, _)| key.clone());
        if let Some(key) = weakest {
            self.entries.remove(&key);
        }
    }

    fn clear(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

/// The global token bucket.
#[derive(Debug)]
struct Bucket {
    tokens: u32,
    refilled_at_ms: i64,
}

impl Bucket {
    /// Takes one try at `now`, or says how long until the next.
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
                .saturating_sub(now)),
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

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets a try for `account` from `source` go on at `now`, charging it
    /// to both, or says how long to wait. A try that waits is charged
    /// nothing and takes nothing from the bucket. Each try let in is
    /// [`settled`](Self::settle) once it is over.
    ///
    /// # Errors
    ///
    /// [`RetryAfter`] while the account or the source is delayed, or the
    /// bucket is empty.
    pub fn admit(&self, account: &str, source: &str, now: i64) -> Result<(), RetryAfter> {
        let (account, source) = (account_key(account), source_key(source));
        let mut guard = self.state();
        let state = &mut *guard;
        let wait = state
            .accounts
            .wait(&account, now)
            .max(state.sources.wait(&source, now));
        if let Some(ms) = wait {
            return Err(RetryAfter::new(ms));
        }
        state.bucket.take(now).map_err(RetryAfter::new)?;
        state.accounts.charge(&account, now);
        state.sources.charge(&source, now);
        Ok(())
    }

    /// Settles a try for `account` that [`admit`](Self::admit) let in.
    /// Its source keeps the charge whatever the outcome.
    pub fn settle(&self, account: &str, outcome: Outcome) {
        let account = account_key(account);
        let mut state = self.state();
        match outcome {
            Outcome::Wrong => {}
            Outcome::Right => state.accounts.clear(&account),
            Outcome::Neither => state.accounts.refund(&account),
        }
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

/// The key of a source: the address of an IP address or of an address and
/// port, as an IPv4 address, or the /64 of an IPv6 address (one host
/// usually holds a whole /64), an IPv4-mapped IPv6 address counting as
/// IPv4. Any other source, such as `socket:uid=1000`, is its own key.
fn source_key(source: &str) -> String {
    let ip = source
        .parse::<IpAddr>()
        .ok()
        .or_else(|| source.parse::<SocketAddr>().ok().map(|addr| addr.ip()));
    match ip {
        Some(IpAddr::V4(v4)) => v4.to_string(),
        Some(IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.to_string()
            } else {
                let [a, b, c, d, ..] = v6.segments();
                format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
            }
        }
        None => source.to_owned(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const T: i64 = 1_796_947_200_000;
    const MINUTE: i64 = 60_000;

    /// Charges `account` from `source` `n` times at `now`, past any wait
    /// or the bucket.
    fn charge_n(throttle: &Throttle, account: &str, source: &str, n: u32, now: i64) {
        let mut state = throttle.state();
        for _ in 0..n {
            state.accounts.charge(&account_key(account), now);
            state.sources.charge(&source_key(source), now);
        }
    }

    fn wait(throttle: &Throttle, account: &str, source: &str, now: i64) -> Option<i64> {
        throttle
            .admit(account, source, now)
            .err()
            .map(RetryAfter::ms)
    }

    fn tries(throttle: &Throttle, account: &str) -> Option<u32> {
        let state = throttle.state();
        state.accounts.entries.get(account).map(|entry| entry.tries)
    }

    #[test]
    fn an_account_is_delayed_from_its_fifth_wrong_try_doubling_up_to_15_minutes() {
        let throttle = Throttle::new(T);
        // Spread over sources so only the account counts.
        for n in 1..=4 {
            charge_n(&throttle, "ops", &format!("198.51.100.{n}"), 1, T);
            assert_eq!(wait(&throttle, "ops", "203.0.113.1", T), None, "{n}");
            throttle.settle("ops", Outcome::Neither);
        }
        let mut expected = 1_000;
        for n in 5..=16 {
            charge_n(&throttle, "ops", &format!("198.51.100.{n}"), 1, T);
            assert_eq!(
                wait(&throttle, "ops", "203.0.113.1", T),
                Some(expected),
                "{n}"
            );
            assert_eq!(
                wait(&throttle, "ops", "203.0.113.1", T + expected - 1),
                Some(1)
            );
            expected = (expected * 2).min(15 * MINUTE);
        }
        assert_eq!(expected, 15 * MINUTE);
    }

    #[test]
    fn a_source_is_delayed_from_its_tenth_try_doubling_up_to_an_hour() {
        let throttle = Throttle::new(T);
        for n in 1..=9 {
            charge_n(&throttle, &format!("user{n}"), "203.0.113.9", 1, T);
        }
        assert_eq!(wait(&throttle, "other", "203.0.113.9", T), None);
        // That admitted try was the tenth.
        assert_eq!(wait(&throttle, "other", "203.0.113.9", T), Some(1_000));
        for n in 11..=40 {
            charge_n(&throttle, &format!("user{n}"), "203.0.113.9", 1, T);
        }
        assert_eq!(
            wait(&throttle, "other", "203.0.113.9", T),
            Some(60 * MINUTE)
        );
        // Another source is not delayed.
        assert_eq!(wait(&throttle, "other", "203.0.113.10", T), None);
    }

    #[test]
    fn a_wait_is_the_longer_of_the_two() {
        let throttle = Throttle::new(T);
        charge_n(&throttle, "ops", "203.0.113.9", 12, T);

        // Account: 12 tries → 2^7 s; source: 12 tries → 2^2 s.
        assert_eq!(wait(&throttle, "ops", "203.0.113.9", T), Some(128_000));
        assert_eq!(wait(&throttle, "dev", "203.0.113.9", T), Some(4_000));
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T), Some(128_000));
    }

    #[test]
    fn tries_sent_together_see_each_other() {
        let throttle = Throttle::new(T);

        for n in 0..5 {
            let source = format!("198.51.100.{n}");
            assert_eq!(wait(&throttle, "ops", &source, T), None, "{n}");
        }
        let sixth = wait(&throttle, "ops", "192.0.2.1", T);
        // None of the five showed a wrong input: the account starts over.
        for _ in 0..5 {
            throttle.settle("ops", Outcome::Neither);
        }

        assert_eq!(sixth, Some(1_000));
        assert_eq!(tries(&throttle, "ops"), None);
        assert_eq!(wait(&throttle, "ops", "192.0.2.1", T), None);
    }

    #[test]
    fn settling_keeps_clears_or_refunds_the_account_but_never_the_source() {
        let throttle = Throttle::new(T);
        charge_n(&throttle, "ops", "203.0.113.9", 10, T);

        throttle.settle("ops", Outcome::Wrong);
        assert_eq!(tries(&throttle, "ops"), Some(10));
        throttle.settle("OPS", Outcome::Neither);
        assert_eq!(tries(&throttle, "ops"), Some(9));
        throttle.settle("ops", Outcome::Right);
        assert_eq!(tries(&throttle, "ops"), None);
        throttle.settle("ops", Outcome::Neither);
        assert_eq!(tries(&throttle, "ops"), None);

        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T), None);
        assert_eq!(wait(&throttle, "dev", "203.0.113.9", T), Some(1_000));
    }

    #[test]
    fn a_refund_takes_its_delay_back_too() {
        let mut table = Table::new(4, 5, 60 * MINUTE);
        for _ in 0..6 {
            table.charge("x", T);
        }
        assert_eq!(table.wait("x", T), Some(2_000));

        table.refund("x");
        assert_eq!(table.wait("x", T), Some(1_000));
        table.refund("x");
        assert_eq!(table.wait("x", T), None);
        for _ in 0..4 {
            table.refund("x");
        }
        assert!(table.entries.is_empty());
    }

    #[test]
    fn tries_are_forgotten_15_minutes_after_the_last_once_the_delay_is_over() {
        let throttle = Throttle::new(T);
        charge_n(&throttle, "ops", "203.0.113.9", 6, T);
        let later = T + 15 * MINUTE;

        // One more a little before: still counted, 7 → 4 s.
        charge_n(&throttle, "ops", "198.51.100.1", 1, later - 1);
        assert_eq!(wait(&throttle, "ops", "198.51.100.2", later), Some(3_999));
        // 15 minutes after that one, it starts over: 1 try, no delay.
        charge_n(&throttle, "ops", "198.51.100.1", 1, later - 1 + 15 * MINUTE);
        assert_eq!(tries(&throttle, "ops"), Some(1));
    }

    #[test]
    fn a_long_delay_outlives_the_forgetting() {
        let mut table = Table::new(4, 0, 60 * MINUTE);
        for _ in 0..13 {
            table.charge("x", T);
        }
        // 13 tries with none free → 2^12 s, capped at an hour.
        assert_eq!(table.wait("x", T), Some(60 * MINUTE));
        // 15 minutes on, still delayed, so still remembered.
        assert!(!table.entries["x"].stale(T + 15 * MINUTE));
        table.charge("x", T + 15 * MINUTE);
        assert_eq!(table.entries["x"].tries, 14);
        // After the delay and 15 quiet minutes it is forgotten.
        assert!(table.entries["x"].stale(T + 90 * MINUTE));
    }

    #[test]
    fn a_clock_that_goes_back_never_holds_a_key_longer_than_it_earned() {
        let throttle = Throttle::new(T);
        charge_n(&throttle, "ops", "203.0.113.9", 6, T);
        let back = T - 60 * MINUTE;

        assert_eq!(wait(&throttle, "ops", "198.51.100.1", back), Some(2_000));
        assert_eq!(
            wait(&throttle, "ops", "198.51.100.1", back + 1_999),
            Some(1)
        );
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", back + 2_000), None);
    }

    #[test]
    fn a_clock_that_ran_ahead_does_not_keep_tries_from_being_forgotten() {
        let mut table = Table::new(4, 5, 60 * MINUTE);
        table.charge("x", T + 24 * 60 * MINUTE);

        table.charge("x", T);
        assert_eq!(table.entries["x"].tries, 2);
        table.charge("x", T + 15 * MINUTE);

        assert_eq!(table.entries["x"].tries, 1);
    }

    #[test]
    fn the_bucket_lets_ten_through_then_one_every_half_second() {
        let throttle = Throttle::new(T);
        let mut n = 0;
        let mut next = |now| {
            n += 1;
            wait(&throttle, &format!("u{n}"), &format!("10.0.0.{n}"), now)
        };
        for i in 0..10 {
            assert_eq!(next(T), None, "{i}");
        }
        assert_eq!(next(T), Some(500));
        assert_eq!(next(T + 499), Some(1));
        assert_eq!(next(T + 500), None);
        assert_eq!(next(T + 500), Some(500));
        // A long pause refills it, but never past ten.
        for i in 0..10 {
            assert_eq!(next(T + MINUTE), None, "{i}");
        }
        assert_eq!(next(T + MINUTE), Some(500));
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
    fn a_clock_that_goes_back_never_lengthens_the_bucket_s_wait() {
        let throttle = Throttle::new(T);
        for n in 0..10 {
            throttle
                .admit(&format!("u{n}"), &format!("10.0.0.{n}"), T)
                .unwrap();
        }
        assert_eq!(wait(&throttle, "u", "10.0.1.1", T - MINUTE), Some(500));
        assert_eq!(wait(&throttle, "u", "10.0.1.2", T - MINUTE + 500), None);
    }

    #[test]
    fn a_delayed_try_is_charged_nothing_and_takes_nothing_from_the_bucket() {
        let throttle = Throttle::new(T);
        charge_n(&throttle, "ops", "203.0.113.9", 5, T);

        for _ in 0..50 {
            assert!(wait(&throttle, "ops", "198.51.100.1", T).is_some());
        }

        assert_eq!(tries(&throttle, "ops"), Some(5));
        for n in 0..10 {
            let fresh = wait(&throttle, &format!("u{n}"), &format!("10.0.0.{n}"), T);
            assert_eq!(fresh, None, "{n}");
        }
    }

    #[test]
    fn a_full_table_drops_stale_entries_first() {
        let mut table = Table::new(3, 5, MINUTE);
        table.charge("old", T);
        table.charge("a", T + FORGET_AFTER_MS);
        table.charge("b", T + FORGET_AFTER_MS);

        table.charge("new", T + FORGET_AFTER_MS);

        let mut keys: Vec<&str> = table.entries.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["a", "b", "new"]);
    }

    #[test]
    fn a_full_table_drops_the_entry_with_fewest_tries_oldest_first() {
        let mut table = Table::new(3, 5, MINUTE);
        for _ in 0..7 {
            table.charge("heavy", T);
        }
        table.charge("light-old", T);
        table.charge("light-new", T + 1);

        table.charge("new", T + 2);

        assert!(table.entries.contains_key("heavy"));
        assert!(!table.entries.contains_key("light-old"));
        assert!(table.entries.contains_key("light-new"));
        assert_eq!(table.entries.len(), 3);
        // A name pushed out starts over.
        table.charge("light-old", T + 3);
        assert_eq!(table.entries["light-old"].tries, 1);
    }

    #[test]
    fn the_tables_hold_their_documented_sizes() {
        let throttle = Throttle::new(T);
        for n in 0..5_000 {
            let source = format!("10.0.{}.{}", n / 256, n % 256);
            charge_n(&throttle, &format!("u{n}"), &source, 1, T);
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
        assert_eq!(source_key("203.0.113.9:51234"), "203.0.113.9");
        assert_eq!(source_key("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::/64");
        assert_eq!(source_key("[2001:db8:1:2::ffff]:443"), "2001:db8:1:2::/64");
        assert_eq!(source_key("::ffff:203.0.113.9"), "203.0.113.9");
        assert_eq!(source_key("socket:uid=1000"), "socket:uid=1000");
        let throttle = Throttle::new(T);
        charge_n(&throttle, "x", "2001:db8:1:2::1", 10, T);
        assert!(wait(&throttle, "y", "2001:db8:1:2::99", T).is_some());
        assert!(wait(&throttle, "y", "2001:db8:1:3::1", T).is_none());
    }

    #[test]
    fn retry_after_is_at_least_a_millisecond_and_rounds_up_to_seconds() {
        assert_eq!(RetryAfter::new(0).ms(), 1);
        assert_eq!(RetryAfter::new(-5).ms(), 1);
        assert_eq!(RetryAfter::new(1).secs(), 1);
        assert_eq!(RetryAfter::new(1_000).secs(), 1);
        assert_eq!(RetryAfter::new(1_001).secs(), 2);
        assert_eq!(RetryAfter::new(i64::MAX).secs(), i64::MAX / 1000);
    }
}
