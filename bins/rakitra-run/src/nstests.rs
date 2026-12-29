//! Tests that need root: each re-runs itself as root of a fresh user and
//! mount namespace (`unshare -Urm`), where the system calls of the launcher
//! work without touching the real system.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use rakitra_ipc::helper::UnitSpec;
use rustix::mount::{MountFlags, mount};

use crate::Options;
use crate::passwd::Account;
use crate::plan::Plan;

const MARK: &str = "RAKITRA_RUN_NAMESPACE";

/// Runs `body` as root of a new namespace: in a child process when this is
/// the parent, directly when it is the child. The test fails when the
/// namespace cannot be made. `name` is the test's path, or its name when it
/// is in this module.
pub(crate) fn in_namespace(name: &str, body: impl FnOnce()) {
    if std::env::var_os(MARK).is_some() {
        body();
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let path = if name.contains("::") {
        name.to_owned()
    } else {
        format!("nstests::{name}")
    };
    let out = Command::new("unshare")
        .args(["-Urm", "--map-users=auto", "--map-groups=auto"])
        .arg(exe)
        .args([path.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env(MARK, "1")
        .output()
        .unwrap();
    // A path that names no test would pass without running anything.
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

const SPEC: &str = r#"{"app":"web","port":20001,"release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","program":{"release":"bin/server"},"args":[],"memory":null,"cpu":null}"#;
const JOB: &str = r#"{"app":"web","program":"/bin/cp","args":[],"workdir":"/tmp","readable":[],"writable":"/var/cache/x","env":[],"env_file":null,"memory":1,"cpu_percent":100,"pids":8}"#;

/// Writes `text` to `path` as root's own file, closed to group and others.
fn write_private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

fn plan() -> Plan {
    let spec: UnitSpec = serde_json::from_str(
        r#"{"app":"web","port":20001,"release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","program":{"release":"bin/server"},"args":[],"memory":null,"cpu":null}"#,
    )
    .unwrap();
    Plan::new(&spec)
}

pub(crate) fn tmpfs_on(path: &str) {
    fs::create_dir_all(path).unwrap();
    mount("tmpfs", path, "tmpfs", MountFlags::empty(), None).unwrap();
}

/// A private copy of the places the plan names, so nothing real is touched.
fn make_places(plan: &Plan) {
    tmpfs_on("/var/lib");
    tmpfs_on("/srv");
    fs::create_dir_all(&plan.data_dir).unwrap();
    fs::create_dir_all(&plan.release_dir).unwrap();
}

#[test]
fn root_is_given_up_and_cannot_be_had_back() {
    in_namespace("root_is_given_up_and_cannot_be_had_back", || {
        let account = Account {
            uid: 1001,
            gid: 1001,
            home: "/home/rk-web".to_owned(),
        };

        crate::identity::drop_privileges(&account).unwrap();

        for capability in rustix::thread::CapabilitySet::all().iter() {
            assert_ne!(
                rustix::thread::capability_is_in_bounding_set(capability),
                Ok(true),
                "{capability:?}"
            );
        }
        assert_eq!(rustix::process::getuid().as_raw(), 1001);
        assert_eq!(rustix::process::getgid().as_raw(), 1001);
        // Nothing is left to change the identity a second time.
        let error = crate::identity::drop_privileges(&account).unwrap_err();
        assert!(
            matches!(error, crate::identity::IdentityError::Call { .. }),
            "{error}"
        );
    });
}

#[test]
fn a_user_that_is_not_root_but_has_not_dropped_is_refused() {
    in_namespace(
        "a_user_that_is_not_root_but_has_not_dropped_is_refused",
        || {
            let error = crate::identity::drop_privileges(&Account {
                uid: 0,
                gid: 0,
                home: String::new(),
            })
            .unwrap_err();

            assert!(
                matches!(error, crate::identity::IdentityError::StillPrivileged(_)),
                "{error}"
            );
        },
    );
}

#[test]
fn the_mounts_get_as_far_as_the_devices_which_a_namespace_cannot_make() {
    in_namespace(
        "the_mounts_get_as_far_as_the_devices_which_a_namespace_cannot_make",
        || {
            let plan = plan();
            make_places(&plan);

            // A user namespace may not make device nodes: that is where
            // the launch stops, with the tmpfs of /dev already mounted.
            let error = crate::mounts::apply(&plan).unwrap_err();

            assert!(error.to_string().starts_with("making /dev/null"), "{error}");
            assert!(fs::write("/tmp/f", "x").is_ok());
        },
    );
}

#[test]
fn the_steps_of_the_mounts_each_do_what_they_say() {
    in_namespace("the_steps_of_the_mounts_each_do_what_they_say", || {
        let plan = plan();
        make_places(&plan);

        crate::mounts::enter_namespace().unwrap();
        crate::mounts::bind_writable(&plan).unwrap();
        // The host's own mounts are not for a user namespace to walk: the
        // table holds only the ones this test made.
        let table = format!(
            "1 0 0:1 / /srv rw - tmpfs tmpfs rw\n2 1 0:1 / {} rw - tmpfs tmpfs rw\n3 1 0:1 / /tmp rw - tmpfs tmpfs rw\n",
            plan.data_dir.display()
        );
        crate::mounts::seal_table(&plan, &table).unwrap();
        // Hidden under the private `/dev`, as `/dev/pts` is: not an error.
        crate::mounts::seal_table(&plan, "1 0 0:1 / /dev/nowhere rw - devpts devpts rw\n").unwrap();
        let error = crate::mounts::seal_table(&plan, "1 0 0:1 / /nowhere rw - tmpfs tmpfs rw\n")
            .unwrap_err();
        assert!(
            error.to_string().starts_with("looking at the mount"),
            "{error}"
        );
        let error = crate::mounts::seal_table(&plan, "garbage").unwrap_err();
        assert!(
            matches!(error, crate::mounts::MountError::MountInfo),
            "{error}"
        );

        assert!(fs::write(plan.data_dir.join("f"), "x").is_ok());
        assert!(fs::write("/tmp/f", "x").is_ok());
        assert!(fs::write(plan.release_dir.join("f"), "x").is_err());
    });
}

#[test]
fn the_proc_sys_tree_is_bound_or_the_refusal_names_it() {
    in_namespace("the_proc_sys_tree_is_bound_or_the_refusal_names_it", || {
        crate::mounts::enter_namespace().unwrap();

        // A user namespace may refuse this bind on some kernels; root of
        // the real system does not.
        match crate::mounts::bind_proc_sys() {
            Ok(()) => {}
            Err(error) => assert!(
                error.to_string().starts_with("binding /proc/sys"),
                "{error}"
            ),
        }
    });
}

#[test]
fn a_data_directory_that_is_not_there_cannot_be_bound() {
    in_namespace("a_data_directory_that_is_not_there_cannot_be_bound", || {
        let error = crate::mounts::bind_writable(&plan()).unwrap_err();

        assert!(error.to_string().starts_with("binding"), "{error}");
    });
}

#[test]
fn a_mount_is_made_read_only_with_its_flags_kept() {
    in_namespace("a_mount_is_made_read_only_with_its_flags_kept", || {
        tmpfs_on("/srv");
        fs::write("/srv/f", "x").unwrap();

        crate::mounts::make_read_only(Path::new("/srv")).unwrap();

        assert!(fs::write("/srv/g", "x").is_err());
        assert_eq!(fs::read_to_string("/srv/f").unwrap(), "x");
        let error = crate::mounts::make_read_only(Path::new("/srv/nowhere")).unwrap_err();
        assert!(
            error.to_string().starts_with("looking at the mount"),
            "{error}"
        );
        let error = crate::mounts::tmpfs(Path::new("/srv/nowhere"), "mode=755").unwrap_err();
        assert!(error.to_string().starts_with("mounting a tmpfs"), "{error}");
    });
}

#[test]
fn a_missing_data_directory_stops_the_mounts() {
    in_namespace("a_missing_data_directory_stops_the_mounts", || {
        let error = crate::mounts::apply(&plan()).unwrap_err();

        assert!(
            matches!(error, crate::mounts::MountError::Call { .. }),
            "{error}"
        );
    });
}

#[test]
fn landlock_is_enforced_with_the_rules_of_the_plan() {
    in_namespace("landlock_is_enforced_with_the_rules_of_the_plan", || {
        let plan = plan();
        make_places(&plan);
        let prepared = crate::confine::prepare(&crate::confine::rules(&plan), plan.port).unwrap();

        let missing = prepared.enforce(true).unwrap();

        assert!(missing.is_empty(), "{missing:?}");
        assert!(fs::write(plan.data_dir.join("f"), "x").is_ok());
        assert!(fs::write("/srv/other", "x").is_err());
        assert!(fs::read_dir("/root").is_err());
    });
}

#[test]
fn landlock_with_no_degradation_allowed_is_enforced_on_this_kernel() {
    in_namespace(
        "landlock_with_no_degradation_allowed_is_enforced_on_this_kernel",
        || {
            let plan = plan();
            make_places(&plan);
            let prepared =
                crate::confine::prepare(&crate::confine::rules(&plan), plan.port).unwrap();

            assert_eq!(
                prepared.enforce(false).unwrap(),
                Vec::<std::string::String>::new()
            );
        },
    );
}

#[test]
fn the_seccomp_filters_are_installed_on_the_thread() {
    in_namespace("the_seccomp_filters_are_installed_on_the_thread", || {
        crate::filter::install().unwrap();

        let status = fs::read_to_string("/proc/thread-self/status").unwrap();
        assert!(status.contains("Seccomp:\t2"), "{status}");
    });
}

#[test]
fn an_app_can_still_start_a_thread_under_the_filters() {
    in_namespace("an_app_can_still_start_a_thread_under_the_filters", || {
        crate::filter::install().unwrap();

        // The C library tries `clone3` first and falls back to `clone` on
        // `ENOSYS`; a filter that kills on `clone3` would end the app here.
        let value = std::thread::spawn(|| 7).join().unwrap();

        assert_eq!(value, 7);
    });
}

#[test]
fn a_call_a_runtime_probes_for_answers_enosys_instead_of_killing() {
    in_namespace(
        "a_call_a_runtime_probes_for_answers_enosys_instead_of_killing",
        || {
            crate::filter::install().unwrap();

            let answer = rustix::process::pidfd_open(
                rustix::process::getpid(),
                rustix::process::PidfdFlags::empty(),
            );

            assert_eq!(answer.unwrap_err(), rustix::io::Errno::NOSYS);
        },
    );
}

/// A passwd file with the app's user, over `/etc/passwd`.
fn passwd_with_the_app() {
    tmpfs_on("/etc");
    fs::write(
        "/etc/passwd",
        "root:x:0:0:root:/root:/bin/sh\nrk-web:x:1001:1001::/home/rk-web:/sbin/nologin\n",
    )
    .unwrap();
}

fn run_args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn checking_a_spec_and_a_job_accepts_them_and_launches_nothing() {
    in_namespace(
        "checking_a_spec_and_a_job_accepts_them_and_launches_nothing",
        || {
            passwd_with_the_app();
            let dir = tempfile::tempdir().unwrap();
            let spec = dir.path().join("web--20001.json");
            write_private(&spec, SPEC);
            let job = dir.path().join("build-web.json");
            write_private(&job, JOB);

            let spec_code = crate::main_with_args(run_args(&["--check", spec.to_str().unwrap()]));
            let job_code =
                crate::main_with_args(run_args(&["--check", "--job", job.to_str().unwrap()]));

            assert_eq!(spec_code, std::process::ExitCode::SUCCESS);
            assert_eq!(job_code, std::process::ExitCode::SUCCESS);
        },
    );
}

#[test]
fn an_app_user_that_is_not_in_the_passwd_file_is_refused() {
    in_namespace(
        "an_app_user_that_is_not_in_the_passwd_file_is_refused",
        || {
            let dir = tempfile::tempdir().unwrap();
            let spec = dir.path().join("web--20001.json");
            write_private(&spec, SPEC);
            tmpfs_on("/etc");
            fs::write("/etc/passwd", "root:x:0:0:root:/root:/bin/sh\n").unwrap();

            let error = crate::run(&Options {
                spec,
                allow_degraded: false,
                check: true,
                kind: crate::Kind::Instance,
            })
            .unwrap_err();

            assert!(matches!(error, crate::RunError::Account(_)), "{error}");
        },
    );
}

#[test]
fn a_podman_spec_and_each_kind_without_its_user_are_checked() {
    in_namespace(
        "a_podman_spec_and_each_kind_without_its_user_are_checked",
        || {
            let dir = tempfile::tempdir().unwrap();
            let jobs = tempfile::tempdir().unwrap();
            let podman = dir.path().join("build-web.json");
            write_private(
                &podman,
                r#"{"app":"web","cgroup":"task","memory":null,"cpu_percent":null,"pids":64,"home":"/h","env_file":false,"start":[],"stop":[]}"#,
            );
            let job = jobs.path().join("build-web.json");
            write_private(&job, JOB);
            let check = |spec: &Path, kind| {
                crate::run(&Options {
                    spec: spec.to_path_buf(),
                    allow_degraded: false,
                    check: true,
                    kind,
                })
            };
            let kind = crate::Kind::Podman { stop: false };

            passwd_with_the_app();
            check(&podman, kind).unwrap();
            fs::write("/etc/passwd", "root:x:0:0:root:/root:/bin/sh\n").unwrap();
            for (spec, kind) in [(&podman, kind), (&job, crate::Kind::Job)] {
                let error = check(spec, kind).unwrap_err();
                assert!(matches!(error, crate::RunError::Account(_)), "{error}");
            }
            let missing = dir.path().join("none.json");
            let error = check(&missing, kind).unwrap_err();
            assert!(matches!(error, crate::RunError::Spec(_)), "{error}");
        },
    );
}

#[test]
fn a_launch_stops_at_the_first_step_that_fails() {
    in_namespace("a_launch_stops_at_the_first_step_that_fails", || {
        passwd_with_the_app();
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join("web--20001.json");
        write_private(&spec, SPEC);
        fs::create_dir_all("/etc/rakitra/env").unwrap();
        fs::write("/etc/rakitra/env/web.env", "A=\"b\"\n").unwrap();
        fs::set_permissions(
            "/etc/rakitra/env/web.env",
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();

        // The cgroup tree is not writable in a namespace: the launch stops
        // there, before anything else is changed.
        let error = crate::run(&Options {
            spec,
            allow_degraded: false,
            check: false,
            kind: crate::Kind::Instance,
        })
        .unwrap_err();

        assert!(matches!(error, crate::RunError::Cgroup(_)), "{error}");
    });
}

#[test]
fn a_job_launch_reads_its_variables_and_env_file_and_stops_at_the_cgroup() {
    in_namespace(
        "a_job_launch_reads_its_variables_and_env_file_and_stops_at_the_cgroup",
        || {
            passwd_with_the_app();
            fs::create_dir_all("/etc/rakitra/env").unwrap();
            write_private(Path::new("/etc/rakitra/env/web.env"), "TOKEN=\"x\"\n");
            let dir = tempfile::tempdir().unwrap();
            let job = dir.path().join("build-web.json");
            write_private(
                &job,
                r#"{"app":"web","program":"/bin/cp","args":[],"workdir":"/tmp","readable":[],"writable":"/var/cache/x","env":[["PATH","/bin"]],"env_file":"/etc/rakitra/env/web.env","memory":1,"cpu_percent":100,"pids":8}"#,
            );

            let error = crate::run(&Options {
                spec: job,
                allow_degraded: false,
                check: false,
                kind: crate::Kind::Job,
            })
            .unwrap_err();

            assert!(matches!(error, crate::RunError::Cgroup(_)), "{error}");
        },
    );
}

#[test]
fn an_env_file_that_is_refused_stops_the_launch_before_the_cgroup() {
    in_namespace(
        "an_env_file_that_is_refused_stops_the_launch_before_the_cgroup",
        || {
            passwd_with_the_app();
            fs::create_dir_all("/etc/rakitra/env").unwrap();
            let dir = tempfile::tempdir().unwrap();
            let spec = dir.path().join("web--20001.json");
            write_private(&spec, SPEC);

            let error = crate::run(&Options {
                spec,
                allow_degraded: false,
                check: false,
                kind: crate::Kind::Instance,
            })
            .unwrap_err();

            assert!(matches!(error, crate::RunError::Env(_)), "{error}");
        },
    );
}

#[test]
fn an_env_file_open_to_others_or_too_large_is_refused() {
    in_namespace("an_env_file_open_to_others_or_too_large_is_refused", || {
        let dir = tempfile::tempdir().unwrap();
        let open = dir.path().join("open.env");
        fs::write(&open, "A=\"b\"\n").unwrap();
        fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let big = dir.path().join("big.env");
        write_private(&big, &"A=\"b\"\n".repeat(400_000));
        let good = dir.path().join("good.env");
        write_private(&good, "A=\"b\"\n");

        let open = crate::envfile::load(&open).unwrap_err().to_string();
        let big = crate::envfile::load(&big).unwrap_err().to_string();

        assert!(open.contains("open to group or others"), "{open}");
        assert!(big.contains("too large"), "{big}");
        assert_eq!(crate::envfile::load(&good).unwrap().len(), 1);
    });
}

#[test]
fn a_spec_that_group_or_others_can_write_is_refused_and_one_of_root_is_accepted() {
    in_namespace(
        "a_spec_that_group_or_others_can_write_is_refused_and_one_of_root_is_accepted",
        || {
            let dir = tempfile::tempdir().unwrap();
            let spec = dir.path().join("web--20001.json");
            write_private(&spec, SPEC);
            assert_eq!(crate::spec::load(&spec).unwrap().port.get(), 20001);
            fs::set_permissions(&spec, std::os::unix::fs::PermissionsExt::from_mode(0o664))
                .unwrap();

            let error = crate::spec::load(&spec).unwrap_err().to_string();

            assert!(error.contains("writable by group or others"), "{error}");
        },
    );
}

#[test]
fn the_check_after_dropping_refuses_the_wrong_user_and_a_root_that_can_come_back() {
    in_namespace(
        "the_check_after_dropping_refuses_the_wrong_user_and_a_root_that_can_come_back",
        || {
            let wrong = crate::identity::verify(rustix::process::Uid::from_raw(5)).unwrap_err();
            let root = crate::identity::verify(rustix::process::Uid::ROOT).unwrap_err();

            assert!(
                wrong.to_string().contains("the UID is not the app's"),
                "{wrong}"
            );
            assert!(root.to_string().contains("root can be had back"), "{root}");
        },
    );
}

#[test]
fn a_tree_the_system_does_not_have_is_not_bound() {
    in_namespace("a_tree_the_system_does_not_have_is_not_bound", || {
        crate::mounts::enter_namespace().unwrap();

        assert!(crate::mounts::bind_tree("/nonexistent/tree").is_ok());
    });
}

#[test]
fn a_job_without_an_env_file_launches_without_reading_one() {
    in_namespace(
        "a_job_without_an_env_file_launches_without_reading_one",
        || {
            passwd_with_the_app();
            let dir = tempfile::tempdir().unwrap();
            let job = dir.path().join("build-web.json");
            write_private(&job, JOB);

            let error = crate::run(&Options {
                spec: job,
                allow_degraded: false,
                check: false,
                kind: crate::Kind::Job,
            })
            .unwrap_err();

            assert!(matches!(error, crate::RunError::Cgroup(_)), "{error}");
        },
    );
}

#[test]
fn the_mount_namespace_is_a_new_one_and_a_tree_is_a_mount_of_its_own() {
    in_namespace(
        "the_mount_namespace_is_a_new_one_and_a_tree_is_a_mount_of_its_own",
        || {
            let before = fs::read_link("/proc/thread-self/ns/mnt").unwrap();
            crate::mounts::enter_namespace().unwrap();
            assert_ne!(fs::read_link("/proc/thread-self/ns/mnt").unwrap(), before);

            tmpfs_on("/srv");
            fs::create_dir("/srv/tree").unwrap();
            let listed = |point: &str| {
                fs::read_to_string("/proc/thread-self/mountinfo")
                    .unwrap()
                    .lines()
                    .any(|line| line.split(' ').nth(4) == Some(point))
            };
            assert!(!listed("/srv/tree"));
            crate::mounts::bind_tree("/srv/tree").unwrap();
            assert!(listed("/srv/tree"));
            crate::mounts::bind_tree("/srv/absent").unwrap();
            assert!(!listed("/srv/absent"));

            if crate::mounts::bind_proc_sys().is_ok() {
                assert!(listed("/proc/sys"));
            }
        },
    );
}

#[test]
fn sealing_makes_the_release_read_only_or_names_the_mount_it_could_not() {
    in_namespace(
        "sealing_makes_the_release_read_only_or_names_the_mount_it_could_not",
        || {
            let plan = plan();
            make_places(&plan);
            crate::mounts::enter_namespace().unwrap();
            crate::mounts::bind_writable(&plan).unwrap();

            match crate::mounts::seal(&plan) {
                Ok(()) => assert!(fs::write(plan.release_dir.join("f"), "x").is_err()),
                Err(error) => assert!(
                    matches!(error, crate::mounts::MountError::Call { .. }),
                    "{error}"
                ),
            }
        },
    );
}

#[test]
fn a_podman_user_keeps_only_what_maps_its_containers_users() {
    in_namespace(
        "a_podman_user_keeps_only_what_maps_its_containers_users",
        || {
            use rustix::thread::CapabilitySet;
            let account = Account {
                uid: 1001,
                gid: 1001,
                home: "/home/rk-web".to_owned(),
            };

            crate::identity::drop_to_podman_user(&account).unwrap();

            for capability in CapabilitySet::all().iter() {
                if rustix::thread::capability_is_in_bounding_set(capability) == Ok(true) {
                    assert!(
                        [
                            CapabilitySet::SETUID,
                            CapabilitySet::SETGID,
                            CapabilitySet::SYS_ADMIN,
                            CapabilitySet::DAC_OVERRIDE,
                        ]
                        .contains(&capability),
                        "{capability:?}"
                    );
                }
            }
            assert_eq!(rustix::process::getuid().as_raw(), 1001);
            assert!(!rustix::thread::no_new_privs().unwrap());
            let error = crate::identity::drop_to_podman_user(&account).unwrap_err();
            assert!(
                matches!(error, crate::identity::IdentityError::Call { .. }),
                "{error}"
            );
        },
    );
}

#[test]
fn checking_a_podman_spec_accepts_it_and_runs_nothing() {
    in_namespace("checking_a_podman_spec_accepts_it_and_runs_nothing", || {
        passwd_with_the_app();
        let text = r#"{"app":"web","cgroup":"task","memory":null,"cpu_percent":null,"pids":64,"home":"/h","env_file":false,"start":[],"stop":[]}"#;
        let spec: rakitra_ipc::helper::PodmanSpec = serde_json::from_str(text).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join(format!("{}.json", spec.cgroup.name(&spec.app)));
        write_private(&path, text);

        let code =
            crate::main_with_args(run_args(&["--check", "--podman", path.to_str().unwrap()]));

        assert_eq!(code, std::process::ExitCode::SUCCESS);
    });
}
