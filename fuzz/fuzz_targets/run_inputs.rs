//! Feeds arbitrary bytes to the three text parsers `rakitra-run` runs as
//! root before it drops privileges: the env file, `/proc/self/mountinfo`
//! and `/etc/passwd` (ADR 0039). None may panic, and what they accept must
//! keep its promises.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_run::{envfile, mounts, passwd};

fuzz_target!(|data: &[u8]| {
    if let Ok(vars) = envfile::parse(data) {
        for (name, _) in &vars {
            assert!(!name.is_empty() && !name.contains('='), "bad name {name:?}");
        }
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(points) = mounts::mount_points(text) {
        for point in &points {
            assert!(point.is_absolute(), "relative mount point {point:?}");
        }
    }
    if let Ok(account) = passwd::parse(text, "rk-web") {
        assert!(account.uid != 0 && account.gid != 0);
    }
});
