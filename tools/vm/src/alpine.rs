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
    /// The `rakitra-run` build, which `OpenRC` starts apps with.
    pub run: Option<&'a Path>,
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
    if let Some(run) = release.run {
        vm.upload(run, &format!("{RELEASE}/rakitra-run"))?;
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
pub(crate) mod tests {
    use super::*;

    use crate::exec::Output;
    use crate::fake::{failed, ok, unrunnable, with_vm};
    use std::cell::Cell;
    use std::rc::Rc;

    type Reply = Result<Output, crate::exec::ExecError>;

    /// What a healthy Alpine VM answers to `line`.
    pub(crate) fn healthy(line: &str) -> Output {
        for (path, expected) in RUN_DIRS {
            if line.ends_with(&format!("'{path}'")) && line.contains("'stat' '-c'") {
                return ok(&format!("{expected}\n"));
            }
        }
        if line.contains("'stat' '-c'") && line.ends_with("master-1.key'") {
            return ok("400 rakitrad:rakitrad\n");
        }
        if line.contains("'-f' '-c' '%T'") {
            return ok("cgroup2fs\n");
        }
        if line.contains("'getcap'") {
            return ok("/usr/local/libexec/rakitra/rakitra-proxy cap_net_bind_service=ep\n");
        }
        if line.contains("'cksum'") {
            return ok("123 45 /etc/rakitra/keys/master-1.key\n");
        }
        if line.contains("'status'") {
            return ok(" * status: started\n");
        }
        if line.contains("'rc-update' 'show'") {
            return ok("rakitra-agent | default\n");
        }
        if line.contains("'rakitra-agent' 'start'") {
            return failed(1, "not joined");
        }
        ok("")
    }

    struct Fixture {
        _bins: rakitra_testkit::PrivateDir,
        rakitrad: PathBuf,
        helper: PathBuf,
        proxy: PathBuf,
        cli: PathBuf,
        packaging: PathBuf,
    }

    fn fixture() -> Fixture {
        let bins = rakitra_testkit::private_dir().unwrap();
        let make = |name: &str| {
            let path = bins.path().join(name);
            std::fs::write(&path, "ELF").unwrap();
            path
        };
        Fixture {
            rakitrad: make("rakitrad"),
            helper: make("rakitra-helper"),
            proxy: make("rakitra-proxy"),
            cli: make("rakitra"),
            packaging: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging"),
            _bins: bins,
        }
    }

    impl Fixture {
        fn release(&self) -> Release<'_> {
            Release {
                rakitrad: &self.rakitrad,
                helper: &self.helper,
                proxy: &self.proxy,
                cli: &self.cli,
                run: None,
                packaging: &self.packaging,
            }
        }
    }

    fn scenario(
        answer: impl FnMut(&str, usize) -> Reply + 'static,
    ) -> (Result<Vec<String>, AlpineError>, Vec<String>) {
        let files = fixture();
        with_vm(answer, |vm| run(vm, &files.release()))
    }

    #[test]
    fn a_healthy_vm_passes_all_three_roles() {
        let (result, lines) = scenario(|line, _| Ok(healthy(line)));
        let report = result.unwrap();
        assert_eq!(report.len(), 4);
        assert!(report[0].starts_with("main:"));
        assert!(report[2].starts_with("cgroup: v2"));
        assert!(report[3].starts_with("worker:"));
        assert!(lines.iter().any(|l| l.contains("'--role' 'main'")));
        assert!(lines.iter().any(|l| l.contains("'--role' 'worker'")));
        assert!(!lines.iter().any(|l| l.contains("'reboot'")));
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
    fn a_command_that_fails_stops_the_scenario_unless_the_scenario_expects_it() {
        let (_, lines) = scenario(|line, _| Ok(healthy(line)));
        for (at, sent) in lines.iter().enumerate() {
            let (result, _) = scenario(move |line, index| {
                if index == at {
                    Ok(failed(2, "boom"))
                } else {
                    Ok(healthy(line))
                }
            });
            // `rc-service ... status` is looked at again, and the agent's
            // refusal is what the worker role wants.
            let tolerated = sent.contains("'status'") || sent.contains("'start'");
            assert_eq!(result.is_ok(), tolerated, "command {at}: {sent}");
        }
    }

    #[test]
    fn a_missing_packaging_file_is_named_before_anything_is_sent() {
        let empty = rakitra_testkit::private_dir().unwrap();
        let files = fixture();
        let (result, lines) = with_vm(
            |line, _| Ok(healthy(line)),
            |vm| {
                let release = Release {
                    packaging: empty.path(),
                    ..files.release()
                };
                run(vm, &release)
            },
        );
        assert!(matches!(result, Err(AlpineError::Packaging { .. })));
        assert_eq!(lines, Vec::<String>::new());
    }

    #[test]
    fn an_installer_that_fails_reports_its_output() {
        let (result, _) = scenario(|line, _| {
            if line.contains("'sh' '/root/release/packaging/install-files.sh'") {
                return Ok(failed(3, "no such user"));
            }
            Ok(healthy(line))
        });
        match result {
            Err(AlpineError::Install { code, output }) => {
                assert_eq!(code, Some(3));
                assert!(output.contains("no such user"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_service_that_never_starts_is_reported_with_its_last_status() {
        let (result, lines) = scenario(|line, _| {
            if line.contains("'status'") {
                return Ok(ok(" * status: crashed\n"));
            }
            Ok(healthy(line))
        });
        match result {
            Err(AlpineError::Fact { what, found, .. }) => {
                assert!(what.contains("rakitra-helper"));
                assert_eq!(found, "* status: crashed");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(lines.iter().filter(|l| l.contains("'status'")).count(), 60);
    }

    #[test]
    fn what_the_installer_leaves_wrong_is_named() {
        for (needle, answer, what) in [
            (
                "'/run/rakitra/proxy'",
                "2755 root:root\n",
                "/run/rakitra/proxy",
            ),
            ("master-1.key'", "644 root:root\n", "master-1.key"),
            ("'getcap'", "\n", "capability"),
            ("'rc-update' 'show'", "rakitrad\n", "rc-update"),
        ] {
            let (result, _) = scenario(move |line, _| {
                if line.contains(needle) && !line.contains("'cksum'") {
                    return Ok(ok(answer));
                }
                Ok(healthy(line))
            });
            match result {
                Err(AlpineError::Fact {
                    what: named, found, ..
                }) => {
                    assert!(named.contains(what), "{named}");
                    assert_eq!(found, answer.trim());
                }
                other => panic!("{needle}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_key_that_changes_on_the_second_run_is_caught() {
        let sums = Rc::new(Cell::new(0));
        let (result, _) = scenario(move |line, _| {
            if line.contains("'cksum'") {
                sums.set(sums.get() + 1);
                return Ok(ok(&format!("{}\n", sums.get())));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Fact { ref what, .. }) if what.contains("second run")
        ));
    }

    #[test]
    fn a_hybrid_image_is_rebooted_and_must_come_back_on_cgroup_v2() {
        let mounted = Rc::new(Cell::new(false));
        let down = Rc::new(Cell::new(false));
        let (result, lines) = scenario(move |line, _| {
            if line.contains("'-f' '-c' '%T'") {
                return Ok(ok(if mounted.get() {
                    "cgroup2fs\n"
                } else {
                    "tmpfs\n"
                }));
            }
            if line.contains("'reboot'") {
                mounted.set(true);
                down.set(true);
                return Ok(ok(""));
            }
            // After the reboot command the VM stops answering once.
            if line == "'true'" && down.replace(false) {
                return Ok(failed(255, "refused"));
            }
            Ok(healthy(line))
        });
        let report = result.unwrap();
        assert!(report.iter().any(|l| l.contains("rebooted")));
        assert!(lines.iter().any(|l| l.contains("'cloud-init' 'status'")));
    }

    #[test]
    fn a_vm_still_answering_is_probed_again_until_it_stops() {
        let mounted = Rc::new(Cell::new(false));
        let answers = Rc::new(Cell::new(0_usize));
        let seen = Rc::clone(&answers);
        let (result, lines) = scenario(move |line, _| {
            if line.contains("'-f' '-c' '%T'") {
                return Ok(ok(if mounted.get() {
                    "cgroup2fs\n"
                } else {
                    "tmpfs\n"
                }));
            }
            if line.contains("'reboot'") {
                mounted.set(true);
                return Ok(ok(""));
            }
            // It answers twice more, then refuses once.
            if line == "'true'" {
                seen.set(seen.get().saturating_add(1));
                if seen.get() == 3 {
                    return Ok(failed(255, "refused"));
                }
            }
            Ok(healthy(line))
        });

        result.unwrap();
        // Three probes (the third one refused), then the login that waits
        // for SSH.
        let probes = lines.iter().filter(|line| *line == "'true'").count();
        assert_eq!(probes, 4, "{lines:?}");
    }

    #[test]
    fn a_vm_that_stays_on_the_hybrid_layout_fails() {
        let down = Rc::new(Cell::new(true));
        let (result, _) = scenario(move |line, _| {
            if line.contains("'-f' '-c' '%T'") {
                return Ok(ok("tmpfs\n"));
            }
            if line == "'true'" && down.replace(false) {
                return Ok(failed(255, "refused"));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Fact { ref what, .. }) if what == "/sys/fs/cgroup"
        ));
    }

    #[test]
    fn an_agent_that_starts_before_the_join_is_caught() {
        let (result, _) = scenario(|line, _| {
            if line.contains("'rakitra-agent' 'start'") {
                return Ok(ok(""));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(AlpineError::Fact { ref expected, .. }) if expected == "a refusal"
        ));
    }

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
