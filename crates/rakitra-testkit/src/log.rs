//! Captures what the code under test logs, so a test can check that a
//! failure was reported, and so log arguments run (and are covered) at all:
//! without a subscriber, `tracing` never evaluates them.

use std::io;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tracing::level_filters::LevelFilter;
use tracing::subscriber::DefaultGuard;

/// Everything logged on this thread, at every level, while it lives.
///
/// The subscriber is the thread's default, so logs from other threads
/// (other tests, `spawn_blocking`) are not captured. A single-threaded tokio
/// test runs its spawned tasks on its own thread, so their logs are.
#[derive(Debug)]
pub struct Captured {
    buffer: Arc<Mutex<Vec<u8>>>,
    _guard: DefaultGuard,
}

impl Captured {
    /// The log so far, one event per line, without timestamps or colours.
    #[must_use]
    pub fn text(&self) -> String {
        let bytes = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Gives the process, once, a global subscriber that takes every event and
/// drops it.
///
/// `tracing` caches, per log site, whether any subscriber wants it. A site
/// first reached on a thread with no subscriber, while there is no global
/// one either, is cached as unwanted; if that happens while another thread
/// starts a [`capture`], the cache can outlive the capture's own update and
/// the captured test misses the line. Once this global subscriber exists,
/// every site is wanted. Test fixtures that run code which logs call this
/// first, so no site is reached before it; [`capture`] calls it too. A test
/// that runs code installing its own global subscriber (such as a binary's
/// `main_with_args`) calls this, or [`capture`], before that code.
pub fn init() {
    static GLOBAL: OnceLock<()> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        let everything = tracing_subscriber::fmt()
            .with_max_level(LevelFilter::TRACE)
            .with_writer(io::sink)
            .finish();
        // Fails only when the process already has one, installed before
        // any of these calls.
        let _ = tracing::subscriber::set_global_default(everything);
    });
}

/// Starts capturing this thread's log, after [`init`].
#[must_use]
pub fn capture() -> Captured {
    init();
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&buffer);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::TRACE)
        .without_time()
        .with_writer(move || Sink(Arc::clone(&writer)))
        .finish();
    Captured {
        buffer,
        _guard: tracing::subscriber::set_default(subscriber),
    }
}

/// Appends to the shared buffer.
struct Sink(Arc<Mutex<Vec<u8>>>);

impl io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn every_level_is_captured_with_its_fields() {
        let log = capture();

        tracing::trace!(detail = 1, "tracing");
        tracing::debug!("debugging");
        tracing::info!(name = "x", "informing");
        tracing::warn!(error = %"broken", "warning");
        tracing::error!("failing");

        let text = log.text();
        for expected in [
            "TRACE",
            "tracing detail=1",
            "DEBUG",
            "debugging",
            "INFO",
            "informing name=\"x\"",
            "WARN",
            "warning error=broken",
            "ERROR",
            "failing",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert_eq!(text.lines().count(), 5, "{text}");
    }

    #[test]
    fn nothing_is_captured_after_the_capture_ends() {
        let log = capture();
        tracing::info!("kept");
        let first = log.text();
        drop(log);

        let again = capture();
        tracing::info!("separate");

        assert!(first.contains("kept"));
        assert!(!again.text().contains("kept"), "{}", again.text());
        assert!(again.text().contains("separate"));
    }

    #[test]
    fn logs_from_other_threads_are_left_out() {
        let log = capture();

        std::thread::spawn(|| tracing::info!("elsewhere"))
            .join()
            .unwrap();
        tracing::info!("here");

        assert!(!log.text().contains("elsewhere"), "{}", log.text());
        assert!(log.text().contains("here"));
    }

    #[test]
    fn init_installs_one_global_subscriber_and_can_run_again() {
        init();
        init();

        // A new thread has no default of its own, so it sees the global one.
        let global = std::thread::spawn(|| {
            tracing::dispatcher::get_default(|dispatch| {
                !dispatch.is::<tracing::subscriber::NoSubscriber>()
            })
        })
        .join()
        .unwrap();
        assert!(global, "no global subscriber");
    }

    #[test]
    fn the_sink_takes_every_byte() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let mut sink = Sink(Arc::clone(&buffer));

        assert_eq!(sink.write(b"abc").unwrap(), 3);
        sink.flush().unwrap();

        assert_eq!(*buffer.lock().unwrap(), b"abc");
    }
}
