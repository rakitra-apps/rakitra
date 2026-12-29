//! The `OpenRC` script and spec of one instance of an app (ADR 0040).
//!
//! `OpenRC` has no sandbox directives, so the script only starts
//! `rakitra-run` under `supervise-daemon`, with the path of a spec as its
//! one argument ([ADR 0039](../../../docs/adr/0039-rakitra-run.md)). The
//! helper writes both from the typed [`UnitSpec`]: the script holds no
//! secret, no argument of the app and no env var, and every value in it is
//! the app's name, the port, or a path fixed here.

use std::fs::{DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rakitra_core::{AppName, AppPort};
use rakitra_ipc::helper::{HelperFailure, ServiceAction, UnitSpec, instance_name, unit_prefix};
use tracing::{info, warn};

use crate::manager::ServiceManager;
use crate::runner::{NFT, RC_SERVICE, RC_UPDATE, Runner, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, write_atomic};

/// Where `OpenRC` keeps its scripts.
pub(crate) const INIT_DIR: &str = "/etc/init.d";

/// Where the specs `rakitra-run` reads are written: root's, `0700`.
pub(crate) const SPEC_DIR: &str = "/etc/rakitra/run";

/// The runlevel an instance is added to, so that it starts at boot.
const RUNLEVEL: &str = "default";

/// Where `rc-update` links the scripts of [`RUNLEVEL`].
pub(crate) const RUNLEVEL_DIR: &str = "/etc/runlevels/default";

/// The cgroup directory `rakitra-run` makes one child of per instance.
pub(crate) const CGROUP_DIR: &str = "/sys/fs/cgroup/rakitra";

/// Where the log of each app is written, root's, `0700` (step 8.2c reads it).
pub(crate) const LOG_DIR: &str = "/var/log/rakitra";

/// The file whose presence lets `rakitra-run` start with fewer Landlock
/// rules than asked (ADR 0039, rule 5). Only the owner makes it.
pub(crate) const DEGRADED_FLAG: &str = "/etc/rakitra/run.allow-degraded";

/// The launcher the script runs.
pub(crate) const LAUNCHER: &str = "/usr/local/libexec/rakitra/rakitra-run";

/// The name of an instance's script, which `OpenRC` also calls its service.
pub(crate) fn service_name(app: &AppName, port: AppPort) -> String {
    instance_name(app, port)
}

/// The file name of an instance's spec, which `rakitra-run` requires to be
/// `<app>--<port>.json`.
pub(crate) fn spec_name(app: &AppName, port: AppPort) -> String {
    format!("{app}--{}.json", port.get())
}

/// Where the helper marks the apps that may only start with their
/// connection rules loaded, each file naming the chain to look for.
const CONNECTION_MARKS: &str = "/etc/rakitra/connections.d";

/// The `start_pre` of an instance script: a marked app does not start while
/// its rules are not loaded (ADR 0049).
pub(crate) fn connection_guard(app: &AppName) -> String {
    format!(
        "
start_pre() {{
\t[ ! -f {CONNECTION_MARKS}/{app} ] ||
\t\t{NFT} list chain inet rakitra_apps \"$(cat {CONNECTION_MARKS}/{app})\" >/dev/null
}}
"
    )
}

/// The text of the script for `spec`. `degraded` adds `--allow-degraded`.
pub(crate) fn render_script(spec: &UnitSpec, degraded: bool) -> String {
    let app = &spec.app;
    let port = spec.port.get();
    let flag = if degraded { "--allow-degraded " } else { "" };
    format!(
        "\
#!/sbin/openrc-run
# Written by rakitra-helper. Changes here are overwritten.
description=\"Rakitra app {app} on port {port}\"
supervisor=supervise-daemon
command=\"{LAUNCHER}\"
command_args=\"{flag}{SPEC_DIR}/{spec}\"
respawn_delay=2
respawn_max=0
output_log=\"{LOG_DIR}/{app}.log\"
error_log=\"{LOG_DIR}/{app}.log\"

depend() {{
\tneed net
\tafter rakitra-connections
}}
{guard}",
        guard = connection_guard(app),
        spec = spec_name(app, spec.port),
    )
}

/// An `rc-service` command.
fn rc_service(service: &str, verb: &str) -> SystemCommand {
    SystemCommand::new(RC_SERVICE, [service, verb])
}

/// An `rc-update` command for the runlevel instances are added to.
fn rc_update(verb: &str, service: &str) -> SystemCommand {
    SystemCommand::new(RC_UPDATE, [verb, service, RUNLEVEL])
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

/// Makes `dir` (and its parents) closed to everyone but root, if missing.
pub(crate) fn make_private_dir(dir: &Path) -> Result<(), Failure> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(Failure::io_with("making", dir))
}

/// Whether the owner allowed a degraded start: the flag file exists. It
/// must be a regular file of the helper's user that nobody else can touch;
/// anything else is refused rather than read as "no".
pub(crate) async fn degraded_allowed<R: Runner>(system: &System<R>) -> Result<bool, Failure> {
    let flag = system.paths.degraded_flag.clone();
    let owner = system.helper_uid;
    blocking(move || match std::fs::symlink_metadata(&flag) {
        Ok(meta) if meta.is_file() && meta.uid() == owner && meta.mode().trailing_zeros() >= 6 => {
            Ok(true)
        }
        Ok(_) => Err(Failure::new(
            HelperFailure::Io,
            format!(
                "{} must be a regular file of root with mode 0600",
                flag.display()
            ),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Failure::io("looking at", &flag, &error)),
    })
    .await
}

/// `OpenRC`: one script and one spec per instance, run by `supervise-daemon`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpenRc;

impl ServiceManager for OpenRc {
    async fn write<R: Runner>(&self, system: &System<R>, spec: &UnitSpec) -> Result<(), Failure> {
        let degraded = degraded_allowed(system).await?;
        let json = serde_json::to_vec(spec).map_err(|error| {
            Failure::new(HelperFailure::Io, format!("encoding the spec: {error}"))
        })?;
        let script = render_script(spec, degraded);
        let service = service_name(&spec.app, spec.port);
        let spec_file = spec_name(&spec.app, spec.port);
        let log = format!("{}.log", spec.app);
        let paths = system.paths.clone();
        blocking(move || {
            make_private_dir(&paths.run_specs)?;
            make_private_dir(&paths.log_dir)?;
            // The supervisor opens the log as root; making it here keeps it
            // closed to everyone else from its first byte.
            let log_path = paths.log_dir.join(log);
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&log_path)
                .map_err(Failure::io_with("making", &log_path))?;
            // The spec first: a script never points at a spec that is not there.
            write_atomic(&paths.run_specs, &spec_file, &json, 0o600)?;
            write_atomic(&paths.init_d, &service, script.as_bytes(), 0o755)
        })
        .await
    }

    async fn remove<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
    ) -> Result<(), Failure> {
        let service = service_name(app, port);
        let script = system.paths.init_d.join(&service);
        if exists(script.clone()).await? {
            system
                .runner
                .run(&rc_service(&service, "stop"))
                .await
                .map_err(|error| Failure::run("rc-service stop", &error))?;
            crate::job::kill_at(instance_cgroup(system, app, port)).await?;
        } else {
            info!(%service, "removing an instance whose script is gone");
        }
        disable(system, &service).await?;
        let spec = system.paths.run_specs.join(spec_name(app, port));
        let cgroup = instance_cgroup(system, app, port);
        blocking(move || {
            remove_if_present(&script)?;
            remove_if_present(&spec)?;
            // `rakitra-run` reuses a cgroup that is left, so one that cannot
            // be removed (it is not there, or is busy) is no reason to fail.
            if let Err(error) = std::fs::remove_dir(&cgroup)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                warn!(cgroup = %cgroup.display(), %error, "removing the cgroup failed");
            }
            Ok(())
        })
        .await
    }

    async fn service<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
        port: AppPort,
        action: ServiceAction,
    ) -> Result<(), Failure> {
        let service = service_name(app, port);
        match action {
            ServiceAction::Start => {
                rotate_log(system, app).await?;
                enable(system, &service).await?;
                run(system, rc_service(&service, "start"), "rc-service start").await
            }
            ServiceAction::Stop => {
                stop(system, app, port).await?;
                disable(system, &service).await
            }
            ServiceAction::Restart => {
                // Not `rc-service restart`: what the app left running would
                // keep the port the new one needs.
                stop(system, app, port).await?;
                rotate_log(system, app).await?;
                run(system, rc_service(&service, "start"), "rc-service start").await
            }
        }
    }

    async fn any_left<R: Runner>(
        &self,
        system: &System<R>,
        app: &AppName,
    ) -> Result<bool, Failure> {
        let dir = system.paths.init_d.clone();
        let prefix = unit_prefix(app);
        blocking(move || {
            let entries = std::fs::read_dir(&dir).map_err(Failure::io_with("listing", &dir))?;
            for entry in entries {
                let entry = entry.map_err(Failure::io_with("listing", &dir))?;
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(&prefix))
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
    }
}

/// Rotates the app's log if it grew too large, before its next start.
async fn rotate_log<R: Runner>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    let (dir, app) = (system.paths.log_dir.clone(), app.clone());
    blocking(move || crate::filelog::rotate(&dir, &app)).await
}

/// The cgroup `rakitra-run` puts an instance in.
fn instance_cgroup<R>(system: &System<R>, app: &AppName, port: AppPort) -> PathBuf {
    system.paths.cgroup.join(format!("{app}--{}", port.get()))
}

/// Stops the instance, then kills what the supervisor does not: the
/// processes the app started itself.
async fn stop<R: Runner>(system: &System<R>, app: &AppName, port: AppPort) -> Result<(), Failure> {
    let service = service_name(app, port);
    run(system, rc_service(&service, "stop"), "rc-service stop").await?;
    crate::job::kill_at(instance_cgroup(system, app, port)).await
}

/// Runs `command`, naming it `what` when it fails.
async fn run<R: Runner>(
    system: &System<R>,
    command: SystemCommand,
    what: &str,
) -> Result<(), Failure> {
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run(what, &error))
}

/// Adds the service to the runlevel, unless it is there: `rc-update add`
/// fails for a service that is already added.
async fn enable<R: Runner>(system: &System<R>, service: &str) -> Result<(), Failure> {
    if exists(system.paths.runlevel.join(service)).await? {
        return Ok(());
    }
    run(system, rc_update("add", service), "rc-update add").await
}

/// Takes the service out of the runlevel, unless it is not there: `rc-update
/// del` fails for a service that is not added.
async fn disable<R: Runner>(system: &System<R>, service: &str) -> Result<(), Failure> {
    if !exists(system.paths.runlevel.join(service)).await? {
        return Ok(());
    }
    run(system, rc_update("del", service), "rc-update del").await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use rakitra_ipc::helper::{HelperRequest, HelperResponse, Program, UnitArgs};

    use crate::manager::Init;

    use super::*;
    use crate::system::tests::{Fixture, app, port};

    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";
    const SERVICE: &str = "rakitra-web--20001";

    fn spec() -> UnitSpec {
        UnitSpec {
            app: app(),
            port: port(),
            release: RELEASE.parse().unwrap(),
            program: Program::Toolchain("node@22.0.0/bin/node".parse().unwrap()),
            args: UnitArgs::try_from(vec!["server.js".parse().unwrap()]).unwrap(),
            memory: Some("256M".parse().unwrap()),
            cpu: None,
        }
    }

    /// A fixture with the places `OpenRC` adds.
    fn fixture() -> Fixture {
        let fixture = Fixture::new();
        std::fs::create_dir(&fixture.system.paths.init_d).unwrap();
        std::fs::create_dir(&fixture.system.paths.runlevel).unwrap();
        fixture
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn names_follow_the_app_and_the_port() {
        assert_eq!(service_name(&app(), port()), SERVICE);
        assert_eq!(spec_name(&app(), port()), "web--20001.json");
    }

    #[test]
    fn the_script_runs_the_launcher_with_the_spec_only() {
        let script = render_script(&spec(), false);
        assert!(script.starts_with("#!/sbin/openrc-run\n"));
        assert!(script.contains("supervisor=supervise-daemon\n"));
        assert!(script.contains("command=\"/usr/local/libexec/rakitra/rakitra-run\"\n"));
        assert!(script.contains("command_args=\"/etc/rakitra/run/web--20001.json\"\n"));
        assert!(script.contains("output_log=\"/var/log/rakitra/web.log\"\n"));
        assert!(script.contains("error_log=\"/var/log/rakitra/web.log\"\n"));
        assert!(script.contains("respawn_max=0\n"));
        assert!(script.contains("depend() {\n\tneed net\n\tafter rakitra-connections\n}\n"));
        assert!(script.contains("[ ! -f /etc/rakitra/connections.d/web ] ||"));
        // Nothing of the app's own: no program, argument, release or limit.
        for absent in ["server.js", "node@22", RELEASE, "256", "allow-degraded"] {
            assert!(!script.contains(absent), "{absent} is in the script");
        }
    }

    #[test]
    fn a_degraded_start_adds_the_flag_before_the_spec() {
        let script = render_script(&spec(), true);
        assert!(
            script.contains("command_args=\"--allow-degraded /etc/rakitra/run/web--20001.json\"\n")
        );
    }

    #[tokio::test]
    async fn write_makes_the_spec_the_script_and_the_log() {
        let fixture = fixture();
        let paths = &fixture.system.paths;
        OpenRc.write(&fixture.system, &spec()).await.unwrap();

        let script = paths.init_d.join(SERVICE);
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            render_script(&spec(), false)
        );
        assert_eq!(mode(&script), 0o755);
        let spec_path = paths.run_specs.join("web--20001.json");
        let written: UnitSpec =
            serde_json::from_slice(&std::fs::read(&spec_path).unwrap()).unwrap();
        assert_eq!(written, spec());
        assert_eq!(mode(&spec_path), 0o600);
        assert_eq!(mode(&paths.run_specs), 0o700);
        assert_eq!(mode(&paths.log_dir), 0o700);
        assert_eq!(mode(&paths.log_dir.join("web.log")), 0o600);
        // Writing runs nothing: OpenRC reads scripts when it starts them.
        assert!(
            fixture.system.runner.lines().is_empty(),
            "{:?}",
            fixture.system.runner.lines()
        );
    }

    #[tokio::test]
    async fn rewriting_keeps_what_the_log_holds() {
        let fixture = fixture();
        OpenRc.write(&fixture.system, &spec()).await.unwrap();
        let log = fixture.system.paths.log_dir.join("web.log");
        std::fs::write(&log, "one line\n").unwrap();
        OpenRc.write(&fixture.system, &spec()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "one line\n");
    }

    #[tokio::test]
    async fn the_flag_file_turns_on_a_degraded_start() {
        let fixture = fixture();
        let flag = &fixture.system.paths.degraded_flag;
        std::fs::write(flag, "").unwrap();
        std::fs::set_permissions(flag, std::fs::Permissions::from_mode(0o600)).unwrap();
        OpenRc.write(&fixture.system, &spec()).await.unwrap();
        let script = std::fs::read_to_string(fixture.system.paths.init_d.join(SERVICE)).unwrap();
        assert!(script.contains("--allow-degraded "));
    }

    #[tokio::test]
    async fn a_flag_others_can_read_or_a_directory_is_refused() {
        let fixture = fixture();
        let flag = fixture.system.paths.degraded_flag.clone();
        std::fs::write(&flag, "").unwrap();
        std::fs::set_permissions(&flag, std::fs::Permissions::from_mode(0o644)).unwrap();
        let failure = OpenRc.write(&fixture.system, &spec()).await.unwrap_err();
        assert_eq!(failure.reason, HelperFailure::Io);
        // Nothing was written for a refused start.
        assert!(!fixture.system.paths.init_d.join(SERVICE).exists());

        std::fs::remove_file(&flag).unwrap();
        std::fs::create_dir(&flag).unwrap();
        let failure = OpenRc.write(&fixture.system, &spec()).await.unwrap_err();
        assert_eq!(failure.reason, HelperFailure::Io);
    }

    #[tokio::test]
    async fn start_adds_to_the_runlevel_then_starts() {
        let fixture = fixture();
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Start)
            .await
            .unwrap();
        assert_eq!(
            fixture.system.runner.lines(),
            [
                format!("/sbin/rc-update add {SERVICE} default"),
                format!("/sbin/rc-service {SERVICE} start"),
            ]
        );
    }

    #[tokio::test]
    async fn start_does_not_add_a_service_that_is_already_added() {
        let fixture = fixture();
        std::fs::write(fixture.system.paths.runlevel.join(SERVICE), "").unwrap();
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Start)
            .await
            .unwrap();
        assert_eq!(
            fixture.system.runner.lines(),
            [format!("/sbin/rc-service {SERVICE} start")]
        );
    }

    #[tokio::test]
    async fn stop_stops_then_takes_the_service_out_of_the_runlevel() {
        let fixture = fixture();
        std::fs::write(fixture.system.paths.runlevel.join(SERVICE), "").unwrap();
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Stop)
            .await
            .unwrap();
        assert_eq!(
            fixture.system.runner.lines(),
            [
                format!("/sbin/rc-service {SERVICE} stop"),
                format!("/sbin/rc-update del {SERVICE} default"),
            ]
        );
    }

    #[tokio::test]
    async fn stop_kills_what_the_app_started_itself() {
        let fixture = fixture();
        let cgroup = fixture.system.paths.cgroup.join("web--20001");
        std::fs::create_dir_all(&cgroup).unwrap();
        std::fs::write(cgroup.join("cgroup.kill"), "").unwrap();
        std::fs::write(cgroup.join("cgroup.procs"), "").unwrap();
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Stop)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(cgroup.join("cgroup.kill")).unwrap(),
            "1"
        );
    }

    #[tokio::test]
    async fn stop_leaves_a_service_that_is_not_added_alone() {
        let fixture = fixture();
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Stop)
            .await
            .unwrap();
        assert_eq!(
            fixture.system.runner.lines(),
            [format!("/sbin/rc-service {SERVICE} stop")]
        );
    }

    #[tokio::test]
    async fn restart_stops_kills_what_is_left_and_starts() {
        let fixture = fixture();
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Restart)
            .await
            .unwrap();
        assert_eq!(
            fixture.system.runner.lines(),
            [
                format!("/sbin/rc-service {SERVICE} stop"),
                format!("/sbin/rc-service {SERVICE} start"),
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_program_is_a_command_failure() {
        let fixture = fixture();
        fixture.system.runner.fail_next("rc-service", Some(1));
        let failure = OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Start)
            .await
            .unwrap_err();
        assert_eq!(failure.reason, HelperFailure::CommandFailed);

        fixture.system.runner.fail_next("rc-update", Some(1));
        let failure = OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Start)
            .await
            .unwrap_err();
        assert_eq!(failure.reason, HelperFailure::CommandFailed);
    }

    #[tokio::test]
    async fn a_stop_that_fails_keeps_the_service_in_the_runlevel() {
        let fixture = fixture();
        std::fs::write(fixture.system.paths.runlevel.join(SERVICE), "").unwrap();
        fixture.system.runner.fail_next("rc-service", Some(1));
        OpenRc
            .service(&fixture.system, &app(), port(), ServiceAction::Stop)
            .await
            .unwrap_err();
        assert_eq!(
            fixture.system.runner.lines(),
            [format!("/sbin/rc-service {SERVICE} stop")]
        );
    }

    #[tokio::test]
    async fn remove_stops_disables_and_deletes_everything_of_the_instance() {
        let fixture = fixture();
        OpenRc.write(&fixture.system, &spec()).await.unwrap();
        let paths = &fixture.system.paths;
        std::fs::write(paths.runlevel.join(SERVICE), "").unwrap();
        let cgroup = paths.cgroup.join("web--20001");
        std::fs::create_dir_all(&cgroup).unwrap();

        OpenRc
            .remove(&fixture.system, &app(), port())
            .await
            .unwrap();

        assert_eq!(
            fixture.system.runner.lines(),
            [
                format!("/sbin/rc-service {SERVICE} stop"),
                format!("/sbin/rc-update del {SERVICE} default"),
            ]
        );
        assert!(!paths.init_d.join(SERVICE).exists());
        assert!(!paths.run_specs.join("web--20001.json").exists());
        assert!(!cgroup.exists());
        // The log stays: it is the app's, not the instance's.
        assert!(paths.log_dir.join("web.log").exists());
    }

    #[tokio::test]
    async fn remove_of_an_instance_already_gone_still_cleans_up() {
        let fixture = fixture();
        let paths = &fixture.system.paths;
        std::fs::write(paths.runlevel.join(SERVICE), "").unwrap();
        std::fs::create_dir_all(&paths.run_specs).unwrap();
        std::fs::write(paths.run_specs.join("web--20001.json"), "{}").unwrap();

        OpenRc
            .remove(&fixture.system, &app(), port())
            .await
            .unwrap();

        // No script, so nothing to stop; the runlevel link and spec go.
        assert_eq!(
            fixture.system.runner.lines(),
            [format!("/sbin/rc-update del {SERVICE} default")]
        );
        assert!(!paths.run_specs.join("web--20001.json").exists());
    }

    #[tokio::test]
    async fn remove_keeps_the_files_when_the_stop_fails() {
        let fixture = fixture();
        OpenRc.write(&fixture.system, &spec()).await.unwrap();
        fixture.system.runner.fail_next("rc-service", Some(1));
        OpenRc
            .remove(&fixture.system, &app(), port())
            .await
            .unwrap_err();
        assert!(fixture.system.paths.init_d.join(SERVICE).exists());
        assert!(
            fixture
                .system
                .paths
                .run_specs
                .join("web--20001.json")
                .exists()
        );
    }

    #[tokio::test]
    async fn a_cgroup_that_cannot_be_removed_does_not_fail_the_removal() {
        let fixture = fixture();
        OpenRc.write(&fixture.system, &spec()).await.unwrap();
        let cgroup = fixture.system.paths.cgroup.join("web--20001");
        std::fs::create_dir_all(&cgroup).unwrap();
        // A directory that is not empty cannot be removed with `remove_dir`.
        std::fs::write(cgroup.join("busy"), "").unwrap();
        OpenRc
            .remove(&fixture.system, &app(), port())
            .await
            .unwrap();
        assert!(cgroup.exists());
    }

    #[tokio::test]
    async fn any_left_sees_only_the_scripts_of_that_app() {
        let fixture = fixture();
        assert!(!OpenRc.any_left(&fixture.system, &app()).await.unwrap());
        let init_d = &fixture.system.paths.init_d;
        std::fs::write(init_d.join("rakitra-webping--20001"), "").unwrap();
        std::fs::write(init_d.join("networking"), "").unwrap();
        assert!(!OpenRc.any_left(&fixture.system, &app()).await.unwrap());
        std::fs::write(init_d.join(SERVICE), "").unwrap();
        assert!(OpenRc.any_left(&fixture.system, &app()).await.unwrap());
    }

    fn on_openrc() -> Fixture {
        let mut fixture = fixture();
        fixture.system.init = Init::OpenRc;
        fixture
    }

    #[tokio::test]
    async fn the_init_dispatch_reaches_openrc_for_every_operation() {
        use rakitra_ipc::helper::ServiceAction;

        let fixture = on_openrc();
        let ask = |request| fixture.ask(request);
        assert_eq!(
            ask(HelperRequest::WriteUnit { spec: spec() }).await,
            HelperResponse::Done
        );
        assert!(fixture.system.paths.init_d.join(SERVICE).exists());
        for action in [
            ServiceAction::Start,
            ServiceAction::Stop,
            ServiceAction::Restart,
        ] {
            let request = HelperRequest::Service {
                app: app(),
                port: port(),
                action,
            };
            assert_eq!(ask(request).await, HelperResponse::Done, "{action:?}");
        }
        assert!(
            Init::OpenRc
                .any_left(&fixture.system, &app())
                .await
                .unwrap()
        );
        assert_eq!(
            ask(HelperRequest::RemoveUnit {
                app: app(),
                port: port()
            })
            .await,
            HelperResponse::Done
        );
        assert!(
            !Init::OpenRc
                .any_left(&fixture.system, &app())
                .await
                .unwrap()
        );
    }

    /// Every command of a write, a start and a removal that fails stops
    /// that request.
    #[tokio::test]
    async fn a_failing_command_stops_each_openrc_request() {
        use rakitra_ipc::helper::ServiceAction;

        for (name, request) in [
            (
                "start",
                HelperRequest::Service {
                    app: app(),
                    port: port(),
                    action: ServiceAction::Start,
                },
            ),
            (
                "stop",
                HelperRequest::Service {
                    app: app(),
                    port: port(),
                    action: ServiceAction::Stop,
                },
            ),
            (
                "restart",
                HelperRequest::Service {
                    app: app(),
                    port: port(),
                    action: ServiceAction::Restart,
                },
            ),
            (
                "remove",
                HelperRequest::RemoveUnit {
                    app: app(),
                    port: port(),
                },
            ),
        ] {
            let setup = || {
                let fixture = on_openrc();
                let system = &fixture.system;
                std::fs::create_dir_all(&system.paths.run_specs).unwrap();
                std::fs::write(system.paths.init_d.join(SERVICE), "").unwrap();
                std::fs::write(system.paths.run_specs.join("web--20001.json"), "{}").unwrap();
                std::fs::write(system.paths.runlevel.join(SERVICE), "").unwrap();
                fixture
            };
            let (clean, walked) = Fixture::walk(setup, &request).await;
            assert_eq!(clean, HelperResponse::Done, "{name}");
            assert!(!walked.is_empty(), "{name}");
            for (line, response) in walked {
                assert_ne!(response, HelperResponse::Done, "{name}: {line}");
            }
        }
    }

    #[tokio::test]
    async fn a_path_below_a_file_is_an_error_not_absence() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(!exists(dir.path().join("gone")).await.unwrap());
        assert!(exists(file.clone()).await.unwrap());
        assert!(exists(file.join("below")).await.is_err());
    }

    #[tokio::test]
    async fn a_start_and_a_restart_rotate_a_log_that_grew_too_large() {
        for action in [ServiceAction::Start, ServiceAction::Restart] {
            let fixture = fixture();
            let dir = fixture.system.paths.log_dir.clone();
            std::fs::create_dir_all(&dir).unwrap();
            let log = std::fs::File::create(dir.join("web.log")).unwrap();
            log.set_len(crate::filelog::MAX_LOG_FILE).unwrap();

            OpenRc
                .service(&fixture.system, &app(), port(), action)
                .await
                .unwrap();

            assert!(dir.join("web.log.1").exists(), "{action:?}");
        }
    }
}
