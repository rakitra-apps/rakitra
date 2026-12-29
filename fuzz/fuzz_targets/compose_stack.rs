//! Reads arbitrary text as the Compose file of a stack, as `rakitrad` does
//! with what a request sends (ADR 0050). It must end on every input, and
//! what it accepts stays within the caps.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_build::stack;

fuzz_target!(|text: &str| {
    if let Ok(services) = stack(text) {
        assert!(text.len() <= 64 * 1024);
        assert!(!services.is_empty());
    }
});
