//! Reads arbitrary bytes as a signed Git webhook delivery: its event and
//! id headers and its push payload. Whatever arrives, reading it neither
//! panics nor overflows the stack, a push to the branch is JSON naming
//! that branch, and an id is one rakitrad can store.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    let _ = rakitrad::fuzzing::webhook(input);
});
