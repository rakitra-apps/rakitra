//! How fast a visitor must send a request body (ADR 0017, "Amandemen
//! 5.2b"): each next [`MIN_UPLOAD`] bytes within the upload time. Only
//! time spent waiting for the visitor counts, so an app that reads slowly
//! never makes a visitor look slow.

use std::future::Future as _;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::time::{Instant, Sleep, sleep};

/// The bytes that must arrive within each upload time.
pub(crate) const MIN_UPLOAD: u64 = 8 * 1024;

/// Times the waits for a request body.
#[derive(Debug)]
pub(crate) struct Pace {
    /// How long the proxy waits for each [`MIN_UPLOAD`] bytes.
    time: Duration,
    /// What is left of that time.
    left: Duration,
    /// The bytes that arrived meanwhile.
    received: u64,
    /// Since when the proxy waits, if it does.
    waiting: Option<Instant>,
    /// Fires when the time is up; made at the first wait, since most
    /// requests have no body to wait for.
    alarm: Option<Pin<Box<Sleep>>>,
}

impl Pace {
    pub(crate) const fn new(time: Duration) -> Self {
        Self {
            time,
            left: time,
            received: 0,
            waiting: None,
            alarm: None,
        }
    }

    /// `bytes` arrived: the wait is over.
    pub(crate) fn received(&mut self, bytes: u64) {
        if let Some(since) = self.waiting.take() {
            self.left = self.left.saturating_sub(since.elapsed());
        }
        self.received = self.received.saturating_add(bytes);
        if self.received >= MIN_UPLOAD {
            self.received = 0;
            self.left = self.time;
        }
    }

    /// Nothing has arrived: ready once the visitor is too slow.
    pub(crate) fn poll_late(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        let left = self.left;
        let alarm = self.alarm.get_or_insert_with(|| Box::pin(sleep(left)));
        if self.waiting.is_none() {
            let now = Instant::now();
            self.waiting = Some(now);
            // A time too far off for the clock is up now, as elsewhere.
            alarm.as_mut().reset(now.checked_add(left).unwrap_or(now));
        }
        ready!(alarm.as_mut().poll(cx));
        Poll::Ready(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::future::poll_fn;

    use super::*;

    const TIME: Duration = Duration::from_secs(30);

    /// Waits for the next bytes, `lasting` long; whether that was too long.
    async fn late_after(pace: &mut Pace, lasting: Duration) -> bool {
        tokio::time::timeout(lasting, poll_fn(|cx| pace.poll_late(cx)))
            .await
            .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_sends_nothing_is_late_after_the_time() {
        let mut pace = Pace::new(TIME);
        let start = Instant::now();

        poll_fn(|cx| pace.poll_late(cx)).await;

        assert_eq!(start.elapsed(), TIME);
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_short_of_the_minimum_buy_no_time() {
        let mut pace = Pace::new(TIME);
        let start = Instant::now();
        for _ in 0..2 {
            assert!(!late_after(&mut pace, Duration::from_secs(10)).await);
            pace.received(MIN_UPLOAD / 2 - 1);
        }

        poll_fn(|cx| pace.poll_late(cx)).await;

        assert_eq!(start.elapsed(), TIME);
    }

    #[tokio::test(start_paused = true)]
    async fn the_minimum_in_several_pieces_starts_the_time_again() {
        let mut pace = Pace::new(TIME);
        for _ in 0..3 {
            for _ in 0..2 {
                assert!(!late_after(&mut pace, Duration::from_secs(14)).await);
                pace.received(MIN_UPLOAD / 2);
            }
        }
        let start = Instant::now();

        poll_fn(|cx| pace.poll_late(cx)).await;

        assert_eq!(start.elapsed(), TIME);
    }

    #[tokio::test(start_paused = true)]
    async fn time_not_spent_waiting_for_the_visitor_does_not_count() {
        let mut pace = Pace::new(TIME);
        assert!(!late_after(&mut pace, Duration::from_secs(20)).await);
        pace.received(1);
        // The app does not take what arrived.
        tokio::time::advance(Duration::from_secs(300)).await;
        pace.received(1);
        let start = Instant::now();

        poll_fn(|cx| pace.poll_late(cx)).await;

        assert_eq!(start.elapsed(), Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn a_time_too_far_off_for_the_clock_is_up_at_once() {
        let mut pace = Pace::new(Duration::MAX);

        assert!(late_after(&mut pace, Duration::from_secs(1)).await);
    }
}
