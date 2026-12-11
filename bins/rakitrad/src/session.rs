//! Session policy (step 2.2, `docs/04-security.md`): how long a session
//! lasts, idle and in all, and how long its sudo window stays open.

/// A session unused this long ends: 30 minutes.
pub const IDLE_TIMEOUT_MS: i64 = 30 * 60 * 1000;

/// A session ends this long after it opened, however much it is used: 12
/// hours.
pub const ABSOLUTE_TIMEOUT_MS: i64 = 12 * 60 * 60 * 1000;

/// Sensitive actions are allowed this long after signing in or
/// re-authenticating: 10 minutes.
pub const SUDO_WINDOW_MS: i64 = 10 * 60 * 1000;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_timeouts_are_the_documented_ones() {
        // docs/04-security.md: 30 minutes idle, 12 hours in all, and a
        // sudo window of 10 minutes.
        assert_eq!(IDLE_TIMEOUT_MS, 1_800_000);
        assert_eq!(ABSOLUTE_TIMEOUT_MS, 43_200_000);
        assert_eq!(SUDO_WINDOW_MS, 600_000);
    }
}
