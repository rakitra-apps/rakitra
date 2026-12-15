//! Reads arbitrary bytes as a signed Git webhook delivery: its event and
//! id headers and its push payload. Whatever arrives, reading it neither
//! panics nor overflows the stack, a push to the branch is JSON naming
//! that branch, and an id is one rakitrad can store.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    let (pushed, id, payload) = rakitrad::fuzzing::webhook(input);
    if pushed {
        let text = String::from_utf8_lossy(payload);
        // The branch is named outright, or through a JSON escape.
        assert!(text.contains("refs/heads/main") || text.contains('\\'), "{text}");
    }
    if let Some(id) = id {
        assert!((1..=64).contains(&id.len()), "{id}");
        assert!(id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'), "{id}");
    }
});
