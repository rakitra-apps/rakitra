//! Decodes arbitrary bytes as a fetch spec and builds the `systemd-run`
//! command line the root helper would run (ADR 0011, amendment 3.5b).
//! Whatever decodes must give a line that runs `git clone` as the app's
//! user in the app's build unit, whose words systemd reads as plain text
//! (no `$` or `%`), and whose URL and branch git can never read as an
//! option.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_helper::fuzzing::fetch_command;
use rakitra_ipc::helper::FetchSpec;

fuzz_target!(|data: &[u8]| {
    let Ok(spec) = serde_json::from_slice::<FetchSpec>(data) else {
        return;
    };
    let line = fetch_command(&spec);
    let unit = format!("--unit=rakitra--build-{}", spec.app);
    let user = format!("--property=User=rk-{}", spec.app);
    assert_eq!(line[0], "/usr/bin/systemd-run");
    assert_eq!(line.iter().filter(|word| **word == unit).count(), 1);
    assert_eq!(line.iter().filter(|word| **word == user).count(), 1);
    assert_eq!(line.iter().filter(|word| word.starts_with("--property=User=")).count(), 1);
    for word in &line {
        assert!(!word.contains('$'), "{word}");
        assert!(!word.contains('%'), "{word}");
        assert!(!word.chars().any(char::is_control), "{word:?}");
    }
    let split = line.iter().position(|word| word == "--").expect("options end with --");
    assert!(line[1..split].iter().all(|word| word.starts_with("--")));
    let fetch = format!("/var/cache/rakitra-build/{}/fetch", spec.app);
    let branch = format!("--branch={}", spec.branch);
    let url = spec.url.to_string();
    let expected: Vec<&str> = vec![
        "/usr/bin/git",
        "clone",
        "--depth=1",
        "--single-branch",
        "--no-tags",
        &branch,
        "--",
        &url,
        &fetch,
    ];
    assert_eq!(line[split + 1..], expected[..]);
    assert!(url.starts_with("https://"), "{url}");
    assert!(!spec.branch.as_str().starts_with('-'), "{}", spec.branch);
});
