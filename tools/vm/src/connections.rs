//! The `connections` scenario: a strict app reaches its declared
//! connections and nothing else of the server, for a native, a Podman and a
//! Docker app (roadmap step 2.5 of Phase 2,
//! [ADR 0049](../../docs/adr/0049-app-connections.md)).
//!
//! It runs after `containers`, with the native app `web`, the Podman apps
//! `box` and `box3`, and the same daemons. Docker and `nft` are installed
//! from the mirror, the unit that loads the saved rules is installed, and a
//! service of the server listens on every address. Each of `web`, `box` and
//! the Docker app `dock` gets one connection, is made strict and is deployed
//! again; then it must reach its peer and neither the service nor `box3`.
//! At the end the table is deleted, and the app must not start without it.

use std::path::Path;

use thiserror::Error;

use crate::apt::{self, AptError};
use crate::containers::{self, ContainersError};
use crate::deploy::{DeployError, PROXY_LISTEN, SOURCE_DIR, expect_page, installed, write};
use crate::guest::{Vm, VmError};
use crate::tools::Tools;

/// The Docker app the scenario creates.
pub const DOCKER_APP: &str = "dock";

/// The domain the Docker app is reached at.
pub const DOCKER_DOMAIN: &str = "dock.test";

/// A domain of `web` without a certificate, so that HTTP is not redirected.
pub const NATIVE_DOMAIN: &str = "link.test";

/// The port of the service of the server, on every address.
const SERVICE_PORT: &str = "9000";

/// The host as slirp4netns shows it to a rootless container.
const SLIRP_HOST: &str = "10.0.2.2";

/// The unit that loads the saved rules at boot.
const RULES_UNIT: &str = include_str!("../../../packaging/systemd/rakitra-connections.service");

/// The variable the connection `peer` sets.
const PEER: &str = "RAKITRA_CONNECT_PEER";

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum ConnectionsError {
    /// A step it shares with `deploy` failed.
    #[error(transparent)]
    Deploy(#[from] DeployError),
    /// A step it shares with `containers` failed.
    #[error(transparent)]
    Containers(#[from] ContainersError),
    /// Docker or `nft` cannot be installed.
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

/// The packages of the image called `image`.
fn packages(image: &str) -> &'static [&'static str] {
    // Debian 13 ships the command apart from the daemon.
    if image == "debian-13" {
        &["nftables", "docker.io", "docker-cli"]
    } else {
        &["nftables", "docker.io"]
    }
}

/// Installs the rules' unit and starts the service of the server.
fn prepare(vm: &mut Vm<'_>) -> Result<(), ConnectionsError> {
    let files = tempfile::tempdir().map_err(|source| DeployError::File {
        path: std::env::temp_dir(),
        source,
    })?;
    let unit = write(files.path().join("rakitra-connections.service"), RULES_UNIT)?;
    vm.put(
        &unit,
        "/etc/systemd/system/rakitra-connections.service",
        "0644",
    )?;
    vm.check(&["systemctl", "daemon-reload"])?;
    let app = installed("rakitra-vm-app");
    let port = format!("--setenv=PORT={SERVICE_PORT}");
    vm.check(&[
        "systemd-run",
        "--quiet",
        "--unit=rakitra-test-service",
        &port,
        "--",
        &app,
        "serve-public",
    ])?;
    Ok(())
}

/// Runs the CLI in the VM.
fn cli(vm: &mut Vm<'_>, args: &[&str]) -> Result<String, VmError> {
    let cli = installed("rakitra");
    let mut line = vec![cli.as_str(), "--no-input"];
    line.extend_from_slice(args);
    vm.check(&line)
}

/// The port of the one instance of the app `name`.
fn instance_port(vm: &mut Vm<'_>, name: &str) -> Result<(String, String), ConnectionsError> {
    let pattern = format!("rakitra-{name}--*");
    let listing = vm.check(&[
        "systemctl",
        "list-units",
        "--plain",
        "--no-legend",
        "--type=service",
        &pattern,
    ])?;
    let prefix = format!("rakitra-{name}--");
    let found = listing
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find_map(|unit| {
            let port = unit.strip_prefix(&prefix)?.strip_suffix(".service")?;
            Some((unit.to_owned(), port.to_owned()))
        });
    found.ok_or(ConnectionsError::Unexpected {
        what: "an instance of the app runs",
        found: listing,
    })
}

/// The address of the server on the bridge of the Docker app.
fn gateway(vm: &mut Vm<'_>) -> Result<String, ConnectionsError> {
    let network = format!("rakitra-{DOCKER_APP}");
    let found = vm.check(&[
        "docker",
        "network",
        "inspect",
        "--format={{range .IPAM.Config}}{{.Gateway}}{{end}}",
        &network,
    ])?;
    Ok(found.trim().to_owned())
}

/// Checks that the app at `domain` finds `target` open or closed.
fn reaches(
    vm: &mut Vm<'_>,
    domain: &str,
    target: &str,
    open: bool,
) -> Result<(), ConnectionsError> {
    let path = format!("/reach/{target}");
    let word = if open { "open" } else { "closed" };
    expect_page(vm, domain, &path, None, &format!("200\n{word}\n"))?;
    Ok(())
}

/// Connects `name` to `peer`, makes it strict and deploys it again.
fn restrict(vm: &mut Vm<'_>, name: &str, peer: &str) -> Result<(), ConnectionsError> {
    cli(vm, &["app", "connect", name, "peer", "--to", peer])?;
    cli(vm, &["app", "strict", name, "on"])?;
    if name == crate::deploy::APP {
        cli(vm, &["deploy", name, "--dir", SOURCE_DIR])?;
    } else {
        cli(vm, &["deploy", name])?;
    }
    Ok(())
}

/// Without the table the app does not start; with it again, it does.
fn fails_closed(vm: &mut Vm<'_>) -> Result<String, ConnectionsError> {
    let (unit, _) = instance_port(vm, crate::deploy::APP)?;
    vm.check(&["nft", "delete", "table", "inet", "rakitra_apps"])?;
    if vm.probe(&["systemctl", "restart", &unit])? {
        return Err(ConnectionsError::Unexpected {
            what: "a strict app does not start without its rules",
            found: unit,
        });
    }
    vm.check(&["nft", "-f", "/etc/rakitra/connections.nft"])?;
    vm.check(&["systemctl", "reset-failed", &unit])?;
    vm.check(&["systemctl", "restart", &unit])?;
    reaches(vm, NATIVE_DOMAIN, PEER, true)?;
    Ok(format!("{unit}: does not start without the rules"))
}

fn steps(
    vm: &mut Vm<'_>,
    tools: &Tools,
    image_name: &str,
    cache: &Path,
) -> Result<Vec<String>, ConnectionsError> {
    let web = crate::deploy::APP;
    let boxed = containers::APP;
    let stranger = containers::MORE[1];
    apt::install(vm, tools, image_name, cache, packages(image_name))?;
    prepare(vm)?;

    let image = format!("{}/app:v1", containers::REGISTRY);
    cli(
        vm,
        &[
            "app", "create", DOCKER_APP, "-p", "demo", "-e", "prod", "--image", &image, "--port",
            "8000", "--engine", "docker",
        ],
    )?;
    cli(vm, &["domain", "add", DOCKER_APP, DOCKER_DOMAIN])?;
    cli(vm, &["deploy", DOCKER_APP])?;
    // The deployment is only queued, and it makes the app's network.
    let page = format!("200\n{}v1\n", crate::app::BODY);
    expect_page(vm, DOCKER_DOMAIN, "/", None, &page)?;
    cli(vm, &["domain", "add", web, NATIVE_DOMAIN])?;
    // Deployed again, so that it runs the test app that answers `/reach/`.
    cli(vm, &["deploy", web, "--dir", SOURCE_DIR])?;

    let (_, stranger_port) = instance_port(vm, stranger)?;
    let gateway = gateway(vm)?;
    let other = format!("127.0.0.1:{stranger_port}");
    let service = format!("127.0.0.1:{SERVICE_PORT}");
    let from_podman = format!("{SLIRP_HOST}:{SERVICE_PORT}");
    let from_docker = format!("{gateway}:{SERVICE_PORT}");
    // Without rules these are open, so a closed one later means something.
    reaches(vm, NATIVE_DOMAIN, &other, true)?;
    reaches(vm, NATIVE_DOMAIN, &service, true)?;
    reaches(vm, DOCKER_DOMAIN, &from_docker, true)?;

    // A rootless app pulls as its own user, so its rules cover the pull
    // from the registry of this server.
    cli(
        vm,
        &[
            "app",
            "connect",
            boxed,
            "registry",
            "--address",
            containers::REGISTRY,
        ],
    )?;
    restrict(vm, web, boxed)?;
    restrict(vm, boxed, web)?;
    restrict(vm, DOCKER_APP, web)?;

    let mut report = Vec::new();
    for (name, domain, closed) in [
        (web, NATIVE_DOMAIN, vec![other.clone(), service.clone()]),
        (
            boxed,
            containers::DOMAIN,
            vec![from_podman, format!("{SLIRP_HOST}:{stranger_port}")],
        ),
        (DOCKER_APP, DOCKER_DOMAIN, vec![from_docker]),
    ] {
        reaches(vm, domain, PEER, true)?;
        for target in &closed {
            reaches(vm, domain, target, false)?;
        }
        report.push(format!(
            "{name}: strict, reaches its connection and not {}",
            closed.join(" or ")
        ));
    }

    let (_, port) = instance_port(vm, web)?;
    let own = format!("127.0.0.1:{port}");
    let app = installed("rakitra-vm-app");
    let answer = vm.exec(
        &["runuser", "-u", "nobody", "--", &app, "get", &own, "x", "/"],
        None,
    )?;
    if answer.success() {
        return Err(ConnectionsError::Unexpected {
            what: "another local user cannot reach a strict app",
            found: answer.stdout_text(),
        });
    }
    // The proxy still can.
    reaches(vm, NATIVE_DOMAIN, PEER, true)?;
    report.push(format!(
        "{web}: {own} is closed to other users, open through {PROXY_LISTEN}"
    ));

    report.push(fails_closed(vm)?);
    Ok(report)
}

/// Runs the scenario after `containers`, on the image called `image_name`;
/// packages are kept in `cache`. On success, the report lines.
///
/// # Errors
///
/// [`ConnectionsError`] for the first step that fails.
pub fn run(
    vm: &mut Vm<'_>,
    tools: &Tools,
    image_name: &str,
    cache: &Path,
) -> Result<Vec<String>, ConnectionsError> {
    let result = steps(vm, tools, image_name, cache);
    if result.is_err() {
        // Shows why in the session log.
        let _ = vm.exec(&["nft", "list", "ruleset"], None);
        let _ = vm.exec(
            &[
                "journalctl",
                "--no-pager",
                "-u",
                "rakitra-test-*",
                "-u",
                "rakitra-connect-*",
                "-u",
                "rakitra-web*",
                "-u",
                "rakitra-box*",
                "-u",
                "rakitra-dock*",
                "-u",
                "docker",
            ],
            None,
        );
    }
    result
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;

    use crate::app::BODY;
    use crate::exec::Output;
    use crate::fake::{failed, fake_tools, ok, unrunnable, with_vm};

    /// What a VM where everything works answers to the lines of this
    /// scenario; `None` for the others. `strict` holds the apps made strict
    /// and `deleted` whether the table is gone.
    pub(crate) fn answers(line: &str, strict: &mut bool, deleted: &mut bool) -> Option<Output> {
        *strict |= line.contains("'strict'");
        if line.contains("'nft' 'delete'") {
            *deleted = true;
        }
        if line.contains("'nft' '-f'") {
            *deleted = false;
        }
        if line.contains("'restart'") && line.contains("rakitra-web--") && *deleted {
            return Some(failed(1, "no table"));
        }
        if line.contains("'list-units'") && line.contains("'rakitra-web--*'") {
            return Some(ok("rakitra-web--20000.service loaded active running x\n"));
        }
        if line.contains("'list-units'") && line.contains("'rakitra-box3--*'") {
            return Some(ok("rakitra-box3--20003.service loaded active running x\n"));
        }
        if line.ends_with("'dock.test' '/'") {
            return Some(ok(&format!("200\n{}v1\n", crate::app::BODY)));
        }
        if line.contains("'network' 'inspect'") {
            return Some(ok("172.18.0.1\n"));
        }
        if line.contains("'runuser'") {
            return Some(failed(1, "refused"));
        }
        if line.contains("'/reach/RAKITRA_CONNECT_PEER'") {
            return Some(ok("200\nopen\n"));
        }
        let control = line.contains("'/reach/127.0.0.1:20003'")
            || line.contains("'/reach/127.0.0.1:9000'")
            || line.contains("'/reach/172.18.0.1:9000'")
            || line.contains("'/reach/10.0.2.2:9000'")
            || line.contains("'/reach/10.0.2.2:20003'");
        if control {
            let word = if *strict { "closed" } else { "open" };
            return Some(ok(&format!("200\n{word}\n")));
        }
        None
    }

    fn scenario(
        image: &'static str,
        answer: impl Fn(&str) -> Option<Output> + 'static,
    ) -> (Result<Vec<String>, ConnectionsError>, Vec<String>) {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (mut strict, mut deleted) = (false, false);
        with_vm(
            move |line, _| {
                Ok(answer(line)
                    .or_else(|| answers(line, &mut strict, &mut deleted))
                    .unwrap_or_else(|| ok(&format!("200\n{BODY}v1\n"))))
            },
            |vm| run(vm, &tools, image, cache.path()),
        )
    }

    #[test]
    fn each_runtime_is_restricted_and_the_table_is_required() {
        let (result, lines) = scenario("debian-12", |_| None);

        let report = result.unwrap();
        assert_eq!(report.len(), 5, "{report:?}");
        for app in ["web", "box", DOCKER_APP] {
            let strict = format!("'app' 'strict' '{app}' 'on'");
            assert!(lines.iter().any(|line| line.contains(&strict)), "{strict}");
        }
    }

    #[test]
    fn an_app_that_reaches_the_service_fails_it() {
        let (result, lines) = scenario("debian-12", |line| {
            line.contains("'/reach/172.18.0.1:9000'")
                .then(|| ok("200\nopen\n"))
        });

        assert!(matches!(
            result,
            Err(ConnectionsError::Deploy(DeployError::Page { .. }))
        ));
        assert!(lines.iter().any(|line| line.starts_with("'journalctl'")));
    }

    #[test]
    fn a_strict_app_that_starts_without_rules_fails_it() {
        let (result, _) = scenario("debian-12", |line| {
            (line.contains("'restart'") && line.contains("rakitra-web--")).then(|| ok(""))
        });

        assert!(matches!(
            result,
            Err(ConnectionsError::Unexpected { what, .. }) if what.contains("without its rules")
        ));
    }

    #[test]
    fn only_debian_13_needs_the_command_apart() {
        assert!(packages("debian-13").contains(&"docker-cli"));
        assert!(!packages("ubuntu-24.04").contains(&"docker-cli"));
    }

    #[test]
    fn a_vm_that_stops_working_at_any_step_fails_the_scenario() {
        for broken in 0.. {
            let cache = rakitra_testkit::private_dir().unwrap();
            let (_dir, tools) = fake_tools();
            let (mut strict, mut deleted) = (false, false);
            let (result, lines) = with_vm(
                move |line, index| {
                    if index == broken {
                        return Err(unrunnable());
                    }
                    Ok(answers(line, &mut strict, &mut deleted)
                        .unwrap_or_else(|| ok(&format!("200\n{BODY}v1\n"))))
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
