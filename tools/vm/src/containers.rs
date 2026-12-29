//! The `containers` scenario: a container app deployed from a registry image
//! answers visitors through `rakitra-proxy` (roadmap step 1.3g of Phase 2).
//!
//! It runs after `deploy`, with the same daemons and the same owner. Podman
//! is installed from a mirror ([`apt`]), and the images are built in the
//! guest from the test app and served by a registry that is the test app
//! again, so the VM stays without a network. The scenario then creates a
//! container app, deploys it, deploys a second image and rolls back while
//! requests go on, reads its log, checks that its port is on `127.0.0.1`
//! only and that the container cannot reach the host's loopback, restarts
//! its instance, adds two more container apps, reports the memory each unit
//! uses, and deletes one app.

use std::path::Path;

use thiserror::Error;

use crate::app::BODY;
use crate::apt::{self, AptError};
use crate::deploy::{DeployError, HELPER, PROXY, RAKITRAD, expect_page, installed, switch, write};
use crate::guest::{Vm, VmError};
use crate::tools::Tools;

/// The container app the scenario follows.
pub const APP: &str = "box";

/// The domain it is reached at.
pub const DOMAIN: &str = "box.test";

/// The apps added to measure memory with several containers.
pub const MORE: [&str; 2] = ["box2", "box3"];

/// Where the registry of the guest listens.
pub const REGISTRY: &str = "127.0.0.1:5000";

/// Where the image layouts are.
const LAYOUTS: &str = "/var/lib/rakitra-registry";

/// The port the app listens on inside its container.
const CONTAINER_PORT: &str = "8000";

/// The host's loopback as a container would reach it, if it could: the
/// address slirp4netns gives the host, and the proxy's port.
const HOST_LOOPBACK: &str = "10.0.2.2:8080";

const REGISTRY_UNIT: &str = "rakitra-test-registry";

/// Lets Podman pull from the guest's registry over plain HTTP.
const REGISTRIES_CONF: &str = "[[registry]]\nlocation = \"127.0.0.1:5000\"\ninsecure = true\n";

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum ContainersError {
    /// A step it shares with `deploy` failed.
    #[error(transparent)]
    Deploy(#[from] DeployError),
    /// Podman cannot be installed.
    #[error(transparent)]
    Apt(#[from] AptError),
    /// The VM could not be used.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// Something is not as it must be.
    #[error("{what}: found {found:?}")]
    Unexpected {
        /// What was checked.
        what: &'static str,
        /// What the VM showed.
        found: String,
    },
}

/// Runs the CLI in the VM.
fn cli(vm: &mut Vm<'_>, args: &[&str]) -> Result<String, VmError> {
    let cli = installed("rakitra");
    let mut line = vec![cli.as_str(), "--no-input"];
    line.extend_from_slice(args);
    vm.check(&line)
}

/// The image tagged `tag` in the guest's registry.
fn image(tag: &str) -> String {
    format!("{REGISTRY}/app:{tag}")
}

/// Builds the images `v1`, `v2` and `spare` from the test app and starts the
/// registry that serves them. No app is deployed from `spare`, so the
/// `managed` scenario may tag it.
fn serve_images(vm: &mut Vm<'_>) -> Result<(), ContainersError> {
    let files = tempfile::tempdir().map_err(|source| DeployError::File {
        path: std::env::temp_dir(),
        source,
    })?;
    let conf = write(files.path().join("registries.conf"), REGISTRIES_CONF)?;
    vm.check(&["mkdir", "-p", "/etc/containers/registries.conf.d", LAYOUTS])?;
    vm.put(
        &conf,
        "/etc/containers/registries.conf.d/rakitra-test.conf",
        "0644",
    )?;
    let app = installed("rakitra-vm-app");
    vm.check(&["install", "-D", "-m", "0755", &app, "/root/image/app"])?;
    for tag in ["v1", "v2", "spare"] {
        let local = format!("localhost/rakitra-test:{tag}");
        let import = format!(
            "tar -C /root/image -cf - app | podman import \
             --change 'ENTRYPOINT [\"/app\"]' \
             --change 'CMD [\"serve-public\",\"{tag}\"]' - {local}"
        );
        vm.check(&["sh", "-c", &import])?;
        let layout = format!("{LAYOUTS}/{tag}");
        vm.check(&[
            "podman", "save", "--format", "oci-dir", "-o", &layout, &local,
        ])?;
    }
    let unit = format!("--unit={REGISTRY_UNIT}");
    vm.check(&[
        "systemd-run",
        "--quiet",
        &unit,
        "--",
        &app,
        "registry",
        REGISTRY,
        LAYOUTS,
    ])?;
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        found = vm
            .exec(&[&app, "get", REGISTRY, "registry", "/v2/"], None)?
            .stdout_text();
        if found.starts_with("200") {
            return Ok(());
        }
        vm.pause();
    }
    Err(ContainersError::Unexpected {
        what: "the registry of the guest answers",
        found,
    })
}

/// Creates the container app `name` at `domain` and deploys it.
fn deploy_app(vm: &mut Vm<'_>, name: &str, domain: &str) -> Result<(), ContainersError> {
    let first = image("v1");
    cli(
        vm,
        &[
            "app",
            "create",
            name,
            "-p",
            "demo",
            "-e",
            "prod",
            "--image",
            &first,
            "--port",
            CONTAINER_PORT,
        ],
    )?;
    cli(vm, &["domain", "add", name, domain])?;
    cli(vm, &["deploy", name])?;
    expect_page(vm, domain, "/", None, &format!("200\n{BODY}v1\n"))?;
    Ok(())
}

/// The names of the service units that match `pattern`.
fn units(vm: &mut Vm<'_>, pattern: &str) -> Result<Vec<String>, VmError> {
    let listing = vm.check(&[
        "systemctl",
        "list-units",
        "--plain",
        "--no-legend",
        "--type=service",
        pattern,
    ])?;
    Ok(listing
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect())
}

/// The one instance unit of [`APP`] and its port.
fn instance(vm: &mut Vm<'_>) -> Result<(String, String), ContainersError> {
    let found = units(vm, &format!("rakitra-{APP}--*"))?;
    if let [unit] = found.as_slice()
        && let Some(port) = unit
            .strip_prefix(&format!("rakitra-{APP}--"))
            .and_then(|rest| rest.strip_suffix(".service"))
            .filter(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
    {
        return Ok((unit.clone(), port.to_owned()));
    }
    Err(ContainersError::Unexpected {
        what: "one instance of the container app runs",
        found: found.join(" "),
    })
}

/// The port is on `127.0.0.1` only, and nothing in the container reaches
/// the host's loopback.
fn closed_off(vm: &mut Vm<'_>, port: &str) -> Result<Vec<String>, ContainersError> {
    let filter = format!("sport = :{port}");
    let listening = vm.check(&["ss", "-ltnH", &filter])?;
    let local: Vec<&str> = listening
        .lines()
        .filter_map(|line| line.split_whitespace().nth(3))
        .collect();
    if local != [format!("127.0.0.1:{port}")] {
        return Err(ContainersError::Unexpected {
            what: "the instance listens on 127.0.0.1 only",
            found: listening,
        });
    }
    // The first shows that the question works: the app reaches itself.
    let itself = format!("/reach/127.0.0.1:{CONTAINER_PORT}");
    expect_page(vm, DOMAIN, &itself, None, "200\nopen\n")?;
    let host = format!("/reach/{HOST_LOOPBACK}");
    expect_page(vm, DOMAIN, &host, None, "200\nclosed\n")?;
    Ok(vec![
        format!("{APP}: published on 127.0.0.1 only"),
        format!("{APP}: the container cannot reach the host's loopback"),
    ])
}

/// One line per unit with the memory of its whole cgroup.
fn memory(vm: &mut Vm<'_>) -> Result<Vec<String>, ContainersError> {
    let mut names = units(vm, "rakitra-box*")?;
    names.extend(units(vm, "rakitra-ctr-box*")?);
    names.extend([HELPER, RAKITRAD, PROXY].map(|daemon| format!("{}.service", daemon.unit)));
    let mut report = Vec::new();
    for name in names {
        let value = vm.check(&["systemctl", "show", "-p", "MemoryCurrent", "--value", &name])?;
        let bytes: u64 = value
            .trim()
            .parse()
            .map_err(|_| ContainersError::Unexpected {
                what: "systemd counts the memory of a unit",
                found: value.clone(),
            })?;
        report.push(format!("memory: {name} {} KiB", bytes / 1024));
    }
    let free = vm.check(&["free", "-m"])?;
    report.extend(free.lines().map(|line| format!("memory: {line}")));
    Ok(report)
}

fn steps(
    vm: &mut Vm<'_>,
    tools: &Tools,
    image_name: &str,
    cache: &Path,
) -> Result<Vec<String>, ContainersError> {
    let sent = apt::install(vm, tools, image_name, cache, &apt::PACKAGES)?;
    let version = vm.check(&["podman", "--version"])?;
    let mut report = vec![format!(
        "{} installed, {sent} packages mirrored into the guest",
        version.trim()
    )];
    serve_images(vm)?;
    report.push(format!("registry with the images v1 and v2 on {REGISTRY}"));

    deploy_app(vm, APP, DOMAIN)?;
    report.push(format!(
        "{DOMAIN} through rakitra-proxy: 200 from the container"
    ));
    let second = image("v2");
    report.push(switch(
        vm,
        "redeploy",
        (APP, DOMAIN),
        ("v1", "v2"),
        &["deploy", APP, "--image", &second],
    )?);
    report.push(switch(
        vm,
        "rollback",
        (APP, DOMAIN),
        ("v2", "v1"),
        &["rollback", APP],
    )?);

    let logs = cli(vm, &["logs", APP])?;
    if !logs.contains("listening on 0.0.0.0:8000") {
        return Err(ContainersError::Unexpected {
            what: "the log of the app is read",
            found: logs,
        });
    }
    report.push(format!("{APP}: its log is read"));

    let (unit, port) = instance(vm)?;
    report.extend(closed_off(vm, &port)?);
    vm.check(&["systemctl", "restart", &unit])?;
    expect_page(vm, DOMAIN, "/", None, &format!("200\n{BODY}v1\n"))?;
    report.push(format!("{APP}: answers again after a restart of {unit}"));

    for name in MORE {
        deploy_app(vm, name, &format!("{name}.test"))?;
    }
    report.push(format!("{} deployed beside {APP}", MORE.join(" and ")));
    report.extend(memory(vm)?);

    let gone = MORE[0];
    cli(
        vm,
        &["domain", "delete", gone, &format!("{gone}.test"), "--yes"],
    )?;
    cli(vm, &["app", "delete", gone, "--yes"])?;
    removed(vm, gone)?;
    report.push(format!("{gone}: deleted, with its units and storage"));
    Ok(report)
}

/// Waits until nothing of the deleted app `name` is left. rakitrad removes
/// it in the background, after the CLI returns.
fn removed(vm: &mut Vm<'_>, name: &str) -> Result<(), ContainersError> {
    let data = format!("/srv/rakitra/apps/{name}");
    let mut left = Vec::new();
    for _ in 0..vm.wait_attempts() {
        left = units(vm, &format!("rakitra-{name}--*"))?;
        left.extend(units(vm, &format!("rakitra-ctr-{name}.service"))?);
        if vm.probe(&["test", "-e", &data])? {
            left.push(data.clone());
        }
        if left.is_empty() {
            return Ok(());
        }
        vm.pause();
    }
    Err(ContainersError::Unexpected {
        what: "a deleted container app leaves nothing behind",
        found: left.join(" "),
    })
}

/// Runs the scenario after `deploy`, on the image called `image_name`;
/// packages are kept in `cache`. On success, the report lines.
///
/// # Errors
///
/// [`ContainersError`] for the first step that fails.
pub fn run(
    vm: &mut Vm<'_>,
    tools: &Tools,
    image_name: &str,
    cache: &Path,
) -> Result<Vec<String>, ContainersError> {
    let result = steps(vm, tools, image_name, cache);
    if result.is_err() {
        // Shows why in the session log.
        let helper = format!("{}.service", HELPER.unit);
        let rakitrad = format!("{}.service", RAKITRAD.unit);
        let _ = vm.exec(
            &[
                "journalctl",
                "--no-pager",
                "-u",
                &rakitrad,
                "-u",
                &helper,
                "-u",
                "rakitra-box*",
                "-u",
                "rakitra-ctr-*",
                "-u",
                "rakitra--build-*",
            ],
            None,
        );
        let _ = vm.exec(&["df", "-h", "/"], None);
    }
    result
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;

    use crate::exec::Output;
    use crate::fake::{fake_tools, ok, unrunnable, with_vm};

    /// What a VM where everything works answers to `line`.
    pub(crate) fn healthy(line: &str, deleted: bool) -> Output {
        if line.contains("'get' '127.0.0.1:5000'") {
            return ok("200\n{}");
        }
        if line.contains("'/reach/127.0.0.1:8000'") {
            return ok("200\nopen\n");
        }
        if line.contains("'/reach/10.0.2.2:8080'") {
            return ok("200\nclosed\n");
        }
        if line.contains("'get' '127.0.0.1:8080'") {
            return ok(&format!("200\n{BODY}v1\n"));
        }
        if line.contains("'logs'") {
            return ok("listening on 0.0.0.0:8000\n");
        }
        if line.contains("'ss'") {
            return ok("LISTEN 0 4096 127.0.0.1:20001 0.0.0.0:*\n");
        }
        if line.contains("'list-units'") {
            let gone = deleted && line.contains("box2");
            return ok(if line.contains("'rakitra-box--*'") {
                "rakitra-box--20001.service loaded active running x\n"
            } else if line.contains("box*") && !gone {
                "rakitra-ctr-box.service loaded active exited x\n"
            } else {
                ""
            });
        }
        if line.contains("MemoryCurrent") {
            return ok("4194304\n");
        }
        if line.starts_with("'test' '-e'") {
            return crate::fake::failed(1, "");
        }
        ok("")
    }

    fn scenario(
        answer: impl Fn(&str, bool) -> Output + 'static,
    ) -> (Result<Vec<String>, ContainersError>, Vec<String>) {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let mut deleted = false;
        with_vm(
            move |line, _| {
                deleted |= line.contains("'delete' 'box2'");
                Ok(answer(line, deleted))
            },
            |vm| run(vm, &tools, "debian-13", cache.path()),
        )
    }

    #[test]
    fn a_container_app_is_deployed_checked_and_measured() {
        let (result, lines) = scenario(healthy);
        let report = result.unwrap();
        assert!(
            report
                .iter()
                .any(|l| l == "memory: rakitra-ctr-box.service 4096 KiB"),
            "{report:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("'--image' '127.0.0.1:5000/app:v1' '--port' '8000'")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_container_that_reaches_the_host_fails_it() {
        let (result, lines) = scenario(|line, deleted| {
            if line.contains("'/reach/10.0.2.2:8080'") {
                ok("200\nopen\n")
            } else {
                healthy(line, deleted)
            }
        });
        assert!(matches!(
            result,
            Err(ContainersError::Deploy(DeployError::Page { .. }))
        ));
        assert!(lines.iter().any(|l| l.starts_with("'journalctl'")));
    }

    #[test]
    fn a_port_open_to_the_world_fails_it() {
        let (result, _) = scenario(|line, deleted| {
            if line.contains("'ss'") {
                ok("LISTEN 0 4096 0.0.0.0:20001 0.0.0.0:*\n")
            } else {
                healthy(line, deleted)
            }
        });
        assert!(matches!(
            result,
            Err(ContainersError::Unexpected { what, .. }) if what.contains("127.0.0.1 only")
        ));
    }

    #[test]
    fn each_wrong_answer_is_named() {
        for (part, answer, what) in [
            ("'/v2/'", "404\n", "the registry of the guest answers"),
            ("'rakitra-box--*'", "", "one instance"),
            (
                "'rakitra-box--*'",
                "rakitra-box--.service loaded active running x\n",
                "one instance",
            ),
            (
                "'rakitra-box--*'",
                "rakitra-box--2x.service loaded active running x\n",
                "one instance",
            ),
            ("'logs'", "nothing\n", "the log of the app is read"),
            (
                "box2",
                "rakitra-ctr-box2.service loaded\n",
                "leaves nothing behind",
            ),
        ] {
            let (result, _) = scenario(move |line, deleted| {
                if line.contains(part) && (part != "box2" || line.contains("'list-units'")) {
                    ok(answer)
                } else {
                    healthy(line, deleted)
                }
            });
            let error = result.unwrap_err().to_string();
            assert!(error.contains(what), "{part} {answer:?}: {error}");
        }
    }

    #[test]
    fn data_that_stays_after_a_delete_is_named() {
        let (result, _) = scenario(|line, deleted| {
            if line.starts_with("'test' '-e'") {
                ok("")
            } else {
                healthy(line, deleted)
            }
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("leaves nothing behind"), "{error}");
    }

    #[test]
    fn a_vm_that_stops_working_at_any_step_fails_the_scenario() {
        for broken in 0.. {
            let cache = rakitra_testkit::private_dir().unwrap();
            let (_dir, tools) = fake_tools();
            let mut deleted = false;
            let (result, lines) = with_vm(
                move |line, index| {
                    if index == broken {
                        return Err(unrunnable());
                    }
                    deleted |= line.contains("'delete' 'box2'");
                    Ok(healthy(line, deleted))
                },
                |vm| run(vm, &tools, "debian-13", cache.path()),
            );
            if lines.len() <= broken {
                break;
            }
            assert!(result.is_err(), "step {broken}: {}", lines[broken]);
        }
    }
}
