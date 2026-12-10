//! Reads arbitrary bytes as a stream of frames and decodes each payload,
//! with a small link limit so the size checks are exercised too.

#![no_main]

mod message;

use std::sync::LazyLock;
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use message::Message;
use rakitra_ipc::{Envelope, Limits, read_frame};
use tokio::runtime::Runtime;

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
});

fuzz_target!(|data: &[u8]| {
    let limits = Limits::new(4096, Duration::from_secs(1)).expect("valid limits");
    RUNTIME.block_on(async {
        let mut stream = data;
        while let Ok(payload) = read_frame(&mut stream, limits).await {
            assert!(!payload.is_empty() && payload.len() <= limits.max_len());
            let _decoded = Envelope::<Message>::from_payload(&payload);
        }
    });
});
