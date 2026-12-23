//! The `panel` scenario: the panel's domain, its two modes, and the CLI
//! reaching it over HTTPS (roadmap step 5.7f).
//!
//! It runs after `acme`, in the same VM: `rakitrad` still orders from the
//! second Pebble, so the panel's own domain gets a certificate the same
//! way the app domains did. Then:
//!
//! - the owner of `deploy` signs in again (the sudo window of the first
//!   sign-in is long over), sets `panel.test` as the panel's domain and
//!   waits for its certificate;
//! - going public is refused: no owner has a second factor yet, and
//!   nothing in the CLI enrolls one;
//! - root without a session (the emergency path) goes public, which needs
//!   no confirmation;
//! - the CLI signs in to `https://panel.test:8443` with the Pebble root as
//!   the only trusted one, and is refused as an owner without a second
//!   factor; without the root, it refuses the certificate;
//! - the owner goes private from the server's own socket, sees the switch
//!   wait for its confirmation, and confirms it.
//!
//! Not covered here, because no owner can have a second factor in a VM:
//! the owner going public, the confirmation arriving over HTTPS, and the
//! automatic return after five minutes. The crate tests cover them.

use thiserror::Error;

use crate::deploy::{self, DeployError, PASSWORD, PROXY_LISTEN_TLS};
use crate::exec::Output;
use crate::guest::{Vm, VmError};

/// The panel's domain: the VM itself.
pub(crate) const DOMAIN: &str = "panel.test";

/// Where the CLI reaches the panel: the domain, on the proxy's TLS port.
const ADDRESS: &str = "https://panel.test:8443";

/// Where the second Pebble, the one `rakitrad` orders from, gives its root.
const ROOT_URL: &str = "https://127.0.0.1:15001/roots/0";

/// A config directory without a session: root there is the emergency path.
const NO_SESSION: &str = "XDG_CONFIG_HOME=/root/panel-no-session";

/// A config directory for the CLI that signs in over HTTPS.
const HTTPS_CONFIG: &str = "XDG_CONFIG_HOME=/root/panel-https";

/// The trust the CLI gets when it should accept Pebble's certificate.
const TRUST: &str = "SSL_CERT_FILE=/opt/pebble/panel-root.pem";

/// Fetches the root over TLS without checking it: it is how the VM learns
/// the root it then trusts, from a server that only answers inside it.
const FETCH_ROOT: &str = "import ssl, urllib.request; \
c = ssl.create_default_context(); c.check_hostname = False; c.verify_mode = ssl.CERT_NONE; \
open('/opt/pebble/panel-root.pem', 'wb').write(urllib.request.urlopen('https://127.0.0.1:15001/roots/0', context=c).read())";

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum PanelError {
    /// The VM could not be used, or a step in it failed.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// A file for the VM could not be written.
    #[error(transparent)]
    Deploy(#[from] DeployError),
    /// The panel's domain has no certificate in time.
    #[error("{DOMAIN} has no valid certificate in time; the last answer was {found:?}")]
    NoCertificate {
        /// What `rakitra panel domain` last printed.
        found: String,
    },
    /// A command ended otherwise than the scenario expects.
    #[error("{step}: expected {expected}, got exit {code:?} with {output:?}")]
    Unexpected {
        /// What the step was after.
        step: &'static str,
        /// What should have happened.
        expected: &'static str,
        /// The exit code.
        code: Option<i32>,
        /// Standard output and error.
        output: String,
    },
}

/// The standard output and error of `output`, one after the other.
fn text(output: &Output) -> String {
    format!("{}{}", output.stdout_text(), output.stderr_text())
}

/// Runs the CLI with `env` set, and `stdin` as its input.
fn cli(
    vm: &mut Vm<'_>,
    env: &[&str],
    args: &[&str],
    stdin: Option<&std::path::Path>,
) -> Result<Output, PanelError> {
    let binary = deploy::installed("rakitra");
    let mut line = vec!["env"];
    line.extend_from_slice(env);
    line.extend_from_slice(&[binary.as_str(), "--no-input"]);
    line.extend_from_slice(args);
    Ok(vm.exec(&line, stdin)?)
}

/// Runs the CLI, which must succeed and print `needle`.
fn passes(
    vm: &mut Vm<'_>,
    step: &'static str,
    env: &[&str],
    args: &[&str],
    needle: &str,
) -> Result<String, PanelError> {
    let output = cli(vm, env, args, None)?;
    let shown = text(&output);
    if output.success() && output.stdout_text().contains(needle) {
        return Ok(shown);
    }
    Err(PanelError::Unexpected {
        step,
        expected: "success with the expected output",
        code: output.code,
        output: shown,
    })
}

/// Runs the CLI, which must fail and say `needle` on standard error.
fn refused(
    vm: &mut Vm<'_>,
    step: &'static str,
    env: &[&str],
    args: &[&str],
    stdin: Option<&std::path::Path>,
    needle: &str,
) -> Result<(), PanelError> {
    let output = cli(vm, env, args, stdin)?;
    if !output.success() && output.stderr_text().contains(needle) {
        return Ok(());
    }
    Err(PanelError::Unexpected {
        step,
        expected: "a refusal with the expected message",
        code: output.code,
        output: text(&output),
    })
}

/// Waits until `rakitra panel domain` shows a valid certificate.
fn wait_for_certificate(vm: &mut Vm<'_>) -> Result<(), PanelError> {
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        let output = cli(vm, &[], &["panel", "domain"], None)?;
        found = text(&output);
        if output.success() && found.contains("valid until") {
            return Ok(());
        }
        vm.pause();
    }
    let _ = vm.exec(
        &[
            "journalctl",
            "--no-pager",
            "-u",
            deploy::RAKITRAD.unit,
            "-u",
            deploy::PROXY.unit,
            "-u",
            "rakitra-test-pebble-alpn",
        ],
        None,
    );
    Err(PanelError::NoCertificate { found })
}

/// Runs the scenario after `acme`; on success, the report lines.
///
/// # Errors
///
/// [`PanelError`] for the first step that fails.
pub fn run(vm: &mut Vm<'_>) -> Result<Vec<String>, PanelError> {
    let mut report = Vec::new();
    let files = tempfile::tempdir().map_err(|source| DeployError::File {
        path: std::env::temp_dir(),
        source,
    })?;
    let password = deploy::write(files.path().join("password"), PASSWORD)?;

    // The sign-in of `deploy` is long past its sudo window.
    let output = cli(vm, &[], &["login", "--username", "owner"], Some(&password))?;
    if !output.success() {
        return Err(PanelError::Unexpected {
            step: "the owner signs in again",
            expected: "success",
            code: output.code,
            output: text(&output),
        });
    }
    passes(
        vm,
        "the panel's domain is set",
        &[],
        &["panel", "domain", DOMAIN],
        DOMAIN,
    )?;
    wait_for_certificate(vm)?;
    report.push(format!(
        "{DOMAIN}: set as the panel's domain, certificate issued"
    ));
    passes(
        vm,
        "the panel starts private",
        &[],
        &["panel", "status"],
        "mode: private",
    )?;

    refused(
        vm,
        "an owner without a second factor goes public",
        &[],
        &["panel", "mode", "public"],
        None,
        "second factor",
    )?;
    report.push("public: refused while no owner has a second factor".to_owned());

    passes(
        vm,
        "root without a session goes public",
        &[NO_SESSION],
        &["panel", "mode", "public"],
        "public",
    )?;
    let status = passes(
        vm,
        "the panel is public",
        &[],
        &["panel", "status"],
        "mode: public",
    )?;
    if status.contains("waiting") {
        return Err(PanelError::Unexpected {
            step: "the emergency path asks for no confirmation",
            expected: "no pending switch",
            code: Some(0),
            output: status,
        });
    }
    report.push("public: set by root without a session, nothing to confirm".to_owned());

    over_https(vm, &password, &mut report)?;
    close(vm, &mut report)?;
    Ok(report)
}

/// The proxy's TLS port answers for the panel's domain.
fn over_https(
    vm: &mut Vm<'_>,
    password: &std::path::Path,
    report: &mut Vec<String>,
) -> Result<(), PanelError> {
    // The proxy's TLS port answers for the panel's domain: the CLI trusts
    // the root of the CA that signed it, or does not.
    vm.check(&["python3", "-c", FETCH_ROOT])?;
    refused(
        vm,
        "an owner without a second factor signs in over HTTPS",
        &[HTTPS_CONFIG, TRUST],
        &["login", ADDRESS, "--username", "owner"],
        Some(password),
        "password or code is wrong",
    )?;
    report.push(format!(
        "{ADDRESS}: trusted through {ROOT_URL}, sign-in refused without a second factor"
    ));
    refused(
        vm,
        "a certificate nobody trusts",
        &[HTTPS_CONFIG],
        &["login", ADDRESS, "--username", "owner"],
        Some(password),
        "certificate",
    )?;
    report.push(format!(
        "{ADDRESS}: refused when its root is not trusted ({PROXY_LISTEN_TLS})"
    ));

    Ok(())
}

/// Closing is accepted from the server's own socket, and waits.
fn close(vm: &mut Vm<'_>, report: &mut Vec<String>) -> Result<(), PanelError> {
    passes(
        vm,
        "the owner goes private",
        &[],
        &["panel", "mode", "private"],
        "private",
    )?;
    passes(
        vm,
        "the switch waits for its confirmation",
        &[],
        &["panel", "status"],
        "waiting: goes back to public",
    )?;
    passes(
        vm,
        "the switch is confirmed",
        &[],
        &["panel", "confirm"],
        "",
    )?;
    let status = passes(
        vm,
        "the panel is private",
        &[],
        &["panel", "status"],
        "mode: private",
    )?;
    if status.contains("waiting") {
        return Err(PanelError::Unexpected {
            step: "a confirmed switch stops waiting",
            expected: "no pending switch",
            code: Some(0),
            output: status,
        });
    }
    report.push("private: set by the owner, confirmed on the server's own socket".to_owned());
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::exec::Cmd;
    use crate::fake::{FakeRunner, failed, fake_tools, ok};
    use crate::guest::{Accel, Boot, Spec, Timeouts};
    use std::collections::HashMap;
    use std::path::Path;

    const BIN: &str = "'/usr/local/libexec/rakitra-test/rakitra' '--no-input'";

    fn line(env: &[&str], args: &[&str]) -> String {
        let mut parts: Vec<String> = vec!["'env'".to_owned()];
        parts.extend(env.iter().map(|e| format!("'{e}'")));
        let quoted: Vec<String> = args.iter().map(|arg| format!("'{arg}'")).collect();
        parts.push(format!("{BIN} {}", quoted.join(" ")));
        parts.join(" ")
    }

    /// Answers by command line; anything unlisted succeeds silently. Each
    /// line's answers are used in turn, the last repeating.
    fn healthy() -> HashMap<String, Vec<Output>> {
        let mut h = HashMap::new();
        h.insert(
            line(&[], &["panel", "domain", DOMAIN]),
            vec![ok("panel.test  none\n")],
        );
        h.insert(
            line(&[], &["panel", "domain"]),
            vec![
                ok("panel.test  none\n"),
                ok("panel.test  valid until 2027-03-20 12:00 UTC\n"),
            ],
        );
        h.insert(
            line(&[], &["panel", "status"]),
            vec![
                ok("mode: private\n"),
                ok("mode: public\n"),
                ok("mode: private\nwaiting: goes back to public\n"),
                ok("mode: private\n"),
            ],
        );
        h.insert(
            line(&[], &["panel", "mode", "public"]),
            vec![failed(1, "needs a second factor\n")],
        );
        h.insert(
            line(&[NO_SESSION], &["panel", "mode", "public"]),
            vec![ok("public\n")],
        );
        h.insert(
            line(
                &[HTTPS_CONFIG, TRUST],
                &["login", ADDRESS, "--username", "owner"],
            ),
            vec![failed(
                3,
                "rakitra: the username, password or code is wrong\n",
            )],
        );
        h.insert(
            line(&[HTTPS_CONFIG], &["login", ADDRESS, "--username", "owner"]),
            vec![failed(1, "the certificate is not trusted\n")],
        );
        h.insert(
            line(&[], &["panel", "mode", "private"]),
            vec![ok("private\n")],
        );
        h
    }

    fn scenario(answers: &HashMap<String, Vec<Output>>) -> Result<Vec<String>, PanelError> {
        let (tools_dir, tools) = fake_tools();
        let run_dir = rakitra_testkit::private_dir().unwrap();
        let log = rakitra_testkit::private_dir().unwrap();
        let mut turns: HashMap<String, usize> = HashMap::new();
        let answers = answers.clone();
        let mut runner = FakeRunner::new(move |cmd: &Cmd| {
            if cmd.program().ends_with("ssh-keygen") {
                let path = std::path::PathBuf::from(cmd.argv().last().unwrap());
                std::fs::write(&path, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n").unwrap();
                std::fs::write(path.with_extension("pub"), "ssh-ed25519 AAAA rakitra-vm\n")
                    .unwrap();
            }
            let line = cmd.argv().last().unwrap().to_string_lossy().into_owned();
            let line = if line.starts_with("'python3'") {
                "python3".to_owned()
            } else {
                line
            };
            let Some(list) = answers.get(&line) else {
                return Ok(ok(""));
            };
            let turn = turns.entry(line).or_default();
            let answer = list[(*turn).min(list.len().saturating_sub(1))].clone();
            *turn = turn.saturating_add(1);
            Ok(answer)
        });
        let boot = Boot {
            image: Path::new("/images/base.qcow2"),
            run_dir: run_dir.path(),
            log_dir: log.path(),
            spec: Spec::default(),
            timeouts: Timeouts::for_accel(Accel::Kvm),
        };
        let result = {
            let mut vm = Vm::boot(&mut runner, &tools, &boot).unwrap();
            run(&mut vm)
        };
        drop(tools_dir);
        result
    }

    #[test]
    fn run_walks_the_panel_through_its_modes() {
        let report = scenario(&healthy()).unwrap();
        assert_eq!(report.len(), 6);
        assert!(report[0].starts_with("panel.test: set as the panel's domain"));
        assert!(report[5].starts_with("private: set by the owner"));
    }

    fn broken(key: String, answers: Vec<Output>) -> PanelError {
        let mut h = healthy();
        h.insert(key, answers);
        scenario(&h).unwrap_err()
    }

    #[test]
    fn run_names_the_step_that_goes_wrong() {
        let status = line(&[], &["panel", "status"]);
        let cases: Vec<(String, Vec<Output>, &str)> = vec![
            (
                line(&[], &["login", "--username", "owner"]),
                vec![failed(1, "no")],
                "the owner signs in again",
            ),
            (
                line(&[], &["panel", "domain", DOMAIN]),
                vec![failed(1, "no")],
                "the panel's domain is set",
            ),
            (
                status.clone(),
                vec![ok("mode: public\n")],
                "the panel starts private",
            ),
            (
                line(&[], &["panel", "mode", "public"]),
                vec![ok("public\n")],
                "an owner without a second factor goes public",
            ),
            (
                line(&[NO_SESSION], &["panel", "mode", "public"]),
                vec![failed(1, "no")],
                "root without a session goes public",
            ),
            (
                status.clone(),
                vec![ok("mode: private\n"), ok("mode: public\nwaiting: x\n")],
                "the emergency path asks for no confirmation",
            ),
            (
                line(
                    &[HTTPS_CONFIG, TRUST],
                    &["login", ADDRESS, "--username", "owner"],
                ),
                vec![ok("")],
                "an owner without a second factor signs in over HTTPS",
            ),
            (
                line(&[HTTPS_CONFIG], &["login", ADDRESS, "--username", "owner"]),
                vec![failed(1, "other")],
                "a certificate nobody trusts",
            ),
            (
                line(&[], &["panel", "mode", "private"]),
                vec![failed(1, "no")],
                "the owner goes private",
            ),
            (
                status.clone(),
                vec![
                    ok("mode: private\n"),
                    ok("mode: public\n"),
                    ok("mode: private\n"),
                ],
                "the switch waits for its confirmation",
            ),
            (
                line(&[], &["panel", "confirm"]),
                vec![failed(1, "no")],
                "the switch is confirmed",
            ),
            (
                status.clone(),
                vec![
                    ok("mode: private\n"),
                    ok("mode: public\n"),
                    ok("waiting: goes back to public\n"),
                    ok("mode: public\n"),
                ],
                "the panel is private",
            ),
            (
                status,
                vec![
                    ok("mode: private\n"),
                    ok("mode: public\n"),
                    ok("waiting: goes back to public\n"),
                    ok("mode: private\nwaiting: x\n"),
                ],
                "a confirmed switch stops waiting",
            ),
        ];
        for (key, answers, step) in cases {
            match broken(key, answers) {
                PanelError::Unexpected { step: got, .. } => assert_eq!(got, step),
                other => panic!("{step}: {other:?}"),
            }
        }
    }

    #[test]
    fn run_gives_up_when_the_certificate_never_comes() {
        let error = broken(
            line(&[], &["panel", "domain"]),
            vec![ok("panel.test  none\n")],
        );
        assert!(
            matches!(&error, PanelError::NoCertificate { found } if found.contains("none")),
            "{error:?}"
        );
        assert!(
            error
                .to_string()
                .contains("panel.test has no valid certificate")
        );
    }

    #[test]
    fn run_fails_when_the_vm_cannot_fetch_the_root() {
        let error = broken("python3".to_owned(), vec![failed(1, "no python3")]);
        assert!(matches!(error, PanelError::Vm(_)), "{error:?}");
    }
}
