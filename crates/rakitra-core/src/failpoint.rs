//! Fault injection for tests (docs/dev/testing.md#fault-injection).
//!
//! [`inject`] stands between a fallible call and its `?`: it hands back the
//! call's own result unless a test armed the named failpoint, and then the
//! error the call site supplies instead. That is how a test reaches error
//! paths no real failure can be provoked for, such as a pragma SQLite
//! refuses or a `/proc/self` that cannot be read.
//!
//! Only the `failpoints` feature can arm anything. Without it [`inject`]
//! hands back the result untouched and the arming API does not exist, and a
//! release build refuses the feature (see lib.rs).
//!
//! Armed failpoints are global to the process. Tests that arm them live in
//! a test binary of their own (`tests/failpoints.rs`) and take [`serial`]
//! first, so they neither run at once nor reach any other test.

/// Returns `result`, or `Err(fail())` instead while the failpoint `name` is
/// armed.
///
/// # Errors
///
/// `result`'s own error, or the injected one.
#[inline]
pub fn inject<T, E>(
    name: &'static str,
    result: Result<T, E>,
    fail: impl FnOnce() -> E,
) -> Result<T, E> {
    #[cfg(feature = "failpoints")]
    if armed::is_armed(name) {
        return Err(fail());
    }
    #[cfg(not(feature = "failpoints"))]
    let _ = (name, fail);
    result
}

#[cfg(feature = "failpoints")]
pub use armed::{Armed, arm, serial};

#[cfg(feature = "failpoints")]
mod armed {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    /// The failpoints armed now; a name armed twice is listed twice.
    static ARMED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

    /// Held by each test that arms failpoints.
    static SERIAL: Mutex<()> = Mutex::new(());

    /// A test that failed while holding a lock must not fail the next one.
    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn is_armed(name: &str) -> bool {
        lock(&ARMED).contains(&name)
    }

    /// A failpoint armed until this is dropped, even when the test panics.
    #[derive(Debug)]
    #[must_use = "the failpoint is disarmed when this is dropped"]
    pub struct Armed {
        name: &'static str,
    }

    impl Drop for Armed {
        fn drop(&mut self) {
            let mut armed = lock(&ARMED);
            // Always found: `arm` listed it, and only this guard removes it.
            let at = armed.iter().position(|name| *name == self.name);
            let _ = at.map(|at| armed.swap_remove(at));
        }
    }

    /// Arms the failpoint `name`.
    pub fn arm(name: &'static str) -> Armed {
        lock(&ARMED).push(name);
        Armed { name }
    }

    /// Runs the tests that arm failpoints one at a time: hold this first.
    pub fn serial() -> MutexGuard<'static, ()> {
        lock(&SERIAL)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn refused() -> &'static str {
        "injected"
    }

    #[test]
    fn an_unarmed_failpoint_hands_back_the_result() {
        assert_eq!(inject("core.test.idle", Ok::<_, &str>(1), refused), Ok(1));
        assert_eq!(
            inject("core.test.idle", Err::<u8, _>("real"), refused),
            Err("real")
        );
    }

    #[cfg(feature = "failpoints")]
    #[test]
    fn an_armed_failpoint_replaces_the_result_until_disarmed() {
        let _serial = serial();
        let armed = arm("core.test.armed");

        assert_eq!(
            inject("core.test.armed", Ok::<_, &str>(1), refused),
            Err("injected")
        );
        assert_eq!(inject("core.test.other", Ok::<_, &str>(1), refused), Ok(1));

        drop(armed);
        assert_eq!(inject("core.test.armed", Ok::<_, &str>(1), refused), Ok(1));
    }

    #[cfg(feature = "failpoints")]
    #[test]
    fn a_name_armed_twice_stays_armed_until_both_are_dropped() {
        let _serial = serial();
        let first = arm("core.test.twice");
        let second = arm("core.test.twice");

        drop(first);
        assert!(armed::is_armed("core.test.twice"));
        drop(second);
        assert!(!armed::is_armed("core.test.twice"));
    }

    #[cfg(feature = "failpoints")]
    #[test]
    fn a_test_that_panics_while_armed_disarms_and_frees_the_lock() {
        let outcome = std::thread::spawn(|| {
            let _serial = serial();
            let _armed = arm("core.test.panic");
            panic!("a failing test");
        })
        .join();

        assert!(outcome.is_err());
        let _serial = serial();
        assert!(!armed::is_armed("core.test.panic"));
    }
}
