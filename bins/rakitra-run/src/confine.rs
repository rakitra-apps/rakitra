//! Landlock: which files the app may touch and which TCP port it may bind
//! (ADR 0039). This is what `ProtectSystem=`, `ProtectHome=`, and
//! `SocketBindAllow=`/`SocketBindDeny=` do for a systemd unit.
//!
//! The rules come from the plan alone ([`rules`]); [`prepare`] opens their
//! paths while the process is still root, and [`Prepared::enforce`] applies
//! the ruleset once the identity has changed.

use std::path::{Path, PathBuf};

use landlock::{
    ABI, Access, AccessFs, AccessNet, LandlockStatus, NetPort, PathBeneath, PathFd, Ruleset,
    RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetError, RulesetStatus, make_bitflags,
};

use crate::plan::{Plan, TOOLCHAINS_DIR};

/// The Landlock ABI the rules are written for: file rights up to
/// truncation (3) and TCP bind (4). A kernel with less is *degraded*.
pub const WANTED_ABI: ABI = ABI::V4;

/// What the app may do with a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    /// Read, and for a directory list it.
    Read,
    /// Read and execute.
    ReadExec,
    /// Read, write, create, and remove.
    ReadWrite,
}

/// One path and what the app may do beneath it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The file or directory.
    pub path: PathBuf,
    /// What is allowed.
    pub right: Right,
    /// Whether the rule is skipped when the path does not exist, as for
    /// `/lib64` on a system without it. The release and data paths are
    /// always required.
    pub optional: bool,
}

/// The system directories whose programs and libraries the app runs.
const SYSTEM_EXEC: [&str; 5] = ["/usr", "/lib", "/lib64", "/bin", "/sbin"];

/// Files and directories of `/etc` the C library and TLS clients read.
const ETC_READ: [&str; 14] = [
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/host.conf",
    "/etc/nsswitch.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/etc/localtime",
    "/etc/passwd",
    "/etc/group",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
];

/// Where runtimes look at the machine they run on.
const INFO_READ: [&str; 8] = [
    "/proc/self",
    "/proc/meminfo",
    "/proc/cpuinfo",
    "/proc/stat",
    "/proc/loadavg",
    "/proc/sys/vm",
    "/sys/fs/cgroup",
    "/sys/devices/system/cpu",
];

/// The rules for `plan`.
#[must_use]
pub fn rules(plan: &Plan) -> Vec<Rule> {
    let rule = |path: &str, right, optional| Rule {
        path: PathBuf::from(path),
        right,
        optional,
    };
    let mut rules: Vec<Rule> = SYSTEM_EXEC
        .iter()
        .map(|path| rule(path, Right::ReadExec, true))
        .collect();
    rules.extend(
        ["/etc/ld-musl-x86_64.path", "/etc/ld-musl-aarch64.path"]
            .iter()
            .map(|path| rule(path, Right::Read, true)),
    );
    rules.extend(ETC_READ.iter().map(|path| rule(path, Right::Read, true)));
    rules.extend(INFO_READ.iter().map(|path| rule(path, Right::Read, true)));
    rules.extend(
        crate::mounts::DEVICES
            .iter()
            .map(|(name, _, _)| rule(&format!("/dev/{name}"), Right::ReadWrite, false)),
    );
    if let Some(toolchain) = plan
        .program
        .strip_prefix(TOOLCHAINS_DIR)
        .ok()
        .and_then(|rest| rest.components().next())
    {
        rules.push(Rule {
            path: Path::new(TOOLCHAINS_DIR).join(toolchain),
            right: Right::ReadExec,
            optional: false,
        });
    }
    rules.extend(plan.readable.iter().map(|path| Rule {
        path: path.clone(),
        right: Right::ReadExec,
        optional: false,
    }));
    rules.push(Rule {
        path: plan.release_dir.clone(),
        right: Right::ReadExec,
        optional: false,
    });
    rules.push(Rule {
        path: plan.data_dir.clone(),
        right: Right::ReadWrite,
        optional: false,
    });
    rules.push(rule("/tmp", Right::ReadWrite, false));
    rules
}

/// Why the ruleset was not made or applied.
#[derive(Debug, thiserror::Error)]
pub enum ConfineError {
    /// Landlock refused a step.
    #[error("landlock: {0}")]
    Ruleset(#[from] RulesetError),
    /// A required path cannot be opened.
    #[error("opening {path} for landlock: {source}")]
    Path {
        /// The path.
        path: String,
        /// What the system said.
        source: landlock::PathFdError,
    },
    /// The kernel cannot enforce all the rules, and degraded was not allowed.
    #[error("the kernel cannot enforce every rule ({0}); pass --allow-degraded to run anyway")]
    Degraded(String),
}

/// A ruleset made and filled, not yet enforced.
pub struct Prepared {
    ruleset: RulesetCreated,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared").finish_non_exhaustive()
    }
}

/// Opens every path of `rules` and fills a ruleset that also allows
/// binding `port` and no other TCP port.
///
/// # Errors
///
/// A [`ConfineError`] when Landlock fails, or a required path cannot be
/// opened. An optional path that does not exist is skipped.
pub fn prepare(rules: &[Rule], port: u16) -> Result<Prepared, ConfineError> {
    let files = AccessFs::from_all(WANTED_ABI);
    let mut ruleset = Ruleset::default()
        .handle_access(files)?
        .handle_access(AccessNet::BindTcp)?
        .create()?;
    for rule in rules {
        let fd = match PathFd::new(&rule.path) {
            Ok(fd) => fd,
            Err(landlock::PathFdError::OpenCall { source, .. })
                if rule.optional && source.kind() == std::io::ErrorKind::NotFound =>
            {
                continue;
            }
            Err(source) => {
                return Err(ConfineError::Path {
                    path: rule.path.display().to_string(),
                    source,
                });
            }
        };
        let access = match rule.right {
            Right::Read => make_bitflags!(AccessFs::{ReadFile | ReadDir}),
            // `from_read` is execute, read file, and read directory.
            Right::ReadExec => AccessFs::from_read(WANTED_ABI),
            Right::ReadWrite => files,
        };
        // Rights that only make sense for a directory are not asked of a
        // file: Landlock would drop them and report a partial enforcement,
        // which the fail-closed default then refuses.
        let access = if is_directory(&rule.path) {
            access
        } else {
            access & AccessFs::from_file(WANTED_ABI)
        };
        ruleset = ruleset.add_rule(PathBeneath::new(fd, access))?;
    }
    ruleset = ruleset.add_rule(NetPort::new(port, AccessNet::BindTcp))?;
    Ok(Prepared { ruleset })
}

/// Whether `path` is a directory, following symlinks as Landlock does.
fn is_directory(path: &Path) -> bool {
    path.metadata().is_ok_and(|meta| meta.is_dir())
}

/// What a kernel's Landlock status means for the rules, if less than all of
/// them can be enforced: a line for the log, or `None` when all can.
#[must_use]
pub fn shortfall(status: LandlockStatus) -> Option<String> {
    match status {
        LandlockStatus::NotEnabled => Some("landlock is not enabled in this kernel".to_owned()),
        LandlockStatus::NotImplemented => Some("landlock is not built into this kernel".to_owned()),
        LandlockStatus::Available { effective_abi, .. } if effective_abi < WANTED_ABI => Some(
            format!("landlock ABI {effective_abi:?} is older than the {WANTED_ABI:?} wanted"),
        ),
        LandlockStatus::Available { .. } => None,
    }
}

impl Prepared {
    /// Applies the ruleset to the calling thread, and so to the app that
    /// replaces it. Returns the lines to log about what is missing: none
    /// when everything is enforced.
    ///
    /// # Errors
    ///
    /// [`ConfineError::Degraded`] when the kernel enforces less than the
    /// rules ask and `allow_degraded` is off; any other [`ConfineError`]
    /// when Landlock fails.
    pub fn enforce(self, allow_degraded: bool) -> Result<Vec<String>, ConfineError> {
        let status = self.ruleset.restrict_self()?;
        assess(
            status.ruleset == RulesetStatus::FullyEnforced,
            status.landlock,
            status.no_new_privs,
            allow_degraded,
        )
    }
}

/// What a restriction's outcome lacks, as lines for the log; an error when
/// something is lacking and `allow_degraded` is off.
fn assess(
    fully_enforced: bool,
    landlock: LandlockStatus,
    no_new_privs: bool,
    allow_degraded: bool,
) -> Result<Vec<String>, ConfineError> {
    let mut missing = Vec::new();
    if !fully_enforced {
        missing.push(
            shortfall(landlock)
                .unwrap_or_else(|| "some landlock rules were not enforced".to_owned()),
        );
    }
    if !no_new_privs {
        missing.push("no_new_privs was not set by landlock".to_owned());
    }
    if missing.is_empty() || allow_degraded {
        Ok(missing)
    } else {
        Err(ConfineError::Degraded(missing.join("; ")))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_ipc::helper::UnitSpec;

    use super::*;

    fn plan(program: &str) -> Plan {
        let spec: UnitSpec = serde_json::from_str(&format!(
            r#"{{"app":"web","port":20001,"release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","program":{program},"args":[],"memory":null,"cpu":null}}"#
        ))
        .unwrap();
        Plan::new(&spec)
    }

    fn find<'a>(rules: &'a [Rule], path: &str) -> Option<&'a Rule> {
        rules.iter().find(|rule| rule.path == Path::new(path))
    }

    #[test]
    fn the_app_writes_only_to_its_data_and_tmp_and_the_devices() {
        let rules = rules(&plan(r#"{"release":"bin/server"}"#));

        let mut writable: Vec<_> = rules
            .iter()
            .filter(|rule| rule.right == Right::ReadWrite)
            .map(|rule| rule.path.display().to_string())
            .collect();
        writable.sort();

        assert_eq!(
            writable,
            [
                "/dev/full",
                "/dev/null",
                "/dev/random",
                "/dev/urandom",
                "/dev/zero",
                "/tmp",
                "/var/lib/rakitra-apps/web",
            ]
        );
    }

    #[test]
    fn the_release_runs_and_is_required_while_system_paths_are_optional() {
        let plan = plan(r#"{"release":"bin/server"}"#);
        let rules = rules(&plan);

        let release = find(&rules, plan.release_dir.to_str().unwrap()).unwrap();
        assert_eq!((release.right, release.optional), (Right::ReadExec, false));
        let lib64 = find(&rules, "/lib64").unwrap();
        assert_eq!((lib64.right, lib64.optional), (Right::ReadExec, true));
        assert_eq!(find(&rules, "/etc/resolv.conf").unwrap().right, Right::Read);
        assert!(find(&rules, "/etc/shadow").is_none());
        assert!(find(&rules, "/srv/rakitra/apps").is_none());
        assert!(find(&rules, "/home").is_none());
    }

    #[test]
    fn a_toolchain_program_gets_its_toolchain_directory_only() {
        let rules = rules(&plan(r#"{"toolchain":"node@22.0.0/bin/node"}"#));

        let toolchain = find(&rules, "/srv/rakitra/toolchains/node@22.0.0").unwrap();
        assert_eq!(
            (toolchain.right, toolchain.optional),
            (Right::ReadExec, false)
        );
        assert!(find(&rules, "/srv/rakitra/toolchains").is_none());
    }

    #[test]
    fn a_release_program_has_no_toolchain_rule() {
        let rules = rules(&plan(r#"{"release":"bin/server"}"#));

        assert!(
            !rules
                .iter()
                .any(|rule| rule.path.starts_with(TOOLCHAINS_DIR))
        );
    }

    #[test]
    fn a_kernel_older_than_wanted_is_a_shortfall() {
        let available = |abi| LandlockStatus::Available {
            effective_abi: abi,
            kernel_abi: None,
        };

        assert!(
            shortfall(LandlockStatus::NotEnabled)
                .unwrap()
                .contains("not enabled")
        );
        assert!(
            shortfall(LandlockStatus::NotImplemented)
                .unwrap()
                .contains("not built")
        );
        assert!(shortfall(available(ABI::V1)).unwrap().contains("V1"));
        assert!(shortfall(available(ABI::V3)).unwrap().contains("V3"));
        assert_eq!(shortfall(available(ABI::V4)), None);
        assert_eq!(shortfall(available(ABI::V6)), None);
    }

    #[test]
    fn a_required_path_that_is_missing_stops_the_ruleset() {
        let rules = [Rule {
            path: PathBuf::from("/nonexistent/rakitra-test"),
            right: Right::Read,
            optional: false,
        }];

        // Where the kernel has no landlock the ruleset itself fails first;
        // either way no ruleset comes out.
        assert!(prepare(&rules, 20001).is_err());
    }

    fn available() -> LandlockStatus {
        LandlockStatus::Available {
            effective_abi: WANTED_ABI,
            kernel_abi: None,
        }
    }

    #[test]
    fn a_fully_enforced_ruleset_lacks_nothing() {
        let missing = assess(true, available(), true, false).unwrap();

        assert_eq!(missing, Vec::<std::string::String>::new());
    }

    #[test]
    fn a_partial_ruleset_or_a_missing_no_new_privs_is_refused_unless_degraded_is_allowed() {
        for (fully, no_new_privs, line) in [
            (false, true, "some landlock rules were not enforced"),
            (true, false, "no_new_privs was not set by landlock"),
        ] {
            let refused = assess(fully, available(), no_new_privs, false).unwrap_err();
            assert!(
                matches!(&refused, ConfineError::Degraded(what) if what.contains(line)),
                "{refused}"
            );

            let allowed = assess(fully, available(), no_new_privs, true).unwrap();
            assert_eq!(allowed, [line]);
        }
    }

    #[test]
    fn what_the_kernel_lacks_is_named_and_both_shortfalls_are_joined() {
        let error = assess(false, LandlockStatus::NotEnabled, false, false).unwrap_err();

        assert!(
            matches!(&error, ConfineError::Degraded(what)
                if what == "landlock is not enabled in this kernel; no_new_privs was not set by landlock"),
            "{error}"
        );
    }

    #[test]
    fn a_missing_required_path_is_named_and_a_missing_optional_one_is_skipped() {
        let required = [Rule {
            path: PathBuf::from("/nonexistent/rakitra-release"),
            right: Right::ReadExec,
            optional: false,
        }];
        let optional = [Rule {
            optional: true,
            ..required[0].clone()
        }];

        let error = prepare(&required, 20001).unwrap_err();

        assert!(
            matches!(&error, ConfineError::Path { path, .. } if path == "/nonexistent/rakitra-release"),
            "{error}"
        );
        assert!(prepare(&optional, 20001).is_ok());
        assert!(format!("{:?}", prepare(&optional, 20001).unwrap()).contains("Prepared"));
    }

    #[test]
    fn a_directory_is_told_from_a_file_and_from_nothing() {
        assert!(is_directory(Path::new("/")));
        assert!(!is_directory(Path::new("/proc/self/stat")));
        assert!(!is_directory(Path::new("/nonexistent")));
    }

    #[test]
    fn an_optional_path_that_cannot_be_opened_for_another_reason_is_still_an_error() {
        // A file is not a directory: ENOTDIR, not ENOENT.
        let rules = [Rule {
            path: PathBuf::from("/proc/self/stat/none"),
            right: Right::Read,
            optional: true,
        }];

        let error = prepare(&rules, 20001).unwrap_err();

        assert!(matches!(error, ConfineError::Path { .. }), "{error}");
    }
}
