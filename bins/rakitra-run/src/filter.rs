//! The seccomp filter: which system calls the app may make (ADR 0039). It
//! is the counterpart of `SystemCallFilter=@system-service`,
//! `SystemCallArchitectures=native`, `RestrictNamespaces=yes`, and
//! `LockPersonality=yes` in a systemd unit.
//!
//! An allowlist: a call that is not in it kills the process, as in systemd.
//! What is left out is what an app has no use for and an attacker does:
//! `ptrace`, `mount`, `bpf`, `unshare`, `setns`, the module, reboot, swap,
//! clock, and raw I/O calls, `personality`, `io_uring`, and the like.

use std::collections::BTreeMap;

use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

/// `fchmodat2`, which has this number on every architecture; `libc` does
/// not name it on aarch64.
const SYS_FCHMODAT2: libc::c_long = 452;

/// The calls every architecture has.
const COMMON: &[libc::c_long] = &[
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_pwrite64,
    libc::SYS_preadv,
    libc::SYS_pwritev,
    libc::SYS_preadv2,
    libc::SYS_pwritev2,
    libc::SYS_openat,
    libc::SYS_openat2,
    libc::SYS_close,
    libc::SYS_close_range,
    libc::SYS_lseek,
    libc::SYS_dup,
    libc::SYS_dup3,
    libc::SYS_pipe2,
    libc::SYS_fcntl,
    libc::SYS_ioctl,
    libc::SYS_flock,
    libc::SYS_fsync,
    libc::SYS_fdatasync,
    libc::SYS_sync_file_range,
    libc::SYS_sync,
    libc::SYS_syncfs,
    libc::SYS_ftruncate,
    libc::SYS_truncate,
    libc::SYS_fallocate,
    libc::SYS_readahead,
    libc::SYS_sendfile,
    libc::SYS_splice,
    libc::SYS_tee,
    libc::SYS_copy_file_range,
    libc::SYS_vmsplice,
    libc::SYS_fadvise64,
    libc::SYS_newfstatat,
    libc::SYS_fstat,
    libc::SYS_statx,
    libc::SYS_statfs,
    libc::SYS_fstatfs,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_readlinkat,
    libc::SYS_getcwd,
    libc::SYS_chdir,
    libc::SYS_fchdir,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_mkdirat,
    libc::SYS_unlinkat,
    libc::SYS_linkat,
    libc::SYS_symlinkat,
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    SYS_FCHMODAT2,
    libc::SYS_fchown,
    libc::SYS_fchownat,
    libc::SYS_umask,
    libc::SYS_getdents64,
    libc::SYS_utimensat,
    libc::SYS_mknodat,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    libc::SYS_getxattr,
    libc::SYS_lgetxattr,
    libc::SYS_fgetxattr,
    libc::SYS_listxattr,
    libc::SYS_llistxattr,
    libc::SYS_flistxattr,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
    libc::SYS_inotify_init1,
    libc::SYS_inotify_add_watch,
    libc::SYS_inotify_rm_watch,
    libc::SYS_memfd_create,
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mprotect,
    libc::SYS_mremap,
    libc::SYS_madvise,
    libc::SYS_brk,
    libc::SYS_mincore,
    libc::SYS_msync,
    libc::SYS_mlock,
    libc::SYS_mlock2,
    libc::SYS_munlock,
    libc::SYS_membarrier,
    libc::SYS_clone,
    // Allowed so that the first filter can answer `ENOSYS`; with it left out,
    // the allowlist would kill the app, and the C library never falls back.
    libc::SYS_clone3,
    libc::SYS_execve,
    libc::SYS_execveat,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_wait4,
    libc::SYS_waitid,
    libc::SYS_kill,
    libc::SYS_tkill,
    libc::SYS_tgkill,
    libc::SYS_getpid,
    libc::SYS_getppid,
    libc::SYS_gettid,
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
    libc::SYS_getgroups,
    libc::SYS_getresuid,
    libc::SYS_getresgid,
    libc::SYS_getpgid,
    libc::SYS_getsid,
    libc::SYS_setsid,
    libc::SYS_setpgid,
    libc::SYS_setuid,
    libc::SYS_setgid,
    libc::SYS_setreuid,
    libc::SYS_setregid,
    libc::SYS_setresuid,
    libc::SYS_setresgid,
    libc::SYS_setgroups,
    libc::SYS_setfsuid,
    libc::SYS_setfsgid,
    libc::SYS_prctl,
    libc::SYS_set_tid_address,
    libc::SYS_set_robust_list,
    libc::SYS_get_robust_list,
    libc::SYS_futex,
    libc::SYS_futex_waitv,
    libc::SYS_rseq,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_sched_setaffinity,
    libc::SYS_sched_getparam,
    libc::SYS_sched_setparam,
    libc::SYS_sched_getscheduler,
    libc::SYS_sched_setscheduler,
    libc::SYS_sched_get_priority_max,
    libc::SYS_sched_get_priority_min,
    libc::SYS_sched_rr_get_interval,
    libc::SYS_sched_getattr,
    libc::SYS_sched_setattr,
    libc::SYS_nanosleep,
    libc::SYS_clock_nanosleep,
    libc::SYS_getpriority,
    libc::SYS_setpriority,
    libc::SYS_ioprio_get,
    libc::SYS_ioprio_set,
    libc::SYS_getrlimit,
    libc::SYS_setrlimit,
    libc::SYS_prlimit64,
    libc::SYS_getrusage,
    libc::SYS_getcpu,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_rt_sigsuspend,
    libc::SYS_rt_sigpending,
    libc::SYS_rt_sigtimedwait,
    libc::SYS_rt_sigqueueinfo,
    libc::SYS_rt_tgsigqueueinfo,
    libc::SYS_sigaltstack,
    libc::SYS_signalfd4,
    libc::SYS_restart_syscall,
    libc::SYS_gettimeofday,
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_times,
    libc::SYS_getitimer,
    libc::SYS_setitimer,
    libc::SYS_timer_create,
    libc::SYS_timer_settime,
    libc::SYS_timer_gettime,
    libc::SYS_timer_getoverrun,
    libc::SYS_timer_delete,
    libc::SYS_timerfd_create,
    libc::SYS_timerfd_settime,
    libc::SYS_timerfd_gettime,
    libc::SYS_epoll_create1,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_pwait,
    libc::SYS_epoll_pwait2,
    libc::SYS_eventfd2,
    libc::SYS_ppoll,
    libc::SYS_pselect6,
    libc::SYS_io_setup,
    libc::SYS_io_destroy,
    libc::SYS_io_submit,
    libc::SYS_io_getevents,
    libc::SYS_io_cancel,
    libc::SYS_socket,
    libc::SYS_socketpair,
    libc::SYS_bind,
    libc::SYS_listen,
    libc::SYS_accept,
    libc::SYS_accept4,
    libc::SYS_connect,
    libc::SYS_getsockname,
    libc::SYS_getpeername,
    libc::SYS_getsockopt,
    libc::SYS_setsockopt,
    libc::SYS_sendto,
    libc::SYS_recvfrom,
    libc::SYS_sendmsg,
    libc::SYS_recvmsg,
    libc::SYS_sendmmsg,
    libc::SYS_recvmmsg,
    libc::SYS_shutdown,
    libc::SYS_shmget,
    libc::SYS_shmat,
    libc::SYS_shmctl,
    libc::SYS_shmdt,
    libc::SYS_semget,
    libc::SYS_semop,
    libc::SYS_semctl,
    libc::SYS_semtimedop,
    libc::SYS_msgget,
    libc::SYS_msgsnd,
    libc::SYS_msgrcv,
    libc::SYS_msgctl,
    libc::SYS_mq_open,
    libc::SYS_mq_unlink,
    libc::SYS_mq_timedsend,
    libc::SYS_mq_timedreceive,
    libc::SYS_mq_notify,
    libc::SYS_mq_getsetattr,
    libc::SYS_getrandom,
    libc::SYS_uname,
    libc::SYS_sysinfo,
    libc::SYS_capget,
];

/// The calls only x86-64 has: the older forms that aarch64 never had.
#[cfg(target_arch = "x86_64")]
const NATIVE: &[libc::c_long] = &[
    libc::SYS_open,
    libc::SYS_creat,
    libc::SYS_dup2,
    libc::SYS_pipe,
    libc::SYS_stat,
    libc::SYS_lstat,
    libc::SYS_access,
    libc::SYS_readlink,
    libc::SYS_rename,
    libc::SYS_mkdir,
    libc::SYS_rmdir,
    libc::SYS_unlink,
    libc::SYS_link,
    libc::SYS_symlink,
    libc::SYS_chmod,
    libc::SYS_chown,
    libc::SYS_lchown,
    libc::SYS_getdents,
    libc::SYS_utime,
    libc::SYS_utimes,
    libc::SYS_futimesat,
    libc::SYS_mknod,
    libc::SYS_inotify_init,
    libc::SYS_epoll_create,
    libc::SYS_epoll_wait,
    libc::SYS_eventfd,
    libc::SYS_poll,
    libc::SYS_select,
    libc::SYS_fork,
    libc::SYS_vfork,
    libc::SYS_getpgrp,
    libc::SYS_pause,
    libc::SYS_alarm,
    libc::SYS_time,
    libc::SYS_arch_prctl,
    libc::SYS_set_thread_area,
    libc::SYS_get_thread_area,
    libc::SYS_signalfd,
];

/// aarch64 has no older forms to add.
#[cfg(target_arch = "aarch64")]
const NATIVE: &[libc::c_long] = &[];

/// The `clone` flags that make a new namespace: `CLONE_NEWTIME`,
/// `CLONE_NEWNS`, `CLONE_NEWCGROUP`, `CLONE_NEWUTS`, `CLONE_NEWIPC`,
/// `CLONE_NEWUSER`, `CLONE_NEWPID`, and `CLONE_NEWNET`.
const NAMESPACE_BITS: [u64; 8] = [
    0x0000_0080,
    0x0002_0000,
    0x0200_0000,
    0x0400_0000,
    0x0800_0000,
    0x1000_0000,
    0x2000_0000,
    0x4000_0000,
];

/// The bits of [`NAMESPACE_BITS`] together (they share none).
fn namespace_flags() -> u64 {
    NAMESPACE_BITS.iter().sum()
}

/// Why the filter could not be built or installed.
#[derive(Debug, thiserror::Error)]
pub enum FilterError {
    /// The filter could not be compiled.
    #[error("compiling the seccomp filter: {0}")]
    Compile(String),
    /// The kernel refused the filter.
    #[error("installing the seccomp filter: {0}")]
    Install(String),
    /// This build has no filter for the architecture it runs on.
    #[error("no seccomp filter for the architecture {0}")]
    Arch(&'static str),
}

/// The system calls the app may make, sorted and without repeats. `clone`
/// is in it, but only without namespace flags ([`filters`]).
#[must_use]
pub fn allowed() -> Vec<i64> {
    let mut calls: Vec<i64> = COMMON.iter().chain(NATIVE).copied().collect();
    calls.sort_unstable();
    calls.dedup();
    calls
}

/// Calls that are denied but answer `ENOSYS`, because common runtimes try
/// them first and have another way when the kernel lacks them: Node sets up
/// `io_uring` as it starts, Go asks for `pidfd` to run another program.
const UNSUPPORTED: [i64; 3] = [
    libc::SYS_io_uring_setup,
    libc::SYS_pidfd_open,
    libc::SYS_pidfd_send_signal,
];

fn compile_error(error: impl std::fmt::Display) -> FilterError {
    FilterError::Compile(error.to_string())
}

fn compile(filter: SeccompFilter) -> Result<BpfProgram, FilterError> {
    BpfProgram::try_from(filter).map_err(compile_error)
}

fn arch_error(_: impl std::fmt::Debug) -> FilterError {
    FilterError::Arch(std::env::consts::ARCH)
}

fn target() -> Result<TargetArch, FilterError> {
    TargetArch::try_from(std::env::consts::ARCH).map_err(arch_error)
}

/// The two filters to install, in order.
///
/// 1. `clone3` answers `ENOSYS`, as under systemd's `RestrictNamespaces=`:
///    its flags sit behind a pointer a filter cannot read, so C libraries
///    fall back to `clone`, whose flags it can. The calls in `UNSUPPORTED`
///    answer the same.
/// 2. The allowlist, with `clone` allowed only when its flags make no
///    namespace.
///
/// The kernel runs both and the stricter answer wins, so what the allowlist
/// lets through for this is still turned into `ENOSYS`.
///
/// # Errors
///
/// A [`FilterError`] when the architecture is unknown or compiling fails.
pub fn filters() -> Result<Vec<BpfProgram>, FilterError> {
    let arch = target()?;
    let enosys = SeccompFilter::new(
        std::iter::once(libc::SYS_clone3)
            .chain(UNSUPPORTED)
            .map(|call| (call, vec![]))
            .collect(),
        SeccompAction::Allow,
        SeccompAction::Errno(u32::try_from(libc::ENOSYS).unwrap_or(38)),
        arch,
    )
    .map_err(compile_error)?;

    let no_namespaces = SeccompRule::new(vec![
        SeccompCondition::new(
            0,
            SeccompCmpArgLen::Qword,
            SeccompCmpOp::MaskedEq(namespace_flags()),
            0,
        )
        .map_err(compile_error)?,
    ])
    .map_err(compile_error)?;
    let clone = libc::SYS_clone;
    let rules: BTreeMap<i64, Vec<SeccompRule>> = allowed()
        .into_iter()
        .chain(UNSUPPORTED)
        .map(|call| {
            let rules = if call == clone {
                vec![no_namespaces.clone()]
            } else {
                vec![]
            };
            (call, rules)
        })
        .collect();
    let allowlist = SeccompFilter::new(
        rules,
        SeccompAction::KillProcess,
        SeccompAction::Allow,
        arch,
    )
    .map_err(compile_error)?;
    Ok(vec![compile(enosys)?, compile(allowlist)?])
}

/// Installs the filters on the calling thread, and so on the app that
/// replaces it. Sets `no_new_privs` itself.
///
/// # Errors
///
/// A [`FilterError`] when the filters cannot be built or the kernel refuses
/// one.
pub fn install() -> Result<(), FilterError> {
    for program in filters()? {
        seccompiler::apply_filter(&program)
            .map_err(|error| FilterError::Install(error.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// The most instructions the kernel accepts in one filter.
    const BPF_MAXINSNS: usize = 4096;

    #[test]
    fn the_list_is_sorted_and_has_no_repeats() {
        let calls = allowed();

        let mut sorted = calls.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(calls, sorted);
        assert!(calls.len() > 200, "{}", calls.len());
    }

    #[test]
    fn fchmodat2_is_allowed_by_its_number_on_every_architecture() {
        assert!(allowed().contains(&452));
        #[cfg(target_arch = "x86_64")]
        assert_eq!(SYS_FCHMODAT2, libc::SYS_fchmodat2);
    }

    #[test]
    fn what_an_app_needs_is_allowed() {
        let calls = allowed();

        for needed in [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_openat,
            libc::SYS_mmap,
            libc::SYS_execve,
            libc::SYS_futex,
            libc::SYS_epoll_ctl,
            libc::SYS_socket,
            libc::SYS_bind,
            libc::SYS_accept4,
            libc::SYS_clone,
            libc::SYS_getrandom,
            libc::SYS_exit_group,
        ] {
            assert!(calls.contains(&needed), "{needed}");
        }
    }

    #[test]
    fn what_an_attacker_wants_is_left_out() {
        let calls = allowed();

        for denied in [
            libc::SYS_ptrace,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_chroot,
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_delete_module,
            libc::SYS_kexec_load,
            libc::SYS_reboot,
            libc::SYS_swapon,
            libc::SYS_settimeofday,
            libc::SYS_clock_settime,
            libc::SYS_personality,
            libc::SYS_io_uring_setup,
            libc::SYS_open_by_handle_at,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_capset,
            libc::SYS_seccomp,
            libc::SYS_userfaultfd,
        ] {
            assert!(!calls.contains(&denied), "{denied}");
        }
    }

    #[test]
    fn both_filters_compile_and_fit_the_kernel_limit() {
        let programs = filters().unwrap();

        assert_eq!(programs.len(), 2);
        for program in &programs {
            assert_ne!(program.as_slice(), []);
            assert!(program.len() <= BPF_MAXINSNS, "{}", program.len());
        }
    }

    #[test]
    fn the_namespace_flags_are_the_eight_clone_new_flags() {
        assert_eq!(namespace_flags(), 0x7e02_0080);
        assert_eq!(namespace_flags().count_ones(), 8);
        assert_eq!(namespace_flags() & 0x0000_0100, 0, "CLONE_VM is not one");
        assert_eq!(
            namespace_flags() & 0x0001_0000,
            0,
            "CLONE_THREAD is not one"
        );
    }

    #[test]
    fn a_filter_that_fails_to_build_names_what_went_wrong() {
        let error = compile_error("bad rule");

        assert_eq!(
            error.to_string(),
            FilterError::Compile("bad rule".to_owned()).to_string()
        );
        assert!(
            matches!(arch_error("sparc"), FilterError::Arch(arch) if arch == std::env::consts::ARCH)
        );
        assert!(target().is_ok());
    }
}
