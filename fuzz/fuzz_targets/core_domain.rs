//! Parses arbitrary text as every domain value type. Whatever parses must
//! have one spelling: names, paths, ports and quotas print back as the
//! text they came from, and hostnames, domains and memory sizes, which have a
//! canonical form, parse again to the same value. A Git token parses only
//! as visible ASCII and never shows in `Debug`.

#![no_main]

use std::path::Component;

use libfuzzer_sys::fuzz_target;
use rakitra_core::{
    AppName, AppPort, CommandArg, CpuQuota, DomainHost, EnvVarName, EnvironmentName, GitBranch,
    GitToken, GitUrl, GitUsername, Hostname, MAX_GIT_TOKEN_LEN, MemorySize, ProjectName,
    ReleasePath, ServerName, Username, WildcardHost,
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
    exact::<Username>(text);
    exact::<EnvVarName>(text);
    exact::<CommandArg>(text);
    exact::<AppPort>(text);
    exact::<CpuQuota>(text);
    if let Ok(quota) = text.parse::<CpuQuota>() {
        assert_eq!(CpuQuota::try_from(quota.percent()), Ok(quota));
    }
    exact::<ReleasePath>(text);
    if let Ok(path) = text.parse::<ReleasePath>() {
        assert!(
            path.as_path()
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        );
    }
    if let Ok(host) = text.parse::<Hostname>() {
        assert!(host.as_str().len() <= 253);
        assert!(
            !host
                .as_str()
                .bytes()
                .any(|b| b.is_ascii_uppercase() || !b.is_ascii())
        );
        assert_eq!(host.as_str().parse::<Hostname>().ok(), Some(host));
    }
    if let Ok(wildcard) = text.parse::<WildcardHost>() {
        assert!(wildcard.to_string().len() <= 253);
        assert_eq!(
            wildcard.to_string().parse::<WildcardHost>().ok(),
            Some(wildcard)
        );
    }
    if let Ok(domain) = text.parse::<DomainHost>() {
        assert_eq!(domain.is_wildcard(), text.starts_with("*."));
        assert_eq!(
            domain.to_string().parse::<DomainHost>().ok(),
            Some(domain.clone())
        );
        if let DomainHost::Wildcard(wildcard) = &domain {
            let base = wildcard.base().clone();
            assert_eq!(WildcardHost::try_from(base).ok().as_ref(), Some(wildcard));
        }
    }
    exact::<GitBranch>(text);
    if let Ok(branch) = text.parse::<GitBranch>() {
        assert!(!branch.as_str().starts_with('-'));
        assert_ne!(branch.as_str(), "HEAD");
    }
    if let Ok(url) = text.parse::<GitUrl>() {
        let url_text = url.to_string();
        assert!(url_text.len() <= 512);
        assert!(url_text.starts_with("https://"));
        assert!(!url_text.contains(['%', '$', '?', '#', '\\', ' ']));
        let authority = &url_text["https://".len()..];
        let authority = authority.split('/').next().unwrap_or_default();
        assert!(!authority.contains('@'));
        assert_eq!(url_text.parse::<GitUrl>().ok(), Some(url));
    }
    if let Ok(url) = text.parse::<GitUrl>() {
        // The same URL is always its own origin.
        assert!(url.same_origin(&url));
    }
    // A user name never holds the `:` that ends it in a Basic header.
    exact::<GitUsername>(text);
    if let Ok(name) = text.parse::<GitUsername>() {
        assert!(!name.as_str().contains(':'));
    }
    // A token is visible ASCII only, and its Debug never shows it.
    if let Ok(token) = text.parse::<GitToken>() {
        assert_eq!(token.expose_secret(), text);
        assert!((1..=MAX_GIT_TOKEN_LEN).contains(&text.len()));
        assert!(text.bytes().all(|byte| byte.is_ascii_graphic()));
        assert_eq!(format!("{token:?}"), "GitToken(..)");
    }
    if let Ok(size) = text.parse::<MemorySize>() {
        assert_eq!(MemorySize::try_from(size.bytes()), Ok(size));
        assert!((MemorySize::MIN..=MemorySize::MAX).contains(&size));
        assert_eq!(size.to_string().parse::<MemorySize>().ok(), Some(size));
    }
});
