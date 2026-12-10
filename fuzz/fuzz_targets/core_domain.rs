//! Parses arbitrary text as every domain value type. Whatever parses must
//! have one spelling: names, paths, ports and quotas print back as the
//! text they came from, and hostnames and memory sizes, which have a
//! canonical form, parse again to the same value.

#![no_main]

use std::path::Component;

use libfuzzer_sys::fuzz_target;
use rakitra_core::{
    AppName, AppPort, CpuQuota, EnvVarName, EnvironmentName, Hostname, MemorySize, ProjectName,
    ReleasePath, ServerName, WildcardHost,
};

/// Asserts that `text` parses as `T` only when it prints back unchanged.
fn exact<T: std::str::FromStr + std::fmt::Display>(text: &str) {
    if let Ok(value) = text.parse::<T>() {
        assert_eq!(value.to_string(), text);
    }
}

fuzz_target!(|text: &str| {
    exact::<ProjectName>(text);
    exact::<EnvironmentName>(text);
    exact::<AppName>(text);
    exact::<ServerName>(text);
    exact::<EnvVarName>(text);
    exact::<AppPort>(text);
    exact::<CpuQuota>(text);
    exact::<ReleasePath>(text);
    if let Ok(path) = text.parse::<ReleasePath>() {
        assert!(path.as_path().components().all(|c| matches!(c, Component::Normal(_))));
    }
    if let Ok(host) = text.parse::<Hostname>() {
        assert!(host.as_str().len() <= 253);
        assert!(!host.as_str().bytes().any(|b| b.is_ascii_uppercase() || !b.is_ascii()));
        assert_eq!(host.as_str().parse::<Hostname>().ok(), Some(host));
    }
    if let Ok(wildcard) = text.parse::<WildcardHost>() {
        assert!(wildcard.to_string().len() <= 253);
        assert_eq!(wildcard.to_string().parse::<WildcardHost>().ok(), Some(wildcard));
    }
    if let Ok(size) = text.parse::<MemorySize>() {
        assert!((MemorySize::MIN..=MemorySize::MAX).contains(&size));
        assert_eq!(size.to_string().parse::<MemorySize>().ok(), Some(size));
    }
});
