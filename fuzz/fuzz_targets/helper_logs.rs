//! Reads arbitrary bytes as what journalctl prints for a read of an app's
//! logs (ADR 0015), handed over in pieces of a size the input picks. The
//! answer must fit one helper frame, keep each message and the entries to
//! their limits, and not depend on how the output was cut.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_core::{AppName, LogCursor, RequestId};
use rakitra_helper::fuzzing::read_journal;
use rakitra_ipc::Envelope;
use rakitra_ipc::helper::{
    HELPER_MAX_FRAME_LEN, HelperResponse, MAX_LOG_ENTRIES_LEN, MAX_LOG_MESSAGE_LEN, helper_limits,
};

fuzz_target!(|data: &[u8]| {
    let Some((&[chunk, line], output)) = data.split_first_chunk::<2>() else {
        return;
    };
    let app: AppName = "web".parse().expect("a valid name");
    let after: LogCursor = "s=0".parse().expect("a valid cursor");
    // Small limits, so that short inputs reach them.
    let line = usize::from(line).saturating_mul(8).max(1);
    let total = output.len().saturating_sub(usize::from(chunk));
    let answer = read_journal(
        &app,
        Some(after.clone()),
        output,
        usize::from(chunk),
        line,
        total,
    );
    let whole = read_journal(&app, Some(after.clone()), output, output.len(), line, total);
    assert_eq!(answer, whole, "the pieces changed the answer");

    let HelperResponse::Logs { entries, cursor } = &answer else {
        panic!("not logs: {answer:?}");
    };
    // A read after a cursor never loses it.
    assert!(cursor.is_some());
    let mut len = 0usize;
    for entry in entries {
        assert!(
            entry.message.len() <= MAX_LOG_MESSAGE_LEN,
            "{}",
            entry.message.len()
        );
        assert!(entry.priority.is_none_or(|priority| priority <= 7));
        let json = serde_json::to_vec(entry).expect("an entry encodes");
        len = len.saturating_add(json.len()).saturating_add(1);
    }
    assert!(len <= MAX_LOG_ENTRIES_LEN, "{len}");
    let payload = Envelope::new(RequestId::generate(), answer.clone())
        .to_payload(helper_limits())
        .expect("the answer encodes within the helper's limits");
    assert!(payload.len() <= HELPER_MAX_FRAME_LEN);
    let back = Envelope::<HelperResponse>::from_payload(&payload).expect("the answer decodes");
    assert_eq!(back.body(), &answer);
});
