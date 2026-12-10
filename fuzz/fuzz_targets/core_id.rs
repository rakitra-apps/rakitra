//! Parses arbitrary text as the domain ids. Only the canonical form may
//! parse, so anything that parses must print back to the same text.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_core::{AuditEventId, RequestId};

fuzz_target!(|text: &str| {
    if let Ok(id) = text.parse::<RequestId>() {
        assert_eq!(id.to_string(), text);
    }
    if let Ok(id) = text.parse::<AuditEventId>() {
        assert_eq!(id.to_string(), text);
    }
});
