//! Parses arbitrary text as every kind of domain id. Only the canonical form may
//! parse, so anything that parses must print back to the same text.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_core::{
    AppId, AuditEventId, CertificateId, DeploymentId, DomainId, EnvironmentId, ProjectId, ReleaseId, RequestId, ServerId,
    SessionId, UserId,
};

fuzz_target!(|text: &str| {
    if let Ok(id) = text.parse::<RequestId>() {
        assert_eq!(id.to_string(), text);
    }
    if let Ok(id) = text.parse::<AuditEventId>() {
        assert_eq!(id.to_string(), text);
    }
    // The other kinds share one parser; each is checked all the same.
    let others = [
        text.parse::<ServerId>().map(|id| id.to_string()),
        text.parse::<ProjectId>().map(|id| id.to_string()),
        text.parse::<EnvironmentId>().map(|id| id.to_string()),
        text.parse::<AppId>().map(|id| id.to_string()),
        text.parse::<DomainId>().map(|id| id.to_string()),
        text.parse::<CertificateId>().map(|id| id.to_string()),
        text.parse::<UserId>().map(|id| id.to_string()),
        text.parse::<SessionId>().map(|id| id.to_string()),
        text.parse::<ReleaseId>().map(|id| id.to_string()),
        text.parse::<DeploymentId>().map(|id| id.to_string()),
    ];
    for id in others.into_iter().flatten() {
        assert_eq!(id, text);
    }
});
