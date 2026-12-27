//! What `rakitra-run` will lock down and where, worked out from the spec
//! alone (ADR 0039).
//!
//! Nothing here touches the system, so it is tested without root. The steps
//! that apply it (cgroup, mounts, identity, Landlock, seccomp) only read it.

use std::path::PathBuf;

use rakitra_core::AppName;
use rakitra_ipc::helper::{JobSpec, Program, UnitSpec};

/// Where releases live: `<APPS_DIR>/<app>/releases/<release>`. The same
/// place as in `rakitra-helper`, which writes the spec.
pub const APPS_DIR: &str = "/srv/rakitra/apps";

/// Where toolchains live, such as `node@22`.
pub const TOOLCHAINS_DIR: &str = "/srv/rakitra/toolchains";

/// Where env files are installed: `<ENV_DIR>/<app>.env`.
pub const ENV_DIR: &str = "/etc/rakitra/env";

/// Where the variables of each app's connections are (ADR 0049).
pub const CONNECT_DIR: &str = "/etc/rakitra/connect";

/// An app's persistent data, one directory per app.
pub const DATA_DIR: &str = "/var/lib/rakitra-apps";

/// The cgroup v2 mount, which `rc_cgroup_mode="unified"` makes the only one.
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// The cgroup Rakitra's instances live under.
pub const CGROUP_PARENT: &str = "rakitra";

/// The most processes and threads an instance may have, as in its systemd
/// unit.
pub const PIDS_MAX: u32 = 512;

/// The cgroup of an app's build or clone, under [`CGROUP_PARENT`].
#[must_use]
pub fn job_cgroup_name(app: &AppName) -> String {
    format!("build-{app}")
}

/// The CPU period of `cpu.max`, in microseconds (the kernel's default).
const CPU_PERIOD_US: u64 = 100_000;

/// The system's own directories in `PATH`, after a toolchain's.
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// The lockdown of one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The app.
    pub app: AppName,
    /// The port the instance may bind, and nothing else.
    pub port: u16,
    /// The Linux user it runs as.
    pub user: String,
    /// Its cgroup, under [`CGROUP_ROOT`].
    pub cgroup: PathBuf,
    /// `memory.max`, in bytes, or none of its own.
    pub memory_max: Option<u64>,
    /// `cpu.max`, as the kernel reads it.
    pub cpu_max: String,
    /// The release: working directory, and readable and executable.
    pub release_dir: PathBuf,
    /// The app's data: the only place besides `/tmp` it can write.
    pub data_dir: PathBuf,
    /// The env file, read as root before the identity changes.
    pub env_file: PathBuf,
    /// The working directory: the release for an instance.
    pub workdir: PathBuf,
    /// Paths readable and executable besides the usual ones.
    pub readable: Vec<PathBuf>,
    /// `pids.max`.
    pub pids_max: u32,
    /// The program to execute, as an absolute path.
    pub program: PathBuf,
    /// Its arguments, as they are.
    pub args: Vec<String>,
    /// `PATH` for the program, with a toolchain's `bin` first.
    pub path: String,
}

impl Plan {
    /// The lockdown for `spec`.
    #[must_use]
    pub fn new(spec: &UnitSpec) -> Self {
        let app = spec.app.clone();
        let port = spec.port.get();
        let release_dir: PathBuf = [
            APPS_DIR,
            app.as_str(),
            "releases",
            &spec.release.to_string(),
        ]
        .iter()
        .collect();
        let (program, path) = match &spec.program {
            Program::Release(file) => (release_dir.join(file.as_str()), SYSTEM_PATH.to_owned()),
            Program::Toolchain(file) => {
                let toolchain = file.as_str().split('/').next().unwrap_or_default();
                (
                    PathBuf::from(TOOLCHAINS_DIR).join(file.as_str()),
                    format!("{TOOLCHAINS_DIR}/{toolchain}/bin:{SYSTEM_PATH}"),
                )
            }
        };
        let cpu_max = match spec.cpu {
            Some(cpu) => format!(
                "{} {CPU_PERIOD_US}",
                u64::from(cpu.percent()).saturating_mul(CPU_PERIOD_US / 100)
            ),
            None => format!("max {CPU_PERIOD_US}"),
        };
        Self {
            user: user_name(&app),
            cgroup: [CGROUP_ROOT, CGROUP_PARENT, &instance_name(&app, port)]
                .iter()
                .collect(),
            memory_max: spec.memory.map(rakitra_core::MemorySize::bytes),
            cpu_max,
            data_dir: [DATA_DIR, app.as_str()].iter().collect(),
            env_file: PathBuf::from(ENV_DIR).join(format!("{app}.env")),
            workdir: release_dir.clone(),
            readable: Vec::new(),
            pids_max: PIDS_MAX,
            release_dir,
            program,
            args: spec
                .args
                .as_slice()
                .iter()
                .map(|arg| arg.as_str().to_owned())
                .collect(),
            path,
            port,
            app,
        }
    }
}

impl Plan {
    /// The lockdown for the job `spec`: it runs as the app's user, in
    /// `rakitra/build-<app>`, and may write only `writable` and `/tmp`.
    /// It binds no port (`port` is 0, which also leaves `PORT` unset).
    #[must_use]
    pub fn job(spec: &JobSpec) -> Self {
        let workdir = PathBuf::from(&spec.workdir);
        let cpu_max = format!(
            "{} {CPU_PERIOD_US}",
            u64::from(spec.cpu_percent).saturating_mul(CPU_PERIOD_US / 100)
        );
        Self {
            user: user_name(&spec.app),
            cgroup: [CGROUP_ROOT, CGROUP_PARENT, &job_cgroup_name(&spec.app)]
                .iter()
                .collect(),
            memory_max: Some(spec.memory),
            cpu_max,
            release_dir: workdir.clone(),
            data_dir: PathBuf::from(&spec.writable),
            env_file: spec.env_file.as_ref().map_or_default(PathBuf::from),
            workdir,
            readable: spec.readable.iter().map(PathBuf::from).collect(),
            pids_max: spec.pids,
            program: PathBuf::from(&spec.program),
            args: spec.args.clone(),
            path: SYSTEM_PATH.to_owned(),
            port: 0,
            app: spec.app.clone(),
        }
    }
}

/// The Linux user of an app, as `rakitra-helper` makes it.
#[must_use]
pub fn user_name(app: &AppName) -> String {
    format!("rk-{app}")
}

/// The name an instance goes by in its spec file and its cgroup.
#[must_use]
pub fn instance_name(app: &AppName, port: u16) -> String {
    format!("{app}--{port}")
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    fn spec(program: &str, memory: &str, cpu: &str) -> UnitSpec {
        serde_json::from_str(&format!(
            r#"{{"app":"web","port":20001,"release":"{RELEASE}","program":{program},"args":["server.js","--x"],"memory":{memory},"cpu":{cpu}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn a_toolchain_program_gets_its_own_bin_first_in_path() {
        let plan = Plan::new(&spec(
            r#"{"toolchain":"node@22.0.0/bin/node"}"#,
            r#""256M""#,
            "null",
        ));

        assert_eq!(plan.user, "rk-web");
        assert_eq!(plan.port, 20001);
        assert_eq!(
            plan.program,
            PathBuf::from("/srv/rakitra/toolchains/node@22.0.0/bin/node")
        );
        assert_eq!(
            plan.path,
            "/srv/rakitra/toolchains/node@22.0.0/bin:/usr/local/bin:/usr/bin:/bin"
        );
        assert_eq!(plan.args, ["server.js", "--x"]);
        assert_eq!(plan.memory_max, Some(256 * 1024 * 1024));
        assert_eq!(plan.cpu_max, "max 100000");
        assert_eq!(
            plan.cgroup,
            PathBuf::from("/sys/fs/cgroup/rakitra/web--20001")
        );
        assert_eq!(plan.data_dir, PathBuf::from("/var/lib/rakitra-apps/web"));
        assert_eq!(plan.env_file, PathBuf::from("/etc/rakitra/env/web.env"));
        assert_eq!(
            plan.release_dir,
            PathBuf::from(format!("/srv/rakitra/apps/web/releases/{RELEASE}"))
        );
    }

    #[test]
    fn a_release_program_runs_from_the_release_with_the_system_path() {
        let plan = Plan::new(&spec(r#"{"release":"bin/server"}"#, "null", "null"));

        assert_eq!(
            plan.program,
            PathBuf::from(format!(
                "/srv/rakitra/apps/web/releases/{RELEASE}/bin/server"
            ))
        );
        assert_eq!(plan.path, "/usr/local/bin:/usr/bin:/bin");
        assert_eq!(plan.memory_max, None);
    }

    #[test]
    fn cpu_percent_becomes_a_quota_per_period() {
        for (percent, expected) in [
            (100, "100000 100000"),
            (50, "50000 100000"),
            (250, "250000 100000"),
        ] {
            let plan = Plan::new(&spec(
                r#"{"release":"a"}"#,
                "null",
                &format!("\"{percent}%\""),
            ));
            assert_eq!(plan.cpu_max, expected, "{percent}%");
        }
    }

    fn job() -> JobSpec {
        serde_json::from_str(
            r#"{"app":"web","program":"/srv/rakitra/toolchains/node@22.0.0/bin/npm","args":["ci"],"workdir":"/var/cache/rakitra-build/web/work","readable":["/srv/rakitra/apps/web/sources/x"],"writable":"/var/cache/rakitra-build/web","env":[["HOME","/var/cache/rakitra-build/web"]],"env_file":null,"memory":1073741824,"cpu_percent":300,"pids":512}"#,
        )
        .unwrap()
    }

    #[test]
    fn a_job_runs_in_its_own_cgroup_with_its_limits_and_no_port() {
        let plan = Plan::job(&job());

        assert_eq!(plan.user, "rk-web");
        assert_eq!(plan.port, 0);
        assert_eq!(
            plan.cgroup,
            PathBuf::from("/sys/fs/cgroup/rakitra/build-web")
        );
        assert_eq!(plan.memory_max, Some(1 << 30));
        assert_eq!(plan.cpu_max, "300000 100000");
        assert_eq!(plan.pids_max, 512);
        assert_eq!(plan.data_dir, PathBuf::from("/var/cache/rakitra-build/web"));
        assert_eq!(
            plan.workdir,
            PathBuf::from("/var/cache/rakitra-build/web/work")
        );
        assert_eq!(
            plan.readable,
            [PathBuf::from("/srv/rakitra/apps/web/sources/x")]
        );
        assert_eq!(plan.args, ["ci"]);
    }

    #[test]
    fn an_instance_keeps_the_default_pids_and_its_release_as_workdir() {
        let plan = Plan::new(&spec(r#"{"release":"bin/server"}"#, "null", "null"));

        assert_eq!(plan.pids_max, PIDS_MAX);
        assert_eq!(plan.workdir, plan.release_dir);
        assert!(plan.readable.is_empty(), "{:?}", plan.readable);
    }
}
