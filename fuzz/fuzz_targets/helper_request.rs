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
        | HelperRequest::AllocateSubIds { .. }
        | HelperRequest::PullImage { .. }
        | HelperRequest::BuildImage { .. }
        | HelperRequest::RemoveImages { .. }
        | HelperRequest::WriteContainerUnit { .. }
        | HelperRequest::WriteUnit { .. }
        | HelperRequest::RemoveUnit { .. }
        | HelperRequest::Service { .. }
        | HelperRequest::InstallEnvFile { .. }
        | HelperRequest::RemoveAppData { .. }
        | HelperRequest::RunBuild { .. }
        | HelperRequest::ReadLogs { .. }
        | HelperRequest::HostUsage
        | HelperRequest::AppUsage { .. }
        | HelperRequest::ReadBuildLog { .. }
        | HelperRequest::PublishSite { .. }
        | HelperRequest::RemoveSite { .. }
        | HelperRequest::PruneSites { .. }
        | HelperRequest::ApplyConnections { .. }
        | HelperRequest::ApplyFirewall { .. }
        | HelperRequest::ConfirmFirewall
        | HelperRequest::Harden { .. }
        | HelperRequest::ServerManagement
        | HelperRequest::LowerServerManagement { .. }
        | HelperRequest::Inventory { .. }
        | HelperRequest::ContainerAction { .. }
        | HelperRequest::InspectContainer { .. }
        | HelperRequest::ContainerUsage { .. }
        | HelperRequest::ContainerLogs { .. }
        | HelperRequest::ListServices { .. }
        | HelperRequest::ControlService { .. }
        | HelperRequest::ServiceLogs { .. }
        | HelperRequest::CreateContainer { .. }
        | HelperRequest::CreatePod { .. }
        | HelperRequest::WriteContainerItem { .. }
        | HelperRequest::ContainerItems { .. }
        | HelperRequest::OpenTerminal { .. }
        | HelperRequest::ReadTerminal { .. }
        | HelperRequest::WriteTerminal { .. }
        | HelperRequest::CloseTerminal { .. }
        | HelperRequest::PullServerImage { .. }
        | HelperRequest::TagServerImage { .. }
        | HelperRequest::PushServerImage { .. }
        | HelperRequest::RemoveServerImage { .. }
        | HelperRequest::PruneServerImages { .. }
        | HelperRequest::CreateVolume { .. }
        | HelperRequest::RemoveVolume { .. }
        | HelperRequest::PruneVolumes { .. }
        | HelperRequest::CreateNetwork { .. }
        | HelperRequest::RemoveNetwork { .. }
        | HelperRequest::PruneNetworks { .. }
        | HelperRequest::BuildServerImage { .. }
        | HelperRequest::RegistryLogout { .. }
        | HelperRequest::Registries
        | HelperRequest::WriteDatabaseUnit { .. }
        | HelperRequest::DatabaseService { .. }
        | HelperRequest::RemoveDatabaseUnit { .. }
        | HelperRequest::CreateNativeDatabase { .. }
        | HelperRequest::DropNativeDatabase { .. }
        | HelperRequest::DumpDatabase { .. }
        | HelperRequest::RestoreDatabase { .. }
        | HelperRequest::RemoveDatabaseDump { .. } => {}
        HelperRequest::RegistryLogin { password, .. } => {
            assert_eq!(format!("{password:?}"), "RegistryPassword(..)");
        }
        HelperRequest::FetchGit { spec } => {
            if let Some(auth) = &spec.auth {
                // The token is in the JSON, never in what may be logged:
                // the credentials show the name and nothing else.
                let shown = format!("{auth:?}").replacen(&format!("{:?}", auth.username), "", 1);
                assert_eq!(shown, "GitAuth { username: , token: GitToken(..) }");
                assert!(format!("{request:?}").contains(&format!("{auth:?}")));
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
