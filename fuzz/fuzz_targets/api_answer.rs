//! Decodes arbitrary bytes as each answer of rakitrad's API, as a client
//! does. A value a client can decode either encodes back to itself or holds
//! an `Unknown` value, which only a later server sends and no client
//! encodes.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_api::{
    ErrorBody, ErrorCode, Health, HealthStatus, Role, SessionInfo, Sessions, UserInfo, Users,
    VersionInfo,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

fn round_trip<T>(data: &[u8], unknown: impl Fn(&T) -> bool)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let Ok(value) = serde_json::from_slice::<T>(data) else {
        return;
    };
    match serde_json::to_vec(&value) {
        Ok(json) => {
            assert!(!unknown(&value), "{value:?} encoded");
            let again: T = serde_json::from_slice(&json).expect("an encoded answer decodes");
            assert_eq!(again, value);
        }
        Err(_) => assert!(unknown(&value), "{value:?} did not encode"),
    }
}

fuzz_target!(|data: &[u8]| {
    round_trip::<Health>(data, |health| health.status == HealthStatus::Unknown);
    round_trip::<ErrorBody>(data, |body| body.error.code == ErrorCode::Unknown);
    round_trip::<VersionInfo>(data, |_| false);
    round_trip::<UserInfo>(data, |user| user.role == Role::Unknown);
    round_trip::<SessionInfo>(data, |session| session.user.role == Role::Unknown);
    round_trip::<Users>(data, |listed| {
        listed.users.iter().any(|user| user.role == Role::Unknown)
    });
    round_trip::<Sessions>(data, |listed| {
        listed.sessions.iter().any(|session| session.user.role == Role::Unknown)
    });
});
