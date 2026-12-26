//! How fast a visitor must send a request body and take in the answers
//! (ADR 0017, "Amandemen 5.2b" and "Amandemen 5.2d"): each next
//! [`MIN_UPLOAD`] or [`MIN_DOWNLOAD`] bytes within the upload or download
//! time. Only time spent waiting for the visitor counts, so a slow app
//! never makes a visitor look slow.

use std::future::Future as _;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::time::{Instant, Sleep, sleep_until};

/// The bytes that must arrive within each upload time.
pub(crate) const MIN_UPLOAD: u64 = 8 * 1024;

/// The bytes that must be taken in within each download time: the pace of
/// an upload, over twice the time. The kernel reports room in a large send
/// buffer only once much of it has drained, so a visitor many times faster
/// than this pace may seem to take nothing for more than half a minute.
pub(crate) const MIN_DOWNLOAD: u64 = 16 * 1024;

/// The time a visitor has for each next so many bytes.
#[derive(Debug)]
pub(crate) struct Allowance {
    /// How many bytes start the time again.
    least: u64,
    /// How long the proxy waits for them.
    time: Duration,
    /// What is left of that time.
    left: Duration,
    /// The bytes that passed meanwhile.
    passed: u64,
    /// Since when the proxy waits, if it does.
    waiting: Option<Instant>,
}

impl Allowance {
    pub(crate) const fn new(least: u64, time: Duration) -> Self {
        Self {
            least,
            time,
            left: time,
            passed: 0,
            waiting: None,
        }
    }

    /// `bytes` passed: the wait is over. Whether they were enough for the
    /// whole time again.
    pub(crate) fn passed(&mut self, bytes: u64) -> bool {
        if let Some(since) = self.waiting.take() {
            self.left = self.left.saturating_sub(since.elapsed());
        }
        self.passed = self.passed.saturating_add(bytes);
        let enough = self.passed >= self.least;
        if enough {
            self.restart();
        }
        enough
    }

    /// The proxy waits for the visitor; whether that began just now.
    pub(crate) fn wait(&mut self) -> bool {
        let begins = self.waiting.is_none();
        if begins {
            self.waiting = Some(Instant::now());
        }
        begins
    }

    /// When the time is up, if the proxy waits.
    pub(crate) fn due(&self) -> Option<Instant> {
        // A time too far off for the clock is up at once, as elsewhere.
        self.waiting
            .map(|since| since.checked_add(self.left).unwrap_or(since))
    }

    /// The whole time again, for what is left of the bytes.
    pub(crate) fn renew(&mut self) {
        self.left = self.time;
        if let Some(since) = &mut self.waiting {
            *since = Instant::now();
        }
    }

    /// The whole time again, for the whole of the bytes.
    fn restart(&mut self) {
        self.left = self.time;
        self.passed = 0;
        self.waiting = None;
    }
}

/// Times the waits for a request body.
#[derive(Debug)]
pub(crate) struct Pace {
    allowance: Allowance,
    /// Since when nothing at all has arrived, over however
    /// many times.
    silent: Option<Instant>,
    /// The time is up, and whoever polls was told to look once more.
    warned: bool,
    /// Fires when the time is up; made at the first wait, since most
    /// requests have no body to wait for.
    alarm: Option<Pin<Box<Sleep>>>,
}

impl Pace {
    pub(crate) const fn new(time: Duration) -> Self {
        Self {
            allowance: Allowance::new(MIN_UPLOAD, time),
            silent: None,
            warned: false,
            alarm: None,
        }
    }

    /// `bytes` arrived: the wait is over.
    pub(crate) fn received(&mut self, bytes: u64) {
        self.allowance.passed(bytes);
        self.silent = None;
        self.warned = false;
    }

    /// Nothing has arrived: ready once the visitor is too slow. With
    /// `pause`, it may be silent that long, and gets the whole time again
    /// until then.
    ///
    /// When the time is up, every task that is ready runs once more before
    /// this says so, so an answer that has just come in is not overlooked.
    pub(crate) fn poll_late(&mut self, cx: &mut Context<'_>, pause: Option<Duration>) -> Poll<()> {
        let silent = *self.silent.get_or_insert_with(Instant::now);
        let began = self.allowance.wait();
        let due = self.allowance.due().unwrap_or(silent);
        let alarm = self.alarm.get_or_insert_with(|| Box::pin(sleep_until(due)));
        if began {
            alarm.as_mut().reset(due);
        }
        ready!(alarm.as_mut().poll(cx));
        if !self.warned {
            self.warned = true;
        } else if pause.is_none_or(|pause| silent.elapsed() >= pause) {
            return Poll::Ready(());
        } else {
            // The next poll starts the time again.
            self.allowance.restart();
            self.warned = false;
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::future::poll_fn;

    use super::*;

    const TIME: Duration = Duration::from_secs(30);

    /// Waits until the visitor is too slow, failing the test if that takes
    /// polls without end: those would keep paused time from passing.
    async fn late(pace: &mut Pace, pause: Option<Duration>) {
        let mut polls = 0;
        poll_fn(|cx| {
            polls = u32::strict_add(polls, 1);
            assert!(polls < 1000, "polled without end");
            pace.poll_late(cx, pause)
        })
        .await;
    }

    /// Waits for the next bytes, `lasting` long; whether that was too long.
    async fn late_after(pace: &mut Pace, lasting: Duration) -> bool {
        tokio::time::timeout(lasting, late(pace, None))
            .await
            .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_sends_nothing_is_late_after_the_time() {
        let mut pace = Pace::new(TIME);
        let start = Instant::now();

        late(&mut pace, None).await;

        assert_eq!(start.elapsed(), TIME);
    }

    #[tokio::test(start_paused = true)]
    async fn a_renewed_allowance_keeps_the_bytes_that_passed() {
        let mut allowance = Allowance::new(10, TIME);
        allowance.renew();
        assert_eq!(allowance.due(), None, "nobody waits");
        assert!(!allowance.passed(4));
        allowance.wait();
        tokio::time::advance(TIME / 2).await;

        allowance.renew();

        assert_eq!(allowance.due(), Some(Instant::now() + TIME));
        assert!(allowance.passed(6));
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_short_of_the_minimum_buy_no_time() {
        let mut pace = Pace::new(TIME);
        let start = Instant::now();
        for _ in 0..2 {
            assert!(!late_after(&mut pace, Duration::from_secs(10)).await);
            pace.received(MIN_UPLOAD / 2 - 1);
        }

        late(&mut pace, None).await;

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

        late(&mut pace, None).await;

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

        late(&mut pace, None).await;

        assert_eq!(start.elapsed(), Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_may_pause_is_late_once_it_was_silent_that_long() {
        let pause = Some(Duration::from_secs(90));
        let mut pace = Pace::new(TIME);
        let start = Instant::now();
        late(&mut pace, pause).await;
        assert_eq!(start.elapsed(), Duration::from_secs(90));

        // A byte ends the silence.
        let mut pace = Pace::new(TIME);
        assert!(
            tokio::time::timeout(Duration::from_secs(80), late(&mut pace, pause))
                .await
                .is_err()
        );
        pace.received(1);
        let start = Instant::now();
        late(&mut pace, pause).await;
        // Looked at when 10 s, 40 s, 70 s and 100 s have passed.
        assert_eq!(start.elapsed(), Duration::from_secs(100));
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_pause_the_whole_minimum_has_to_come_in_the_whole_time() {
        let mut pace = Pace::new(TIME);
        pace.received(MIN_UPLOAD - 1);
        let paused = late(&mut pace, Some(Duration::MAX));
        assert!(
            tokio::time::timeout(Duration::from_secs(31), paused)
                .await
                .is_err()
        );
        // One second into the second round; what came in the first one does
        // not count.
        pace.received(1);
        let start = Instant::now();

        late(&mut pace, None).await;

        assert_eq!(start.elapsed(), Duration::from_secs(29));
    }

    #[tokio::test(start_paused = true)]
    async fn the_visitor_is_late_only_after_everyone_else_had_a_turn() {
        let mut pace = Pace::new(TIME);
        for _ in 0..2 {
            assert!(!late_after(&mut pace, Duration::ZERO).await);
            tokio::time::advance(TIME).await;

            let mut polls = Vec::new();
            for _ in 0..2 {
                polls.push(poll_fn(|cx| Poll::Ready(pace.poll_late(cx, None).is_ready())).await);
            }

            assert_eq!(polls, [false, true]);
            // And again after new bytes.
            pace.received(MIN_UPLOAD);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_time_too_far_off_for_the_clock_is_up_at_once() {
        let mut pace = Pace::new(Duration::MAX);

        assert!(late_after(&mut pace, Duration::from_secs(1)).await);
    }
}
