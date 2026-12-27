//! The systemd unit of one instance of an app (ADR 0010).
//!
//! The helper writes the whole unit itself. From `rakitrad` it takes only
//! typed values: the app, the port, the release, the program and its
//! arguments, and the resource limits. The user, the sandbox and every path
//! are fixed here, so no directive can be slipped in from outside.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rakitra_core::{AppName, AppPort};
use rakitra_ipc::helper::{Program, ServiceAction, UnitSpec, unit_name, unit_prefix};

use tracing::info;

use crate::runner::{Runner, SYSTEMCTL, SystemCommand};
use crate::system::{Failure, System, blocking, user_name, write_atomic};

/// Where releases live: `<APPS_DIR>/<app>/releases/<release>`.
pub(crate) const APPS_DIR: &str = "/srv/rakitra/apps";

/// Where toolchains live, such as `node@22`.
pub(crate) const TOOLCHAINS_DIR: &str = "/srv/rakitra/toolchains";

/// Where env files are installed: `<ENV_DIR>/<app>.env`.
pub(crate) const ENV_DIR: &str = "/etc/rakitra/env";

/// Where the variables of each app\'s connections are (ADR 0049).
pub(crate) const CONNECT_DIR: &str = "/etc/rakitra/connect";

/// The app's data directory under `/var/lib`, made by systemd.
pub(crate) const STATE_DIR: &str = "rakitra-apps";

/// The most processes and threads an instance may have.
const TASKS_MAX: u32 = 512;

/// The journal field each entry of an app's instances carries, with the
/// app's name: reading its log takes these entries, not those of its builds
/// (ADR 0015).
pub(crate) const APP_LOG_FIELD: &str = "RAKITRA_APP";

/// The sandbox of every unit the helper starts for an app: its instances
/// and its builds (ADR 0010, ADR 0012).
pub(crate) const SANDBOX: &[&str] = &[
    "NoNewPrivileges=yes",
    "CapabilityBoundingSet=",
    "AmbientCapabilities=",
    "ProtectSystem=strict",
    "ProtectHome=yes",
    "PrivateTmp=yes",
    "PrivateDevices=yes",
    "ProtectKernelTunables=yes",
    "ProtectKernelModules=yes",
    "ProtectKernelLogs=yes",
    "ProtectControlGroups=yes",
    "ProtectClock=yes",
    "ProtectHostname=yes",
    "RestrictSUIDSGID=yes",
    "RestrictNamespaces=yes",
    "RestrictRealtime=yes",
    "LockPersonality=yes",
    "SystemCallArchitectures=native",
    "SystemCallFilter=@system-service",
];

/// Writes `text` as one word of `ExecStart=`: in double quotes, with `\`
/// and `"` escaped for systemd's quoting, `%` doubled against specifier
/// expansion and `$` doubled against variable expansion. Control
/// characters never get here: the types refuse them.
pub(crate) fn exec_word(text: &str) -> String {
    let mut word = String::with_capacity(text.len().saturating_add(2));
    word.push('"');
    for c in text.chars() {
        match c {
            '\\' => word.push_str("\\\\"),
            '"' => word.push_str("\\\""),
            '%' => word.push_str("%%"),
            '$' => word.push_str("$$"),
            _ => word.push(c),
        }
    }
    word.push('"');
    word
}

/// The release directory an instance runs in.
fn release_dir(spec: &UnitSpec) -> String {
    format!("{APPS_DIR}/{}/releases/{}", spec.app, spec.release)
}

/// The program's absolute path.
pub(crate) fn program_path(spec: &UnitSpec) -> String {
    match &spec.program {
        Program::Release(path) => format!("{}/{path}", release_dir(spec)),
        Program::Toolchain(path) => format!("{TOOLCHAINS_DIR}/{path}"),
    }
}

/// For a program from a toolchain, `PATH` with the toolchain's `bin`
/// first: `npm` is a script whose `#!/usr/bin/env node` must find that
/// toolchain's `node`, and so must what `npm start` runs.
fn toolchain_path(spec: &UnitSpec) -> String {
    match &spec.program {
        Program::Release(_) => String::new(),
        Program::Toolchain(path) => {
            let toolchain = path.as_str().split('/').next().unwrap_or_default();
            format!("Environment=PATH={TOOLCHAINS_DIR}/{toolchain}/bin:{SYSTEM_PATH}\n")
        }
    }
}

/// The system's own directories in `PATH`, after a toolchain's.
pub(crate) const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// The text of the unit for `spec`.
///
/// - `EnvironmentFile=` is required: `rakitrad` installs one before it
///   starts an instance, empty when the app has no env vars, so an app never
///   starts without its secrets by mistake.
/// - Variables from the env file win over `Environment=`. `rakitrad` never
///   writes `PORT` there (an `EnvVarName` cannot be `PORT`); the port itself
///   is held by `SocketBindAllow=`, whatever the variable says.
/// - `SocketBindAllow=` limits the port, not the address: keeping the app off
///   other interfaces is the firewall's work (ADR 0010, step 6.3).
pub(crate) fn render(spec: &UnitSpec) -> String {
    let app = &spec.app;
    let port = spec.port.get();
    let user = user_name(app);
    let mut exec = exec_word(&program_path(spec));
    for arg in spec.args.as_slice() {
        exec.push(' ');
        exec.push_str(&exec_word(arg.as_str()));
    }
    let mut limits = String::new();
    if let Some(memory) = spec.memory {
        let _ = writeln!(limits, "MemoryMax={}", memory.bytes());
    }
    if let Some(cpu) = spec.cpu {
        let _ = writeln!(limits, "CPUQuota={}%", cpu.percent());
    }
    format!(
        "\
# Written by rakitra-helper. Changes here are overwritten.
[Unit]
Description=Rakitra app {app} on port {port}
After=network.target

[Service]
Type=simple
User={user}
Group={user}
ExecStart={exec}
WorkingDirectory={release}
Environment=PORT={port}
{path}EnvironmentFile={ENV_DIR}/{app}.env
EnvironmentFile=-{CONNECT_DIR}/{app}.env
StateDirectory={STATE_DIR}/{app}
StateDirectoryMode=0700
UMask=0077
Restart=on-failure
RestartSec=2
TimeoutStopSec=30
LogExtraFields={APP_LOG_FIELD}={app}
{limits}TasksMax={TASKS_MAX}
{sandbox}SocketBindAllow=tcp:{port}
SocketBindDeny=any

[Install]
WantedBy=multi-user.target
",
        release = release_dir(spec),
        sandbox = SANDBOX.iter().fold(String::new(), |mut lines, line| {
            lines.push_str(line);
            lines.push('\n');
            lines
        }),
        path = toolchain_path(spec),
    )
}

/// `systemctl` with the options every call gets.
pub(crate) fn systemctl<'a>(args: impl IntoIterator<Item = &'a str>) -> SystemCommand {
    SystemCommand::new(
        SYSTEMCTL,
        ["--no-ask-password", "--quiet"].into_iter().chain(args),
    )
}

/// Makes systemd read the units again.
pub(crate) async fn reload<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    system
        .runner
        .run(&systemctl(["daemon-reload"]))
        .await
        .map_err(|error| Failure::run("systemctl daemon-reload", &error))
}

/// Writes the unit for `spec` and reloads systemd.
pub(crate) async fn write<R: Runner>(system: &System<R>, spec: &UnitSpec) -> Result<(), Failure> {
    let dir = system.paths.units.clone();
    let name = unit_name(&spec.app, spec.port);
    let text = render(spec);
    blocking(move || write_atomic(&dir, &name, text.as_bytes(), 0o644)).await?;
    reload(system).await
}

/// Whether `path` exists, without following a symlink.
async fn exists(path: PathBuf) -> Result<bool, Failure> {
    blocking(move || match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Failure::io("looking at", &path, &error)),
    })
    .await
}

/// Stops and disables one instance, removes its unit, and reloads systemd.
///
/// When the unit file is already gone (an earlier attempt removed it and
/// then failed to reload, or someone deleted it), the instance is still
/// stopped and disabled as far as systemd knows it, then systemd reloads.
/// `systemctl` may fail there for a unit it no longer knows, which is
/// what is wanted, so that failure only goes to the log.
pub(crate) async fn remove<R: Runner>(
    system: &System<R>,
    app: &AppName,
    port: AppPort,
) -> Result<(), Failure> {
    let name = unit_name(app, port);
    let path = system.paths.units.join(&name);
    if !exists(path.clone()).await? {
        if let Err(error) = system
            .runner
            .run(&systemctl(["disable", "--now", name.as_str()]))
            .await
        {
            info!(unit = %name, %error, "disabling a unit whose file is gone did nothing");
        }
        return reload(system).await;
    }
    system
        .runner
        .run(&systemctl(["disable", "--now", name.as_str()]))
        .await
        .map_err(|error| Failure::run("systemctl disable --now", &error))?;
    blocking(move || std::fs::remove_file(&path).map_err(Failure::io_with("removing", &path)))
        .await?;
    reload(system).await
}

/// Starts (and enables), stops (and disables) or restarts one instance.
pub(crate) async fn service<R: Runner>(
    system: &System<R>,
    app: &AppName,
    port: AppPort,
    action: ServiceAction,
) -> Result<(), Failure> {
    let name = unit_name(app, port);
    let args: &[&str] = match action {
        ServiceAction::Start => &["enable", "--now"],
        ServiceAction::Stop => &["disable", "--now"],
        ServiceAction::Restart => &["restart"],
    };
    let command = systemctl(args.iter().copied().chain([name.as_str()]));
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("systemctl", &error))
}

/// Whether any unit of `app` is still written.
pub(crate) async fn any_left(units: &Path, app: &AppName) -> Result<bool, Failure> {
    let dir = units.to_owned();
    let prefix = unit_prefix(app);
    blocking(move || {
        let entries = std::fs::read_dir(&dir).map_err(Failure::io_with("listing", &dir))?;
        for entry in entries {
            let entry = entry.map_err(Failure::io_with("listing", &dir))?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".service"))
            {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use rakitra_ipc::helper::{HelperFailure, HelperRequest, HelperResponse, UnitArgs};

    use super::*;
    use crate::runner::SYSTEMCTL;
    use crate::system::tests::{Fixture, app, port};

    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    fn args(list: &[&str]) -> UnitArgs {
        list.iter()
            .map(|arg| arg.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    }

    fn spec() -> UnitSpec {
        UnitSpec {
            app: app(),
            port: port(),
            release: RELEASE.parse().unwrap(),
            program: Program::Toolchain("node@22.0.0/bin/node".parse().unwrap()),
            args: args(&["server.js", "--name=a b"]),
            memory: Some("256M".parse().unwrap()),
            cpu: Some("50%".parse().unwrap()),
        }
    }

    /// Reads one word as systemd reads a double-quoted `ExecStart=` word
    /// after specifier and variable expansion: `\\` and `\"` are escapes,
    /// `%%` is `%`, `$$` is `$`.
    fn read_word(word: &str) -> String {
        let inner = word
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap();
        let mut text = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let next = chars.next().unwrap();
                    assert!(next == '\\' || next == '"', "stray escape in {word}");
                    text.push(next);
                }
                '%' | '$' => assert_eq!(chars.next(), Some(c), "single {c} in {word}"),
                '"' => panic!("unescaped quote in {word}"),
                _ => {}
            }
            if c != '\\' {
                text.push(c);
            }
        }
        text
    }

    #[test]
    fn exec_words_read_back_as_typed() {
        for text in [
            "server.js",
            "a b",
            "$HOME",
            "${HOME}",
            "$$",
            "%h",
            "%%",
            "\"",
            "\\",
            "\\\"",
            "it's",
            ";",
            "x;y",
            "-x",
            "+y",
            "@z",
            "é ü",
            "a\\nb",
        ] {
            let word = exec_word(text);
            assert_eq!(read_word(&word), text, "{word}");
        }
        assert_eq!(exec_word("a$b%c\"d\\e"), r#""a$$b%%c\"d\\e""#);
    }

    #[test]
    fn the_unit_is_written_as_documented() {
        let expected = format!(
            "\
# Written by rakitra-helper. Changes here are overwritten.
[Unit]
Description=Rakitra app web on port 20001
After=network.target

[Service]
Type=simple
User=rk-web
Group=rk-web
ExecStart=\"/srv/rakitra/toolchains/node@22.0.0/bin/node\" \"server.js\" \"--name=a b\"
WorkingDirectory=/srv/rakitra/apps/web/releases/{RELEASE}
Environment=PORT=20001
Environment=PATH=/srv/rakitra/toolchains/node@22.0.0/bin:/usr/local/bin:/usr/bin:/bin
EnvironmentFile=/etc/rakitra/env/web.env
EnvironmentFile=-/etc/rakitra/connect/web.env
StateDirectory=rakitra-apps/web
StateDirectoryMode=0700
UMask=0077
Restart=on-failure
RestartSec=2
TimeoutStopSec=30
LogExtraFields=RAKITRA_APP=web
MemoryMax=268435456
CPUQuota=50%
TasksMax=512
NoNewPrivileges=yes
CapabilityBoundingSet=
AmbientCapabilities=
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
RestrictSUIDSGID=yes
RestrictNamespaces=yes
RestrictRealtime=yes
LockPersonality=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SocketBindAllow=tcp:20001
SocketBindDeny=any

[Install]
WantedBy=multi-user.target
"
        );

        assert_eq!(render(&spec()), expected);
    }

    #[test]
    fn a_release_program_runs_from_the_release_and_limits_are_optional() {
        let mut spec = spec();
        spec.program = Program::Release("bin/my server".parse().unwrap());
        spec.args = UnitArgs::default();
        spec.memory = None;
        spec.cpu = None;

        let text = render(&spec);

        let exec =
            format!("ExecStart=\"/srv/rakitra/apps/web/releases/{RELEASE}/bin/my server\"\n");
        assert!(text.contains(&exec), "{text}");
        assert!(!text.contains("MemoryMax"));
        assert!(!text.contains("CPUQuota"));
        assert!(text.contains("TimeoutStopSec=30\nLogExtraFields=RAKITRA_APP=web\nTasksMax=512\n"));
    }

    #[test]
    fn only_a_toolchain_program_gets_the_toolchains_path() {
        let mut spec = spec();
        spec.program = Program::Toolchain("go@1.27.5/bin/go".parse().unwrap());
        assert!(render(&spec).contains(
            "\nEnvironment=PATH=/srv/rakitra/toolchains/go@1.27.5/bin:/usr/local/bin:/usr/bin:/bin\n"
        ));
        spec.program = Program::Release(".rakitra/app".parse().unwrap());
        assert!(!render(&spec).contains("PATH"));
    }

    #[test]
    fn arguments_cannot_add_lines_or_directives() {
        let mut spec = spec();
        spec.args = args(&["x User=root", "\" ExecStartPre=+/bin/sh \"", "%u", "$USER"]);
        spec.program = Program::Release("a\"b".parse().unwrap());

        let text = render(&spec);

        // A release program has no toolchain PATH line; nothing else may
        // differ in count.
        let plain = render(&self::spec());
        assert_eq!(text.lines().count() + 1, plain.lines().count());
        assert!(!text.contains("Environment=PATH="));
        let starts: Vec<_> = text.lines().filter(|l| l.starts_with("User=")).collect();
        assert_eq!(starts, ["User=rk-web"]);
        assert!(!text.lines().any(|l| l.starts_with("ExecStartPre")));
        let exec = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
        assert!(exec.contains(r#""\" ExecStartPre=+/bin/sh \"""#), "{exec}");
        assert!(exec.contains(r#""%%u" "$$USER""#), "{exec}");
    }

    #[tokio::test]
    async fn write_unit_writes_the_file_and_reloads_systemd() {
        let fixture = Fixture::new();

        let response = fixture.ask(HelperRequest::WriteUnit { spec: spec() }).await;

        assert_eq!(response, HelperResponse::Done);
        let path = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20001.service");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), render(&spec()));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        assert_eq!(
            fixture.ran(),
            ["/usr/bin/systemctl --no-ask-password --quiet daemon-reload"]
        );
    }

    #[tokio::test]
    async fn a_unit_that_cannot_be_written_does_not_reload() {
        let fixture = Fixture::new();
        std::fs::remove_dir(&fixture.system.paths.units).unwrap();

        let response = fixture.ask(HelperRequest::WriteUnit { spec: spec() }).await;

        assert_eq!(
            response,
            HelperResponse::Failed {
                reason: HelperFailure::Io
            }
        );
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_failed_reload_is_reported() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(SYSTEMCTL, None);

        let response = fixture.ask(HelperRequest::WriteUnit { spec: spec() }).await;

        assert_eq!(
            response,
            HelperResponse::Failed {
                reason: HelperFailure::TimedOut
            }
        );
    }

    #[tokio::test]
    async fn remove_unit_disables_removes_and_reloads() {
        let fixture = Fixture::new();
        let path = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20001.service");
        std::fs::write(&path, "x").unwrap();

        let response = fixture
            .ask(HelperRequest::RemoveUnit {
                app: app(),
                port: port(),
            })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert!(!path.exists());
        assert_eq!(
            fixture.ran(),
            [
                "/usr/bin/systemctl --no-ask-password --quiet disable --now rakitra-web--20001.service",
                "/usr/bin/systemctl --no-ask-password --quiet daemon-reload"
            ]
        );
    }

    #[tokio::test]
    async fn removing_a_missing_unit_only_reloads() {
        let fixture = Fixture::new();

        let response = fixture
            .ask(HelperRequest::RemoveUnit {
                app: app(),
                port: port(),
            })
            .await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(
            fixture.ran(),
            [
                "/usr/bin/systemctl --no-ask-password --quiet disable --now rakitra-web--20001.service",
                "/usr/bin/systemctl --no-ask-password --quiet daemon-reload"
            ]
        );

        // systemd no longer knowing the unit is not a failure.
        let fixture = Fixture::new();
        fixture.runner().fail_next("disable", Some(1));
        let response = fixture
            .ask(HelperRequest::RemoveUnit {
                app: app(),
                port: port(),
            })
            .await;
        assert_eq!(response, HelperResponse::Done);
    }

    #[tokio::test]
    async fn a_retry_after_a_failed_reload_reloads() {
        let fixture = Fixture::new();
        let path = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20001.service");
        std::fs::write(&path, "x").unwrap();
        let remove = || HelperRequest::RemoveUnit {
            app: app(),
            port: port(),
        };
        fixture.runner().fail_next("daemon-reload", None);

        let first = fixture.ask(remove()).await;
        let second = fixture.ask(remove()).await;

        assert_eq!(
            first,
            HelperResponse::Failed {
                reason: HelperFailure::TimedOut
            }
        );
        assert!(!path.exists());
        assert_eq!(second, HelperResponse::Done);
        assert_eq!(
            fixture.ran(),
            [
                "/usr/bin/systemctl --no-ask-password --quiet disable --now rakitra-web--20001.service",
                "/usr/bin/systemctl --no-ask-password --quiet daemon-reload",
                "/usr/bin/systemctl --no-ask-password --quiet disable --now rakitra-web--20001.service",
                "/usr/bin/systemctl --no-ask-password --quiet daemon-reload"
            ]
        );
    }

    #[tokio::test]
    async fn a_unit_that_does_not_stop_is_kept() {
        let fixture = Fixture::new();
        let path = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20001.service");
        std::fs::write(&path, "x").unwrap();
        fixture.runner().fail_next(SYSTEMCTL, Some(1));

        let response = fixture
            .ask(HelperRequest::RemoveUnit {
                app: app(),
                port: port(),
            })
            .await;

        assert_eq!(
            response,
            HelperResponse::Failed {
                reason: HelperFailure::CommandFailed
            }
        );
        assert!(path.exists());
        assert_eq!(fixture.ran().len(), 1);
    }

    #[tokio::test]
    async fn a_unit_path_that_cannot_be_examined_is_an_io_failure() {
        let fixture = Fixture::new();
        // A file where the units directory should be: looking inside fails
        // with "not a directory", which is not "not found".
        std::fs::remove_dir(&fixture.system.paths.units).unwrap();
        std::fs::write(&fixture.system.paths.units, "").unwrap();

        let response = fixture
            .ask(HelperRequest::RemoveUnit {
                app: app(),
                port: port(),
            })
            .await;

        assert_eq!(
            response,
            HelperResponse::Failed {
                reason: HelperFailure::Io
            }
        );
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn service_actions_map_to_systemctl() {
        for (action, args) in [
            (ServiceAction::Start, "enable --now"),
            (ServiceAction::Stop, "disable --now"),
            (ServiceAction::Restart, "restart"),
        ] {
            let fixture = Fixture::new();

            let response = fixture
                .ask(HelperRequest::Service {
                    app: app(),
                    port: port(),
                    action,
                })
                .await;

            assert_eq!(response, HelperResponse::Done);
            assert_eq!(
                fixture.ran(),
                [format!(
                    "/usr/bin/systemctl --no-ask-password --quiet {args} rakitra-web--20001.service"
                )]
            );
        }
    }

    #[tokio::test]
    async fn a_failed_service_action_is_reported() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(SYSTEMCTL, Some(5));

        let response = fixture
            .ask(HelperRequest::Service {
                app: app(),
                port: port(),
                action: ServiceAction::Start,
            })
            .await;

        assert_eq!(
            response,
            HelperResponse::Failed {
                reason: HelperFailure::CommandFailed
            }
        );
    }

    #[tokio::test]
    async fn only_the_apps_own_units_are_counted() {
        let fixture = Fixture::new();
        let units = &fixture.system.paths.units;
        for name in [
            "rakitra-web2--20001.service",
            "rakitra-we--20001.service",
            ".rakitra-web--20001.service.tmp",
            "rakitra-web--20001.service.d",
            "rakitra-web.service",
        ] {
            std::fs::write(units.join(name), "").unwrap();
        }
        assert!(!any_left(units, &app()).await.unwrap());

        std::fs::write(units.join("rakitra-web--29999.service"), "").unwrap();
        assert!(any_left(units, &app()).await.unwrap());

        let missing = fixture.dir.path().join("missing");
        assert_eq!(
            any_left(&missing, &app()).await.unwrap_err().reason,
            HelperFailure::Io
        );
    }
}
