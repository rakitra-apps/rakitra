//! The `isolation` scenario: the sandbox of `rakitra-run` holds on every
//! init system (roadmap step 8.3, ADR 0039 and 0040).
//!
//! `rakitra-run` is the same program under systemd and under `OpenRC`, so
//! the same scenario runs on every image. It makes the account `rk-probe`
//! by hand, then runs `rakitra-run --job` on the test app's `probe` mode,
//! which prints what the sandbox around it looks like, and checks the
//! answer: the app's user, `no_new_privs`, no capabilities, a seccomp
//! filter, its own cgroup, a read-only root and `/etc`, a writable `/tmp`
//! and data directory, and a file outside both that it cannot read. The
//! cgroup left behind is then killed and removed, as the helper does after
//! a build.
//!
//! The strict launcher refuses to start without cgroup v2 at
//! `/sys/fs/cgroup`, so on an `OpenRC` image this needs the setting that
//! `rakitra setup` makes (step 8.4); the scenario says so when it fails
//! there.

use std::fs;
use std::path::Path;

use thiserror::Error;

use crate::deploy::installed;
use crate::guest::{Vm, VmError};

/// The account's name, uid and gid.
const USER: &str = "rk-probe";
const ID: u32 = 62001;

/// The one directory the job may write besides `/tmp`.
const DATA: &str = "/var/lib/rakitra-probe";

/// A file that exists outside what the job may read.
const OTHER_DIR: &str = "/srv/rakitra-probe-other";
const OTHER: &str = "/srv/rakitra-probe-other/secret";

/// Where the job's file is, and the cgroup it runs in.
const JOB: &str = "/etc/rakitra/run/build-probe.json";
const CGROUP: &str = "/sys/fs/cgroup/rakitra/build-probe";

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum IsolationError {
    /// The VM could not be used, or a step in it failed.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// The job's file cannot be written here.
    #[error("cannot write the job file: {0}")]
    File(#[from] std::io::Error),
    /// The launcher did not run the probe.
    #[error(
        "rakitra-run --job failed with {code:?}: {output}\n\
         (an OpenRC image needs cgroup v2 at /sys/fs/cgroup: rc_cgroup_mode=\"unified\", step 8.4)"
    )]
    Launch {
        /// Its exit code.
        code: Option<i32>,
        /// What it printed.
        output: String,
    },
    /// The sandbox is not what it should be.
    #[error("{fact}: the sandbox answered {found:?}, not {expected:?}")]
    Fact {
        /// The fact.
        fact: &'static str,
        /// What the probe printed.
        found: String,
        /// What it should have.
        expected: String,
    },
}

/// The job: the probe, as the account, with the data directory writable.
#[must_use]
pub fn job_json() -> String {
    format!(
        "{{\"app\":\"probe\",\"program\":\"{program}\",\"args\":[\"probe\",\"{DATA}\",\"{OTHER}\"],\
         \"workdir\":\"/tmp\",\"readable\":[],\"writable\":\"{DATA}\",\
         \"env\":[[\"PATH\",\"/usr/local/bin:/usr/bin:/bin\"]],\"env_file\":null,\
         \"memory\":134217728,\"cpu_percent\":100,\"pids\":64}}\n",
        program = installed("rakitra-vm-app"),
    )
}

/// What the probe must print, as fact and expected value.
#[must_use]
pub fn expected() -> Vec<(&'static str, String)> {
    vec![
        ("uid", ID.to_string()),
        ("no_new_privs", "1".to_owned()),
        ("cap_eff", "0000000000000000".to_owned()),
        ("seccomp", "2".to_owned()),
        ("write_root", "no".to_owned()),
        ("write_etc", "no".to_owned()),
        ("write_tmp", "yes".to_owned()),
        ("write_data", "yes".to_owned()),
        ("read_other", "no".to_owned()),
    ]
}

/// Checks the probe's `output` against [`expected`], and that it ran in the
/// cgroup of the job.
///
/// # Errors
///
/// The first fact that differs.
pub fn check(output: &str) -> Result<(), IsolationError> {
    let mut facts = expected();
    facts.push(("cgroup", String::new()));
    for (fact, expected) in facts {
        let found = output
            .lines()
            .find_map(|line| line.strip_prefix(fact)?.strip_prefix('='))
            .unwrap_or("")
            .to_owned();
        let right = if fact == "cgroup" {
            found.ends_with("/rakitra/build-probe")
        } else {
            found == expected
        };
        if !right {
            let expected = if fact == "cgroup" {
                "…/rakitra/build-probe".to_owned()
            } else {
                expected
            };
            return Err(IsolationError::Fact {
                fact,
                found,
                expected,
            });
        }
    }
    Ok(())
}

/// What `rakitra-run` says when the kernel's Landlock is too old for a rule.
const REFUSAL: &str = "cannot enforce every rule";

/// Runs the scenario; the lines say what held.
///
/// With `old_kernel_allowed`, for an image where `rakitra-run` is not what
/// runs apps (systemd does), a kernel too old for every Landlock rule must
/// first be refused, and the rest of the sandbox is then looked at with
/// `--allow-degraded`.
///
/// # Errors
///
/// [`IsolationError`] for the first thing that does not hold.
pub fn run(
    vm: &mut Vm<'_>,
    launcher: &Path,
    app: &Path,
    old_kernel_allowed: bool,
) -> Result<Vec<String>, IsolationError> {
    let rakitra_run = installed("rakitra-run");
    vm.upload(launcher, &rakitra_run)?;
    vm.upload(app, &installed("rakitra-vm-app"))?;

    // The account, as the helper makes it (a local line, no NSS).
    let passwd = format!("{USER}:x:{ID}:{ID}::{DATA}:/sbin/nologin\n");
    let group = format!("{USER}:x:{ID}:\n");
    vm.check(&[
        "sh",
        "-c",
        &format!("printf '%s' '{passwd}' >> /etc/passwd"),
    ])?;
    vm.check(&["sh", "-c", &format!("printf '%s' '{group}' >> /etc/group")])?;
    vm.check(&["install", "-d", "-m", "0750", "-o", USER, "-g", USER, DATA])?;
    vm.check(&["install", "-d", "-m", "0755", OTHER_DIR])?;
    vm.check(&[
        "sh",
        "-c",
        &format!("echo secret > {OTHER}; chmod 0644 {OTHER}"),
    ])?;
    vm.check(&[
        "install",
        "-d",
        "-m",
        "0755",
        "/etc/rakitra",
        "/etc/rakitra/run",
    ])?;
    let files = tempfile::tempdir()?;
    let local = files.path().join("job.json");
    fs::write(&local, job_json())?;
    vm.put(&local, JOB, "0600")?;

    let mut output = vm.exec(&[&rakitra_run, "--job", JOB], None)?;
    let mut report = Vec::new();
    if old_kernel_allowed && !output.success() && output.stderr_text().contains(REFUSAL) {
        report.push(
            "rakitra-run refuses a kernel whose landlock cannot enforce every rule".to_owned(),
        );
        output = vm.exec(&[&rakitra_run, "--allow-degraded", "--job", JOB], None)?;
    }
    if !output.success() {
        return Err(IsolationError::Launch {
            code: output.code,
            output: format!("{}{}", output.stdout_text(), output.stderr_text()),
        });
    }
    let text = output.stdout_text();
    check(&text)?;
    report.push(format!(
        "rakitra-run --job: {USER} with no capabilities, no_new_privs, seccomp, its own cgroup, \
         a read-only root, a private /tmp and one writable directory"
    ));

    // What the helper does after a build step: kill the cgroup, remove it.
    vm.check(&["sh", "-c", &format!("echo 1 > {CGROUP}/cgroup.kill")])?;
    vm.check(&["rmdir", CGROUP])?;
    report.push("the job's cgroup is killed and removed".to_owned());
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;

    fn good() -> String {
        format!(
            "uid={ID}\nno_new_privs=1\ncap_eff=0000000000000000\nseccomp=2\n\
             cgroup=0::/rakitra/build-probe\nwrite_root=no\nwrite_etc=no\nwrite_tmp=yes\n\
             write_data=yes\nread_other=no\n"
        )
    }

    use crate::exec::{ExecError, Output};
    use crate::fake::{failed, ok, unrunnable, with_vm};

    type Reply = Result<Output, ExecError>;

    pub(crate) fn healthy(line: &str) -> Output {
        if line.contains("'--job'") {
            return ok(&good());
        }
        ok("")
    }

    fn scenario(
        answer: impl FnMut(&str, usize) -> Reply + 'static,
    ) -> (Result<Vec<String>, IsolationError>, Vec<String>) {
        let files = rakitra_testkit::private_dir().unwrap();
        let launcher = files.path().join("rakitra-run");
        let app = files.path().join("rakitra-vm-app");
        std::fs::write(&launcher, "ELF").unwrap();
        std::fs::write(&app, "ELF").unwrap();
        with_vm(answer, |vm| run(vm, &launcher, &app, false))
    }

    fn old_kernel(line: &str) -> Output {
        if line.contains("'--job'") && !line.contains("--allow-degraded") {
            return failed(1, "the kernel cannot enforce every rule (landlock ABI V2)");
        }
        healthy(line)
    }

    #[test]
    fn an_old_kernel_is_refused_first_and_then_looked_at_degraded_where_allowed() {
        let files = rakitra_testkit::private_dir().unwrap();
        let launcher = files.path().join("rakitra-run");
        let app = files.path().join("rakitra-vm-app");
        std::fs::write(&launcher, "ELF").unwrap();
        std::fs::write(&app, "ELF").unwrap();

        let (result, lines) = with_vm(
            |line, _| Ok(old_kernel(line)),
            |vm| run(vm, &launcher, &app, true),
        );
        let report = result.unwrap();
        assert_eq!(report.len(), 3);
        assert!(report[0].contains("refuses"));
        assert!(lines.iter().any(|l| l.contains("--allow-degraded")));

        let (result, lines) = with_vm(
            |line, _| Ok(old_kernel(line)),
            |vm| run(vm, &launcher, &app, false),
        );
        assert!(matches!(result, Err(IsolationError::Launch { .. })));
        assert!(!lines.iter().any(|l| l.contains("--allow-degraded")));
    }

    #[test]
    fn a_healthy_vm_reports_the_sandbox_and_the_cleanup() {
        let (result, lines) = scenario(|line, _| Ok(healthy(line)));
        let report = result.unwrap();
        assert_eq!(report.len(), 2);
        assert!(report[0].contains(USER));
        assert!(report[1].contains("killed and removed"));
        assert!(lines.iter().any(|l| l.contains("'--job'")));
        assert!(lines.last().unwrap().contains(CGROUP));
    }

    #[test]
    fn a_command_that_cannot_run_or_fails_stops_the_scenario_wherever_it_is() {
        let (_, lines) = scenario(|line, _| Ok(healthy(line)));
        for at in 0..lines.len() {
            let (result, _) = scenario(move |line, index| {
                if index == at {
                    Err(unrunnable())
                } else {
                    Ok(healthy(line))
                }
            });
            assert!(matches!(result, Err(IsolationError::Vm(_))), "{at}");
            let (result, _) = scenario(move |line, index| {
                if index == at {
                    Ok(failed(2, "boom"))
                } else {
                    Ok(healthy(line))
                }
            });
            assert!(result.is_err(), "{at}");
        }
    }

    #[test]
    fn a_launcher_that_fails_says_what_it_printed_and_how_to_fix_it() {
        let (result, _) = scenario(|line, _| {
            if line.contains("'--job'") {
                return Ok(failed(1, "cgroup v2 is needed"));
            }
            Ok(healthy(line))
        });
        match result {
            Err(error @ IsolationError::Launch { .. }) => {
                let text = error.to_string();
                assert!(text.contains("cgroup v2 is needed"));
                assert!(text.contains("rc_cgroup_mode"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_probe_that_shows_a_hole_in_the_sandbox_fails_the_scenario() {
        let (result, lines) = scenario(|line, _| {
            if line.contains("'--job'") {
                return Ok(ok(&good().replace("write_root=no", "write_root=yes")));
            }
            Ok(healthy(line))
        });
        assert!(matches!(
            result,
            Err(IsolationError::Fact {
                fact: "write_root",
                ..
            })
        ));
        assert!(!lines.iter().any(|l| l.contains("cgroup.kill")));
    }

    #[test]
    fn the_job_is_valid_json_for_the_probe() {
        let job = job_json();
        for part in [
            "\"app\":\"probe\"",
            &format!("\"writable\":\"{DATA}\""),
            &format!("\"args\":[\"probe\",\"{DATA}\",\"{OTHER}\"]"),
            "/rakitra-vm-app\"",
            "\"env_file\":null",
        ] {
            assert!(job.contains(part), "{part} in {job}");
        }
        assert!(job.ends_with("}\n"));
    }

    #[test]
    fn a_sandbox_that_holds_passes() {
        check(&good()).unwrap();
    }

    #[test]
    fn every_fact_that_differs_is_named() {
        for (fact, wrong) in [
            ("uid", "0"),
            ("no_new_privs", "0"),
            ("cap_eff", "000001ffffffffff"),
            ("seccomp", "0"),
            ("write_root", "yes"),
            ("write_etc", "yes"),
            ("write_tmp", "no"),
            ("write_data", "no"),
            ("read_other", "yes"),
        ] {
            let broken: String = good()
                .lines()
                .map(|line| {
                    if line.starts_with(&format!("{fact}=")) {
                        format!("{fact}={wrong}\n")
                    } else {
                        format!("{line}\n")
                    }
                })
                .collect();
            match check(&broken) {
                Err(IsolationError::Fact {
                    fact: named, found, ..
                }) => {
                    assert_eq!(named, fact);
                    assert_eq!(found, wrong);
                }
                other => panic!("{fact}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_job_in_another_cgroup_or_a_silent_probe_fails() {
        let other = good().replace("/rakitra/build-probe", "/system.slice/x");
        assert!(matches!(
            check(&other),
            Err(IsolationError::Fact { fact: "cgroup", .. })
        ));
        assert!(check("").is_err());
    }
}
