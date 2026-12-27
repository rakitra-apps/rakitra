//! Decodes arbitrary bytes as a container unit spec and renders the unit
//! the root helper would write (ADR 0045). Whatever decodes must render to
//! a unit whose lines are all the helper's own, whose container publishes
//! on the host's loopback only and keeps every default it did not ask to
//! relax.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_helper::fuzzing::render_container_unit;
use rakitra_ipc::helper::ContainerUnitSpec;

fuzz_target!(|data: &[u8]| {
    let Ok(spec) = serde_json::from_slice::<ContainerUnitSpec>(data) else {
        return;
    };
    let text = render_container_unit(&spec, 255);

    let mut bare = spec.clone();
    bare.memory = None;
    bare.cpu = None;
    let limits = usize::from(spec.memory.is_some()) + usize::from(spec.cpu.is_some());
    assert_eq!(
        text.lines().count(),
        render_container_unit(&bare, 255).lines().count() + limits
    );

    let user = format!("User=rk-{}", spec.app);
    let users: Vec<_> = text.lines().filter(|line| line.starts_with("User=")).collect();
    assert_eq!(users, [user.as_str()]);
    let start = text
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .expect("one ExecStart line");
    let publish = format!(
        "\"--publish=127.0.0.1:{}:{}\"",
        spec.port, spec.container_port
    );
    assert_eq!(start.matches("--publish").count(), 1);
    assert!(start.contains(&publish), "{start}");
    assert!(start.contains("\"--cap-drop=all\""));
    assert_eq!(start.matches("\"--cap-add=").count(), spec.capabilities.len());
    assert_eq!(start.contains("\"--read-only\""), !spec.writable_root);
    assert!(!start.contains("--privileged"));
    assert!(start.ends_with(&format!(" \"{}\"", spec.image)));
});
