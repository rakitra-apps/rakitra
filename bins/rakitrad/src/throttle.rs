//! Brute-force protection for signing in and re-authenticating (step 2.3,
//! `docs/04-security.md`).
//!
//! Three limits stand in front of Argon2id, checked before any password is
//! hashed:
//!
//! - **Per account**: from the 5th wrong try on a username, each new try
//!   waits a delay that doubles from 1 second up to 15 minutes. A username
//!   is tracked whether or not it is an account, so the answer tells
//!   nothing about which names exist. A sign-in that succeeds clears the
//!   wrong tries already settled.
//! - **Per source**: from the 10th try from one source (an IPv4 address,
//!   an IPv6 /64, or a socket peer's uid) that did not sign in, the same
//!   doubling up to 1 hour. A second factor still needed or a busy queue
//!   counts here too, so one source cannot hold the global bucket with
//!   them, and success clears nothing: one known password must not buy
//!   guesses at the other accounts.
//! - **Global**: a token bucket of 10 tries that refills one every 500
//!   milliseconds, so a flood from many sources cannot keep Argon2id busy.
//!
//! A try is counted against its account and its source the moment it is
//! let in, under one lock, so tries sent together see each other: a delay
//! holds however many arrive at once. The [`Ticket`] it gets settles it
//! once it is over, and a ticket dropped unsettled (its client gone) shows
//! nothing either way. Each ticket settles only the entry it was counted
//! in, so one that was cleared, forgotten or pushed out meanwhile is left
//! alone.
//!
//! A key is forgotten 15 minutes after its last wrong try, once nothing is
//! under way and its delay is over. The tables are bounded: when one is
//! full, the entry with the fewest tries (the oldest among equals) makes
//! room, so pushing out a heavily delayed name takes as many tries on each
//! of the others. Time is passed in, so tests move the clock. A clock that
//! goes back never holds a key longer than the delay its tries earned, nor
//! the bucket longer than one refill, and one that ran ahead and came back
//! does not keep old tries from being forgotten.
//!
//! The per-account delay also slows the account's owner while someone
//! guesses at it: at most 15 minutes at a time, and root's emergency path
//! on the server never signs in. A source whose sign-ins succeed is never
//! delayed, so a client that knows a password can still use the global
//! bucket; each of its sign-ins is audited and opens a session.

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
/// A key's tries are forgotten this long after its last wrong one.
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
    /// A wrong username, password or code.
    Wrong,
    /// It signed in.
    Right,
    /// Neither, such as a second factor still needed, a busy queue or a
    /// breakdown.
    Neither,
}

/// How a settled try changes its entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// It counts as a wrong try.
    Keep,
    /// It counts for nothing.
    Refund,
    /// It and every wrong try already settled are cleared.
    Clear,
}

/// One key's tries.
#[derive(Debug, Clone, Copy)]
struct Entry {
    /// Which entry this is, so a ticket settles only its own.
    id: u64,
    /// Wrong tries, settled.
    wrong: u32,
    /// Tries let in and not yet settled.
    pending: u32,
    /// When the last wrong try was let in.
    last_wrong_ms: i64,
    blocked_until_ms: i64,
}

impl Entry {
    fn tries(&self) -> u32 {
        self.wrong.saturating_add(self.pending)
    }

    /// Whether it can be forgotten at `now`: nothing under way, its delay
    /// over and its last wrong try long enough ago.
    fn stale(&self, now: i64) -> bool {
        self.pending == 0
            && now >= self.blocked_until_ms
            && now.saturating_sub(self.last_wrong_ms) >= FORGET_AFTER_MS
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
        entry.last_wrong_ms = entry.last_wrong_ms.min(now);
        let longest = now.saturating_add(delay(entry.tries(), free, max_delay_ms));
        entry.blocked_until_ms = entry.blocked_until_ms.min(longest);
        Some(entry)
    }

    /// How long `key` must still wait at `now`, if at all.
    fn wait(&mut self, key: &str, now: i64) -> Option<i64> {
        let entry = self.entry_at(key, now)?;
        let left = entry.blocked_until_ms.saturating_sub(now);
        (left > 0).then_some(left)
    }

    /// Counts a try under way for `key` at `now`; the id of its entry.
    fn charge(&mut self, key: &str, now: i64, fresh: u64) -> u64 {
        let (free, max_delay_ms) = (self.free, self.max_delay_ms);
        if let Some(entry) = self.entry_at(key, now) {
            if entry.stale(now) {
                entry.wrong = 0;
            }
            entry.pending = entry.pending.saturating_add(1);
            let earned = now.saturating_add(delay(entry.tries(), free, max_delay_ms));
            entry.blocked_until_ms = entry.blocked_until_ms.max(earned);
            return entry.id;
        }
        if self.entries.len() >= self.max {
            self.make_room(now);
        }
        let entry = Entry {
            id: fresh,
            wrong: 0,
            pending: 1,
            last_wrong_ms: now,
            blocked_until_ms: now.saturating_add(delay(1, free, max_delay_ms)),
        };
        self.entries.insert(key.to_owned(), entry);
        fresh
    }

    /// Settles a try counted in entry `id` of `key` at `at`. A delay a
    /// try no longer earns is cut back when the entry is next read
    /// ([`Table::entry_at`]), not here, so as not to cut one that a later
    /// try earned.
    fn settle(&mut self, key: &str, id: u64, how: Settle, at: i64) {
        let Some(entry) = self.entries.get_mut(key).filter(|entry| entry.id == id) else {
            return;
        };
        let Some(pending) = entry.pending.checked_sub(1) else {
            return;
        };
        entry.pending = pending;
        match how {
            Settle::Keep => {
                entry.wrong = entry.wrong.saturating_add(1);
                entry.last_wrong_ms = entry.last_wrong_ms.max(at);
            }
            Settle::Refund => {}
            Settle::Clear => entry.wrong = 0,
        }
        if entry.tries() == 0 {
            self.entries.remove(key);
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
            .min_by_key(|(_, entry)| (entry.tries(), entry.last_wrong_ms))
            .map(|(key, _)| key.clone());
        if let Some(key) = weakest {
            self.entries.remove(&key);
        }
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
        // A clock that went back starts counting from here.
        self.refilled_at_ms = self.refilled_at_ms.min(now);
        let earned = now
            .saturating_sub(self.refilled_at_ms)
            .div_euclid(REFILL_EVERY_MS);
        let earned = u32::try_from(earned).unwrap_or(u32::MAX);
        self.tokens = self.tokens.saturating_add(earned).min(BUCKET_SIZE);
        // A full bucket earns nothing more until a try is taken.
        self.refilled_at_ms = if self.tokens == BUCKET_SIZE {
            now
        } else {
            let spent = i64::from(earned).saturating_mul(REFILL_EVERY_MS);
            self.refilled_at_ms.saturating_add(spent)
        };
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
    /// The id the next new entry gets.
    next_id: u64,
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
                next_id: 0,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets a try for `account` from `source` go on at `now`, counting it
    /// against both, or says how long to wait. A try that waits counts for
    /// nothing and takes nothing from the bucket.
    ///
    /// # Errors
    ///
    /// [`RetryAfter`] while the account or the source is delayed, or the
    /// bucket is empty.
    pub fn admit(&self, account: &str, source: &str, now: i64) -> Result<Ticket<'_>, RetryAfter> {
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
        let account_id = state.accounts.charge(&account, now, state.next_id);
        let source_id = state
            .sources
            .charge(&source, now, state.next_id.wrapping_add(1));
        state.next_id = state.next_id.wrapping_add(2);
        Ok(Ticket {
            throttle: self,
            account,
            account_id,
            source,
            source_id,
            at: now,
            settled: false,
        })
    }
}

/// A try that [`Throttle::admit`] let in, to [`settle`](Self::settle) once
/// it is over. Dropped unsettled, it settles as [`Outcome::Neither`].
#[derive(Debug)]
#[must_use = "a try is settled with its outcome"]
pub struct Ticket<'a> {
    throttle: &'a Throttle,
    account: String,
    account_id: u64,
    source: String,
    source_id: u64,
    at: i64,
    settled: bool,
}

impl Ticket<'_> {
    /// Settles the try. A wrong try counts against its account and its
    /// source; a success clears the account and counts against neither;
    /// anything else counts against the source only.
    pub fn settle(mut self, outcome: Outcome) {
        self.apply(outcome);
        self.settled = true;
    }

    fn apply(&self, outcome: Outcome) {
        let (account, source) = match outcome {
            Outcome::Wrong => (Settle::Keep, Settle::Keep),
            Outcome::Right => (Settle::Clear, Settle::Refund),
            Outcome::Neither => (Settle::Refund, Settle::Keep),
        };
        let mut state = self.throttle.state();
        state
            .accounts
            .settle(&self.account, self.account_id, account, self.at);
        state
            .sources
            .settle(&self.source, self.source_id, source, self.at);
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.apply(Outcome::Neither);
        }
    }
}

/// Failed requests per source that need no sign-in, such as webhook
/// deliveries with a bad signature through the panel (ADR 0022): the first
/// [`SOURCE_FREE`] cost nothing, then each doubles the wait.
#[derive(Debug)]
pub(crate) struct Failures(Mutex<(Table, u64)>);

impl Default for Failures {
    fn default() -> Self {
        Self(Mutex::new((
            Table::new(MAX_SOURCES, SOURCE_FREE, SOURCE_MAX_DELAY_MS),
            0,
        )))
    }
}

impl Failures {
    fn state(&self) -> MutexGuard<'_, (Table, u64)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets a request from `source` go on at `now`, or says how long it
    /// must wait.
    ///
    /// # Errors
    ///
    /// [`RetryAfter`] while the source is delayed.
    pub(crate) fn admit(&self, source: &str, now: i64) -> Result<Pending<'_>, RetryAfter> {
        let source = source_key(source);
        let mut state = self.state();
        let (table, next_id) = &mut *state;
        if let Some(ms) = table.wait(&source, now) {
            return Err(RetryAfter::new(ms));
        }
        let id = table.charge(&source, now, *next_id);
        *next_id = next_id.wrapping_add(1);
        Ok(Pending {
            failures: self,
            source,
            id,
            at: now,
            how: Settle::Refund,
        })
    }
}

/// A request [`Failures::admit`] let in. It counts for nothing unless it
/// [`failed`](Self::failed).
#[derive(Debug)]
#[must_use = "a request is forgotten unless it is said to have failed"]
pub(crate) struct Pending<'a> {
    failures: &'a Failures,
    source: String,
    id: u64,
    at: i64,
    how: Settle,
}

impl Pending<'_> {
    /// Counts the request against its source.
    pub(crate) fn failed(mut self) {
        self.how = Settle::Keep;
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.failures
            .state()
            .0
            .settle(&self.source, self.id, self.how, self.at);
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
pub(crate) fn source_key(source: &str) -> String {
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

    /// Settles `n` wrong tries on `account` from `source` at `now`, past
    /// any wait or the bucket.
    fn wrong_n(throttle: &Throttle, account: &str, source: &str, n: u32, now: i64) {
        let (account, source) = (account_key(account), source_key(source));
        let mut state = throttle.state();
        for _ in 0..n {
            let id = state.next_id;
            state.next_id = id.wrapping_add(2);
            let a = state.accounts.charge(&account, now, id);
            state.accounts.settle(&account, a, Settle::Keep, now);
            let s = state.sources.charge(&source, now, id.wrapping_add(1));
            state.sources.settle(&source, s, Settle::Keep, now);
        }
    }

    /// Lets a try in and settles it as `outcome`; the wait, if it waited.
    fn attempt(
        throttle: &Throttle,
        account: &str,
        source: &str,
        now: i64,
        outcome: Outcome,
    ) -> Option<i64> {
        match throttle.admit(account, source, now) {
            Ok(ticket) => {
                ticket.settle(outcome);
                None
            }
            Err(retry) => Some(retry.ms()),
        }
    }

    fn wait(throttle: &Throttle, account: &str, source: &str, now: i64) -> Option<i64> {
        attempt(throttle, account, source, now, Outcome::Neither)
    }

    /// `key`'s (wrong, pending) in the account table.
    fn account(throttle: &Throttle, key: &str) -> Option<(u32, u32)> {
        let state = throttle.state();
        let entry = state.accounts.entries.get(key)?;
        Some((entry.wrong, entry.pending))
    }

    fn source(throttle: &Throttle, key: &str) -> Option<(u32, u32)> {
        let state = throttle.state();
        let entry = state.sources.entries.get(key)?;
        Some((entry.wrong, entry.pending))
    }

    #[test]
    fn an_account_is_delayed_from_its_fifth_wrong_try_doubling_up_to_15_minutes() {
        let throttle = Throttle::new(T);
        // Spread over sources so only the account counts.
        for n in 1..=4 {
            wrong_n(&throttle, "ops", &format!("198.51.100.{n}"), 1, T);
            assert_eq!(wait(&throttle, "ops", "203.0.113.1", T), None, "{n}");
        }
        let mut expected = 1_000;
        for n in 5..=16 {
            wrong_n(&throttle, "ops", &format!("198.51.100.{n}"), 1, T);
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
            wrong_n(&throttle, &format!("user{n}"), "203.0.113.9", 1, T);
        }
        // A tenth that shows neither still counts against the source.
        assert_eq!(wait(&throttle, "other", "203.0.113.9", T), None);
        assert_eq!(wait(&throttle, "other", "203.0.113.9", T), Some(1_000));
        assert_eq!(source(&throttle, "203.0.113.9"), Some((10, 0)));
        for n in 11..=40 {
            wrong_n(&throttle, &format!("user{n}"), "203.0.113.9", 1, T);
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
        wrong_n(&throttle, "ops", "203.0.113.9", 12, T);

        // Account: 12 tries → 2^7 s; source: 12 tries → 2^2 s.
        assert_eq!(wait(&throttle, "ops", "203.0.113.9", T), Some(128_000));
        assert_eq!(wait(&throttle, "dev", "203.0.113.9", T), Some(4_000));
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T), Some(128_000));
    }

    #[test]
    fn tries_sent_together_see_each_other() {
        let throttle = Throttle::new(T);

        let tickets: Vec<Ticket<'_>> = (0..5)
            .map(|n| {
                let source = format!("198.51.100.{n}");
                throttle.admit("ops", &source, T).unwrap()
            })
            .collect();
        let sixth = throttle.admit("ops", "192.0.2.1", T).map(drop);

        assert_eq!(sixth, Err(RetryAfter::new(1_000)));
        assert_eq!(account(&throttle, "ops"), Some((0, 5)));
        for ticket in tickets {
            ticket.settle(Outcome::Wrong);
        }
        assert_eq!(account(&throttle, "ops"), Some((5, 0)));
        assert_eq!(wait(&throttle, "ops", "192.0.2.1", T), Some(1_000));
    }

    #[test]
    fn each_outcome_settles_the_account_and_the_source_its_own_way() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 3, T);
        let mut at = T;
        let mut settle = |outcome| {
            at += 1;
            attempt(&throttle, "OPS", "203.0.113.9", at, outcome)
        };

        assert_eq!(settle(Outcome::Wrong), None);
        assert_eq!(account(&throttle, "ops"), Some((4, 0)));
        assert_eq!(source(&throttle, "203.0.113.9"), Some((4, 0)));
        assert_eq!(settle(Outcome::Neither), None);
        assert_eq!(account(&throttle, "ops"), Some((4, 0)));
        assert_eq!(source(&throttle, "203.0.113.9"), Some((5, 0)));
        assert_eq!(settle(Outcome::Right), None);
        assert_eq!(account(&throttle, "ops"), None);
        assert_eq!(source(&throttle, "203.0.113.9"), Some((5, 0)));
    }

    #[test]
    fn success_spares_wrong_tries_still_under_way() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 2, T);
        let guesses: Vec<Ticket<'_>> = (0..2)
            .map(|n| throttle.admit("ops", &format!("192.0.2.{n}"), T).unwrap())
            .collect();

        attempt(&throttle, "ops", "198.51.100.1", T, Outcome::Right);
        assert_eq!(account(&throttle, "ops"), Some((0, 2)));
        for guess in guesses {
            guess.settle(Outcome::Wrong);
        }

        assert_eq!(account(&throttle, "ops"), Some((2, 0)));
    }

    #[test]
    fn a_ticket_dropped_unsettled_shows_neither() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 4, T);

        drop(throttle.admit("ops", "203.0.113.9", T).unwrap());

        assert_eq!(account(&throttle, "ops"), Some((4, 0)));
        assert_eq!(source(&throttle, "203.0.113.9"), Some((5, 0)));
        assert_eq!(wait(&throttle, "ops", "198.51.100.1", T), None);
    }

    #[test]
    fn a_ticket_settles_only_the_entry_it_was_counted_in() {
        let throttle = Throttle::new(T);
        let old = throttle.admit("ops", "203.0.113.9", T).unwrap();
        // The owner signs in meanwhile, which clears the entry, and a new
        // guess makes a new one.
        attempt(&throttle, "ops", "198.51.100.1", T, Outcome::Right);
        assert_eq!(account(&throttle, "ops"), Some((0, 1)));
        attempt(&throttle, "ops", "192.0.2.1", T, Outcome::Wrong);
        assert_eq!(account(&throttle, "ops"), Some((1, 1)));
        old.settle(Outcome::Neither);
        assert_eq!(account(&throttle, "ops"), Some((1, 0)));

        let mut table = Table::new(4, 5, MINUTE);
        let first = table.charge("x", T, 7);
        table.entries.remove("x");
        let second = table.charge("x", T, 8);
        table.settle("x", first, Settle::Refund, T);
        assert_eq!((first, second), (7, 8));
        assert_eq!(table.entries["x"].pending, 1);
        table.settle("x", second, Settle::Refund, T);
        // A second settle of a try is ignored.
        table.charge("x", T, 9);
        table.entries.get_mut("x").unwrap().pending = 0;
        table.entries.get_mut("x").unwrap().wrong = 1;
        table.settle("x", 9, Settle::Refund, T);
        assert_eq!(table.entries["x"].wrong, 1);
    }

    #[test]
    fn a_refund_takes_its_delay_back_too() {
        let mut table = Table::new(4, 5, 60 * MINUTE);
        for id in 0..5 {
            let id = table.charge("x", T, id);
            table.settle("x", id, Settle::Keep, T);
        }
        let id = table.charge("x", T, 9);
        assert_eq!(table.wait("x", T), Some(2_000));

        table.settle("x", id, Settle::Refund, T);

        assert_eq!(table.wait("x", T), Some(1_000));
        assert_eq!(table.entries["x"].tries(), 5);
    }

    #[test]
    fn a_refunded_try_does_not_keep_wrong_ones_from_being_forgotten() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 4, T);

        for n in 1..=4 {
            let at = T + n * 4 * MINUTE;
            let source = format!("198.51.100.{n}");
            assert_eq!(wait(&throttle, "ops", &source, at), None, "{n}");
        }
        attempt(
            &throttle,
            "ops",
            "192.0.2.1",
            T + 16 * MINUTE,
            Outcome::Wrong,
        );

        assert_eq!(account(&throttle, "ops"), Some((1, 0)));
    }

    #[test]
    fn tries_are_forgotten_15_minutes_after_the_last_once_the_delay_is_over() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 6, T);
        let later = T + 15 * MINUTE;

        // One more a little before: still counted, 7 → 4 s.
        wrong_n(&throttle, "ops", "198.51.100.1", 1, later - 1);
        assert_eq!(wait(&throttle, "ops", "198.51.100.2", later), Some(3_999));
        // 15 minutes after that one, it starts over: 1 try, no delay.
        wrong_n(&throttle, "ops", "198.51.100.1", 1, later - 1 + 15 * MINUTE);
        assert_eq!(account(&throttle, "ops"), Some((1, 0)));
    }

    #[test]
    fn a_long_delay_outlives_the_forgetting() {
        let mut table = Table::new(4, 0, 60 * MINUTE);
        for id in 0..13 {
            let id = table.charge("x", T, id);
            table.settle("x", id, Settle::Keep, T);
        }
        // 13 tries with none free → 2^12 s, capped at an hour.
        assert_eq!(table.wait("x", T), Some(60 * MINUTE));
        // 15 minutes on, still delayed, so still remembered.
        assert!(!table.entries["x"].stale(T + 15 * MINUTE));
        let id = table.charge("x", T + 15 * MINUTE, 99);
        assert_eq!(table.entries["x"].tries(), 14);
        // Never forgotten while a try is under way.
        assert!(!table.entries["x"].stale(T + 900 * MINUTE));
        table.settle("x", id, Settle::Keep, T + 15 * MINUTE);
        // Forgotten once the delay is over and the last wrong try is 15
        // minutes old, whichever comes later.
        assert!(!table.entries["x"].stale(T + 75 * MINUTE - 1));
        assert!(table.entries["x"].stale(T + 75 * MINUTE));
    }

    #[test]
    fn a_clock_that_goes_back_never_holds_a_key_longer_than_it_earned() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 6, T);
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
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 1, T + 24 * 60 * MINUTE);

        wrong_n(&throttle, "ops", "203.0.113.9", 1, T);
        assert_eq!(account(&throttle, "ops"), Some((2, 0)));
        wrong_n(&throttle, "ops", "203.0.113.9", 1, T + 15 * MINUTE);

        assert_eq!(account(&throttle, "ops"), Some((1, 0)));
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
            wait(&throttle, &format!("u{n}"), &format!("10.0.0.{n}"), T);
        }
        assert_eq!(wait(&throttle, "u", "10.0.1.1", T - MINUTE), Some(500));
        assert_eq!(wait(&throttle, "u", "10.0.1.2", T - MINUTE + 500), None);
    }

    #[test]
    fn a_delayed_try_counts_for_nothing_and_takes_nothing_from_the_bucket() {
        let throttle = Throttle::new(T);
        wrong_n(&throttle, "ops", "203.0.113.9", 5, T);

        for _ in 0..50 {
            assert!(wait(&throttle, "ops", "198.51.100.1", T).is_some());
        }

        assert_eq!(account(&throttle, "ops"), Some((5, 0)));
        assert_eq!(source(&throttle, "198.51.100.1"), None);
        for n in 0..10 {
            let fresh = wait(&throttle, &format!("u{n}"), &format!("10.0.0.{n}"), T);
            assert_eq!(fresh, None, "{n}");
        }
    }

    #[test]
    fn a_full_table_drops_stale_entries_first() {
        let mut table = Table::new(3, 5, MINUTE);
        for (id, (key, at)) in [
            ("old", T),
            ("a", T + FORGET_AFTER_MS),
            ("b", T + FORGET_AFTER_MS),
        ]
        .into_iter()
        .enumerate()
        {
            let id = u64::try_from(id).unwrap();
            table.charge(key, at, id);
            table.settle(key, id, Settle::Keep, at);
        }

        table.charge("new", T + FORGET_AFTER_MS, 9);

        let mut keys: Vec<&str> = table.entries.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["a", "b", "new"]);
    }

    #[test]
    fn a_full_table_drops_the_entry_with_fewest_tries_oldest_first() {
        let mut table = Table::new(3, 5, MINUTE);
        for _ in 0..7 {
            table.charge("heavy", T, 1);
        }
        table.charge("light-old", T, 2);
        table.charge("light-new", T + 1, 3);

        table.charge("new", T + 2, 4);

        assert!(table.entries.contains_key("heavy"));
        assert!(!table.entries.contains_key("light-old"));
        assert!(table.entries.contains_key("light-new"));
        assert_eq!(table.entries.len(), 3);
        // A name pushed out starts over.
        table.charge("light-old", T + 3, 5);
        assert_eq!(table.entries["light-old"].tries(), 1);
    }

    #[test]
    fn the_tables_hold_their_documented_sizes() {
        let throttle = Throttle::new(T);
        for n in 0..5_000 {
            let source = format!("10.0.{}.{}", n / 256, n % 256);
            wrong_n(&throttle, &format!("u{n}"), &source, 1, T);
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
        wrong_n(&throttle, "x", "2001:db8:1:2::1", 10, T);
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

    #[test]
    fn only_requests_said_to_have_failed_are_counted() {
        let failures = Failures::default();

        for _ in 0..100 {
            drop(failures.admit("203.0.113.7", 0).unwrap());
        }
        for _ in 0..SOURCE_FREE {
            failures.admit("203.0.113.7", 0).unwrap().failed();
        }

        let wait = failures.admit("203.0.113.7", 0).unwrap_err();
        assert_eq!(wait, RetryAfter::new(1_000));
        assert!(failures.admit("203.0.113.8", 0).is_ok());
        assert!(failures.admit("203.0.113.7", 1_000).is_ok());
    }
}
