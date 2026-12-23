//! Failing the n-th database call, for tests of code that uses the
//! database (docs/dev/testing.md#fault-injection).
//!
//! Every use of the database by another crate is a read or a write, and
//! each has an error arm in its caller. [`Database::fail_call`] makes one
//! chosen call fail, so a test can walk an operation call by call and reach
//! every one of those arms. Without the `testing` feature this is an empty
//! type and [`Faults::check`] always passes; a release build never has it.

use crate::DbError;

#[cfg(feature = "testing")]
mod armed {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Counts the calls and knows which one fails.
    #[derive(Debug)]
    pub(super) struct Counters {
        made: AtomicU64,
        failing: AtomicU64,
    }

    impl Counters {
        pub(super) fn new() -> Self {
            Self {
                made: AtomicU64::new(0),
                failing: AtomicU64::new(u64::MAX),
            }
        }

        pub(super) fn arm(&self, n: u64) {
            self.failing.store(n, Ordering::SeqCst);
            self.made.store(0, Ordering::SeqCst);
        }

        pub(super) fn made(&self) -> u64 {
            self.made.load(Ordering::SeqCst)
        }

        pub(super) fn due(&self) -> bool {
            self.made.fetch_add(1, Ordering::SeqCst) == self.failing.load(Ordering::SeqCst)
        }
    }
}

/// The fault state of one [`crate::Database`].
#[cfg(feature = "testing")]
#[derive(Debug, Clone)]
pub(crate) struct Faults(std::sync::Arc<armed::Counters>);

/// Nothing to inject without the `testing` feature.
#[cfg(not(feature = "testing"))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Faults;

impl Faults {
    #[cfg(feature = "testing")]
    pub(crate) fn new() -> Self {
        Self(std::sync::Arc::new(armed::Counters::new()))
    }

    #[cfg(not(feature = "testing"))]
    pub(crate) fn new() -> Self {
        Self
    }

    #[cfg(feature = "testing")]
    pub(crate) fn arm(&self, n: u64) {
        self.0.arm(n);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn made(&self) -> u64 {
        self.0.made()
    }

    /// Passes, or fails the call chosen with `Database::fail_call`.
    #[cfg(feature = "testing")]
    pub(crate) fn check(&self) -> Result<(), DbError> {
        if self.0.due() {
            Err(DbError::WriterStopped)
        } else {
            Ok(())
        }
    }

    /// Always passes.
    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    pub(crate) fn check(&self) -> Result<(), DbError> {
        Ok(())
    }
}
