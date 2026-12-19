//! The `smoke` scenario: the image is a platform Rakitra supports
//! (docs/09-platform-support.md) and the release binaries run on it.
//!
//! It checks what every later scenario relies on: kernel ≥ 5.15, the
//! expected init system, a kernel with cgroup v2, and that the static musl
//! `rakitrad` and `rakitra-helper` start and report this build's version.
//! It also records facts later steps will need, without failing on them:
//! whether cgroup v2 is the hierarchy at `/sys/fs/cgroup` (`OpenRC` mounts a
//! hybrid one by default, which `rakitra setup` will switch), the active
//! LSMs and nftables.

use std::path::Path;

use thiserror::Error;

use crate::guest::{Vm, VmError};
use crate::image::{Image, Init};

/// The oldest kernel Rakitra supports.
pub const MIN_KERNEL: (u32, u32) = (5, 15);

/// Where the binaries under test are installed in the VM.
pub const INSTALL_DIR: &str = "/usr/local/libexec/rakitra-test";

/// The binaries under test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binaries<'a> {
    /// The `rakitrad` release build.
    pub rakitrad: &'a Path,
    /// The `rakitra-helper` release build.
    pub helper: &'a Path,
}

/// Why the image or the binaries failed the scenario.
#[derive(Debug, Error)]
pub enum SmokeError {
    /// The VM could not be used.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// The kernel is older than [`MIN_KERNEL`], or its version unreadable.
    #[error("kernel {found:?} is older than 5.15 or not a kernel version")]
    Kernel {
        /// What `uname -r` printed.
        found: String,
    },
    /// The image does not run the init system it is pinned with.
    #[error("the image does not run {expected:?}")]
    Init {
        /// The init system expected.
        expected: Init,
    },
    /// The kernel does not support cgroup v2.
    #[error("the kernel does not support cgroup v2")]
    Cgroup,
    /// A binary did not report this build's version.
    #[error("{binary} --version printed {output:?}, not {expected:?}")]
    Version {
        /// The binary.
        binary: &'static str,
        /// What it printed.
        output: String,
        /// What it should have printed.
        expected: String,
    },
}

/// The `major.minor` at the start of a kernel release such as
/// `6.1.0-28-cloud-amd64`.
#[must_use]
pub fn kernel_version(release: &str) -> Option<(u32, u32)> {
    let mut parts = release.trim().splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts
        .next()?
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    Some((major, minor))
}

/// Runs the scenario; on success, the report lines.
///
/// # Errors
///
/// [`SmokeError`] for the first check that fails.
pub fn run(
    vm: &mut Vm<'_>,
    image: &Image,
    binaries: Binaries<'_>,
) -> Result<Vec<String>, SmokeError> {
    let mut report = Vec::new();

    let release = vm.check(&["uname", "-r"])?;
    let release = release.trim().to_owned();
    match kernel_version(&release) {
        Some(version) if version >= MIN_KERNEL => report.push(format!("kernel {release}: ok")),
        _ => return Err(SmokeError::Kernel { found: release }),
    }

    let systemd = vm.probe(&["test", "-d", "/run/systemd/system"])?;
    let openrc = vm.probe(&["test", "-d", "/run/openrc"])?;
    let (expected, runs) = match image.init {
        Init::Systemd => ("systemd", systemd && !openrc),
        Init::OpenRc => ("OpenRC", openrc && !systemd),
    };
    if !runs {
        return Err(SmokeError::Init {
            expected: image.init,
        });
    }
    report.push(format!("init {expected}: ok"));

    if !vm.probe(&["grep", "-qx", "nodev\tcgroup2", "/proc/filesystems"])? {
        return Err(SmokeError::Cgroup);
    }
    report.push("cgroup v2: supported".to_owned());

    vm.check(&["mkdir", "-p", INSTALL_DIR])?;
    for (binary, local) in [
        ("rakitrad", binaries.rakitrad),
        ("rakitra-helper", binaries.helper),
    ] {
        let remote = format!("{INSTALL_DIR}/{binary}");
        vm.upload(local, &remote)?;
        let output = vm.check(&[&remote, "--version"])?;
        let expected = format!("{binary} {}\n", env!("CARGO_PKG_VERSION"));
        if output != expected {
            return Err(SmokeError::Version {
                binary,
                output,
                expected,
            });
        }
        report.push(format!("{binary} {}: runs", env!("CARGO_PKG_VERSION")));
    }

    let lsm = vm.exec(&["cat", "/sys/kernel/security/lsm"], None)?;
    let lsm = if lsm.success() {
        lsm.stdout_text().trim().to_owned()
    } else {
        "unreadable".to_owned()
    };
    report.push(format!("fact: active LSMs {lsm}"));
    let unified = vm.probe(&["test", "-f", "/sys/fs/cgroup/cgroup.controllers"])?;
    report.push(format!(
        "fact: cgroup v2 {} at /sys/fs/cgroup",
        if unified { "mounted" } else { "not mounted" }
    ));
    let nft = vm.probe(&["test", "-x", "/usr/sbin/nft"])?;
    report.push(format!(
        "fact: nft {}",
        if nft { "installed" } else { "not installed" }
    ));
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::exec::{Cmd, Output};
    use crate::fake::{FakeRunner, failed, fake_tools, ok};
    use crate::guest::{Accel, Boot, Spec, Timeouts};
    use crate::image::find;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;

    const VERSION: &str = env!("CARGO_PKG_VERSION");

    #[test]
    fn kernel_version_reads_major_and_minor() {
        assert_eq!(kernel_version("6.1.0-28-cloud-amd64\n"), Some((6, 1)));
        assert_eq!(kernel_version("5.15.0-130-generic"), Some((5, 15)));
        assert_eq!(kernel_version("6.12.9-0-virt"), Some((6, 12)));
        assert_eq!(kernel_version("6.18"), Some((6, 18)));
        assert_eq!(kernel_version("6.7-rc1"), Some((6, 7)));
    }

    #[test]
    fn kernel_version_refuses_what_is_not_a_version() {
        for text in ["", "6", "6.", ".1", "x.1", "6.x", "-6.1", "6.99999999999"] {
            assert_eq!(kernel_version(text), None, "{text:?}");
        }
    }

    #[test]
    fn min_kernel_compares_across_the_boundary() {
        assert!(kernel_version("5.15.0").unwrap() >= MIN_KERNEL);
        assert!(kernel_version("5.14.21").unwrap() < MIN_KERNEL);
        assert!(kernel_version("4.19.0").unwrap() < MIN_KERNEL);
        assert!(kernel_version("6.0.0").unwrap() >= MIN_KERNEL);
    }

    /// A fake VM host: SSH answers from `answers`, keyed by the quoted
    /// command line; anything else succeeds silently.
    fn host(answers: HashMap<String, Output>) -> FakeRunner {
        FakeRunner::new(move |cmd: &Cmd| {
            let program = cmd
                .program()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            if program == "ssh-keygen" {
                let path = PathBuf::from(cmd.argv().last().unwrap());
                fs::write(&path, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n").unwrap();
                fs::write(path.with_extension("pub"), "ssh-ed25519 AAAA rakitra-vm\n").unwrap();
            }
            let line = cmd.argv().last().unwrap().to_string_lossy().into_owned();
            Ok(answers.get(&line).cloned().unwrap_or_else(|| ok("")))
        })
    }

    /// The answers of a healthy systemd VM.
    fn healthy() -> HashMap<String, Output> {
        let mut answers = HashMap::new();
        answers.insert("'uname' '-r'".into(), ok("6.1.0-28-cloud-amd64\n"));
        answers.insert("'test' '-d' '/run/openrc'".into(), failed(1, ""));
        answers.insert(
            format!("'{INSTALL_DIR}/rakitrad' '--version'"),
            ok(&format!("rakitrad {VERSION}\n")),
        );
        answers.insert(
            format!("'{INSTALL_DIR}/rakitra-helper' '--version'"),
            ok(&format!("rakitra-helper {VERSION}\n")),
        );
        answers.insert(
            "'cat' '/sys/kernel/security/lsm'".into(),
            ok("lockdown,capability,landlock,yama,apparmor\n"),
        );
        answers
    }

    fn scenario(
        answers: HashMap<String, Output>,
        image: &str,
    ) -> (Result<Vec<String>, SmokeError>, Vec<String>) {
        let (tools_dir, tools) = fake_tools();
        let run_dir = rakitra_testkit::private_dir().unwrap();
        let log = rakitra_testkit::private_dir().unwrap();
        let bins = rakitra_testkit::private_dir().unwrap();
        fs::write(bins.path().join("rakitrad"), "ELF").unwrap();
        fs::write(bins.path().join("rakitra-helper"), "ELF").unwrap();
        let mut runner = host(answers);
        let boot = Boot {
            image: Path::new("/images/base.qcow2"),
            run_dir: run_dir.path(),
            log_dir: log.path(),
            spec: Spec::default(),
            timeouts: Timeouts::for_accel(Accel::Kvm),
        };
        let result = {
            let mut vm = Vm::boot(&mut runner, &tools, &boot).unwrap();
            run(
                &mut vm,
                find(image).unwrap(),
                Binaries {
                    rakitrad: &bins.path().join("rakitrad"),
                    helper: &bins.path().join("rakitra-helper"),
                },
            )
        };
        drop(tools_dir);
        let lines = runner
            .calls
            .iter()
            .filter(|cmd| cmd.program().ends_with("ssh"))
            .map(|cmd| cmd.argv().last().unwrap().to_string_lossy().into_owned())
            .collect();
        (result, lines)
    }

    #[test]
    fn run_reports_a_healthy_systemd_image() {
        let (result, lines) = scenario(healthy(), "debian-12");
        assert_eq!(
            result.unwrap(),
            [
                "kernel 6.1.0-28-cloud-amd64: ok".to_owned(),
                "init systemd: ok".to_owned(),
                "cgroup v2: supported".to_owned(),
                format!("rakitrad {VERSION}: runs"),
                format!("rakitra-helper {VERSION}: runs"),
                "fact: active LSMs lockdown,capability,landlock,yama,apparmor".to_owned(),
                "fact: cgroup v2 mounted at /sys/fs/cgroup".to_owned(),
                "fact: nft installed".to_owned(),
            ]
        );
        assert!(lines.contains(&format!("'mkdir' '-p' '{INSTALL_DIR}'")));
        assert!(lines.contains(&format!("'dd' 'of={INSTALL_DIR}/rakitrad' 'bs=65536'")));
        assert!(lines.contains(&format!(
            "'dd' 'of={INSTALL_DIR}/rakitra-helper' 'bs=65536'"
        )));
    }

    #[test]
    fn run_reports_a_healthy_openrc_image_and_missing_facts() {
        let mut answers = healthy();
        answers.insert("'test' '-d' '/run/openrc'".into(), ok(""));
        answers.insert("'test' '-d' '/run/systemd/system'".into(), failed(1, ""));
        answers.insert(
            "'cat' '/sys/kernel/security/lsm'".into(),
            failed(1, "No such file\n"),
        );
        answers.insert("'test' '-x' '/usr/sbin/nft'".into(), failed(1, ""));
        answers.insert(
            "'test' '-f' '/sys/fs/cgroup/cgroup.controllers'".into(),
            failed(1, ""),
        );
        let (result, _) = scenario(answers, "alpine-3.25");
        let report = result.unwrap();
        assert_eq!(report[1], "init OpenRC: ok");
        assert_eq!(report[2], "cgroup v2: supported");
        assert_eq!(report[5], "fact: active LSMs unreadable");
        assert_eq!(report[6], "fact: cgroup v2 not mounted at /sys/fs/cgroup");
        assert_eq!(report[7], "fact: nft not installed");
    }

    #[test]
    fn run_fails_on_a_kernel_below_5_15_or_unreadable() {
        for release in ["5.14.21-150500\n", "4.19.0\n", "linux\n"] {
            let mut answers = healthy();
            answers.insert("'uname' '-r'".into(), ok(release));
            let (result, _) = scenario(answers, "debian-12");
            assert!(
                matches!(result, Err(SmokeError::Kernel { ref found }) if found == release.trim()),
                "{release:?}"
            );
        }
    }

    #[test]
    fn run_accepts_exactly_5_15() {
        let mut answers = healthy();
        answers.insert("'uname' '-r'".into(), ok("5.15.0-130-generic\n"));
        let (result, _) = scenario(answers, "ubuntu-22.04");
        assert_eq!(result.unwrap()[0], "kernel 5.15.0-130-generic: ok");
    }

    #[test]
    fn run_fails_when_the_init_system_is_not_the_pinned_one() {
        let cases = [
            // systemd image without systemd
            ("debian-12", false, false, Init::Systemd),
            // systemd image that also looks like OpenRC
            ("debian-12", true, true, Init::Systemd),
            // OpenRC image running systemd
            ("alpine-3.25", true, false, Init::OpenRc),
            // OpenRC image that also looks like systemd
            ("alpine-3.25", true, true, Init::OpenRc),
        ];
        for (image, systemd, openrc, expected) in cases {
            let mut answers = healthy();
            let answer = |yes: bool| if yes { ok("") } else { failed(1, "") };
            answers.insert("'test' '-d' '/run/systemd/system'".into(), answer(systemd));
            answers.insert("'test' '-d' '/run/openrc'".into(), answer(openrc));
            let (result, _) = scenario(answers, image);
            assert!(
                matches!(result, Err(SmokeError::Init { expected: found }) if found == expected),
                "{image} {systemd} {openrc}"
            );
        }
    }

    #[test]
    fn run_fails_on_a_kernel_without_cgroup_v2() {
        let mut answers = healthy();
        answers.insert(
            "'grep' '-qx' 'nodev\tcgroup2' '/proc/filesystems'".into(),
            failed(1, ""),
        );
        let (result, _) = scenario(answers, "debian-13");
        assert!(matches!(result, Err(SmokeError::Cgroup)));
    }

    #[test]
    fn run_fails_when_a_binary_reports_another_version() {
        for (binary, line) in [("rakitrad", "rakitrad 0.0.0\n"), ("rakitra-helper", "")] {
            let mut answers = healthy();
            answers.insert(format!("'{INSTALL_DIR}/{binary}' '--version'"), ok(line));
            let (result, _) = scenario(answers, "debian-12");
            assert!(
                matches!(result, Err(SmokeError::Version { binary: b, ref output, ref expected })
                    if b == binary && output == line && *expected == format!("{binary} {VERSION}\n")),
                "{binary}"
            );
        }
    }

    #[test]
    fn run_fails_when_a_binary_does_not_run() {
        let mut answers = healthy();
        answers.insert(
            format!("'{INSTALL_DIR}/rakitrad' '--version'"),
            failed(126, "Exec format error\n"),
        );
        let (result, _) = scenario(answers, "debian-12");
        assert!(matches!(
            result,
            Err(SmokeError::Vm(VmError::Remote {
                code: Some(126),
                ..
            }))
        ));
    }

    #[test]
    fn run_passes_on_vm_errors() {
        let mut answers = healthy();
        answers.insert("'uname' '-r'".into(), failed(255, "connection closed\n"));
        let (result, _) = scenario(answers, "debian-12");
        assert!(matches!(
            result,
            Err(SmokeError::Vm(VmError::Remote {
                code: Some(255),
                ..
            }))
        ));
    }
}
