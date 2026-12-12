//! Decodes arbitrary bytes as a build spec and builds the `systemd-run`
//! command lines the root helper would run (ADR 0012). Whatever decodes
//! must give lines that run as the app's user in the app's build unit,
//! whose words systemd reads as plain text (no `$` or `%` beyond the fixed
//! CPU quota), and whose program is `rm`, `cp` or the named toolchain's.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_helper::fuzzing::build_commands;
use rakitra_ipc::helper::BuildSpec;

fuzz_target!(|data: &[u8]| {
    let Ok(spec) = serde_json::from_slice::<BuildSpec>(data) else {
        return;
    };
    let commands = build_commands(&spec);
    assert_eq!(commands.len(), spec.steps.as_slice().len() + 2);
    let unit = format!("--unit=rakitra-build-{}", spec.app);
    let user = format!("--property=User=rk-{}", spec.app);
    let toolchain_bin = format!("/srv/rakitra/toolchains/{}/bin/", spec.toolchain);
    for line in &commands {
        assert_eq!(line[0], "/usr/bin/systemd-run");
        assert_eq!(line.iter().filter(|word| **word == unit).count(), 1);
        assert_eq!(line.iter().filter(|word| **word == user).count(), 1);
        assert_eq!(line.iter().filter(|word| word.starts_with("--property=User=")).count(), 1);
        for word in line {
            assert!(!word.contains('$'), "{word}");
            assert!(!word.contains('%') || word == "--property=CPUQuota=200%", "{word}");
            assert!(!word.chars().any(char::is_control), "{word:?}");
        }
        let split = line.iter().position(|word| word == "--").expect("options end with --");
        assert!(line[1..split].iter().all(|word| word.starts_with("--")));
        let program = &line[split + 1];
        assert!(
            program == "/bin/rm" || program == "/bin/cp" || program.starts_with(&toolchain_bin),
            "{program}"
        );
        assert!(!program.contains(".."), "{program}");
    }
});
