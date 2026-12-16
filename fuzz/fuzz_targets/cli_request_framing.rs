//! Reads arbitrary bytes as the requests `rakitra bridge` takes from stdin
//! (ADR 0016). Read whole or a byte at a time, the requests and how
//! reading them ends are the same; what is passed on is always the start
//! of the input, so the bridge never sends a byte the client did not; a
//! head is never over its limit.

#![no_main]

use std::io::{BufRead, BufReader, Cursor};

use libfuzzer_sys::fuzz_target;
use rakitra::framing::{self, Head, MAX_HEAD};

/// The heads and bodies read, the bytes passed on, and the error if any.
fn requests(input: &mut dyn BufRead) -> (Vec<(Head, Vec<u8>)>, Vec<u8>, Option<String>) {
    let mut seen = Vec::new();
    let mut passed = Vec::new();
    loop {
        let head = match framing::read_head(input) {
            Ok(Some(head)) => head,
            Ok(None) => return (seen, passed, None),
            Err(error) => return (seen, passed, Some(error.to_string())),
        };
        assert!(head.bytes.len() <= MAX_HEAD);
        assert!(head.bytes.ends_with(b"\r\n\r\n"));
        passed.extend_from_slice(&head.bytes);
        let mut body = Vec::new();
        let outcome = framing::copy_body(input, head.body, &mut body);
        passed.extend_from_slice(&body);
        seen.push((head, body));
        if let Err(error) = outcome {
            return (seen, passed, Some(error.to_string()));
        }
    }
}

fuzz_target!(|bytes: &[u8]| {
    let whole = requests(&mut Cursor::new(bytes));
    let byte_by_byte = requests(&mut BufReader::with_capacity(1, Cursor::new(bytes)));
    assert_eq!(whole, byte_by_byte);
    let (_, passed, error) = whole;
    assert!(bytes.starts_with(&passed));
    if error.is_none() {
        assert_eq!(passed, bytes);
    }
});
