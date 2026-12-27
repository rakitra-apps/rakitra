//! Decodes arbitrary bytes as a container unit spec and renders the unit
//! the root helper would write (ADR 0045). Whatever decodes must render to
//! a unit whose lines are all the helper's own, whose container publishes
//! on the host's loopback only and keeps every default it did not ask to
//! relax.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_helper::fuzzing::render_container_unit;
use rakitra_ipc::helper::{ContainerRun, ContainerUnitSpec};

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
    let lines = |prefix: &'static str| text.lines().filter_map(move |line| line.strip_prefix(prefix));
    let publish = format!(
        "\"--publish=127.0.0.1:{}:{}\"",
        spec.port, spec.container_port
    );
    // The lines that say how a container is confined, one per container, and
    // the one line that publishes its port.
    let (published, containers): (&str, Vec<&str>) = match &spec.run {
        ContainerRun::Image(image) => {
            let start = lines("ExecStart=").next().expect("one ExecStart line");
            assert!(start.ends_with(&format!(" \"{image}\"")));
            (start, vec![start])
        }
        ContainerRun::Services(services) => {
            // The old pod goes, a new one is made, then its services.
            let before: Vec<_> = lines("ExecStartPre=").collect();
            assert_eq!(before.len(), services.as_slice().len() + 2);
            (before[1], before[2..].to_vec())
        }
    };
    assert_eq!(published.matches("\"--publish=").count(), 1);
    assert!(published.contains(&publish), "{published}");
    for container in containers {
        assert!(container.contains("\"--cap-drop=all\""));
        assert!(container.contains("\"--security-opt=no-new-privileges\""));
    }
});
