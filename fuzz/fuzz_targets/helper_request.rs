//! Decodes arbitrary bytes as a request to the root helper, with the
//! helper's own limits. Only allowlisted requests may decode, and anything
//! that decodes must encode and decode back to the same request.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_ipc::Envelope;
use rakitra_ipc::helper::{HELPER_MAX_FRAME_LEN, HelperRequest, helper_limits};

fuzz_target!(|data: &[u8]| {
    if data.len() > HELPER_MAX_FRAME_LEN {
        return;
    }
    let Ok(request) = Envelope::<HelperRequest>::from_payload(data) else {
        return;
    };
    // Every variant is named, so a new request fails to build here until
    // this target is looked at again.
    match request.body() {
        HelperRequest::Ping
        | HelperRequest::Version
        | HelperRequest::CreateAppUser { .. }
        | HelperRequest::DeleteAppUser { .. }
        | HelperRequest::WriteUnit { .. }
        | HelperRequest::RemoveUnit { .. }
        | HelperRequest::Service { .. }
        | HelperRequest::InstallEnvFile { .. }
        | HelperRequest::RemoveAppData { .. }
        | HelperRequest::RunBuild { .. } => {}
        HelperRequest::FetchGit { spec } => {
            if spec.auth.is_some() {
                // The token is in the JSON, never in what may be logged.
                assert!(format!("{request:?}").contains("GitToken(..)"));
            }
        }
    }
    let payload = request
        .to_payload(helper_limits())
        .expect("a decoded request encodes again");
    let again = Envelope::<HelperRequest>::from_payload(&payload)
        .expect("an encoded request decodes again");
    assert_eq!(again, request);
});
