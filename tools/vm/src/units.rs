//! The `units` scenario: the systemd units of `packaging/`, as the installer
//! lays them out, start and stay up (ADR 0006).
//!
//! The other scenarios start the daemons with `systemd-run`, which has none of
//! the sandboxing of the shipped units; a directive that breaks a daemon would
//! pass them all. It runs last, because it replaces those daemons.

use crate::alpine::{AlpineError, Release, fact};
use crate::guest::Vm;

/// Where the release is unpacked in the VM.
const RELEASE: &str = "/root/installed";

/// The files of `packaging/` the installer needs on systemd, relative to it.
pub const PACKAGING_FILES: &[&str] = &[
    "install-files.sh",
    "sysusers.d/rakitra.conf",
    "tmpfiles.d/rakitra.conf",
    "systemd/rakitra-helper.service",
    "systemd/rakitra-proxy.service",
    "systemd/rakitrad.service",
    "systemd/rakitra-agent.service",
    "systemd/rakitra-firewall.service",
    "systemd/rakitra-connections.service",
];

/// The services of a main server, each with the command that succeeds once it
/// really serves: a unit is "active" before its program has done anything.
const SERVICES: [(&str, &[&str]); 3] = [
    (
        "rakitra-helper",
        &["test", "-S", "/run/rakitra/helper/helper.sock"],
    ),
    (
        "rakitra-proxy",
        &["sh", "-c", "ss -Hltn 'sport = :80' | grep -q ."],
    ),
    (
        "rakitrad",
        &["test", "-S", "/run/rakitra/rakitrad/api.sock"],
    ),
];

/// Where the proxy writes, and the directory above it that no one else enters.
const PROXY_STATE: [(&str, &str); 2] = [
    ("/var/lib/rakitra-proxy", "750 root:rakitra-proxy"),
    (
        "/var/lib/rakitra-proxy/state",
        "700 rakitra-proxy:rakitra-proxy",
    ),
];

/// What the earlier scenarios leave behind that a fresh host does not have.
const CLEAR: &str = "systemctl stop 'rakitra-test-*' && \
    rm -rf /var/lib/rakitra /var/lib/rakitra-proxy /run/rakitra";

fn upload_release(vm: &mut Vm<'_>, release: &Release<'_>) -> Result<(), AlpineError> {
    for file in PACKAGING_FILES {
        let local = release.packaging.join(file);
        if !local.is_file() {
            return Err(AlpineError::Packaging { path: local });
        }
    }
    let packaging = format!("{RELEASE}/packaging");
    vm.check(&[
        "mkdir",
        "-p",
        &format!("{packaging}/sysusers.d"),
        &format!("{packaging}/tmpfiles.d"),
        &format!("{packaging}/systemd"),
    ])?;
    for (local, name) in [
        (release.rakitrad, "rakitrad"),
        (release.helper, "rakitra-helper"),
        (release.proxy, "rakitra-proxy"),
        (release.cli, "rakitra"),
    ] {
        vm.upload(local, &format!("{RELEASE}/{name}"))?;
    }
    for file in PACKAGING_FILES {
        vm.upload(
            &release.packaging.join(file),
            &format!("{packaging}/{file}"),
        )?;
    }
    Ok(())
}

fn install(vm: &mut Vm<'_>) -> Result<(), AlpineError> {
    let script = format!("{RELEASE}/packaging/install-files.sh");
    let output = vm.exec(&["sh", &script, "--release", RELEASE], None)?;
    if !output.success() {
        return Err(AlpineError::Install {
            code: output.code,
            output: format!("{}{}", output.stdout_text(), output.stderr_text()),
        });
    }
    Ok(())
}

/// Waits until `probe` succeeds, then checks that `name` got there without
/// systemd having had to start it again.
fn serves(vm: &mut Vm<'_>, name: &str, probe: &[&str]) -> Result<(), AlpineError> {
    let mut up = false;
    for _ in 0..vm.wait_attempts() {
        up = vm.exec(probe, None)?.success();
        if up {
            break;
        }
        vm.pause();
    }
    if !up {
        let status = vm.exec(&["systemctl", "status", "--no-pager", name], None)?;
        return Err(AlpineError::Fact {
            what: format!("{name} under its unit"),
            expected: "serving".to_owned(),
            found: status.stdout_text().trim().to_owned(),
        });
    }
    let restarts = vm.check(&["systemctl", "show", "-p", "NRestarts", "--value", name])?;
    fact(&format!("restarts of {name}"), "0", restarts.trim())
}

/// Runs the scenario on a systemd VM.
///
/// # Errors
///
/// [`AlpineError`] for the first thing that is not as the installer should
/// leave it.
pub fn run(vm: &mut Vm<'_>, release: &Release<'_>) -> Result<Vec<String>, AlpineError> {
    vm.check(&["sh", "-c", CLEAR])?;
    upload_release(vm, release)?;
    install(vm)?;
    for (name, probe) in SERVICES {
        serves(vm, name, probe)?;
    }
    for (path, expected) in PROXY_STATE {
        let found = vm.check(&["stat", "-c", "%a %U:%G", path])?;
        fact(path, expected, found.trim())?;
    }
    Ok(vec![
        "units: helper, proxy and rakitrad serve under the shipped units, without a restart"
            .to_owned(),
    ])
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::exec::{ExecError, Output};
    use crate::fake::{failed, ok, unrunnable, with_vm};

    type Reply = Result<Output, ExecError>;

    fn healthy(line: &str) -> Output {
        if line.contains("NRestarts") {
            return ok("0\n");
        }
        if line.contains("'stat'") {
            if line.contains("rakitra-proxy/state") {
                return ok("700 rakitra-proxy:rakitra-proxy\n");
            }
            return ok("750 root:rakitra-proxy\n");
        }
        ok("")
    }

    fn scenario_with(
        packaging: &Path,
        answer: impl FnMut(&str, usize) -> Reply + 'static,
    ) -> (Result<Vec<String>, AlpineError>, Vec<String>) {
        let bins = rakitra_testkit::private_dir().unwrap();
        let bin: PathBuf = bins.path().join("bin");
        std::fs::write(&bin, "ELF").unwrap();
        let release = Release {
            rakitrad: &bin,
            helper: &bin,
            proxy: &bin,
            cli: &bin,
            run: None,
            packaging,
        };
        with_vm(answer, |vm| run(vm, &release))
    }

    fn scenario(
        answer: impl FnMut(&str, usize) -> Reply + 'static,
    ) -> (Result<Vec<String>, AlpineError>, Vec<String>) {
        let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging");
        scenario_with(&packaging, answer)
    }

    #[test]
    fn a_healthy_host_passes_and_installs_after_clearing() {
        let (result, lines) = scenario(|line, _| Ok(healthy(line)));
        assert_eq!(result.unwrap().len(), 1);
        let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
        assert!(at("rakitra-test-*") < at("'--release'"), "{lines:?}");
    }

    #[test]
    fn a_command_that_cannot_run_stops_the_scenario_wherever_it_is() {
        let (healthy_run, lines) = scenario(|line, _| Ok(healthy(line)));
        healthy_run.unwrap();
        for at in 0..lines.len() {
            let (result, _) = scenario(move |line, index| {
                if index == at {
                    Err(unrunnable())
                } else {
                    Ok(healthy(line))
                }
            });
            assert!(matches!(result, Err(AlpineError::Vm(_))), "command {at}");
        }
    }

    #[test]
    fn a_missing_packaging_file_is_named() {
        let empty = rakitra_testkit::private_dir().unwrap();
        let (result, _) = scenario_with(empty.path(), |line, _| Ok(healthy(line)));
        assert!(matches!(
            result,
            Err(AlpineError::Packaging { path }) if path.ends_with("install-files.sh")
        ));
    }

    #[test]
    fn a_failing_installer_reports_its_output() {
        let (result, _) = scenario(|line, _| {
            if line.contains("'--release'") {
                return Ok(failed(1, "no room"));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Install { output, .. }) if output.contains("no room")
        ));
    }

    #[test]
    fn a_proxy_that_never_listens_is_reported_with_its_status() {
        let (result, _) = scenario(|line, _| {
            if line.contains("sport = :80") {
                return Ok(failed(1, ""));
            }
            if line.contains("'status'") {
                return Ok(ok("activating (auto-restart)\n"));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Fact { what, found, .. })
                if what.starts_with("rakitra-proxy") && found.contains("auto-restart")
        ));
    }

    #[test]
    fn a_service_that_had_to_be_restarted_is_caught() {
        let (result, _) = scenario(|line, _| {
            if line.contains("NRestarts") {
                return Ok(ok("2\n"));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Fact { found, .. }) if found == "2"
        ));
    }

    #[test]
    fn a_proxy_state_others_can_reach_is_caught() {
        let (result, _) = scenario(|line, _| {
            if line.contains("'stat'") {
                return Ok(ok("700 rakitra-proxy:rakitra-proxy\n"));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Fact { what, .. }) if what == "/var/lib/rakitra-proxy"
        ));
    }

    #[test]
    fn every_file_the_installer_needs_is_in_the_repository() {
        let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging");
        for file in PACKAGING_FILES {
            assert!(packaging.join(file).is_file(), "{file}");
        }
    }
}
