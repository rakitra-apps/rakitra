//! The `managed` scenario: the owner manages what the server runs, as far as
//! its level allows and no further (roadmap step 3.10 of Phase 2,
//! [ADR 0048](../../docs/adr/0048-server-management-levels.md),
//! [ADR 0050](../../docs/adr/0050-typed-helper-requests.md) and
//! [ADR 0051](../../docs/adr/0051-no-swarm-own-secrets-and-logs.md)).
//!
//! It runs after `connections`, with the daemons, both engines and the
//! registry of the guest still there. At `off` nothing is shown, and at
//! `view` nothing is changed. At `manage`, for Docker and for Podman, a
//! container gets a volume, a network, a secret and a config; its output
//! goes to the journal; the value of the secret is in the container and
//! nowhere else; and the services of a Compose file reach each other by
//! name. The services of the system take `full`.

use std::path::Path;

use thiserror::Error;

use crate::app::BODY;
use crate::containers::REGISTRY;
use crate::deploy::{DeployError, PASSWORD, installed, write};
use crate::guest::{Vm, VmError};

/// The name of the main server.
const SERVER: &str = "main";

/// The secret and the config the containers get.
const SECRET: &str = "managed-key";
const CONFIG: &str = "managed-conf";

/// Their values. The secret's is searched for on disk.
const SECRET_VALUE: &str = "managed-secret-value-5c1e";
const CONFIG_VALUE: &str = "managed-config-value";

/// The service of the system the scenario controls.
const SERVICE: &str = "managed-svc";

/// Each engine with the port of its container and the port of its stack.
const ENGINES: [(&str, &str, &str); 2] =
    [("docker", "18081", "18091"), ("podman", "18082", "18092")];

/// Where Rakitra keeps what it must not keep in the clear.
const STATE_DIRS: [&str; 2] = ["/var/lib/rakitra", "/etc/rakitra"];

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum ManagedError {
    /// A step it shares with `deploy` failed.
    #[error(transparent)]
    Deploy(#[from] DeployError),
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

/// The files the CLI reads in the VM, kept on the host until they are sent.
struct Inputs {
    dir: tempfile::TempDir,
}

impl Inputs {
    fn new() -> Result<Self, ManagedError> {
        let dir = tempfile::tempdir().map_err(|source| DeployError::File {
            path: std::env::temp_dir(),
            source,
        })?;
        Ok(Self { dir })
    }

    fn file(&self, name: &str, content: &str) -> Result<std::path::PathBuf, ManagedError> {
        Ok(write(self.dir.path().join(name), content)?)
    }
}

fn line<'a>(cli: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    let mut line = vec![cli, "--no-input"];
    line.extend_from_slice(args);
    line
}

/// Runs the CLI in the VM, which must succeed.
fn cli(vm: &mut Vm<'_>, args: &[&str]) -> Result<String, VmError> {
    let cli = installed("rakitra");
    vm.check(&line(&cli, args))
}

/// Runs the CLI in the VM with the file `stdin`, which must succeed.
fn cli_with(vm: &mut Vm<'_>, args: &[&str], stdin: &Path) -> Result<(), ManagedError> {
    let cli = installed("rakitra");
    let line = line(&cli, args);
    let output = vm.exec(&line, Some(stdin))?;
    if output.success() {
        return Ok(());
    }
    Err(VmError::Remote {
        command: line.join(" "),
        code: output.code,
        stderr: output.stderr_text().trim().to_owned(),
    }
    .into())
}

/// Checks that the CLI is refused.
fn refused(vm: &mut Vm<'_>, what: &'static str, args: &[&str]) -> Result<(), ManagedError> {
    let cli = installed("rakitra");
    let output = vm.exec(&line(&cli, args), None)?;
    if output.success() {
        return Err(ManagedError::Unexpected {
            what,
            found: output.stdout_text(),
        });
    }
    Ok(())
}

fn contains(what: &'static str, found: String, part: &str) -> Result<(), ManagedError> {
    if found.contains(part) {
        Ok(())
    } else {
        Err(ManagedError::Unexpected { what, found })
    }
}

fn lacks(what: &'static str, found: String, part: &str) -> Result<(), ManagedError> {
    if found.contains(part) {
        Err(ManagedError::Unexpected { what, found })
    } else {
        Ok(())
    }
}

/// Podman 3.4 of Ubuntu 22.04 cannot start a container on a network it
/// created: its CNI plugins are older than the configuration it writes
/// (ADR 0050).
fn own_networks_start_nothing(vm: &mut Vm<'_>, engine: &str) -> Result<bool, VmError> {
    Ok(engine == "podman"
        && vm
            .check(&["podman", "--version"])?
            .starts_with("podman version 3."))
}

/// Signs in again, which gives the next removals their sudo window.
fn sign_in(vm: &mut Vm<'_>, inputs: &Inputs) -> Result<(), ManagedError> {
    let password = inputs.file("password", PASSWORD)?;
    cli_with(vm, &["login", "--username", "owner"], &password)
}

/// Sets the level on the server itself, as root.
fn level(vm: &mut Vm<'_>, level: &str) -> Result<(), VmError> {
    cli(vm, &["server-management", level])?;
    Ok(())
}

/// Waits until what listens on `port` answers `path` with `expected`.
fn answers_with(
    vm: &mut Vm<'_>,
    port: &str,
    path: &str,
    expected: &str,
) -> Result<(), ManagedError> {
    let app = installed("rakitra-vm-app");
    let address = format!("127.0.0.1:{port}");
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        found = vm
            .exec(&[&app, "get", &address, "x", path], None)?
            .stdout_text();
        if found == expected {
            return Ok(());
        }
        vm.pause();
    }
    Err(ManagedError::Unexpected {
        what: "the container answers",
        found,
    })
}

/// The secret is a file of the container, and its value is nowhere else.
fn kept(vm: &mut Vm<'_>, engine: &str, name: &str) -> Result<(), ManagedError> {
    let inspect = vm.check(&[engine, "inspect", name])?;
    if inspect.contains(SECRET_VALUE) {
        return Err(ManagedError::Unexpected {
            what: "the engine does not know the value of a secret",
            found: inspect,
        });
    }
    contains(
        "the secret is mounted",
        inspect,
        &format!("/run/secrets/{SECRET}"),
    )?;
    let file = format!("/run/rakitra/items/{name}/secrets/{SECRET}");
    let value = vm.check(&["cat", &file])?;
    contains("the file of the secret has its value", value, SECRET_VALUE)?;
    for dir in STATE_DIRS {
        if vm.probe(&["grep", "-rqF", SECRET_VALUE, dir])? {
            return Err(ManagedError::Unexpected {
                what: "the value of a secret is not kept in the clear",
                found: dir.to_owned(),
            });
        }
    }
    Ok(())
}

/// One container with everything it can be given.
fn one_container(
    vm: &mut Vm<'_>,
    inputs: &Inputs,
    engine: &str,
    port: &str,
) -> Result<String, ManagedError> {
    let name = format!("managed-{engine}");
    let volume = format!("managed-data-{engine}");
    let network = format!("managed-net-{engine}");
    let image = format!("{REGISTRY}/app:v1");
    let tagged = format!("{REGISTRY}/app:managed-{engine}");

    cli(vm, &["image", "pull", SERVER, engine, &image])?;
    // Rakitra protects what it pulled for an app, so the tag is of another.
    let spare = format!("{REGISTRY}/app:spare");
    cli(vm, &["image", "pull", SERVER, engine, &spare])?;
    cli(vm, &["image", "tag", SERVER, engine, &spare, &tagged])?;
    let images = cli(vm, &["image", "list", SERVER, engine])?;
    contains(
        "the new tag is listed",
        images,
        &format!("managed-{engine}"),
    )?;
    cli(vm, &["image", "remove", SERVER, engine, &tagged, "--yes"])?;
    cli(vm, &["volume", "create", SERVER, engine, &volume])?;
    cli(vm, &["network", "create", SERVER, engine, &network])?;

    let env = inputs.file("env", "PORT=8000\n")?;
    let remote_env = "/root/managed.env";
    vm.put(&env, remote_env, "0600")?;
    let publish = format!("127.0.0.1:{port}:8000");
    let mount = format!("{volume}:/data");
    let create = vec![
        "container",
        "create",
        SERVER,
        engine,
        &name,
        &image,
        "--publish",
        &publish,
        "--volume",
        &mount,
        "--network",
        &network,
        "--env-file",
        remote_env,
        "--secret",
        SECRET,
        "--config",
        CONFIG,
        "--",
        "serve-public",
        "managed",
    ];
    create_on_its_network(vm, engine, &name, &network, create)?;
    let page = format!("200\n{BODY}managed\n");
    answers_with(vm, port, "/", &page)?;
    kept(vm, engine, &name)?;
    let driver = vm.check(&[
        engine,
        "inspect",
        "--format={{.HostConfig.LogConfig.Type}}",
        &name,
    ])?;
    contains("the output goes to the journal", driver, "journald")?;

    let listed = cli(vm, &["container", "list", SERVER, engine])?;
    contains("the container is listed", listed, &name)?;
    for command in ["show", "usage", "logs"] {
        cli(vm, &["container", command, SERVER, engine, &name])?;
    }
    cli(vm, &["container", "stop", SERVER, engine, &name])?;
    let app = installed("rakitra-vm-app");
    let address = format!("127.0.0.1:{port}");
    let stopped = vm.exec(&[&app, "get", &address, "x", "/"], None)?;
    if stopped.success() {
        return Err(ManagedError::Unexpected {
            what: "a stopped container does not answer",
            found: stopped.stdout_text(),
        });
    }
    cli(vm, &["container", "start", SERVER, engine, &name])?;
    cli(vm, &["container", "restart", SERVER, engine, &name])?;
    answers_with(vm, port, "/", &page)?;

    sign_in(vm, inputs)?;
    cli(vm, &["container", "stop", SERVER, engine, &name])?;
    cli(vm, &["container", "remove", SERVER, engine, &name, "--yes"])?;
    let file = format!("/run/rakitra/items/{name}");
    if vm.probe(&["test", "-e", &file])? {
        return Err(ManagedError::Unexpected {
            what: "the files of a removed container are gone",
            found: file,
        });
    }
    cli(vm, &["volume", "remove", SERVER, engine, &volume, "--yes"])?;
    cli(
        vm,
        &["network", "remove", SERVER, engine, &network, "--yes"],
    )?;
    Ok(format!(
        "{name}: created with a volume, a network, a secret and a config; stopped, started, removed"
    ))
}

/// Creates the container of `create`, without its network where this Podman
/// refuses to start one on it.
fn create_on_its_network(
    vm: &mut Vm<'_>,
    engine: &str,
    name: &str,
    network: &str,
    mut create: Vec<&str>,
) -> Result<(), ManagedError> {
    if own_networks_start_nothing(vm, engine)? {
        refused(
            vm,
            "a container on a network of this Podman does not start",
            &create,
        )?;
        let left = cli(vm, &["container", "list", SERVER, engine])?;
        lacks("a container that did not start is removed", left, name)?;
        create.retain(|arg| *arg != "--network" && *arg != network);
    }
    cli(vm, &create)?;
    Ok(())
}

/// The Compose file of the stack published on `port`.
fn compose(port: &str) -> String {
    format!(
        "services:\n  \
           web:\n    \
             image: {REGISTRY}/app:v1\n    \
             command:\n      - serve-public\n      - stack\n    \
             environment:\n      PORT: \"8000\"\n    \
             ports:\n      - \"127.0.0.1:{port}:8000\"\n  \
           peer:\n    \
             image: {REGISTRY}/app:v1\n    \
             command:\n      - serve-public\n    \
             environment:\n      PORT: \"8000\"\n"
    )
}

/// The services of a Compose file reach each other by name.
fn stack(
    vm: &mut Vm<'_>,
    inputs: &Inputs,
    engine: &str,
    port: &str,
) -> Result<String, ManagedError> {
    let name = format!("shop-{engine}");
    let file = inputs.file("compose.yaml", &compose(port))?;
    let remote = "/root/managed-compose.yaml";
    vm.put(&file, remote, "0600")?;
    let create = ["stack", "create", SERVER, engine, &name, remote];
    // A stack is a network of its own.
    if own_networks_start_nothing(vm, engine)? {
        refused(vm, "a stack does not start on this Podman", &create)?;
        let left = cli(vm, &["network", "list", SERVER, engine])?;
        lacks("a stack that did not start leaves no network", left, &name)?;
        return Ok(format!("{name}: refused, as Podman 3 cannot start it"));
    }
    cli(vm, &create)?;
    answers_with(vm, port, "/", &format!("200\n{BODY}stack\n"))?;
    answers_with(vm, port, "/reach/peer:8000", "200\nopen\n")?;
    sign_in(vm, inputs)?;
    for service in ["web", "peer"] {
        let container = format!("{name}-{service}");
        cli(vm, &["container", "stop", SERVER, engine, &container])?;
        cli(
            vm,
            &["container", "remove", SERVER, engine, &container, "--yes"],
        )?;
    }
    cli(vm, &["network", "remove", SERVER, engine, &name, "--yes"])?;
    Ok(format!("{name}: its services reach each other by name"))
}

/// A unit of the system, which only `full` shows and controls.
fn services(vm: &mut Vm<'_>, inputs: &Inputs) -> Result<String, ManagedError> {
    refused(
        vm,
        "`manage` does not show the services of the system",
        &["service", "list", SERVER],
    )?;
    let app = installed("rakitra-vm-app");
    let unit = inputs.file(
        "managed-svc.service",
        &format!(
            "[Service]\nEnvironment=PORT=9001\nExecStart={app} serve-public\n\n\
             [Install]\nWantedBy=multi-user.target\n"
        ),
    )?;
    let path = format!("/etc/systemd/system/{SERVICE}.service");
    vm.put(&unit, &path, "0644")?;
    vm.check(&["systemctl", "daemon-reload"])?;
    level(vm, "full")?;
    let listed = cli(vm, &["service", "list", SERVER])?;
    contains("the service is listed", listed, SERVICE)?;
    for (action, asked, expected) in [
        ("start", "is-active", true),
        ("restart", "is-active", true),
        ("stop", "is-active", false),
        ("enable", "is-enabled", true),
        ("disable", "is-enabled", false),
    ] {
        cli(vm, &["service", action, SERVER, SERVICE])?;
        // `systemctl` answers no with more than one exit code.
        let found = vm.exec(&["systemctl", asked, "--quiet", SERVICE], None)?;
        if found.success() != expected {
            return Err(ManagedError::Unexpected {
                what: "the service is as it was told to be",
                found: format!("{action}: {asked} is {}", found.success()),
            });
        }
    }
    cli(vm, &["service", "logs", SERVER, SERVICE])?;
    refused(
        vm,
        "Rakitra's own services are not stopped from here",
        &["service", "stop", SERVER, "rakitra-helper"],
    )?;
    Ok(format!("{SERVICE}: controlled at `full`"))
}

/// Sets Podman up the way the containers guide asks for on a server that
/// also has Docker: Docker drops forwarded traffic it does not know, which
/// netavark's nftables driver cannot override.
fn beside_docker(vm: &mut Vm<'_>, inputs: &Inputs) -> Result<(), ManagedError> {
    let conf = inputs.file(
        "firewall.conf",
        "[network]\nfirewall_driver = \"iptables\"\n",
    )?;
    vm.check(&["mkdir", "-p", "/etc/containers/containers.conf.d"])?;
    vm.put(
        &conf,
        "/etc/containers/containers.conf.d/rakitra-docker.conf",
        "0644",
    )?;
    Ok(())
}

fn steps(vm: &mut Vm<'_>) -> Result<Vec<String>, ManagedError> {
    let inputs = Inputs::new()?;
    let mut report = Vec::new();
    beside_docker(vm, &inputs)?;
    sign_in(vm, &inputs)?;

    level(vm, "off")?;
    refused(
        vm,
        "nothing is shown at `off`",
        &["container", "list", SERVER, "podman"],
    )?;
    level(vm, "view")?;
    cli(vm, &["container", "list", SERVER, "podman"])?;
    refused(
        vm,
        "nothing is changed at `view`",
        &["volume", "create", SERVER, "podman", "managed-early"],
    )?;
    report.push("off shows nothing, view changes nothing".to_owned());

    level(vm, "manage")?;
    let secret = inputs.file("secret", SECRET_VALUE)?;
    let config = inputs.file("config", CONFIG_VALUE)?;
    cli_with(vm, &["secret", "set", SERVER, SECRET], &secret)?;
    cli_with(vm, &["config", "set", SERVER, CONFIG], &config)?;
    let names = cli(vm, &["secret", "list", SERVER])?;
    contains("the secret is listed", names, SECRET)?;
    let value = cli(vm, &["config", "get", SERVER, CONFIG])?;
    contains("the config is read back", value, CONFIG_VALUE)?;

    for (engine, port, stack_port) in ENGINES {
        report.push(one_container(vm, &inputs, engine, port)?);
        report.push(stack(vm, &inputs, engine, stack_port)?);
    }
    report.push(services(vm, &inputs)?);

    sign_in(vm, &inputs)?;
    cli(vm, &["secret", "remove", SERVER, SECRET, "--yes"])?;
    cli(vm, &["config", "remove", SERVER, CONFIG, "--yes"])?;
    level(vm, "off")?;
    Ok(report)
}

/// Runs the scenario after `connections`. On success, the report lines.
///
/// # Errors
///
/// [`ManagedError`] for the first step that fails.
pub fn run(vm: &mut Vm<'_>) -> Result<Vec<String>, ManagedError> {
    let result = steps(vm);
    if result.is_err() {
        // Shows why in the session log.
        let _ = vm.exec(
            &[
                "journalctl",
                "--no-pager",
                "-u",
                "rakitra-test-*",
                "-u",
                "docker",
                "-u",
                SERVICE,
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

    use crate::exec::Output;
    use crate::fake::{failed, ok, unrunnable, with_vm};

    /// What the fake VM remembers.
    #[derive(Debug, Default)]
    pub(crate) struct Fake {
        level: String,
        stopped: bool,
        active: bool,
        enabled: bool,
    }

    /// What a VM where everything works answers to the lines of this
    /// scenario; `None` for the others.
    pub(crate) fn answers(line: &str, fake: &mut Fake) -> Option<Output> {
        let has = |part: &str| line.contains(part);
        if let Some((_, level)) = line.split_once("'server-management' '") {
            fake.level = level.trim_end_matches('\'').to_owned();
            return Some(ok(""));
        }
        let ours = ["'main'", "managed", "shop-", "'127.0.0.1:180"];
        if !ours.iter().any(|part| has(part)) {
            return None;
        }
        if has("'get' '127.0.0.1:180") {
            return Some(if fake.stopped {
                failed(1, "")
            } else if has("'/reach/") {
                ok("200\nopen\n")
            } else if has(":18091'") || has(":18092'") {
                ok(&format!("200\n{BODY}stack\n"))
            } else {
                ok(&format!("200\n{BODY}managed\n"))
            });
        }
        if has("'main'") {
            let changes = ["'create'", "'set'", "'pull'"];
            let denied = fake.level == "off" && has("'list'")
                || fake.level == "view" && changes.iter().any(|part| has(part))
                || fake.level != "full" && has("'service'")
                || has("'rakitra-helper'");
            if denied {
                return Some(failed(1, "refused"));
            }
            if has("'container' 'stop'") {
                fake.stopped = true;
            } else if has("'container' 'start'") || has("'container' 'create'") {
                fake.stopped = false;
            } else if has("'service' 'start'") || has("'service' 'restart'") {
                fake.active = true;
            } else if has("'service' 'stop'") {
                fake.active = false;
            } else if has("'service' 'enable'") {
                fake.enabled = true;
            } else if has("'service' 'disable'") {
                fake.enabled = false;
            } else if has("'stack' 'create'") {
                fake.stopped = false;
            }
            return Some(ok(&format!(
                "managed-docker managed-podman {SECRET} {SERVICE} {CONFIG_VALUE}\n"
            )));
        }
        Some(if has("'inspect' '--format") {
            ok("journald\n")
        } else if has("'inspect'") {
            ok(&format!("\"Destination\": \"/run/secrets/{SECRET}\"\n"))
        } else if has("'cat' ") {
            ok(SECRET_VALUE)
        } else if has("'grep' ") || has("'test' '-e'") {
            failed(1, "")
        } else if has("'is-active'") {
            if fake.active { ok("") } else { failed(3, "") }
        } else if has("'is-enabled'") {
            if fake.enabled { ok("") } else { failed(1, "") }
        } else {
            ok("")
        })
    }

    /// The scenario on a fake VM where `change` may answer first.
    fn scenario(
        change: impl Fn(&str) -> Option<Output> + 'static,
    ) -> (Result<Vec<String>, ManagedError>, Vec<String>) {
        let mut fake = Fake::default();
        with_vm(
            move |line, _| {
                Ok(change(line)
                    .or_else(|| answers(line, &mut fake))
                    .unwrap_or_else(|| ok("")))
            },
            run,
        )
    }

    fn failure(change: impl Fn(&str) -> Option<Output> + 'static) -> String {
        scenario(change).0.unwrap_err().to_string()
    }

    #[test]
    fn a_server_that_keeps_its_levels_passes() {
        let (report, lines) = scenario(|_| None);

        assert_eq!(report.unwrap().len(), 6);
        assert!(lines.iter().any(|line| line.ends_with("'full'")));
        assert!(lines.last().unwrap().ends_with("'server-management' 'off'"));
        // The value of the secret is never an argument of the CLI.
        assert!(
            !lines
                .iter()
                .any(|line| line.contains("'--no-input'") && line.contains(SECRET_VALUE))
        );
    }

    #[test]
    fn a_list_shown_at_off_fails() {
        let error = failure(|line| line.contains("'container' 'list'").then(|| ok("x\n")));

        assert!(error.starts_with("nothing is shown at `off`"), "{error}");
    }

    #[test]
    fn a_secret_the_engine_knows_fails() {
        let error =
            failure(|line| (line.contains("'inspect' 'managed-")).then(|| ok(SECRET_VALUE)));

        assert!(error.starts_with("the engine does not know"), "{error}");
    }

    #[test]
    fn a_secret_in_the_clear_on_disk_fails() {
        let error = failure(|line| line.contains("'grep' ").then(|| ok("")));

        assert!(error.contains("not kept in the clear"), "{error}");
    }

    #[test]
    fn a_stopped_container_that_answers_fails() {
        let error = failure(|line| {
            line.contains("'get' '127.0.0.1:18081'")
                .then(|| ok(&format!("200\n{BODY}managed\n")))
        });

        assert!(error.starts_with("a stopped container"), "{error}");
    }

    #[test]
    fn files_that_stay_after_a_removal_fail() {
        let error = failure(|line| {
            line.starts_with("'test' '-e' '/run/rakitra/items/")
                .then(|| ok(""))
        });

        assert!(error.starts_with("the files of a removed"), "{error}");
    }

    #[test]
    fn a_service_that_stays_fails() {
        let error = failure(|line| line.contains("'is-active'").then(|| ok("")));

        assert!(
            error.starts_with("the service is as it was told"),
            "{error}"
        );
    }

    #[test]
    fn a_vm_that_stops_working_at_any_step_fails_the_scenario() {
        let steps = scenario(|_| None).1.len();

        for broken in 0..steps {
            let mut fake = Fake::default();
            let (result, lines) = with_vm(
                move |line, index| {
                    if index == broken {
                        return Err(unrunnable());
                    }
                    Ok(answers(line, &mut fake).unwrap_or_else(|| ok("")))
                },
                run,
            );

            assert!(result.is_err(), "step {broken}: {:?}", lines.get(broken));
        }
    }

    /// What an Ubuntu 22.04 VM answers where the scenario differs: Podman 3
    /// starts nothing on a network it created and leaves nothing behind.
    fn podman_3() -> impl Fn(&str) -> Option<Output> + 'static {
        let tried = std::cell::Cell::new(false);
        let created = std::cell::Cell::new(false);
        move |line| {
            let has = |part: &str| line.contains(part);
            if has("'podman' '--version'") {
                return Some(ok("podman version 3.4.4\n"));
            }
            if has("'stack' 'create' 'main' 'podman'")
                || has("'container' 'create' 'main' 'podman'") && has("'--network'")
            {
                tried.set(true);
                return Some(failed(1, "refused"));
            }
            if has("'container' 'create' 'main' 'podman'") {
                created.set(true);
            }
            let listed = has("'container' 'list' 'main' 'podman'")
                || has("'network' 'list' 'main' 'podman'");
            (listed && tried.get() && !created.get()).then(|| ok(""))
        }
    }

    #[test]
    fn podman_3_is_refused_its_own_networks_and_passes() {
        let (report, lines) = scenario(podman_3());

        let report = report.unwrap();
        assert!(
            report
                .iter()
                .any(|line| line.contains("shop-podman: refused")),
            "{report:?}"
        );
        assert!(
            lines.iter().any(
                |line| line.contains("'create' 'main' 'podman' 'managed-podman'")
                    && !line.contains("'--network'")
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn a_podman_3_that_starts_on_its_network_fails() {
        let other = podman_3();
        let error = failure(move |line| {
            if line.contains("'container' 'create' 'main' 'podman'") {
                return Some(ok(""));
            }
            other(line)
        });

        assert!(error.starts_with("a container on a network"), "{error}");
    }

    #[test]
    fn what_a_refused_podman_3_leaves_behind_fails() {
        for (list, left, what) in [
            (
                "'container' 'list' 'main' 'podman'",
                "managed-podman",
                "a container that did not start",
            ),
            (
                "'network' 'list' 'main' 'podman'",
                "shop-podman",
                "a stack that did not start",
            ),
        ] {
            let other = podman_3();
            // The first listings are of the levels, before anything is made.
            let refused = std::cell::Cell::new(false);
            let error = failure(move |line| {
                if line.contains("'create' 'main' 'podman'") {
                    refused.set(true);
                }
                if refused.get() && line.contains(list) {
                    return Some(ok(left));
                }
                other(line)
            });

            assert!(error.starts_with(what), "{error}");
        }
    }

    #[test]
    fn a_compose_file_publishes_only_on_the_loopback() {
        let file = compose("18091");

        assert!(file.starts_with("services:\n  web:\n    image: "), "{file}");
        assert!(file.contains("- \"127.0.0.1:18091:8000\""), "{file}");
        assert!(file.contains("\n  peer:\n"), "{file}");
    }
}
