//! Decodes arbitrary bytes as an IPC payload. Anything that decodes must
//! encode and decode back to the same envelope.

#![no_main]

mod message;

use libfuzzer_sys::fuzz_target;
use message::Message;
use rakitra_ipc::{Envelope, Limits, MAX_FRAME_LEN};

fuzz_target!(|data: &[u8]| {
    let Ok(envelope) = Envelope::<Message>::from_payload(data) else {
        return;
    };
    let limits =
        Limits::new(MAX_FRAME_LEN, std::time::Duration::from_secs(1)).expect("valid limits");
    let payload = envelope
        .to_payload(limits)
        .expect("a decoded envelope encodes again");
    let again =
        Envelope::<Message>::from_payload(&payload).expect("an encoded envelope decodes again");
    assert_eq!(again, envelope);
});
