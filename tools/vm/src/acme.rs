//! The `acme` scenario: `rakitrad` orders a certificate from Pebble, the
//! ACME test server of Let's Encrypt, and the proxy then serves the
//! domain over TLS (roadmap step 5.4e).
//!
//! The VM has no network (ADR 0006), so the host downloads Pebble with
//! the same pinned, hash-checked fetch as the images and uploads it. The
//! scenario runs after `deploy`, in the same VM, where the app `web` and
//! its domain `web.test` exist. It starts Pebble on a local port, makes
//! `web.test` resolve to the VM itself, restarts `rakitrad` with the
//! ACME flags, and passes once the CLI shows a valid certificate and the
//! proxy redirects plain HTTP for the domain to HTTPS.
//!
//! The test server's listener key is public test material (it is in the
//! Pebble repository) and only ever answers inside the VM.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::deploy::{self, DOMAIN, DeployError, PROXY_LISTEN_TLS, RAKITRAD};
use crate::exec::Runner;
use crate::guest::{Vm, VmError};
use crate::image::{Image, ImageError, Init, fetch};
use crate::tools::Tools;

/// Where Pebble and its files are in the VM.
pub const DIR: &str = "/opt/pebble";

/// The files Pebble needs, pinned like the images. They are the v2.10.3
/// release for Linux `x86_64` and the test certificate of its listener.
pub const ASSETS: [Image; 4] = [
    Image {
        name: "pebble",
        url: "https://github.com/letsencrypt/pebble/releases/download/v2.10.3/pebble-linux-amd64.tar.gz",
        sha512: "3276f734f4682d4652c663a9fd0afbf28d1f0aae0e5b97788aea7047b48245fb0021142c84ee76c90dcc59886ce854eee5013342ea13a6b7dcb29fa0935d6da0",
        init: Init::Systemd,
    },
    Image {
        name: "minica",
        url: "https://raw.githubusercontent.com/letsencrypt/pebble/v2.10.3/test/certs/pebble.minica.pem",
        sha512: "131f49fa1b6b8dab918d6fed063eb4f177586d835925988adf810e49b48a3560e18cb5229cef374349db4141e4804b35d27441d531ecd5e268d26bc49ead2e38",
        init: Init::Systemd,
    },
    Image {
        name: "cert",
        url: "https://raw.githubusercontent.com/letsencrypt/pebble/v2.10.3/test/certs/localhost/cert.pem",
        sha512: "51c5976ac1ad9521bac4ae2b35c54e661e23ebf7a8ebaa23aa9c613dacbe7baff3a3bbd7d0af338f6e5c1fc5f083aa2153cff13dbb1abb97e6c425b470a37327",
        init: Init::Systemd,
    },
    Image {
        name: "key",
        url: "https://raw.githubusercontent.com/letsencrypt/pebble/v2.10.3/test/certs/localhost/key.pem",
        sha512: "83147edc73e41125ff52e9c0ac6a7c858ae6fec83af8696857a887d842935a54752edb2012e2cb7a131c84c6616cf2c698e1857b4163668e583c22f580fd57a4",
        init: Init::Systemd,
    },
];

/// The Pebble files on the host, after [`fetch_assets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assets {
    /// The release archive.
    pub tarball: PathBuf,
    /// The CA that signed the listener's certificate.
    pub minica: PathBuf,
    /// The listener's certificate.
    pub cert: PathBuf,
    /// The listener's private key.
    pub key: PathBuf,
}

/// A Pebble instance: the ACME listener on loopback, the management
/// listener, and the ports it validates challenges on.
struct Instance {
    /// The transient unit's name.
    unit: &'static str,
    /// The file name of its configuration in [`DIR`].
    config: &'static str,
    /// Where it serves the ACME directory.
    port: u16,
    /// Where it validates HTTP-01 challenges: the proxy's port, or one
    /// nobody listens on, so that only TLS-ALPN-01 can succeed.
    http_port: u16,
}

impl Instance {
    /// Its directory, as `rakitrad` is told.
    fn directory(&self) -> String {
        format!("https://localhost:{}/dir", self.port)
    }

    /// Its configuration file. TLS-ALPN-01 is validated on the proxy's TLS
    /// port.
    fn config_text(&self) -> String {
        format!(
            concat!(
                "{{\"pebble\":{{\"listenAddress\":\"127.0.0.1:{}\",",
                "\"managementListenAddress\":\"127.0.0.1:{}\",",
                "\"certificate\":\"{dir}/cert.pem\",",
                "\"privateKey\":\"{dir}/key.pem\",",
                "\"httpPort\":{},\"tlsPort\":{},",
                "\"ocspResponderURL\":\"\",\"externalAccountBindingRequired\":false}}}}\n"
            ),
            self.port,
            self.port.saturating_add(1000),
            self.http_port,
            TLS_PORT,
            dir = DIR,
        )
    }
}

/// The instance that validates on the proxy's ports: HTTP-01 succeeds.
const HTTP: Instance = Instance {
    unit: "rakitra-test-pebble",
    config: "config.json",
    port: 14000,
    http_port: 8080,
};

/// The instance whose HTTP-01 port is closed: only TLS-ALPN-01 succeeds.
const ALPN: Instance = Instance {
    unit: "rakitra-test-pebble-alpn",
    config: "config-alpn.json",
    port: 14001,
    http_port: 8081,
};

/// The proxy's TLS port in the VM.
const TLS_PORT: u16 = 8443;

/// The domain only TLS-ALPN-01 can validate.
const ALPN_DOMAIN: &str = "alpn.test";

/// Downloads and checks the Pebble files into `cache`.
///
/// # Errors
///
/// [`ImageError`] when one cannot be downloaded or is not the pinned file.
pub fn fetch_assets(
    runner: &mut dyn Runner,
    tools: &Tools,
    cache: &Path,
) -> Result<Assets, ImageError> {
    let [tarball, minica, cert, key] = ASSETS;
    let mut get = |image: Image| fetch(runner, tools, &image, cache);
    Ok(Assets {
        tarball: get(tarball)?,
        minica: get(minica)?,
        cert: get(cert)?,
        key: get(key)?,
    })
}

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum AcmeError {
    /// The VM could not be used, or a step in it failed.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// A daemon could not be started again.
    #[error(transparent)]
    Deploy(#[from] DeployError),
    /// Pebble did not listen in time.
    #[error(
        "{unit} did not listen on 127.0.0.1:{port} in time; see its journal in the session log"
    )]
    NotStarted {
        /// The unit.
        unit: &'static str,
        /// The port.
        port: u16,
    },
    /// The domain has no certificate in time.
    #[error("{host} has no valid certificate in time; the last listing was {found:?}")]
    NoCertificate {
        /// The domain.
        host: &'static str,
        /// The last `rakitra domain list` output.
        found: String,
    },
    /// The proxy did not redirect the domain to HTTPS.
    #[error("{DOMAIN} through rakitra-proxy answered {found:?}, not a 308 redirect")]
    NoRedirect {
        /// The last answer.
        found: String,
    },
    /// A renewal of a fresh certificate was not refused as too early.
    #[error("renewing a fresh certificate printed {stderr:?} (exit {code:?}), not a refusal")]
    Renewed {
        /// The exit code.
        code: Option<i32>,
        /// What the CLI said.
        stderr: String,
    },
}

/// Uploads Pebble and writes its configurations.
fn install(vm: &mut Vm<'_>, assets: &Assets) -> Result<(), AcmeError> {
    let files = tempfile::tempdir().map_err(|source| DeployError::File {
        path: std::env::temp_dir(),
        source,
    })?;
    vm.check(&["install", "-d", "-m", "0755", DIR])?;
    let archive = format!("{DIR}/pebble.tar.gz");
    vm.put(&assets.tarball, &archive, "0644")?;
    vm.check(&["tar", "-xzf", &archive, "-C", DIR, "--strip-components=3"])?;
    vm.check(&["chmod", "0755", &format!("{DIR}/pebble")])?;
    for (local, name, mode) in [
        (&assets.minica, "pebble.minica.pem", "0644"),
        (&assets.cert, "cert.pem", "0644"),
        (&assets.key, "key.pem", "0600"),
    ] {
        vm.put(local, &format!("{DIR}/{name}"), mode)?;
    }
    for instance in [&HTTP, &ALPN] {
        let config = deploy::write(files.path().join(instance.config), &instance.config_text())?;
        vm.put(&config, &format!("{DIR}/{}", instance.config), "0644")?;
    }
    // Pebble checks a domain by connecting to it: it is the VM itself.
    // The panel's name too: Pebble caches the hosts file for a few seconds, so a
    // name added after it started would not resolve in time for `panel`.
    let panel = crate::panel::DOMAIN;
    let hosts = format!("echo '127.0.0.1 {DOMAIN} {ALPN_DOMAIN} {panel}' >> /etc/hosts");
    vm.check(&["sh", "-c", &hosts])?;
    Ok(())
}

/// Starts the Pebble `instance` and waits until it accepts connections.
fn start_pebble(vm: &mut Vm<'_>, instance: &Instance) -> Result<(), AcmeError> {
    let unit = format!("--unit={}", instance.unit);
    let binary = format!("{DIR}/pebble");
    let config = format!("{DIR}/{}", instance.config);
    vm.check(&[
        "systemd-run",
        "--quiet",
        &unit,
        "--setenv=PEBBLE_VA_NOSLEEP=1",
        "--",
        &binary,
        "-config",
        &config,
    ])?;
    let probe = format!("echo > /dev/tcp/127.0.0.1/{}", instance.port);
    for _ in 0..vm.wait_attempts() {
        if vm.probe(&["bash", "-c", &probe])? {
            return Ok(());
        }
        vm.pause();
    }
    let _ = vm.exec(&["journalctl", "--no-pager", "-u", instance.unit], None);
    Err(AcmeError::NotStarted {
        unit: instance.unit,
        port: instance.port,
    })
}

/// Restarts `rakitrad` with the ACME flags for `directory`: its database
/// stays, so it orders for the domains that exist.
fn restart_rakitrad(vm: &mut Vm<'_>, directory: &str) -> Result<(), AcmeError> {
    let proxy = deploy::id(vm, "-u", "rakitra-proxy")?;
    vm.check(&["systemctl", "stop", RAKITRAD.unit])?;
    vm.check(&["rm", "-f", RAKITRAD.socket])?;
    let ca = format!("{DIR}/pebble.minica.pem");
    deploy::start(
        vm,
        &RAKITRAD,
        &[
            "--key-dir",
            deploy::KEY_DIR,
            "--proxy-uid",
            &proxy,
            "--acme-terms-agreed",
            "--acme-directory",
            directory,
            "--acme-ca-file",
            &ca,
        ],
    )?;
    Ok(())
}

/// Runs the CLI and checks that it succeeds.
fn cli(vm: &mut Vm<'_>, args: &[&str]) -> Result<String, AcmeError> {
    let binary = deploy::installed("rakitra");
    let mut line = vec![binary.as_str(), "--no-input"];
    line.extend_from_slice(args);
    Ok(vm.check(&line)?)
}

/// Waits until `rakitra domain list` shows a valid certificate for `host`.
fn wait_for_certificate(vm: &mut Vm<'_>, host: &'static str) -> Result<(), AcmeError> {
    let binary = deploy::installed("rakitra");
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        let output = vm.exec(
            &[&binary, "--no-input", "domain", "list", deploy::APP],
            None,
        )?;
        found = output.stdout_text();
        if found
            .lines()
            .any(|row| row.contains(host) && row.contains("valid until"))
        {
            return Ok(());
        }
        vm.pause();
    }
    let _ = vm.exec(
        &[
            "journalctl",
            "--no-pager",
            "-u",
            RAKITRAD.unit,
            "-u",
            deploy::PROXY.unit,
            "-u",
            HTTP.unit,
            "-u",
            ALPN.unit,
        ],
        None,
    );
    Err(AcmeError::NoCertificate { host, found })
}

/// Runs the scenario after `deploy`; on success, the report lines.
///
/// # Errors
///
/// [`AcmeError`] for the first step that fails.
pub fn run(vm: &mut Vm<'_>, assets: &Assets) -> Result<Vec<String>, AcmeError> {
    let mut report = Vec::new();
    install(vm, assets)?;
    start_pebble(vm, &HTTP)?;
    report.push("pebble: started".to_owned());
    restart_rakitrad(vm, &HTTP.directory())?;
    report.push("rakitrad: restarted with the ACME flags".to_owned());
    wait_for_certificate(vm, DOMAIN)?;
    report.push(format!("{DOMAIN}: certificate issued by pebble (HTTP-01)"));

    // With a certificate, the proxy sends plain HTTP for the domain to
    // HTTPS; rakitrad hands it the certificate in the background.
    let mut answer = String::new();
    let mut redirected = false;
    for _ in 0..vm.wait_attempts() {
        answer = deploy::visit(vm, DOMAIN)?;
        if answer.split_once('\n').map(|(code, _)| code) == Some("308") {
            redirected = true;
            break;
        }
        vm.pause();
    }
    if !redirected {
        return Err(AcmeError::NoRedirect { found: answer });
    }
    report.push(format!(
        "{DOMAIN} through rakitra-proxy: 308 to HTTPS on {PROXY_LISTEN_TLS}"
    ));

    let binary = deploy::installed("rakitra");
    let renew = vm.exec(
        &[
            &binary,
            "--no-input",
            "domain",
            "renew",
            deploy::APP,
            DOMAIN,
        ],
        None,
    )?;
    let stderr = renew.stderr_text();
    if renew.success() || !stderr.contains("valid for more than 30 days") {
        return Err(AcmeError::Renewed {
            code: renew.code,
            stderr: stderr.trim().to_owned(),
        });
    }
    report.push("renewing a fresh certificate: refused as too early".to_owned());

    // A second CA whose HTTP-01 port is closed: the order falls back to
    // TLS-ALPN-01, answered by the proxy during the TLS handshake. It is
    // another directory, so rakitrad registers another account there.
    start_pebble(vm, &ALPN)?;
    // The domain is added once rakitrad asks this CA: the running one,
    // still on the first CA, would order at once and be backed off.
    restart_rakitrad(vm, &ALPN.directory())?;
    cli(vm, &["domain", "add", deploy::APP, ALPN_DOMAIN])?;
    wait_for_certificate(vm, ALPN_DOMAIN)?;
    report.push(format!(
        "{ALPN_DOMAIN}: certificate issued by pebble (HTTP-01 refused, TLS-ALPN-01)"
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
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::fs;
    use std::rc::Rc;

    /// [`Vm::wait_attempts`] with KVM, which the scenario boots with.
    const ATTEMPTS: usize = 60;
    const LIST: &str =
        "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'domain' 'list' 'web'";
    const RENEW: &str =
        "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'domain' 'renew' 'web' 'web.test'";
    const GET: &str =
        "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'get' '127.0.0.1:8080' 'web.test'";
    const PROBE: &str = "'bash' '-c' 'echo > /dev/tcp/127.0.0.1/14000'";
    const PROBE_ALPN: &str = "'bash' '-c' 'echo > /dev/tcp/127.0.0.1/14001'";
    const ADD: &str =
        "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'domain' 'add' 'web' 'alpn.test'";
    const STOP: &str = "'systemctl' 'stop' 'rakitra-test-rakitrad'";
    const WEB_NONE: &str = "web.test  none\n";
    const WEB_VALID: &str = "web.test  valid until 2027-03-20 12:00 UTC\n";
    const REFUSED: &str =
        "rakitra: the certificate is valid for more than 30 days; it is renewed then\n";

    /// How the fake VM answers, by command line: each line's answers in
    /// turn, the last one repeating; any other line succeeds silently.
    struct Host {
        answers: HashMap<String, Vec<Output>>,
    }

    impl Host {
        fn set(&mut self, line: &str, answers: Vec<Output>) {
            self.answers.insert(line.to_owned(), answers);
        }
    }

    fn healthy() -> Host {
        let mut host = Host {
            answers: HashMap::new(),
        };
        host.set("'id' '-u' 'rakitra-proxy'", vec![ok("996\n")]);
        host.set(PROBE, vec![failed(1, ""), ok("")]);
        host.set(
            LIST,
            vec![
                ok(WEB_NONE),
                ok(WEB_VALID),
                ok(&format!("{WEB_VALID}alpn.test  none\n")),
                ok(&format!(
                    "{WEB_VALID}alpn.test  valid until 2027-03-20 12:00 UTC\n"
                )),
            ],
        );
        host.set(
            GET,
            vec![ok("503\n"), ok("308\nlocation: https://web.test/\n")],
        );
        host.set(RENEW, vec![failed(1, REFUSED)]);
        host
    }

    struct Run {
        result: Result<Vec<String>, AcmeError>,
        lines: Vec<String>,
        pauses: usize,
        uploads: Vec<(String, String)>,
    }

    fn scenario(host: Host) -> Run {
        let (tools_dir, tools) = fake_tools();
        let run_dir = rakitra_testkit::private_dir().unwrap();
        let log = rakitra_testkit::private_dir().unwrap();
        let files = rakitra_testkit::private_dir().unwrap();
        let assets = Assets {
            tarball: files.path().join("pebble.tar.gz"),
            minica: files.path().join("minica.pem"),
            cert: files.path().join("cert.pem"),
            key: files.path().join("key.pem"),
        };
        for path in [&assets.tarball, &assets.minica, &assets.cert, &assets.key] {
            fs::write(path, path.file_name().unwrap().as_encoded_bytes()).unwrap();
        }
        let uploads = Rc::new(RefCell::new(Vec::new()));
        let mut turns: HashMap<String, usize> = HashMap::new();
        let mut runner = {
            let uploads = Rc::clone(&uploads);
            FakeRunner::new(move |cmd: &Cmd| {
                let program = cmd.program().file_name().unwrap().to_str().unwrap();
                if program == "ssh-keygen" {
                    let path = PathBuf::from(cmd.argv().last().unwrap());
                    fs::write(&path, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n").unwrap();
                    fs::write(path.with_extension("pub"), "ssh-ed25519 AAAA rakitra-vm\n").unwrap();
                }
                let line = cmd.argv().last().unwrap().to_string_lossy().into_owned();
                if let Some(path) = cmd.stdin_file() {
                    uploads
                        .borrow_mut()
                        .push((line.clone(), fs::read_to_string(path).unwrap_or_default()));
                }
                let Some(answers) = host.answers.get(&line) else {
                    return Ok(ok(""));
                };
                let turn = turns.entry(line).or_default();
                let answer = answers[(*turn).min(answers.len().saturating_sub(1))].clone();
                *turn = turn.saturating_add(1);
                Ok(answer)
            })
        };
        let boot = Boot {
            image: Path::new("/images/base.qcow2"),
            run_dir: run_dir.path(),
            log_dir: log.path(),
            spec: Spec::default(),
            timeouts: Timeouts::for_accel(Accel::Kvm),
        };
        let result = {
            let mut vm = Vm::boot(&mut runner, &tools, &boot).unwrap();
            run(&mut vm, &assets)
        };
        drop(tools_dir);
        let lines = runner
            .calls
            .iter()
            .filter(|cmd| cmd.program().ends_with("ssh"))
            .map(|cmd| cmd.argv().last().unwrap().to_string_lossy().into_owned())
            .collect();
        let pauses = runner.pauses.len();
        let uploads = uploads.borrow().clone();
        Run {
            result,
            lines,
            pauses,
            uploads,
        }
    }

    #[test]
    fn run_has_rakitrad_order_a_certificate_from_pebble() {
        let run = scenario(healthy());
        assert_eq!(
            run.result.unwrap(),
            [
                "pebble: started",
                "rakitrad: restarted with the ACME flags",
                "web.test: certificate issued by pebble (HTTP-01)",
                "web.test through rakitra-proxy: 308 to HTTPS on 127.0.0.1:8443",
                "renewing a fresh certificate: refused as too early",
                "alpn.test: certificate issued by pebble (HTTP-01 refused, TLS-ALPN-01)",
            ]
        );
        let order = [
            "'install' '-d' '-m' '0755' '/opt/pebble'",
            "'dd' 'of=/opt/pebble/pebble.tar.gz' 'bs=65536'",
            "'tar' '-xzf' '/opt/pebble/pebble.tar.gz' '-C' '/opt/pebble' '--strip-components=3'",
            "'chmod' '0755' '/opt/pebble/pebble'",
            "'dd' 'of=/opt/pebble/pebble.minica.pem' 'bs=65536'",
            "'chmod' '0644' '/opt/pebble/pebble.minica.pem'",
            "'dd' 'of=/opt/pebble/cert.pem' 'bs=65536'",
            "'dd' 'of=/opt/pebble/key.pem' 'bs=65536'",
            "'chmod' '0600' '/opt/pebble/key.pem'",
            "'dd' 'of=/opt/pebble/config.json' 'bs=65536'",
            "'dd' 'of=/opt/pebble/config-alpn.json' 'bs=65536'",
            "'sh' '-c' 'echo '\\''127.0.0.1 web.test alpn.test panel.test'\\'' >> /etc/hosts'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-pebble' '--setenv=PEBBLE_VA_NOSLEEP=1' '--' '/opt/pebble/pebble' '-config' '/opt/pebble/config.json'",
            PROBE,
            "'id' '-u' 'rakitra-proxy'",
            STOP,
            "'rm' '-f' '/run/rakitra/rakitrad/api.sock'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-rakitrad' '--uid=rakitrad' '--gid=rakitrad' '--' '/usr/local/libexec/rakitra-test/rakitrad' '--key-dir' '/etc/rakitra-test/keys' '--proxy-uid' '996' '--acme-terms-agreed' '--acme-directory' 'https://localhost:14000/dir' '--acme-ca-file' '/opt/pebble/pebble.minica.pem'",
            "'test' '-S' '/run/rakitra/rakitrad/api.sock'",
            LIST,
            GET,
            RENEW,
            "'systemd-run' '--quiet' '--unit=rakitra-test-pebble-alpn' '--setenv=PEBBLE_VA_NOSLEEP=1' '--' '/opt/pebble/pebble' '-config' '/opt/pebble/config-alpn.json'",
            PROBE_ALPN,
            "'id' '-u' 'rakitra-proxy'",
            STOP,
            "'rm' '-f' '/run/rakitra/rakitrad/api.sock'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-rakitrad' '--uid=rakitrad' '--gid=rakitrad' '--' '/usr/local/libexec/rakitra-test/rakitrad' '--key-dir' '/etc/rakitra-test/keys' '--proxy-uid' '996' '--acme-terms-agreed' '--acme-directory' 'https://localhost:14001/dir' '--acme-ca-file' '/opt/pebble/pebble.minica.pem'",
            "'test' '-S' '/run/rakitra/rakitrad/api.sock'",
            ADD,
            LIST,
        ];
        // Each line comes after the one before it, also those that run twice.
        let mut from = 0;
        for line in order {
            let at = run.lines[from..]
                .iter()
                .position(|found| found == line)
                .unwrap_or_else(|| {
                    panic!("{line} was not run after {from}:\n{}", run.lines.join("\n"))
                });
            from += at + 1;
        }
        // Per Pebble, one failed probe, then the open port; the listing
        // has no certificate, then the first, then the second; one visit
        // before the redirect.
        let count = |wanted: &str| run.lines.iter().filter(|line| *line == wanted).count();
        assert_eq!(count(PROBE), 2);
        assert_eq!(count(PROBE_ALPN), 1);
        assert_eq!(count(LIST), 4);
        assert_eq!(count(GET), 2);
        assert_eq!(count(STOP), 2);
        assert_eq!(run.pauses, 4);
        let sent = |remote: &str| {
            run.uploads
                .iter()
                .find(|(line, _)| line == &format!("'dd' 'of={remote}' 'bs=65536'"))
                .map(|(_, text)| text.as_str())
        };
        assert_eq!(sent("/opt/pebble/pebble.tar.gz"), Some("pebble.tar.gz"));
        assert_eq!(sent("/opt/pebble/pebble.minica.pem"), Some("minica.pem"));
        assert_eq!(sent("/opt/pebble/cert.pem"), Some("cert.pem"));
        assert_eq!(sent("/opt/pebble/key.pem"), Some("key.pem"));
        assert_eq!(
            sent("/opt/pebble/config.json"),
            Some(HTTP.config_text().as_str())
        );
        assert_eq!(
            sent("/opt/pebble/config-alpn.json"),
            Some(ALPN.config_text().as_str())
        );
    }

    #[test]
    fn configs_listen_on_loopback_and_differ_in_the_http_port() {
        assert_eq!(
            HTTP.config_text(),
            "{\"pebble\":{\"listenAddress\":\"127.0.0.1:14000\",\"managementListenAddress\":\"127.0.0.1:15000\",\"certificate\":\"/opt/pebble/cert.pem\",\"privateKey\":\"/opt/pebble/key.pem\",\"httpPort\":8080,\"tlsPort\":8443,\"ocspResponderURL\":\"\",\"externalAccountBindingRequired\":false}}\n"
        );
        assert_eq!(
            ALPN.config_text(),
            "{\"pebble\":{\"listenAddress\":\"127.0.0.1:14001\",\"managementListenAddress\":\"127.0.0.1:15001\",\"certificate\":\"/opt/pebble/cert.pem\",\"privateKey\":\"/opt/pebble/key.pem\",\"httpPort\":8081,\"tlsPort\":8443,\"ocspResponderURL\":\"\",\"externalAccountBindingRequired\":false}}\n"
        );
        assert_eq!(HTTP.directory(), "https://localhost:14000/dir");
        assert_eq!(ALPN.directory(), "https://localhost:14001/dir");
        assert_eq!(DIR, "/opt/pebble");
        assert_eq!(
            (HTTP.unit, ALPN.unit),
            ("rakitra-test-pebble", "rakitra-test-pebble-alpn")
        );
        assert_eq!(ALPN_DOMAIN, "alpn.test");
        // HTTP-01 goes to the proxy's port in one, and to a closed port in
        // the other; both validate TLS-ALPN-01 on the proxy's TLS port.
        assert!(deploy::PROXY_LISTEN.ends_with(&format!(":{}", HTTP.http_port)));
        assert!(PROXY_LISTEN_TLS.ends_with(&format!(":{TLS_PORT}")));
        assert_ne!(ALPN.http_port, HTTP.http_port);
        assert!(!deploy::PROXY_LISTEN.ends_with(&format!(":{}", ALPN.http_port)));
    }

    #[test]
    fn run_fails_when_a_pebble_never_listens() {
        for (probe, unit, port) in [
            (PROBE, "rakitra-test-pebble", 14000),
            (PROBE_ALPN, "rakitra-test-pebble-alpn", 14001),
        ] {
            let mut host = healthy();
            host.set(probe, vec![failed(1, "")]);
            let run = scenario(host);
            assert!(
                matches!(run.result, Err(AcmeError::NotStarted { unit: u, port: p }) if u == unit && p == port),
                "{unit}"
            );
            assert_eq!(
                run.lines.last().unwrap(),
                &format!("'journalctl' '--no-pager' '-u' '{unit}'")
            );
        }
        let mut host = healthy();
        host.set(PROBE, vec![failed(1, "")]);
        let run = scenario(host);
        assert_eq!(run.pauses, ATTEMPTS);
        assert!(!run.lines.iter().any(|line| line == STOP));
    }

    #[test]
    fn run_fails_when_no_certificate_comes() {
        let journal = "'journalctl' '--no-pager' '-u' 'rakitra-test-rakitrad' '-u' 'rakitra-test-proxy' '-u' 'rakitra-test-pebble' '-u' 'rakitra-test-pebble-alpn'";
        // A row of another domain, or one without a valid certificate, or
        // a certificate for a domain that merely contains the name.
        for listing in [
            "web.test  none\n",
            "",
            "web.test  expiring 2027-01-01\n",
            "other.test  valid until 2027-01-01\nweb.test  none\n",
            "valid until\nweb.test\n",
        ] {
            let mut host = healthy();
            host.set(LIST, vec![ok(listing)]);
            let run = scenario(host);
            assert!(
                matches!(run.result, Err(AcmeError::NoCertificate { host: DOMAIN, ref found }) if found == listing),
                "{listing:?}"
            );
            // The probe takes one pause, then every attempt of the wait.
            assert_eq!(run.pauses, 1 + ATTEMPTS, "{listing:?}");
            assert_eq!(run.lines.last().unwrap(), journal);
            assert!(!run.lines.iter().any(|line| line == GET));
        }
    }

    #[test]
    fn run_fails_when_the_alpn_domain_gets_no_certificate() {
        let mut host = healthy();
        let only_web = format!("{WEB_VALID}alpn.test  none\n");
        host.set(LIST, vec![ok(WEB_NONE), ok(WEB_VALID), ok(&only_web)]);
        let run = scenario(host);
        assert!(
            matches!(run.result, Err(AcmeError::NoCertificate { host: ALPN_DOMAIN, ref found }) if *found == only_web),
            "{:?}",
            run.result
        );
        assert!(run.lines.iter().any(|line| line == ADD));
    }

    #[test]
    fn run_fails_when_the_proxy_never_redirects() {
        for answer in ["200\nhello\n", "503\n", "3080\n", "308", ""] {
            let mut host = healthy();
            host.set(GET, vec![ok(answer)]);
            let run = scenario(host);
            assert!(
                matches!(run.result, Err(AcmeError::NoRedirect { ref found }) if found == answer),
                "{answer:?}"
            );
            assert!(!run.lines.iter().any(|line| line == RENEW), "{answer:?}");
        }
    }

    #[test]
    fn run_waits_for_the_proxy_to_get_the_certificate() {
        let mut host = healthy();
        host.set(GET, vec![ok("200\n"), ok("503\n"), ok("308\n")]);
        let run = scenario(host);
        assert!(run.result.is_ok(), "{:?}", run.result);
        assert_eq!(run.lines.iter().filter(|line| *line == GET).count(), 3);
    }

    #[test]
    fn run_fails_when_a_fresh_certificate_can_be_renewed() {
        for (answer, code, stderr) in [
            (ok("renewed\n"), Some(0), ""),
            (failed(1, "rakitra: nope\n"), Some(1), "rakitra: nope"),
            (failed(1, ""), Some(1), ""),
        ] {
            let mut host = healthy();
            host.set(RENEW, vec![answer]);
            let run = scenario(host);
            assert!(
                matches!(run.result, Err(AcmeError::Renewed { code: c, stderr: ref s })
                    if c == code && s == stderr),
                "{code:?} {stderr:?}"
            );
        }
    }

    #[test]
    fn run_fails_on_a_step_that_fails() {
        for line in [
            "'install' '-d' '-m' '0755' '/opt/pebble'",
            "'dd' 'of=/opt/pebble/pebble.tar.gz' 'bs=65536'",
            "'tar' '-xzf' '/opt/pebble/pebble.tar.gz' '-C' '/opt/pebble' '--strip-components=3'",
            "'chmod' '0755' '/opt/pebble/pebble'",
            "'dd' 'of=/opt/pebble/pebble.minica.pem' 'bs=65536'",
            "'dd' 'of=/opt/pebble/cert.pem' 'bs=65536'",
            "'dd' 'of=/opt/pebble/key.pem' 'bs=65536'",
            "'dd' 'of=/opt/pebble/config.json' 'bs=65536'",
            "'dd' 'of=/opt/pebble/config-alpn.json' 'bs=65536'",
            "'sh' '-c' 'echo '\\''127.0.0.1 web.test alpn.test panel.test'\\'' >> /etc/hosts'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-pebble' '--setenv=PEBBLE_VA_NOSLEEP=1' '--' '/opt/pebble/pebble' '-config' '/opt/pebble/config.json'",
            "'rm' '-f' '/run/rakitra/rakitrad/api.sock'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-pebble-alpn' '--setenv=PEBBLE_VA_NOSLEEP=1' '--' '/opt/pebble/pebble' '-config' '/opt/pebble/config-alpn.json'",
            STOP,
            ADD,
        ] {
            let mut host = healthy();
            host.set(line, vec![failed(2, "boom\n")]);
            let run = scenario(host);
            assert!(
                matches!(
                    run.result,
                    Err(AcmeError::Vm(VmError::Remote { code: Some(2), .. }))
                ),
                "{line}"
            );
            assert_eq!(run.lines.last().unwrap(), line);
        }
    }

    #[test]
    fn run_fails_when_rakitrad_does_not_come_back() {
        let mut host = healthy();
        host.set(
            "'test' '-S' '/run/rakitra/rakitrad/api.sock'",
            vec![failed(1, "")],
        );
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(AcmeError::Deploy(DeployError::NotStarted {
                daemon: "rakitrad",
                ..
            }))
        ));
    }

    #[test]
    fn run_fails_when_the_proxy_user_has_no_id() {
        let mut host = healthy();
        host.set("'id' '-u' 'rakitra-proxy'", vec![ok("\n")]);
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(AcmeError::Deploy(DeployError::Id {
                user: "rakitra-proxy",
                ..
            }))
        ));
        assert!(!run.lines.iter().any(|line| line.contains("systemctl")));
    }

    // The pinned files: what is downloaded is checked against these.

    #[test]
    fn assets_are_pinned_https_files_of_one_release() {
        let names: Vec<_> = ASSETS.iter().map(Image::file_name).collect();
        assert_eq!(
            names,
            [
                "pebble-linux-amd64.tar.gz",
                "pebble.minica.pem",
                "cert.pem",
                "key.pem"
            ]
        );
        for asset in ASSETS {
            assert!(asset.url.starts_with("https://"), "{}", asset.url);
            assert!(asset.url.contains("v2.10.3"), "{}", asset.url);
            assert_eq!(asset.sha512.len(), 128, "{}", asset.name);
            assert!(
                asset
                    .sha512
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{}",
                asset.name
            );
        }
        assert_eq!(
            ASSETS.map(|asset| asset.name),
            ["pebble", "minica", "cert", "key"]
        );
    }

    fn hash_by_name(by_name: HashMap<&'static str, &'static str>) -> FakeRunner {
        FakeRunner::new(move |cmd: &Cmd| {
            let program = cmd.program().file_name().unwrap().to_str().unwrap();
            if program != "sha512sum" {
                return Ok(ok(""));
            }
            let name = cmd
                .stdin_file()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy();
            Ok(ok(&format!("{}  -\n", by_name[name.as_ref()])))
        })
    }

    #[test]
    fn fetch_assets_returns_the_verified_files_of_the_cache() {
        let (_tools_dir, tools) = fake_tools();
        let cache = rakitra_testkit::private_dir().unwrap();
        let mut by_name = HashMap::new();
        for asset in ASSETS {
            fs::write(cache.path().join(asset.file_name()), "x").unwrap();
            by_name.insert(asset.file_name(), asset.sha512);
        }
        let mut runner = hash_by_name(by_name);
        let assets = fetch_assets(&mut runner, &tools, cache.path()).unwrap();
        assert_eq!(
            assets,
            Assets {
                tarball: cache.path().join("pebble-linux-amd64.tar.gz"),
                minica: cache.path().join("pebble.minica.pem"),
                cert: cache.path().join("cert.pem"),
                key: cache.path().join("key.pem"),
            }
        );
    }

    #[test]
    fn fetch_assets_stops_at_a_file_that_is_not_the_pinned_one() {
        let (_tools_dir, tools) = fake_tools();
        let cache = rakitra_testkit::private_dir().unwrap();
        let mut by_name = HashMap::new();
        for asset in ASSETS {
            fs::write(cache.path().join(asset.file_name()), "x").unwrap();
            by_name.insert(asset.file_name(), asset.sha512);
        }
        by_name.insert("cert.pem", ASSETS[0].sha512);
        let mut runner = hash_by_name(by_name);
        let error = fetch_assets(&mut runner, &tools, cache.path()).unwrap_err();
        assert!(matches!(error, ImageError::Mismatch { .. }), "{error:?}");
        assert!(!cache.path().join("cert.pem").exists(), "deleted");
        assert!(cache.path().join("pebble.minica.pem").exists());
        assert!(cache.path().join("key.pem").exists(), "never checked");
    }
}
