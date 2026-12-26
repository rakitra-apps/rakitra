//! Decodes arbitrary bytes as a DNS response, as the propagation check does
//! with what a name server sends (ADR 0042). It must end on every input, and
//! what it accepts stays within the caps.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_dns::{MESSAGE_MAX, WireError, decode_response};

fuzz_target!(|data: &[u8]| {
    match decode_response(data) {
        Ok(response) => {
            assert!(data.len() <= MESSAGE_MAX);
            assert!(response.answers.len() + response.authority.len() <= 64);
            assert!(response.question.len() <= 253);
        }
        Err(WireError::TooLarge | WireError::Malformed) => {}
    }
});
