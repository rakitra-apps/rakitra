//! How long a worker waits before it connects again.

use std::time::Duration;

/// The first wait.
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait, before jitter.
const LONGEST: Duration = Duration::from_secs(60);

/// Doubling waits from one second to one minute, each stretched by up to a
/// quarter at random so that workers that lost main together do not come
/// back together.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// A backoff with no failures.
    #[must_use]
    pub const fn new() -> Self {
        Self { failures: 0 }
    }

    /// The wait after one more failure.
    pub fn next_wait(&mut self) -> Duration {
        let base = Self::base(self.failures);
        self.failures = self.failures.saturating_add(1);
        let mut random = [0_u8; 1];
        // Without randomness the waits are merely all the same.
        let _ = getrandom::fill(&mut random);
        let extra = base
            .checked_div(4)
            .unwrap_or_default()
            .mul_f64(f64::from(random[0]) / 255.0);
        base.saturating_add(extra)
    }

    /// A connection worked: the next failure waits the first time again.
    pub const fn reset(&mut self) {
        self.failures = 0;
    }

    /// The wait after `failures` earlier ones, without jitter.
    #[must_use]
    pub fn base(failures: u32) -> Duration {
        FIRST
            .checked_mul(2_u32.checked_pow(failures).unwrap_or(u32::MAX))
            .map_or(LONGEST, |wait| wait.min(LONGEST))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_up_to_a_minute() {
        let waits: Vec<u64> = (0..9).map(|n| Backoff::base(n).as_secs()).collect();

        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn a_huge_number_of_failures_does_not_overflow() {
        assert_eq!(Backoff::base(u32::MAX), LONGEST);
        assert_eq!(Backoff::base(40), LONGEST);
    }

    #[test]
    fn the_jitter_adds_at_most_a_quarter() {
        let mut backoff = Backoff::new();
        for failures in 0..20 {
            let base = Backoff::base(failures);

            let wait = backoff.next_wait();

            assert!(wait >= base && wait <= base + base / 4, "{wait:?}");
        }
    }

    #[test]
    fn a_connection_that_worked_starts_the_waits_over() {
        let mut backoff = Backoff::new();
        let _ = (
            backoff.next_wait(),
            backoff.next_wait(),
            backoff.next_wait(),
        );

        backoff.reset();

        assert!(backoff.next_wait() < Duration::from_secs(2));
    }
}
