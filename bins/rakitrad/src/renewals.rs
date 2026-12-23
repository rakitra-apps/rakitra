//! How often a domain may ask for a certificate order (ADR 0019): once per
//! 10 minutes, so `rakitra domain renew` cannot be used to hammer the CA.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use rakitra_core::DomainId;

/// How long a domain waits between two requests: 10 minutes.
pub(crate) const RENEW_INTERVAL_MS: i64 = 10 * 60 * 1000;

/// When each domain last asked, forgotten once the wait is over. At most
/// one entry per domain, and a server holds a bounded number of domains.
#[derive(Default)]
pub(crate) struct Renewals {
    asked: Mutex<HashMap<DomainId, i64>>,
}

impl Renewals {
    /// Lets `domain` ask at `now_unix_ms`, or says how many seconds it must
    /// still wait (at least 1, at most the whole interval, even when the
    /// clock went back).
    pub(crate) fn claim(&self, domain: DomainId, now_unix_ms: i64) -> Result<(), i64> {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        asked.retain(|_, at| now_unix_ms.saturating_sub(*at) < RENEW_INTERVAL_MS);
        if let Some(at) = asked.get(&domain) {
            let left = at
                .saturating_add(RENEW_INTERVAL_MS)
                .saturating_sub(now_unix_ms)
                .clamp(1, RENEW_INTERVAL_MS);
            return Err(left.saturating_add(999) / 1000);
        }
        asked.insert(domain, now_unix_ms);
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const AT: i64 = 1_000_000_000;

    #[test]
    fn the_interval_is_ten_minutes() {
        rakitra_testkit::log::init();
        assert_eq!(RENEW_INTERVAL_MS, 600_000);
    }

    #[test]
    fn a_domain_asks_once_per_interval() {
        rakitra_testkit::log::init();
        let renewals = Renewals::default();
        let domain = DomainId::generate();

        assert_eq!(renewals.claim(domain, AT), Ok(()));
        assert_eq!(renewals.claim(domain, AT + 1), Err(600));
        assert_eq!(renewals.claim(domain, AT + 1_000), Err(599));
        assert_eq!(renewals.claim(domain, AT + RENEW_INTERVAL_MS - 1), Err(1));
        assert_eq!(renewals.claim(domain, AT + RENEW_INTERVAL_MS), Ok(()));
    }

    #[test]
    fn domains_wait_on_their_own() {
        rakitra_testkit::log::init();
        let renewals = Renewals::default();

        assert_eq!(renewals.claim(DomainId::generate(), AT), Ok(()));
        assert_eq!(renewals.claim(DomainId::generate(), AT), Ok(()));
    }

    #[test]
    fn a_clock_that_went_back_never_holds_a_domain_longer_than_the_interval() {
        rakitra_testkit::log::init();
        let renewals = Renewals::default();
        let domain = DomainId::generate();
        renewals.claim(domain, AT).unwrap();

        assert_eq!(renewals.claim(domain, AT - 3_600_000), Err(600));
    }

    #[test]
    fn old_entries_are_forgotten() {
        rakitra_testkit::log::init();
        let renewals = Renewals::default();
        renewals.claim(DomainId::generate(), AT).unwrap();
        renewals
            .claim(DomainId::generate(), AT + RENEW_INTERVAL_MS)
            .unwrap();

        assert_eq!(renewals.asked.lock().unwrap().len(), 1);
    }
}
