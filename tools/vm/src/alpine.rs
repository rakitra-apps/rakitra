//! The `alpine` scenario: Rakitra installs and starts on an `OpenRC` image
//! (roadmap step 8.5, ADR 0041).
//!
//! It runs the real `packaging/install-files.sh`, as `install.sh` does after
//! it has verified a release, on the unpacked binaries and the scripts of
//! `packaging/`:
//!
//! 1. **main**: users, directories, the master key, the scripts and
//!    `rc-update`; `rakitra-helper`, `rakitra-proxy` and `rakitrad` are
//!    started and must report `started`; the sockets' directories have the
//!    modes the daemons check; the key is `rakitrad`'s `0400` file; the proxy
//!    holds its file capability. A second run keeps the key.
//! 2. **cgroup v2**: the installer sets `rc_cgroup_mode="unified"`; when the
//!    image booted with the hybrid layout the VM is rebooted, and the three
//!    services must come back by themselves.
//! 3. **worker**: the main role is taken off the host, then the installer
//!    runs with `--role worker`: the helper and the proxy run, the agent is
//!    added to the runlevel but refuses to start before `rakitra join`.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::guest::{Vm, VmError};

/// Where the release is unpacked in the VM.
const RELEASE: &str = "/root/release";

/// The scripts of `packaging/` the installer needs, relative to it.
pub const PACKAGING_FILES: &[&str] = &[
    "install-files.sh",
    "openrc/rakitra-helper",
    "openrc/rakitra-proxy",
    "openrc/rakitrad",
    "openrc/rakitra-agent",
    "openrc/rakitra-firewall",
];

/// The services of a main server, in the order they start.
const MAIN_SERVICES: [&str; 3] = ["rakitra-helper", "rakitra-proxy", "rakitrad"];

/// The directories under `/run/rakitra`: the path, its mode and its owner.
const RUN_DIRS: [(&str, &str); 4] = [
    ("/run/rakitra/rakitrad", "2750 rakitrad:rakitra"),
    ("/run/rakitra/proxy", "2750 rakitra-proxy:rakitrad"),
    ("/run/rakitra/panel", "2750 rakitrad:rakitra-proxy"),
    ("/run/rakitra/agent", "2750 rakitrad:rakitra-proxy"),
];

/// The binaries of the release and where `packaging/` is on the host.
#[derive(Debug, Clone, Copy)]
pub struct Release<'a> {
    /// The `rakitrad` build.
    pub rakitrad: &'a Path,
    /// The `rakitra-helper` build.
    pub helper: &'a Path,
    /// The `rakitra-proxy` build.
    pub proxy: &'a Path,
    /// The CLI build, `rakitra`.
    pub cli: &'a Path,
    /// The `packaging/` directory of the repository.
    pub packaging: &'a Path,
}

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum AlpineError {
    /// The VM could not be used, or a step in it failed.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// A file of `packaging/` is missing on the host.
    #[error("{path} is missing: not the packaging directory of a checkout")]
    Packaging {
        /// The file.
        path: PathBuf,
    },
    /// The installer did not finish.
    #[error("install-files.sh failed with {code:?}: {output}")]
    Install {
        /// Its exit code.
        code: Option<i32>,
        /// What it printed.
        output: String,
    },
    /// Something the installer should have made is not as it should be.
    #[error("{what}: expected {expected:?}, found {found:?}")]
    Fact {
        /// What was looked at.
        what: String,
        /// What it should have been.
        expected: String,
        /// What it was.
        found: String,
    },
}

fn fact(what: &str, expected: &str, found: &str) -> Result<(), AlpineError> {
    if expected == found {
        return Ok(());
    }
    Err(AlpineError::Fact {
        what: what.to_owned(),
        expected: expected.to_owned(),
        found: found.to_owned(),
    })
}

/// Whether `rc-service NAME status` says the service is up.
fn started(status: &str) -> bool {
    status.contains("status: started")
}

/// The `mode owner:group` of `path`, as `stat -c '%a %U:%G'` prints it.
fn stat(vm: &mut Vm<'_>, path: &str) -> Result<String, AlpineError> {
    Ok(vm
        .check(&["stat", "-c", "%a %U:%G", path])?
        .trim()
        .to_owned())
}

fn upload_release(vm: &mut Vm<'_>, release: &Release<'_>) -> Result<(), AlpineError> {
    for file in PACKAGING_FILES {
        let local = release.packaging.join(file);
        if !local.is_file() {
            return Err(AlpineError::Packaging { path: local });
        }
    }
    vm.check(&["mkdir", "-p", &format!("{RELEASE}/packaging/openrc")])?;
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
            &format!("{RELEASE}/packaging/{file}"),
        )?;
    }
    Ok(())
}

fn install(vm: &mut Vm<'_>, role: &str) -> Result<String, AlpineError> {
    let script = format!("{RELEASE}/packaging/install-files.sh");
    let output = vm.exec(
        &[
            "sh",
            &script,
            "--release",
            RELEASE,
            "--init",
            "openrc",
            "--role",
            role,
        ],
        None,
    )?;
    if !output.success() {
        return Err(AlpineError::Install {
            code: output.code,
            output: format!("{}{}", output.stdout_text(), output.stderr_text()),
        });
    }
    Ok(output.stdout_text())
}

/// Waits until `rc-service NAME status` says `started`, looking as often as
/// the VM allows.
fn wait_started(vm: &mut Vm<'_>, name: &str) -> Result<(), AlpineError> {
    let mut last = String::new();
    for _ in 0..vm.wait_attempts() {
        let output = vm.exec(&["rc-service", name, "status"], None)?;
        last = format!("{}{}", output.stdout_text(), output.stderr_text());
        if started(&last) {
            return Ok(());
        }
        vm.pause();
    }
    Err(AlpineError::Fact {
        what: format!("rc-service {name} status"),
        expected: "started".to_owned(),
        found: last.trim().to_owned(),
    })
}

fn main_role(vm: &mut Vm<'_>, release: &Release<'_>) -> Result<Vec<String>, AlpineError> {
    upload_release(vm, release)?;
    install(vm, "main")?;
    for name in MAIN_SERVICES {
        wait_started(vm, name)?;
    }
    for (path, expected) in RUN_DIRS {
        fact(path, expected, &stat(vm, path)?)?;
    }
    fact(
        "/etc/rakitra/keys/master-1.key",
        "400 rakitrad:rakitrad",
        &stat(vm, "/etc/rakitra/keys/master-1.key")?,
    )?;
    let caps = vm.check(&["getcap", "/usr/local/libexec/rakitra/rakitra-proxy"])?;
    if !caps.contains("cap_net_bind_service") {
        return Err(AlpineError::Fact {
            what: "the file capability of rakitra-proxy".to_owned(),
            expected: "cap_net_bind_service".to_owned(),
            found: caps.trim().to_owned(),
        });
    }
    // The key is made once: a second run keeps it.
    let before = vm.check(&["cksum", "/etc/rakitra/keys/master-1.key"])?;
    install(vm, "main")?;
    let after = vm.check(&["cksum", "/etc/rakitra/keys/master-1.key"])?;
    fact("the master key after a second run", &before, &after)?;
    for name in MAIN_SERVICES {
        wait_started(vm, name)?;
    }
    Ok(vec![
        "main: the installer ran twice; helper, proxy and rakitrad started".to_owned(),
        "main: socket directories, the 0400 key of rakitrad and the proxy's capability are right"
            .to_owned(),
    ])
}

/// Reboots when the image booted with the hybrid cgroup layout, then checks
/// that cgroup v2 is at `/sys/fs/cgroup` and the services came back.
fn cgroup_v2(vm: &mut Vm<'_>) -> Result<Vec<String>, AlpineError> {
    let mut report = Vec::new();
    let mode = vm.check(&["stat", "-f", "-c", "%T", "/sys/fs/cgroup"])?;
    if mode.trim() != "cgroup2fs" {
        vm.reboot()?;
        report.push("cgroup: rebooted so that rc_cgroup_mode=\"unified\" applies".to_owned());
    }
    let mode = vm.check(&["stat", "-f", "-c", "%T", "/sys/fs/cgroup"])?;
    fact("/sys/fs/cgroup", "cgroup2fs", mode.trim())?;
    for name in MAIN_SERVICES {
        wait_started(vm, name)?;
    }
    report.push("cgroup: v2 at /sys/fs/cgroup; the three services started at boot".to_owned());
    Ok(report)
}

fn worker_role(vm: &mut Vm<'_>) -> Result<Vec<String>, AlpineError> {
    for name in MAIN_SERVICES {
        vm.check(&["rc-service", name, "stop"])?;
    }
    vm.check(&["rc-update", "del", "rakitrad", "default"])?;
    install(vm, "worker")?;
    for name in ["rakitra-helper", "rakitra-proxy"] {
        wait_started(vm, name)?;
    }
    let listed = vm.check(&["rc-update", "show", "default"])?;
    if !listed.contains("rakitra-agent") {
        return Err(AlpineError::Fact {
            what: "rc-update show default".to_owned(),
            expected: "rakitra-agent in it".to_owned(),
            found: listed.trim().to_owned(),
        });
    }
    // Not joined yet: the script refuses, and nothing is left running.
    let start = vm.exec(&["rc-service", "rakitra-agent", "start"], None)?;
    if start.success() {
        return Err(AlpineError::Fact {
            what: "rc-service rakitra-agent start before the join".to_owned(),
            expected: "a refusal".to_owned(),
            found: "it started".to_owned(),
        });
    }
    Ok(vec![
        "worker: helper and proxy run; the agent is added and refuses to start before the join"
            .to_owned(),
    ])
}

/// Runs the scenario on an `OpenRC` VM.
///
/// # Errors
///
/// [`AlpineError`] for the first thing that is not as the installer should
/// leave it.
pub fn run(vm: &mut Vm<'_>, release: &Release<'_>) -> Result<Vec<String>, AlpineError> {
    let mut report = main_role(vm, release)?;
    report.extend(cgroup_v2(vm)?);
    report.extend(worker_role(vm)?);
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_started_service_is_recognised() {
        assert!(started(" * status: started\n"));
        assert!(!started(" * status: stopped\n"));
        assert!(!started(" * status: crashed\n"));
        assert!(!started(""));
    }

    #[test]
    fn a_fact_that_differs_names_both_sides() {
        assert!(fact("x", "a", "a").is_ok());
        let error = fact("the key", "400", "644").unwrap_err().to_string();
        assert!(error.contains("the key"));
        assert!(error.contains("400") && error.contains("644"));
    }

    #[test]
    fn every_script_the_installer_reads_is_listed() {
        let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging");
        for file in PACKAGING_FILES {
            assert!(packaging.join(file).is_file(), "{file}");
        }
        for service in ["helper", "proxy", "agent", "firewall"] {
            assert!(PACKAGING_FILES.contains(&format!("openrc/rakitra-{service}").as_str()));
        }
        assert!(PACKAGING_FILES.contains(&"openrc/rakitrad"));
    }

    #[test]
    fn the_run_directories_match_the_helper_script() {
        let script = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/openrc/rakitra-helper"),
        )
        .unwrap();
        for (path, expected) in RUN_DIRS {
            let (mode, owner) = expected.split_once(' ').unwrap();
            assert!(
                script.contains(&format!("checkpath -d -m {mode} -o {owner} {path}")),
                "{path}"
            );
        }
    }
}
