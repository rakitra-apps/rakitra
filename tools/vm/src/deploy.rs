//! The `deploy` scenario: an app deployed with the CLI answers visitors
//! through `rakitra-proxy` (roadmap step 5.1d).
//!
//! It installs the daemons by hand the way the installer (M6) will: the
//! users `rakitrad` and `rakitra-proxy`, the CLI group `rakitra`, the
//! directories and a master key. It then starts `rakitra-helper`,
//! `rakitra-proxy` and `rakitrad` as transient systemd units. Through the
//! CLI it creates the first owner, signs in, creates a project, an
//! environment and an app, adds a domain, and deploys a directory holding
//! the test app (`rakitra-vm-app`) with `build = "binary"`. The scenario
//! passes once a request for that domain to the proxy's listener returns
//! the app's answer. A second version is then deployed and rolled back,
//! each while requests go on without pause: none may fail (roadmap step
//! 5.6d). A second app is then deployed as a static site, which
//! the proxy serves from files: the page, a precompressed file, the site's
//! own `404.html`, and nothing outside the site for a path that climbs out of
//! it (roadmap step 5.5e).
//!
//! It needs systemd: on `OpenRC` images the native runtime does not exist
//! yet (M8), so the caller skips it there.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::app::BODY;
use crate::guest::{Vm, VmError};
use crate::smoke::INSTALL_DIR;

/// Where `rakitra-proxy` listens in the VM, instead of port 80.
pub const PROXY_LISTEN: &str = "127.0.0.1:8080";

/// Where it listens for TLS, instead of port 443.
pub const PROXY_LISTEN_TLS: &str = "127.0.0.1:8443";

/// The domain the app is reached at.
pub const DOMAIN: &str = "web.test";

/// A domain no app has: the proxy answers it `404` once it has a table.
pub const UNKNOWN: &str = "other.test";

/// The app's name.
pub const APP: &str = "web";

/// The static site's app, and the domain it is reached at.
pub const SITE_APP: &str = "docs";

/// The domain of the static site.
pub const SITE_DOMAIN: &str = "docs.test";

/// The directory of the static site, deployed with `rakitra deploy --dir`.
pub const SITE_DIR: &str = "/root/docs";

/// The files of the static site: name, then content. `app.css.gz` is not
/// gzip: the proxy sends the file as it is, so its content tells which
/// file answered.
pub const SITE_FILES: &[(&str, &str)] = &[
    ("index.html", "<h1>docs index</h1>\n"),
    ("app.css", "body { margin: 0 }\n"),
    ("app.css.gz", "stand-in for the gzip file\n"),
    ("404.html", "<h1>docs not found</h1>\n"),
];

/// Where the master key is kept, as `--key-dir`.
pub const KEY_DIR: &str = "/etc/rakitra-test/keys";

/// The directory deployed with `rakitra deploy --dir`.
pub const SOURCE_DIR: &str = "/root/web";

/// The owner's password: this VM lives for one run only.
pub(crate) const PASSWORD: &str = "rakitra-vm owner password\n";

/// The `rakitra.toml` of the deployed directory.
const RAKITRA_TOML: &str = "[app]\nbuild = \"binary\"\nstart = [\"rakitra-vm-app\", \"serve\"]\n";

/// The same for the second version, which names itself in its answers.
const RAKITRA_TOML_V2: &str =
    "[app]\nbuild = \"binary\"\nstart = [\"rakitra-vm-app\", \"serve\", \"v2\"]\n";

/// The users, the group and the directories, as the installer makes them.
const SETUP: &[&[&str]] = &[
    &["groupadd", "--system", "rakitra"],
    &[
        "useradd",
        "--system",
        "--user-group",
        "--no-create-home",
        "--home-dir",
        "/nonexistent",
        "--shell",
        "/usr/sbin/nologin",
        "rakitrad",
    ],
    &[
        "useradd",
        "--system",
        "--user-group",
        "--no-create-home",
        "--home-dir",
        "/nonexistent",
        "--shell",
        "/usr/sbin/nologin",
        "rakitra-proxy",
    ],
    &[
        "install",
        "-d",
        "-m",
        "0755",
        "-o",
        "root",
        "-g",
        "root",
        "/run/rakitra",
    ],
    &[
        "install",
        "-d",
        "-m",
        "2750",
        "-o",
        "rakitrad",
        "-g",
        "rakitra",
        "/run/rakitra/rakitrad",
    ],
    &[
        "install",
        "-d",
        "-m",
        "2750",
        "-o",
        "rakitra-proxy",
        "-g",
        "rakitrad",
        "/run/rakitra/proxy",
    ],
    // What the installer makes for `panel.sock` (ADR 0022): only the proxy's
    // group may reach it.
    &[
        "install",
        "-d",
        "-m",
        "2750",
        "-o",
        "rakitrad",
        "-g",
        "rakitra-proxy",
        "/run/rakitra/panel",
    ],
    // And for `agent.sock`, where the proxy hands workers over (ADR 0027).
    &[
        "install",
        "-d",
        "-m",
        "2750",
        "-o",
        "rakitrad",
        "-g",
        "rakitra-proxy",
        "/run/rakitra/agent",
    ],
    &[
        "install",
        "-d",
        "-m",
        "0700",
        "-o",
        "rakitrad",
        "-g",
        "rakitrad",
        "/var/lib/rakitra",
    ],
    &[
        "install",
        "-d",
        "-m",
        "0750",
        "-o",
        "root",
        "-g",
        "rakitra-proxy",
        "/var/lib/rakitra-proxy",
    ],
    &[
        "install",
        "-d",
        "-m",
        "0700",
        "-o",
        "rakitra-proxy",
        "-g",
        "rakitra-proxy",
        "/var/lib/rakitra-proxy/state",
    ],
    &[
        "install",
        "-d",
        "-m",
        "0755",
        "-o",
        "rakitrad",
        "-g",
        "rakitrad",
        "/srv/rakitra/apps",
        "/srv/rakitra/toolchains",
    ],
    &[
        "install",
        "-d",
        "-m",
        "0700",
        "-o",
        "root",
        "-g",
        "root",
        "/etc/rakitra/env",
    ],
    &[
        "install", "-d", "-m", "0700", "-o", "rakitrad", "-g", "rakitrad", KEY_DIR,
    ],
];

/// The binaries this scenario adds to those of `smoke`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binaries<'a> {
    /// The `rakitra-proxy` release build.
    pub proxy: &'a Path,
    /// The CLI, `rakitra`.
    pub cli: &'a Path,
    /// The test app, `rakitra-vm-app`.
    pub app: &'a Path,
}

/// Why the scenario failed.
#[derive(Debug, Error)]
pub enum DeployError {
    /// The VM could not be used, or a step in it failed.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// A file to send to the VM cannot be written here.
    #[error("cannot write {}", path.display())]
    File {
        /// The file.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// `id` printed something that is not a number.
    #[error("id printed {output:?} for {user}")]
    Id {
        /// The user.
        user: &'static str,
        /// What it printed.
        output: String,
    },
    /// A daemon's socket did not appear in time.
    #[error("{daemon} did not create {socket} in time; see its journal in the session log")]
    NotStarted {
        /// The daemon.
        daemon: &'static str,
        /// The socket looked for.
        socket: &'static str,
    },
    /// A page of the static site was not served as expected.
    #[error("{path} of the static site answered {found:?}, not {expected:?}")]
    Page {
        /// The path asked for.
        path: String,
        /// The answer expected.
        expected: String,
        /// The last answer, or why there was none.
        found: String,
    },
    /// A request failed while the app switched releases.
    #[error("requests during the {what} of {APP}: {found:?}")]
    Dropped {
        /// The `redeploy` or the `rollback`.
        what: &'static str,
        /// What `rakitra-vm-app watch` printed.
        found: String,
    },
    /// A domain did not answer as expected in time.
    #[error("{host} through rakitra-proxy answered {found:?}, not {expected:?}")]
    Answer {
        /// The domain asked for.
        host: &'static str,
        /// The answer expected: status code, then body.
        expected: String,
        /// The last answer, or why there was none.
        found: String,
    },
}

/// A daemon this scenario starts.
pub(crate) struct Daemon {
    /// Its binary in [`INSTALL_DIR`].
    binary: &'static str,
    /// The transient unit's name.
    pub(crate) unit: &'static str,
    /// The user it runs as; root without one.
    user: Option<&'static str>,
    /// The socket it creates once it serves.
    pub(crate) socket: &'static str,
}

pub(crate) const HELPER: Daemon = Daemon {
    binary: "rakitra-helper",
    unit: "rakitra-test-helper",
    user: None,
    socket: "/run/rakitra/helper/helper.sock",
};

pub(crate) const PROXY: Daemon = Daemon {
    binary: "rakitra-proxy",
    unit: "rakitra-test-proxy",
    user: Some("rakitra-proxy"),
    socket: "/run/rakitra/proxy/proxy.sock",
};

pub(crate) const RAKITRAD: Daemon = Daemon {
    binary: "rakitrad",
    unit: "rakitra-test-rakitrad",
    user: Some("rakitrad"),
    socket: "/run/rakitra/rakitrad/api.sock",
};

/// `path` in [`INSTALL_DIR`].
pub(crate) fn installed(binary: &str) -> String {
    format!("{INSTALL_DIR}/{binary}")
}

pub(crate) fn write(path: PathBuf, text: &str) -> Result<PathBuf, DeployError> {
    fs::write(&path, text).map_err(|source| DeployError::File {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// The numeric id `id <flag> <user>` prints.
pub(crate) fn id(vm: &mut Vm<'_>, flag: &str, user: &'static str) -> Result<String, DeployError> {
    let output = vm.check(&["id", flag, user])?;
    let id = output.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DeployError::Id { user, output });
    }
    Ok(id.to_owned())
}

/// Starts `daemon` with `args` and waits for its socket.
pub(crate) fn start(vm: &mut Vm<'_>, daemon: &Daemon, args: &[&str]) -> Result<(), DeployError> {
    let unit = format!("--unit={}", daemon.unit);
    let mut line = vec!["systemd-run", "--quiet", unit.as_str()];
    let user = daemon
        .user
        .map(|user| (format!("--uid={user}"), format!("--gid={user}")));
    if let Some((uid, gid)) = &user {
        line.push(uid);
        line.push(gid);
    }
    let binary = installed(daemon.binary);
    line.push("--");
    line.push(&binary);
    line.extend_from_slice(args);
    vm.check(&line)?;
    for _ in 0..vm.wait_attempts() {
        if vm.probe(&["test", "-S", daemon.socket])? {
            return Ok(());
        }
        vm.pause();
    }
    // Shows why in the session log; the error says where to look.
    let _ = vm.exec(&["journalctl", "--no-pager", "-u", daemon.unit], None);
    Err(DeployError::NotStarted {
        daemon: daemon.binary,
        socket: daemon.socket,
    })
}

/// What the proxy answers for `host`: status code, then body, or why
/// there is no answer.
pub(crate) fn visit(vm: &mut Vm<'_>, host: &str) -> Result<String, DeployError> {
    let output = vm.exec(
        &[&installed("rakitra-vm-app"), "get", PROXY_LISTEN, host],
        None,
    )?;
    Ok(output.stdout_text())
}

/// Waits until the proxy answers `host` with `status` (and any body).
fn expect_status(vm: &mut Vm<'_>, host: &'static str, status: &str) -> Result<(), DeployError> {
    // rakitrad sends the table in the background, after the CLI returns.
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        found = visit(vm, host)?;
        if found.split_once('\n').map(|(code, _)| code) == Some(status) {
            return Ok(());
        }
        vm.pause();
    }
    Err(DeployError::Answer {
        host,
        expected: format!("{status} before the app is deployed"),
        found,
    })
}

/// What the proxy answers for `path` of `host`, sent as it is, with
/// `Accept-Encoding` when `encoding` is given: status code, then body.
fn visit_path(
    vm: &mut Vm<'_>,
    host: &str,
    path: &str,
    encoding: Option<&str>,
) -> Result<String, DeployError> {
    let app = installed("rakitra-vm-app");
    let mut line = vec![app.as_str(), "get", PROXY_LISTEN, host, path];
    line.extend(encoding);
    Ok(vm.exec(&line, None)?.stdout_text())
}

/// Waits until `host` answers `path` with `expected` (status code, then
/// body). The table reaches the proxy in the background, after the CLI
/// returns.
pub(crate) fn expect_page(
    vm: &mut Vm<'_>,
    host: &str,
    path: &str,
    encoding: Option<&str>,
    expected: &str,
) -> Result<(), DeployError> {
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        found = visit_path(vm, host, path, encoding)?;
        if found == expected {
            return Ok(());
        }
        vm.pause();
    }
    Err(DeployError::Page {
        path: path.to_owned(),
        expected: expected.to_owned(),
        found,
    })
}

/// Runs `action` while requests to [`DOMAIN`] go on, from version `from`
/// to version `to`; the report line.
pub(crate) fn switch(
    vm: &mut Vm<'_>,
    what: &'static str,
    (name, domain): (&str, &str),
    (from, to): (&str, &str),
    action: &[&str],
) -> Result<String, DeployError> {
    let app = installed("rakitra-vm-app");
    let cli = installed("rakitra");
    let mut line = vec![
        app.as_str(),
        "watch",
        PROXY_LISTEN,
        domain,
        from,
        to,
        "--",
        cli.as_str(),
        "--no-input",
    ];
    line.extend_from_slice(action);
    let output = vm.exec(&line, None)?;
    let printed = output.stdout_text();
    if !output.success() {
        return Err(DeployError::Dropped {
            what,
            found: printed,
        });
    }
    Ok(format!("{what} of {name}: {}", printed.trim_end()))
}

/// Deploys the static site and checks what the proxy serves from it.
fn static_site(vm: &mut Vm<'_>, local: &Path, cli: &str) -> Result<Vec<String>, DeployError> {
    for line in [
        &["app", "create", SITE_APP, "-p", "demo", "-e", "prod"][..],
        &["domain", "add", SITE_APP, SITE_DOMAIN],
    ] {
        let mut full = vec![cli, "--no-input"];
        full.extend_from_slice(line);
        vm.check(&full)?;
    }
    vm.check(&["install", "-d", "-m", "0755", SITE_DIR])?;
    for (name, content) in SITE_FILES {
        let file = write(local.join(format!("site-{name}")), content)?;
        vm.put(&file, &format!("{SITE_DIR}/{name}"), "0644")?;
    }
    vm.check(&[cli, "--no-input", "deploy", SITE_APP, "--dir", SITE_DIR])?;

    let file = |name: &str| {
        SITE_FILES
            .iter()
            .find(|(file, _)| *file == name)
            .map_or("", |(_, content)| *content)
    };
    expect_page(
        vm,
        SITE_DOMAIN,
        "/",
        None,
        &format!("200\n{}", file("index.html")),
    )?;
    let mut report = vec![format!("{SITE_DOMAIN}: the index page served from files")];
    expect_page(
        vm,
        SITE_DOMAIN,
        "/app.css",
        None,
        &format!("200\n{}", file("app.css")),
    )?;
    expect_page(
        vm,
        SITE_DOMAIN,
        "/app.css",
        Some("gzip"),
        &format!("200\n{}", file("app.css.gz")),
    )?;
    report.push(format!(
        "{SITE_DOMAIN}: app.css plain, and app.css.gz for a browser that takes gzip"
    ));
    expect_page(
        vm,
        SITE_DOMAIN,
        "/missing",
        None,
        &format!("404\n{}", file("404.html")),
    )?;
    report.push(format!("{SITE_DOMAIN}: 404 with the site's own 404.html"));
    // Paths that climb out of the site: the proxy answers a refusal or a
    // 404, and never a file of the VM.
    for path in ["/../../../etc/passwd", "/%2e%2e/%2e%2e/%2e%2e/etc/passwd"] {
        let found = visit_path(vm, SITE_DOMAIN, path, None)?;
        let status = found.split_once('\n').map(|(code, _)| code);
        if !matches!(status, Some("400" | "404")) || found.contains("root:") {
            return Err(DeployError::Page {
                path: path.to_owned(),
                expected: "400 or 404, and nothing of /etc/passwd".to_owned(),
                found,
            });
        }
    }
    report.push(format!("{SITE_DOMAIN}: a path out of the site is refused"));
    Ok(report)
}

/// Uploads the binaries and makes the users, the directories and the
/// master key.
fn install(vm: &mut Vm<'_>, binaries: Binaries<'_>) -> Result<(), DeployError> {
    for (binary, local) in [
        ("rakitra-proxy", binaries.proxy),
        ("rakitra", binaries.cli),
        ("rakitra-vm-app", binaries.app),
    ] {
        vm.upload(local, &installed(binary))?;
    }
    for step in SETUP {
        vm.check(step)?;
    }
    let key = format!("{KEY_DIR}/master-1.key");
    let target = format!("of={key}");
    vm.check(&[
        "dd",
        "if=/dev/urandom",
        &target,
        "bs=32",
        "count=1",
        "status=none",
    ])?;
    vm.check(&["chown", "rakitrad:rakitrad", &key])?;
    vm.check(&["chmod", "0600", &key])?;
    Ok(())
}

/// Starts the helper, the proxy and rakitrad, in that order.
fn start_all(vm: &mut Vm<'_>) -> Result<(), DeployError> {
    let uid = id(vm, "-u", "rakitrad")?;
    let group = id(vm, "-g", "rakitrad")?;
    let proxy = id(vm, "-u", "rakitra-proxy")?;
    start(
        vm,
        &HELPER,
        &["--allowed-uid", &uid, "--allowed-gid", &group],
    )?;
    start(
        vm,
        &PROXY,
        &[
            "--allowed-uid",
            &uid,
            "--listen",
            PROXY_LISTEN,
            "--listen-tls",
            PROXY_LISTEN_TLS,
        ],
    )?;
    start(
        vm,
        &RAKITRAD,
        &["--key-dir", KEY_DIR, "--proxy-uid", &proxy],
    )
}

/// Runs the scenario after `smoke`, which installed `rakitrad` and
/// `rakitra-helper`; on success, the report lines.
///
/// # Errors
///
/// [`DeployError`] for the first step that fails.
pub fn run(vm: &mut Vm<'_>, binaries: Binaries<'_>) -> Result<Vec<String>, DeployError> {
    let mut report = Vec::new();
    install(vm, binaries)?;
    report.push("users, directories and master key: created".to_owned());
    start_all(vm)?;
    report.push("rakitra-helper, rakitra-proxy, rakitrad: started".to_owned());

    let files = tempfile::tempdir().map_err(|source| DeployError::File {
        path: std::env::temp_dir(),
        source,
    })?;
    let password = write(files.path().join("password"), PASSWORD)?;
    let manifest = write(files.path().join("rakitra.toml"), RAKITRA_TOML)?;
    let cli = installed("rakitra");
    for (args, stdin) in [
        (&["user", "create", "owner"][..], Some(password.as_path())),
        (&["login", "--username", "owner"], Some(&password)),
        (&["project", "create", "demo"], None),
        (&["environment", "create", "demo", "prod"], None),
        (&["app", "create", APP, "-p", "demo", "-e", "prod"], None),
        (&["domain", "add", APP, DOMAIN], None),
    ] {
        let mut line = vec![cli.as_str(), "--no-input"];
        line.extend_from_slice(args);
        let output = vm.exec(&line, stdin)?;
        if !output.success() {
            return Err(VmError::Remote {
                command: line.join(" "),
                code: output.code,
                stderr: output.stderr_text().trim().to_owned(),
            }
            .into());
        }
    }
    report.push(format!(
        "owner, project, environment, app {APP}, domain {DOMAIN}: created"
    ));

    // The proxy has rakitrad's table: a domain nobody has is not found,
    // and the app's domain is there without an instance (ADR 0017).
    expect_status(vm, UNKNOWN, "404")?;
    expect_status(vm, DOMAIN, "503")?;
    report.push(format!("before deploying: {UNKNOWN} 404, {DOMAIN} 503"));

    vm.check(&["install", "-d", "-m", "0755", SOURCE_DIR])?;
    vm.upload(binaries.app, &format!("{SOURCE_DIR}/rakitra-vm-app"))?;
    vm.put(&manifest, &format!("{SOURCE_DIR}/rakitra.toml"), "0644")?;
    vm.check(&[&cli, "--no-input", "deploy", APP, "--dir", SOURCE_DIR])?;

    let expected = format!("200\n{BODY}");
    let mut found = String::new();
    for _ in 0..vm.wait_attempts() {
        found = visit(vm, DOMAIN)?;
        if found == expected {
            report.push(format!("{DOMAIN} through rakitra-proxy: 200 from the app"));
            let second = write(files.path().join("rakitra-v2.toml"), RAKITRA_TOML_V2)?;
            vm.put(&second, &format!("{SOURCE_DIR}/rakitra.toml"), "0644")?;
            report.push(switch(
                vm,
                "redeploy",
                (APP, DOMAIN),
                ("-", "v2"),
                &["deploy", APP, "--dir", SOURCE_DIR],
            )?);
            report.push(switch(
                vm,
                "rollback",
                (APP, DOMAIN),
                ("v2", "-"),
                &["rollback", APP],
            )?);
            report.extend(static_site(vm, files.path(), &cli)?);
            return Ok(report);
        }
        vm.pause();
    }
    // Shows how the deployment went, and why, in the session log.
    let _ = vm.exec(&[&cli, "--no-input", "deployment", "list", APP], None);
    let _ = vm.exec(
        &[
            "journalctl",
            "--no-pager",
            "-u",
            RAKITRAD.unit,
            "-u",
            HELPER.unit,
            "-u",
            "rakitra-web*",
        ],
        None,
    );
    Err(DeployError::Answer {
        host: DOMAIN,
        expected,
        found,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// [`Vm::wait_attempts`] with KVM, which the scenario boots with.
    const ATTEMPTS: usize = 60;
    use crate::exec::{Cmd, Output};
    use crate::fake::{FakeRunner, failed, fake_tools, ok};
    use crate::guest::{Accel, Boot, Spec, Timeouts};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    const GET: &str =
        "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'get' '127.0.0.1:8080' 'web.test'";
    const GET_UNKNOWN: &str =
        "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'get' '127.0.0.1:8080' 'other.test'";

    const APP_BIN: &str =
        "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'get' '127.0.0.1:8080' 'docs.test'";

    fn site_get(path: &str, encoding: Option<&str>) -> String {
        let encoding = encoding.map_or_else(String::new, |list| format!(" '{list}'"));
        format!("{APP_BIN} '{path}'{encoding}")
    }

    /// How the fake VM answers, by command line: each line's answers in
    /// turn, the last one repeating; any other line succeeds silently.
    struct Host {
        answers: HashMap<String, Vec<Output>>,
        /// The command (counted from zero) that cannot be run at all.
        unrunnable_at: Option<usize>,
    }

    impl Host {
        fn set(&mut self, line: &str, answers: Vec<Output>) {
            self.answers.insert(line.to_owned(), answers);
        }
    }

    fn healthy() -> Host {
        let mut host = Host {
            answers: HashMap::new(),
            unrunnable_at: None,
        };
        host.set("'id' '-u' 'rakitrad'", vec![ok("998\n")]);
        host.set("'id' '-g' 'rakitrad'", vec![ok("997\n")]);
        host.set("'id' '-u' 'rakitra-proxy'", vec![ok("996\n")]);
        host.set(
            GET,
            vec![
                ok("503\n503 Service Unavailable\n"),
                failed(
                    1,
                    "error: GET http://web.test/ through 127.0.0.1:8080: refused\n",
                ),
                ok("502\n"),
                ok(&format!("200\n{BODY}")),
            ],
        );
        host.set(GET_UNKNOWN, vec![ok("404\n404 Not Found\n")]);
        host.set(REDEPLOY, vec![ok("900 requests, none failed\n")]);
        host.set(ROLLBACK, vec![ok("800 requests, none failed\n")]);
        host.set(
            &site_get("/", None),
            vec![ok("404\n"), ok(&format!("200\n{}", SITE_FILES[0].1))],
        );
        host.set(
            &site_get("/app.css", None),
            vec![ok(&format!("200\n{}", SITE_FILES[1].1))],
        );
        host.set(
            &site_get("/app.css", Some("gzip")),
            vec![ok(&format!("200\n{}", SITE_FILES[2].1))],
        );
        host.set(
            &site_get("/missing", None),
            vec![ok(&format!("404\n{}", SITE_FILES[3].1))],
        );
        host.set(
            &site_get("/../../../etc/passwd", None),
            vec![ok("400\nbad request\n")],
        );
        host.set(
            &site_get("/%2e%2e/%2e%2e/%2e%2e/etc/passwd", None),
            vec![ok("404\nnot found\n")],
        );
        host
    }

    struct Run {
        result: Result<Vec<String>, DeployError>,
        lines: Vec<String>,
        stdins: Vec<(String, String)>,
        pauses: usize,
    }

    fn scenario(host: Host) -> Run {
        let (tools_dir, tools) = fake_tools();
        let run_dir = rakitra_testkit::private_dir().unwrap();
        let log = rakitra_testkit::private_dir().unwrap();
        let bins = rakitra_testkit::private_dir().unwrap();
        for name in ["rakitra-proxy", "rakitra", "rakitra-vm-app"] {
            fs::write(bins.path().join(name), "ELF").unwrap();
        }
        let stdins = Rc::new(RefCell::new(Vec::new()));
        let mut turns: HashMap<String, usize> = HashMap::new();
        let mut sent = 0_usize;
        let mut runner = {
            let stdins = Rc::clone(&stdins);
            FakeRunner::new(move |cmd: &Cmd| {
                let program = cmd.program().file_name().unwrap().to_str().unwrap();
                if program == "ssh-keygen" {
                    let path = PathBuf::from(cmd.argv().last().unwrap());
                    fs::write(&path, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n").unwrap();
                    fs::write(path.with_extension("pub"), "ssh-ed25519 AAAA rakitra-vm\n").unwrap();
                }
                let line = cmd.argv().last().unwrap().to_string_lossy().into_owned();
                if program == "ssh" {
                    if host.unrunnable_at == Some(sent) {
                        return Err(crate::fake::unrunnable());
                    }
                    sent = sent.saturating_add(1);
                }
                if let Some(path) = cmd.stdin_file() {
                    stdins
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
            run(
                &mut vm,
                Binaries {
                    proxy: &bins.path().join("rakitra-proxy"),
                    cli: &bins.path().join("rakitra"),
                    app: &bins.path().join("rakitra-vm-app"),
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
        let pauses = runner.pauses.len();
        let stdins = stdins.borrow().clone();
        Run {
            result,
            lines,
            stdins,
            pauses,
        }
    }

    fn position(lines: &[String], line: &str) -> usize {
        lines
            .iter()
            .position(|found| found == line)
            .unwrap_or_else(|| panic!("{line} was not run:\n{}", lines.join("\n")))
    }

    const REDEPLOY: &str = "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'watch' '127.0.0.1:8080' 'web.test' '-' 'v2' '--' '/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'deploy' 'web' '--dir' '/root/web'";
    const ROLLBACK: &str = "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'watch' '127.0.0.1:8080' 'web.test' 'v2' '-' '--' '/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'rollback' 'web'";

    #[test]
    fn run_fails_when_a_request_is_lost_during_a_switch() {
        for (line, switch) in [(REDEPLOY, "redeploy"), (ROLLBACK, "rollback")] {
            let mut host = healthy();
            host.set(line, vec![failed(1, "")]);
            let run = scenario(host);
            assert!(
                matches!(
                    run.result,
                    Err(DeployError::Dropped { what, ref found }) if what == switch && found.is_empty()
                ),
                "{switch}"
            );
            assert_eq!(run.lines.last().unwrap(), line);
        }
    }

    #[test]
    fn run_fails_on_each_source_step_that_fails() {
        let cli = "'/usr/local/libexec/rakitra-test/rakitra' '--no-input'";
        let upload = "'dd' 'of=/root/web/rakitra-vm-app' 'bs=65536'";
        let manifest = "'dd' 'of=/root/web/rakitra.toml' 'bs=65536'";
        // The manifest is put twice: the second time for the redeploy.
        for (line, earlier) in [
            ("'install' '-d' '-m' '0755' '/root/web'".to_owned(), 0),
            (upload.to_owned(), 0),
            (manifest.to_owned(), 0),
            (manifest.to_owned(), 1),
            (format!("{cli} 'deploy' 'web' '--dir' '/root/web'"), 0),
        ] {
            let mut host = healthy();
            let mut answers = vec![ok(""); earlier];
            answers.push(failed(1, "error: refused\n"));
            host.set(&line, answers);
            let run = scenario(host);
            assert!(
                matches!(
                    run.result,
                    Err(DeployError::Vm(VmError::Remote { code: Some(1), .. }))
                ),
                "{line} after {earlier}"
            );
            assert_eq!(run.lines.last().unwrap(), &line, "after {earlier}");
        }
    }

    #[test]
    fn run_stops_when_any_command_cannot_be_run() {
        // The boot sends two commands before the scenario's first.
        let all = scenario(healthy()).lines.len();
        for at in 2..all {
            let mut host = healthy();
            host.unrunnable_at = Some(at);
            let run = scenario(host);
            assert!(run.result.is_err(), "command {at}");
        }
    }

    #[test]
    fn the_second_version_names_itself() {
        assert_eq!(
            RAKITRA_TOML_V2,
            RAKITRA_TOML.replace("\"serve\"]", "\"serve\", \"v2\"]")
        );
    }

    #[test]
    fn run_deploys_the_app_and_reaches_it_through_the_proxy() {
        let run = scenario(healthy());
        assert_eq!(
            run.result.unwrap(),
            [
                "users, directories and master key: created",
                "rakitra-helper, rakitra-proxy, rakitrad: started",
                "owner, project, environment, app web, domain web.test: created",
                "before deploying: other.test 404, web.test 503",
                "web.test through rakitra-proxy: 200 from the app",
                "redeploy of web: 900 requests, none failed",
                "rollback of web: 800 requests, none failed",
                "docs.test: the index page served from files",
                "docs.test: app.css plain, and app.css.gz for a browser that takes gzip",
                "docs.test: 404 with the site's own 404.html",
                "docs.test: a path out of the site is refused",
            ]
        );
        let order = [
            "'dd' 'of=/usr/local/libexec/rakitra-test/rakitra-proxy' 'bs=65536'",
            "'groupadd' '--system' 'rakitra'",
            "'install' '-d' '-m' '2750' '-o' 'rakitrad' '-g' 'rakitra' '/run/rakitra/rakitrad'",
            "'install' '-d' '-m' '2750' '-o' 'rakitra-proxy' '-g' 'rakitrad' '/run/rakitra/proxy'",
            "'dd' 'if=/dev/urandom' 'of=/etc/rakitra-test/keys/master-1.key' 'bs=32' 'count=1' 'status=none'",
            "'chown' 'rakitrad:rakitrad' '/etc/rakitra-test/keys/master-1.key'",
            "'chmod' '0600' '/etc/rakitra-test/keys/master-1.key'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-helper' '--' '/usr/local/libexec/rakitra-test/rakitra-helper' '--allowed-uid' '998' '--allowed-gid' '997'",
            "'test' '-S' '/run/rakitra/helper/helper.sock'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-proxy' '--uid=rakitra-proxy' '--gid=rakitra-proxy' '--' '/usr/local/libexec/rakitra-test/rakitra-proxy' '--allowed-uid' '998' '--listen' '127.0.0.1:8080' '--listen-tls' '127.0.0.1:8443'",
            "'test' '-S' '/run/rakitra/proxy/proxy.sock'",
            "'systemd-run' '--quiet' '--unit=rakitra-test-rakitrad' '--uid=rakitrad' '--gid=rakitrad' '--' '/usr/local/libexec/rakitra-test/rakitrad' '--key-dir' '/etc/rakitra-test/keys' '--proxy-uid' '996'",
            "'test' '-S' '/run/rakitra/rakitrad/api.sock'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'user' 'create' 'owner'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'login' '--username' 'owner'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'app' 'create' 'web' '-p' 'demo' '-e' 'prod'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'domain' 'add' 'web' 'web.test'",
            GET_UNKNOWN,
            GET,
            "'dd' 'of=/root/web/rakitra-vm-app' 'bs=65536'",
            "'dd' 'of=/root/web/rakitra.toml' 'bs=65536'",
            "'chmod' '0644' '/root/web/rakitra.toml'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'deploy' 'web' '--dir' '/root/web'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'app' 'create' 'docs' '-p' 'demo' '-e' 'prod'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'domain' 'add' 'docs' 'docs.test'",
            "'dd' 'of=/root/docs/index.html' 'bs=65536'",
            "'dd' 'of=/root/docs/404.html' 'bs=65536'",
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'deploy' 'docs' '--dir' '/root/docs'",
            "'/usr/local/libexec/rakitra-test/rakitra-vm-app' 'get' '127.0.0.1:8080' 'docs.test' '/'",
        ];
        let switches = [
            position(&run.lines, REDEPLOY),
            position(&run.lines, ROLLBACK),
        ];
        assert!(switches.is_sorted(), "{switches:?}");
        let places: Vec<usize> = order
            .iter()
            .map(|line| position(&run.lines, line))
            .collect();
        assert!(places.is_sorted(), "{places:?}");
        // One visit before deploying, then three until the app answers.
        assert_eq!(run.lines.iter().filter(|line| *line == GET).count(), 4);
        // The site's first visit is early: the table has not arrived.
        assert_eq!(run.pauses, 3);
        let password = run
            .stdins
            .iter()
            .filter(|(_, text)| text == PASSWORD)
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>();
        assert_eq!(password, [order[13], order[14]]);
        assert_eq!(
            run.lines.iter().filter(|line| *line == GET_UNKNOWN).count(),
            1
        );
        assert!(
            run.stdins
                .iter()
                .any(|(line, text)| line == order[20] && text == RAKITRA_TOML)
        );
    }

    #[test]
    fn the_static_site_has_a_page_a_precompressed_file_and_a_404_page() {
        let names: Vec<&str> = SITE_FILES.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["index.html", "app.css", "app.css.gz", "404.html"]);
        let contents: Vec<&str> = SITE_FILES.iter().map(|(_, content)| *content).collect();
        for (at, content) in contents.iter().enumerate() {
            assert_eq!(
                contents.iter().filter(|other| *other == content).count(),
                1,
                "{at}"
            );
        }
    }

    #[test]
    fn run_fails_when_the_site_serves_the_plain_file_to_a_gzip_browser() {
        let mut host = healthy();
        host.set(
            &site_get("/app.css", Some("gzip")),
            vec![ok(&format!("200\n{}", SITE_FILES[1].1))],
        );
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Page { ref path, ref expected, ref found })
                if path == "/app.css"
                    && *expected == format!("200\n{}", SITE_FILES[2].1)
                    && *found == format!("200\n{}", SITE_FILES[1].1)
        ));
        let tries = run
            .lines
            .iter()
            .filter(|line| **line == site_get("/app.css", Some("gzip")))
            .count();
        assert_eq!(tries, ATTEMPTS);
    }

    #[test]
    fn run_fails_when_a_path_out_of_the_site_is_answered_with_a_file() {
        for answer in ["200\nroot:x:0:0:\n", "404\nroot:x:0:0:\n", "", "200\n"] {
            let mut host = healthy();
            host.set(&site_get("/../../../etc/passwd", None), vec![ok(answer)]);
            let run = scenario(host);
            assert!(
                matches!(
                    run.result,
                    Err(DeployError::Page { ref path, ref found, .. })
                        if path == "/../../../etc/passwd" && found == answer
                ),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn run_fails_when_the_second_climbing_path_is_served() {
        let mut host = healthy();
        host.set(
            &site_get("/%2e%2e/%2e%2e/%2e%2e/etc/passwd", None),
            vec![ok("200\nroot:x:0:0:\n")],
        );
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Page { ref path, .. }) if path == "/%2e%2e/%2e%2e/%2e%2e/etc/passwd"
        ));
    }

    #[test]
    fn run_fails_on_a_site_cli_step_that_fails() {
        let line = "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'deploy' 'docs' '--dir' '/root/docs'";
        let mut host = healthy();
        host.set(line, vec![failed(1, "error: not a site\n")]);
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Vm(VmError::Remote { code: Some(1), .. }))
        ));
        assert_eq!(run.lines.last().unwrap(), line);
    }

    #[test]
    fn run_fails_on_each_site_setup_step_that_fails() {
        let cli = "'/usr/local/libexec/rakitra-test/rakitra' '--no-input'";
        for line in [
            format!("{cli} 'app' 'create' 'docs' '-p' 'demo' '-e' 'prod'"),
            format!("{cli} 'domain' 'add' 'docs' 'docs.test'"),
            "'install' '-d' '-m' '0755' '/root/docs'".to_owned(),
        ] {
            let mut host = healthy();
            host.set(&line, vec![failed(1, "error: refused\n")]);
            let run = scenario(host);
            assert!(
                matches!(
                    run.result,
                    Err(DeployError::Vm(VmError::Remote { code: Some(1), .. }))
                ),
                "{line}"
            );
            assert_eq!(run.lines.last().unwrap(), &line);
        }
    }

    #[test]
    fn rakitra_toml_starts_the_app_by_its_relative_path() {
        assert_eq!(
            RAKITRA_TOML,
            "[app]\nbuild = \"binary\"\nstart = [\"rakitra-vm-app\", \"serve\"]\n"
        );
        assert!(PASSWORD.trim_end().chars().count() >= 12);
    }

    #[test]
    fn run_fails_when_the_app_never_answers() {
        let mut host = healthy();
        host.answers.get_mut(GET).unwrap().truncate(3);
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Answer { host: DOMAIN, ref expected, ref found })
                if *expected == format!("200\n{BODY}") && found == "502\n"
        ));
        // One visit before deploying, then every attempt.
        let visits = run.lines.iter().filter(|line| *line == GET).count();
        assert_eq!(visits, 1 + ATTEMPTS);
        assert_eq!(run.pauses, ATTEMPTS);
        let tail = &run.lines[run.lines.len() - 2..];
        assert_eq!(
            tail,
            [
                "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'deployment' 'list' 'web'",
                "'journalctl' '--no-pager' '-u' 'rakitra-test-rakitrad' '-u' 'rakitra-test-helper' '-u' 'rakitra-web*'",
            ]
        );
    }

    #[test]
    fn run_fails_when_a_domain_answers_otherwise_before_the_deploy() {
        let answers = [
            ok(&format!("200\n{BODY}")),
            failed(1, "refused\n"),
            ok("502\n"),
            ok("5030\n"),
            ok("404"),
            ok(""),
        ];
        for (line, domain, status) in [(GET_UNKNOWN, UNKNOWN, "404"), (GET, DOMAIN, "503")] {
            for before in &answers {
                let mut host = healthy();
                host.set(line, vec![before.clone()]);
                let run = scenario(host);
                assert!(
                    matches!(
                        run.result,
                        Err(DeployError::Answer { host, ref expected, ref found })
                            if host == domain
                                && *expected == format!("{status} before the app is deployed")
                                && *found == before.stdout_text()
                    ),
                    "{domain} {before:?}"
                );
                let visits = run.lines.iter().filter(|found| *found == line).count();
                assert_eq!(visits, ATTEMPTS, "{domain} {before:?}");
                assert!(!run.lines.iter().any(|line| line.contains("'deploy'")));
            }
        }
    }

    #[test]
    fn run_waits_for_the_route_table_before_the_deploy() {
        // The proxy has no table yet, then the one without web.test.
        let mut host = healthy();
        host.set(
            GET_UNKNOWN,
            vec![
                ok("503\n503 Service Unavailable\n"),
                ok("404\n404 Not Found\n"),
            ],
        );
        let mut answers = host.answers[GET].clone();
        answers.insert(0, ok("404\n404 Not Found\n"));
        host.set(GET, answers);
        let run = scenario(host);
        assert!(run.result.is_ok(), "{:?}", run.result);
        let unknown = run.lines.iter().filter(|line| *line == GET_UNKNOWN).count();
        assert_eq!(unknown, 2);
        let deploy = position(
            &run.lines,
            "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'deploy' 'web' '--dir' '/root/web'",
        );
        let before = run.lines[..deploy]
            .iter()
            .filter(|line| *line == GET)
            .count();
        assert_eq!(before, 2);
    }

    #[test]
    fn write_reports_the_file_it_could_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("password");
        let error = write(path.clone(), PASSWORD).unwrap_err();
        assert!(
            matches!(error, DeployError::File { path: ref p, .. } if *p == path),
            "{error:?}"
        );
        let written = write(dir.path().join("password"), PASSWORD).unwrap();
        assert_eq!(fs::read_to_string(written).unwrap(), PASSWORD);
    }

    #[test]
    fn run_fails_when_a_daemon_never_creates_its_socket() {
        for (socket, daemon) in [
            ("/run/rakitra/helper/helper.sock", "rakitra-helper"),
            ("/run/rakitra/proxy/proxy.sock", "rakitra-proxy"),
            ("/run/rakitra/rakitrad/api.sock", "rakitrad"),
        ] {
            let mut host = healthy();
            host.set(&format!("'test' '-S' '{socket}'"), vec![failed(1, "")]);
            let run = scenario(host);
            assert!(
                matches!(
                    run.result,
                    Err(DeployError::NotStarted { daemon: d, socket: s }) if d == daemon && s == socket
                ),
                "{daemon}"
            );
            assert_eq!(run.pauses, ATTEMPTS, "{daemon}");
            assert!(
                run.lines
                    .last()
                    .unwrap()
                    .starts_with("'journalctl' '--no-pager' '-u' 'rakitra-test-")
            );
        }
    }

    #[test]
    fn run_waits_for_a_socket_that_comes_late() {
        let line = "'test' '-S' '/run/rakitra/proxy/proxy.sock'";
        let mut host = healthy();
        host.set(line, vec![failed(1, ""), failed(1, ""), ok("")]);
        let run = scenario(host);
        assert!(run.result.is_ok());
        assert_eq!(run.lines.iter().filter(|found| *found == line).count(), 3);
        // Two for the socket, two for the app, one for the site.
        assert_eq!(run.pauses, 5);
        assert!(
            !run.lines
                .iter()
                .any(|line| line.starts_with("'journalctl'"))
        );
    }

    #[test]
    fn run_passes_on_a_probe_that_errs() {
        let mut host = healthy();
        host.set(
            "'test' '-S' '/run/rakitra/helper/helper.sock'",
            vec![failed(255, "connection closed\n")],
        );
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Vm(VmError::Remote {
                code: Some(255),
                ..
            }))
        ));
    }

    #[test]
    fn run_fails_when_id_prints_no_number() {
        for output in ["", "\n", "rakitrad\n", "-1\n", "12a\n"] {
            let mut host = healthy();
            host.set("'id' '-g' 'rakitrad'", vec![ok(output)]);
            let run = scenario(host);
            assert!(
                matches!(run.result, Err(DeployError::Id { user: "rakitrad", output: ref o }) if o == output),
                "{output:?}"
            );
        }
    }

    #[test]
    fn run_fails_on_a_cli_step_that_fails() {
        let line = "'/usr/local/libexec/rakitra-test/rakitra' '--no-input' 'domain' 'add' 'web' 'web.test'";
        let mut host = healthy();
        host.set(line, vec![failed(1, "error: web.test is taken\n")]);
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Vm(VmError::Remote { ref command, code: Some(1), ref stderr }))
                if command.ends_with("rakitra --no-input domain add web web.test")
                    && stderr == "error: web.test is taken"
        ));
        assert_eq!(run.lines.last().unwrap(), line);
    }

    #[test]
    fn run_fails_on_a_setup_step_that_fails() {
        let mut host = healthy();
        host.set(
            "'groupadd' '--system' 'rakitra'",
            vec![failed(9, "group 'rakitra' already exists\n")],
        );
        let run = scenario(host);
        assert!(matches!(
            run.result,
            Err(DeployError::Vm(VmError::Remote { code: Some(9), .. }))
        ));
    }
}
