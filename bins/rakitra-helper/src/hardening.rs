//! Hardens the host (ADR 0024): the firewall and the steps of
//! [`HardenStep`].
//!
//! Every file and every command line here is fixed text. The only values
//! that come from `rakitrad` are the SSH port, a number checked by
//! [`SshPort`], and the choice of a step.
//!
//! The firewall is the one change that can cut the administrator off, so
//! it is loaded on probation: [`apply_firewall`] schedules the way back
//! first, as a transient systemd timer that the helper does not have to
//! outlive, and only [`confirm_firewall`] saves the rules and cancels it.

use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use rakitra_ipc::helper::{FIREWALL_CONFIRM_WINDOW, HardenStep, HelperFailure, SshPort};
use tracing::info;

use crate::manager::Init;
use crate::runner::{
    FALLOCATE, MKSWAP, NFT, RC_SERVICE, RC_UPDATE, RunError, Runner, SSHD, SWAPON, SYSCTL,
    SYSTEMCTL, SYSTEMD_RUN, SystemCommand,
};
use crate::system::{Failure, System, blocking, write_atomic};

/// Where the host-wide files are. The real places are fixed; only tests
/// move them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostPaths {
    /// The saved firewall rules, `/etc/rakitra/firewall.nft`, which the
    /// unit `rakitra-firewall.service` loads at boot.
    pub(crate) firewall: PathBuf,
    /// The kernel settings, `/etc/sysctl.d/90-rakitra.conf`.
    pub(crate) sysctl: PathBuf,
    /// The `sshd` settings, `/etc/ssh/sshd_config.d/00-rakitra.conf`: the
    /// `00` makes them the first, and `sshd` keeps the first value it reads.
    pub(crate) sshd: PathBuf,
    /// The settings of automatic updates,
    /// `/etc/apt/apt.conf.d/52rakitra-auto-upgrades`.
    pub(crate) apt: PathBuf,
    /// The swap file, `/var/swap/rakitra.swap`.
    pub(crate) swap: PathBuf,
    /// The file systems table, `/etc/fstab`.
    pub(crate) fstab: PathBuf,
    /// The program of automatic updates, which must be installed.
    pub(crate) unattended: PathBuf,
    /// `OpenRC`: the script `crond` runs daily for automatic updates,
    /// `/etc/periodic/daily/rakitra-security-updates`.
    pub(crate) periodic: PathBuf,
    /// `OpenRC`: the program that runs the daily scripts, `/usr/sbin/crond`,
    /// which must be installed.
    pub(crate) crond: PathBuf,
    /// `OpenRC`: the script that puts the old firewall rules back,
    /// `/run/rakitra/firewall-revert.sh`.
    pub(crate) revert_script: PathBuf,
    /// `OpenRC`: the pid file of that script while it waits,
    /// `/run/rakitra/firewall-revert.pid`.
    pub(crate) revert_pid: PathBuf,
}

impl HostPaths {
    /// The real places.
    pub(crate) fn system() -> Self {
        Self {
            firewall: PathBuf::from("/etc/rakitra/firewall.nft"),
            sysctl: PathBuf::from("/etc/sysctl.d/90-rakitra.conf"),
            sshd: PathBuf::from("/etc/ssh/sshd_config.d/00-rakitra.conf"),
            apt: PathBuf::from("/etc/apt/apt.conf.d/52rakitra-auto-upgrades"),
            swap: PathBuf::from("/var/swap/rakitra.swap"),
            fstab: PathBuf::from("/etc/fstab"),
            unattended: PathBuf::from("/usr/bin/unattended-upgrade"),
            periodic: PathBuf::from("/etc/periodic/daily/rakitra-security-updates"),
            crond: PathBuf::from("/usr/sbin/crond"),
            revert_script: PathBuf::from("/run/rakitra/firewall-revert.sh"),
            revert_pid: PathBuf::from("/run/rakitra/firewall-revert.pid"),
        }
    }
}

/// The transient timer that puts the old rules back.
const REVERT_TIMER: &str = "rakitra-firewall-revert.timer";

/// The unit that loads the saved rules at boot.
const BOOT_UNIT: &str = "rakitra-firewall.service";

/// The `OpenRC` script that does the same.
const OPENRC_FIREWALL: &str = "rakitra-firewall";

/// `OpenRC`'s program that starts a process in the background and keeps its pid.
const START_STOP_DAEMON: &str = "/sbin/start-stop-daemon";

/// The shell that runs the way back under `OpenRC`: it runs one fixed script.
const SH: &str = "/bin/sh";

/// The script `crond` runs every day under `OpenRC` (Alpine has no
/// `unattended-upgrades`). `apk` has no security-only upgrade: every package
/// is brought to the version of its release branch.
const PERIODIC_SCRIPT: &str = "\
#!/bin/sh
# Written by rakitra-helper (ADR 0041). Changes are overwritten.
exec /sbin/apk upgrade --quiet --no-progress
";

/// The size of the swap file: 1 GiB.
const SWAP_SIZE: &str = "1G";

/// The most of an `authorized_keys` file that is read.
const MAX_KEYS_LEN: u64 = 64 * 1024;

/// The kernel settings. `sysctl -e` skips a key this kernel does not have.
const SYSCTL_CONF: &str = "\
# Written by rakitra-helper (ADR 0024). Changes are overwritten.
net.ipv4.conf.all.rp_filter = 1
net.ipv4.conf.default.rp_filter = 1
net.ipv4.conf.all.accept_redirects = 0
net.ipv4.conf.default.accept_redirects = 0
net.ipv6.conf.all.accept_redirects = 0
net.ipv6.conf.default.accept_redirects = 0
net.ipv4.conf.all.send_redirects = 0
net.ipv4.conf.all.accept_source_route = 0
net.ipv6.conf.all.accept_source_route = 0
net.ipv4.tcp_syncookies = 1
net.ipv4.icmp_echo_ignore_broadcasts = 1
kernel.kptr_restrict = 2
kernel.dmesg_restrict = 1
kernel.unprivileged_bpf_disabled = 1
fs.protected_hardlinks = 1
fs.protected_symlinks = 1
fs.suid_dumpable = 0
";

/// The `sshd` settings. Sessions that are open keep running when `sshd`
/// reloads them.
const SSHD_CONF: &str = "\
# Written by rakitra-helper (ADR 0024). Changes are overwritten.
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
PermitEmptyPasswords no
X11Forwarding no
MaxAuthTries 3
LoginGraceTime 30
";

/// Automatic security updates.
const APT_CONF: &str = "\
// Written by rakitra-helper (ADR 0024). Changes are overwritten.
APT::Periodic::Update-Package-Lists \"1\";
APT::Periodic::Unattended-Upgrade \"1\";
";

/// The firewall rules: everything is refused unless it is listed. The
/// ports of the apps are closed to the network; the proxy reaches them over
/// the loopback. The first two lines make loading the file replace the
/// table whether or not it exists.
pub(crate) fn ruleset(ssh_port: SshPort) -> String {
    let apps = rakitra_ipc::helper::APP_PORT_RANGE;
    format!(
        "\
add table inet rakitra
delete table inet rakitra
table inet rakitra {{
\tchain input {{
\t\ttype filter hook input priority 0; policy drop;
\t\tiif \"lo\" accept
\t\tct state invalid drop
\t\tct state established,related accept
\t\ttcp dport {first}-{last} drop
\t\tmeta l4proto ipv6-icmp accept
\t\tip6 saddr fe80::/10 udp dport 546 accept
\t\ticmp type echo-request limit rate 10/second accept
\t\ttcp dport {{ 80, 443, {ssh} }} accept
\t}}
}}
",
        first = apps.start(),
        last = apps.end(),
        ssh = ssh_port.get(),
    )
}

/// The path of a program that is not in the same place on every distro.
fn tool(init: Init, systemd: &'static str, openrc: &'static str) -> &'static str {
    match init {
        Init::Systemd => systemd,
        Init::OpenRc => openrc,
    }
}

/// `rc-update add SERVICE RUNLEVEL`.
fn rc_add(service: &str, runlevel: &str) -> SystemCommand {
    SystemCommand::new(RC_UPDATE, ["add", service, runlevel])
}

/// `start-stop-daemon` acting on the pid file of the way back.
fn revert_daemon(pid_file: &Path, verb: &str) -> SystemCommand {
    SystemCommand::new(
        START_STOP_DAEMON,
        [
            std::ffi::OsString::from(verb),
            "--quiet".into(),
            "--pidfile".into(),
            pid_file.as_os_str().to_owned(),
        ],
    )
}

fn systemctl<'a>(args: impl IntoIterator<Item = &'a str>) -> SystemCommand {
    SystemCommand::new(
        SYSTEMCTL,
        ["--no-ask-password", "--quiet"].into_iter().chain(args),
    )
}

/// Writes `text` to `path` as one file replace, making its directory.
async fn write_text(path: &Path, text: String, mode: u32) -> Result<(), Failure> {
    let path = path.to_owned();
    blocking(move || {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return Err(Failure::new(
                HelperFailure::Io,
                format!("no directory or name in {}", path.display()),
            ));
        };
        std::fs::create_dir_all(dir).map_err(Failure::io_with("creating", dir))?;
        write_atomic(dir, name, text.as_bytes(), mode)
    })
    .await
}

async fn write_file(path: &Path, text: &str, mode: u32) -> Result<(), Failure> {
    write_text(path, text.to_owned(), mode).await
}

/// The file the rules wait in until they are confirmed.
fn pending_path(saved: &Path) -> PathBuf {
    let mut name = saved.as_os_str().to_owned();
    name.push(".pending");
    PathBuf::from(name)
}

/// Whether the way back is still scheduled: `systemctl is-active` succeeds
/// only for a timer that has not fired.
async fn revert_scheduled<R: Runner>(system: &System<R>) -> bool {
    let check = match system.init {
        Init::Systemd => systemctl(["is-active", REVERT_TIMER]),
        Init::OpenRc => revert_daemon(&system.paths.host.revert_pid, "--status"),
    };
    system.runner.run(&check).await.is_ok()
}

/// Cancels the way back.
async fn cancel_revert<R: Runner>(system: &System<R>) -> Result<(), RunError> {
    let stop = match system.init {
        Init::Systemd => systemctl(["stop", REVERT_TIMER]),
        Init::OpenRc => revert_daemon(&system.paths.host.revert_pid, "--stop"),
    };
    system.runner.run(&stop).await
}

/// Schedules `nft args` to run in [`FIREWALL_CONFIRM_WINDOW`], so that it
/// happens even if the helper dies. systemd: a transient timer. `OpenRC`: a
/// fixed script, started in the background by `start-stop-daemon`.
async fn schedule_revert<R: Runner>(
    system: &System<R>,
    back: Vec<std::ffi::OsString>,
) -> Result<(), Failure> {
    let window = FIREWALL_CONFIRM_WINDOW.as_secs();
    if system.init == Init::OpenRc {
        let mut line = String::new();
        for word in &back {
            let word = word.to_str().filter(|w| !w.contains('\'')).ok_or_else(|| {
                Failure::new(HelperFailure::Io, "a path of the firewall cannot be quoted")
            })?;
            line.push_str(" '");
            line.push_str(word);
            line.push('\'');
        }
        let script = format!(
            "#!/bin/sh\n# Written by rakitra-helper (ADR 0041).\nsleep {window}\nexec {NFT}{line}\n"
        );
        write_text(&system.paths.host.revert_script, script, 0o700).await?;
        let start = SystemCommand::new(
            START_STOP_DAEMON,
            [
                std::ffi::OsString::from("--start"),
                "--quiet".into(),
                "--background".into(),
                "--make-pidfile".into(),
                "--pidfile".into(),
                system.paths.host.revert_pid.as_os_str().to_owned(),
                "--exec".into(),
                SH.into(),
                "--".into(),
                system.paths.host.revert_script.as_os_str().to_owned(),
            ],
        );
        return system
            .runner
            .run(&start)
            .await
            .map_err(|error| Failure::run("start-stop-daemon (the way back)", &error));
    }
    let mut schedule: Vec<std::ffi::OsString> = vec![
        "--quiet".into(),
        "--unit=rakitra-firewall-revert".into(),
        format!("--on-active={window}s").into(),
        "--timer-property=AccuracySec=1s".into(),
        NFT.into(),
    ];
    schedule.extend(back);
    system
        .runner
        .run(&SystemCommand::new(SYSTEMD_RUN, schedule))
        .await
        .map_err(|error| Failure::run("systemd-run (the way back)", &error))
}

async fn exists(path: PathBuf) -> Result<bool, Failure> {
    blocking(move || match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Failure::io("looking at", &path, &error)),
    })
    .await
}

/// Loads the rules for [`FIREWALL_CONFIRM_WINDOW`], with the way back
/// scheduled before they are loaded.
pub(crate) async fn apply_firewall<R: Runner>(
    system: &System<R>,
    ssh_port: SshPort,
) -> Result<(), Failure> {
    let saved = &system.paths.host.firewall;
    let pending = pending_path(saved);
    if revert_scheduled(system).await {
        return Err(Failure::new(
            HelperFailure::FirewallPending,
            "the last firewall change is not confirmed yet",
        ));
    }
    write_text(&pending, ruleset(ssh_port), 0o600).await?;
    let loaded = load(system, saved, &pending).await;
    if loaded.is_err() {
        // The rules were never loaded, or loading them failed: nothing to
        // keep.
        let _ = std::fs::remove_file(&pending);
    }
    loaded
}

async fn load<R: Runner>(system: &System<R>, saved: &Path, pending: &Path) -> Result<(), Failure> {
    system
        .runner
        .run(&SystemCommand::new(
            NFT,
            [Path::new("-c"), Path::new("-f"), pending],
        ))
        .await
        .map_err(|error| Failure::run("nft -c", &error))?;
    // The way back first: if the helper dies after the rules are in, the
    // timer still fires.
    let back: Vec<std::ffi::OsString> = if exists(saved.to_owned()).await? {
        vec!["-f".into(), saved.as_os_str().to_owned()]
    } else {
        ["delete", "table", "inet", "rakitra"]
            .into_iter()
            .map(Into::into)
            .collect()
    };
    schedule_revert(system, back).await?;
    let loaded = system
        .runner
        .run(&SystemCommand::new(NFT, [Path::new("-f"), pending]))
        .await;
    if let Err(error) = loaded {
        if let Err(stop) = cancel_revert(system).await {
            info!(%stop, "stopping the way back after a failed load did nothing");
        }
        return Err(Failure::run("nft -f", &error));
    }
    Ok(())
}

/// Flushes the directory of `path`, so a rename into it survives a crash.
fn sync_parent(path: &Path) -> Result<(), Failure> {
    path.parent().map_or(Ok(()), |dir| {
        std::fs::File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(Failure::io_with("flushing", dir))
    })
}

/// Saves the rules that are on probation and cancels the way back.
pub(crate) async fn confirm_firewall<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    let saved = system.paths.host.firewall.clone();
    let pending = pending_path(&saved);
    if !revert_scheduled(system).await || !exists(pending.clone()).await? {
        return Err(Failure::new(
            HelperFailure::NothingPending,
            "no firewall change is waiting to be confirmed",
        ));
    }
    {
        let (saved, pending) = (saved.clone(), pending.clone());
        blocking(move || {
            std::fs::rename(&pending, &saved).map_err(Failure::io_with("renaming over", &saved))?;
            sync_parent(&saved)
        })
        .await?;
    }
    let enable = match system.init {
        Init::Systemd => Some(systemctl(["enable", BOOT_UNIT])),
        // `rc-update add` of a script that is added already is not an error
        // worth running; look first.
        Init::OpenRc => {
            if exists(system.paths.runlevel.join(OPENRC_FIREWALL)).await? {
                None
            } else {
                Some(rc_add(OPENRC_FIREWALL, "default"))
            }
        }
    };
    if let Some(enable) = enable {
        system
            .runner
            .run(&enable)
            .await
            .map_err(|error| Failure::run("enabling the firewall at boot", &error))?;
    }
    cancel_revert(system)
        .await
        .map_err(|error| Failure::run("cancelling the way back", &error))
}

/// Carries out one hardening step.
pub(crate) async fn harden<R: Runner>(system: &System<R>, step: HardenStep) -> Result<(), Failure> {
    match step {
        HardenStep::Sysctl => sysctl(system).await,
        HardenStep::Swap => swap(system).await,
        HardenStep::AutoUpdates => auto_updates(system).await,
        HardenStep::Ssh => ssh(system).await,
    }
}

async fn sysctl<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    let path = &system.paths.host.sysctl;
    write_file(path, SYSCTL_CONF, 0o644).await?;
    system
        .runner
        .run(&SystemCommand::new(
            tool(system.init, SYSCTL, "/sbin/sysctl"),
            [Path::new("-e"), Path::new("-q"), Path::new("-p"), path],
        ))
        .await
        .map_err(|error| Failure::run("sysctl -p", &error))
}

/// `OpenRC`: a daily `apk upgrade` through `crond`, which is made sure to run.
async fn auto_updates_openrc<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    if !exists(system.paths.host.crond.clone()).await? {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            "crond is not installed",
        ));
    }
    write_file(&system.paths.host.periodic, PERIODIC_SCRIPT, 0o755).await?;
    if !exists(system.paths.runlevel.join("crond")).await? {
        system
            .runner
            .run(&rc_add("crond", "default"))
            .await
            .map_err(|error| Failure::run("rc-update add crond", &error))?;
    }
    let running = SystemCommand::new(RC_SERVICE, ["crond", "status"]);
    if system.runner.run(&running).await.is_err() {
        system
            .runner
            .run(&SystemCommand::new(RC_SERVICE, ["crond", "start"]))
            .await
            .map_err(|error| Failure::run("rc-service crond start", &error))?;
    }
    Ok(())
}

async fn auto_updates<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    if system.init == Init::OpenRc {
        return auto_updates_openrc(system).await;
    }
    if !exists(system.paths.host.unattended.clone()).await? {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            "unattended-upgrades is not installed",
        ));
    }
    write_file(&system.paths.host.apt, APT_CONF, 0o644).await?;
    system
        .runner
        .run(&systemctl([
            "enable",
            "--now",
            "apt-daily.timer",
            "apt-daily-upgrade.timer",
        ]))
        .await
        .map_err(|error| Failure::run("systemctl enable --now", &error))
}

/// Makes the swap file once: a file that is there already counts as done.
async fn swap<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    let path = system.paths.host.swap.clone();
    if exists(path.clone()).await? {
        return Ok(());
    }
    {
        let path = path.clone();
        blocking(move || {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(Failure::io_with("creating", dir))?;
            }
            // Root's alone from the first byte: swap holds memory.
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map(drop)
                .map_err(Failure::io_with("creating", &path))
        })
        .await?;
    }
    let made = make_swap(system, &path).await;
    if made.is_err() {
        // A half-made file would count as done next time.
        let _ = std::fs::remove_file(&path);
        return made;
    }
    add_to_fstab(system, path).await
}

async fn make_swap<R: Runner>(system: &System<R>, path: &Path) -> Result<(), Failure> {
    system
        .runner
        .run(&SystemCommand::new(
            FALLOCATE,
            [Path::new("-l"), Path::new(SWAP_SIZE), path],
        ))
        .await
        .map_err(|error| Failure::run("fallocate", &error))?;
    system
        .runner
        .run(&SystemCommand::new(
            tool(system.init, MKSWAP, "/sbin/mkswap"),
            [path],
        ))
        .await
        .map_err(|error| Failure::run("mkswap", &error))?;
    system
        .runner
        .run(&SystemCommand::new(
            tool(system.init, SWAPON, "/sbin/swapon"),
            [path],
        ))
        .await
        .map_err(|error| Failure::run("swapon", &error))
}

/// Adds the swap file to `/etc/fstab` unless it is there.
async fn add_to_fstab<R: Runner>(system: &System<R>, swap: PathBuf) -> Result<(), Failure> {
    let fstab = system.paths.host.fstab.clone();
    blocking(move || {
        let mut text = match std::fs::read_to_string(&fstab) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => return Err(Failure::io("reading", &fstab, &error)),
        };
        let name = swap.to_string_lossy();
        if text
            .lines()
            .any(|line| line.split_whitespace().next() == Some(name.as_ref()))
        {
            return Ok(());
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&name);
        text.push_str(" none swap sw 0 0\n");
        let (Some(dir), Some(file)) = (fstab.parent(), fstab.file_name().and_then(|n| n.to_str()))
        else {
            return Err(Failure::new(
                HelperFailure::Io,
                "no directory in fstab path",
            ));
        };
        write_atomic(dir, file, text.as_bytes(), 0o644)
    })
    .await
}

/// Whether some login has an authorized key. A login is root or a user
/// from uid 1000 with a shell; a key is a line in a regular
/// `authorized_keys` file that starts with a key type.
fn has_login_key(passwd: &Path) -> Result<bool, Failure> {
    let text = std::fs::read_to_string(passwd).map_err(Failure::io_with("reading", passwd))?;
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let [_, _, uid, _, _, home, shell] = fields.as_slice() else {
            continue;
        };
        let login = uid.parse::<u32>().is_ok_and(|uid| uid == 0 || uid >= 1000)
            && !shell.ends_with("nologin")
            && !shell.ends_with("/false");
        if !login || !Path::new(home).is_absolute() {
            continue;
        }
        let keys = Path::new(home).join(".ssh/authorized_keys");
        let is_file = std::fs::symlink_metadata(&keys).is_ok_and(|m| m.file_type().is_file());
        if !is_file {
            continue;
        }
        let mut bytes = Vec::new();
        if std::fs::File::open(&keys)
            .and_then(|file| file.take(MAX_KEYS_LEN).read_to_end(&mut bytes))
            .is_err()
        {
            continue;
        }
        let found = String::from_utf8_lossy(&bytes).lines().any(|line| {
            let line = line.trim_start();
            ["ssh-", "ecdsa-", "sk-"]
                .iter()
                .any(|kind| line.starts_with(kind))
        });
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Turns passwords off in `sshd`, after checking that a key can still get
/// in and that `sshd` accepts the new file.
async fn ssh<R: Runner>(system: &System<R>) -> Result<(), Failure> {
    let passwd = system.paths.passwd.clone();
    if !blocking(move || has_login_key(&passwd)).await? {
        return Err(Failure::new(
            HelperFailure::NoSshKey,
            "no login has an authorized key; turning passwords off would lock everyone out",
        ));
    }
    let path = system.paths.host.sshd.clone();
    let old = {
        let path = path.clone();
        blocking(move || match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Failure::io("reading", &path, &error)),
        })
        .await?
    };
    write_file(&path, SSHD_CONF, 0o644).await?;
    let checked = system.runner.run(&SystemCommand::new(SSHD, ["-t"])).await;
    if let Err(error) = checked {
        restore(&path, old).await?;
        return Err(Failure::run("sshd -t", &error));
    }
    let reload = match system.init {
        Init::Systemd => systemctl(["reload", "ssh.service"]),
        Init::OpenRc => SystemCommand::new(RC_SERVICE, ["sshd", "reload"]),
    };
    system
        .runner
        .run(&reload)
        .await
        .map_err(|error: RunError| Failure::run("reloading sshd", &error))
}

/// Puts `old` back where `path` was, or removes the file that was not there.
async fn restore(path: &Path, old: Option<Vec<u8>>) -> Result<(), Failure> {
    let path = path.to_owned();
    blocking(move || match old {
        None => std::fs::remove_file(&path).map_err(Failure::io_with("removing", &path)),
        Some(bytes) => {
            let (Some(dir), Some(name)) =
                (path.parent(), path.file_name().and_then(|n| n.to_str()))
            else {
                return Ok(());
            };
            write_atomic(dir, name, &bytes, 0o644)
        }
    })
    .await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use rakitra_ipc::helper::{HelperRequest, HelperResponse};

    use super::*;
    use crate::system::tests::Fixture;

    const TIMER: &str =
        "/usr/bin/systemctl --no-ask-password --quiet is-active rakitra-firewall-revert.timer";
    const STOP: &str =
        "/usr/bin/systemctl --no-ask-password --quiet stop rakitra-firewall-revert.timer";

    fn ssh_port(port: u16) -> SshPort {
        SshPort::try_from(port).unwrap()
    }

    fn failed(reason: HelperFailure) -> HelperResponse {
        HelperResponse::Failed { reason }
    }

    fn apply(port: u16) -> HelperRequest {
        HelperRequest::ApplyFirewall {
            ssh_port: ssh_port(port),
        }
    }

    fn harden_request(step: HardenStep) -> HelperRequest {
        HelperRequest::Harden { step }
    }

    #[test]
    fn the_ruleset_denies_by_default_and_opens_three_ports() {
        let rules = ruleset(ssh_port(2222));

        assert!(rules.contains("policy drop;"));
        assert!(rules.contains("tcp dport { 80, 443, 2222 } accept"));
        // Without the DHCPv6 answers a host loses its address when the lease ends.
        assert!(rules.contains("ip6 saddr fe80::/10 udp dport 546 accept"));
        // The apps' ports are dropped before any accept can reach them, and
        // the loopback is accepted before that.
        let lo = rules.find("iif \"lo\" accept").unwrap();
        let apps = rules.find("tcp dport 20000-29999 drop").unwrap();
        let open = rules.find("tcp dport { 80").unwrap();
        assert!(lo < apps && apps < open);
        // Loading it replaces the table, whether or not it exists.
        assert!(rules.starts_with("add table inet rakitra\ndelete table inet rakitra\n"));
    }

    #[test]
    fn the_ssh_port_is_checked() {
        for port in [0, 80, 443, 20_000, 25_000, 29_999] {
            assert!(SshPort::try_from(port).is_err(), "{port}");
        }
        for port in [1, 22, 2222, 19_999, 30_000, 65_535] {
            assert_eq!(SshPort::try_from(port).unwrap().get(), port);
        }
        assert!("22".parse::<SshPort>().is_ok());
        assert!("x".parse::<SshPort>().is_err());
        assert!("65536".parse::<SshPort>().is_err());
        assert!(serde_json::from_str::<SshPort>("20001").is_err());
        assert!(serde_json::from_str::<SshPort>("-1").is_err());
        assert!(serde_json::from_str::<SshPort>("\"22\"").is_err());
        assert_eq!(serde_json::from_str::<SshPort>("22").unwrap().get(), 22);
    }

    #[tokio::test]
    async fn a_firewall_change_schedules_its_way_back_before_loading() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(TIMER, Some(3));

        let response = fixture.ask(apply(22)).await;

        assert_eq!(response, HelperResponse::Done);
        let pending = pending_path(&fixture.system.paths.host.firewall);
        assert_eq!(
            std::fs::read_to_string(&pending).unwrap(),
            ruleset(ssh_port(22))
        );
        assert_eq!(
            std::fs::metadata(&pending).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let ran = fixture.ran();
        assert!(ran[0].ends_with("is-active rakitra-firewall-revert.timer"));
        assert!(ran[1].starts_with("/usr/sbin/nft -c -f "));
        // Nothing saved yet: the way back deletes the table.
        assert!(ran[2].starts_with(
            "/usr/bin/systemd-run --quiet --unit=rakitra-firewall-revert --on-active=60s"
        ));
        assert!(ran[2].ends_with("/usr/sbin/nft delete table inet rakitra"));
        assert!(ran[3].starts_with("/usr/sbin/nft -f "));
        assert_eq!(ran.len(), 4);
        // Not saved until it is confirmed.
        assert!(!fixture.system.paths.host.firewall.exists());
    }

    #[tokio::test]
    async fn the_way_back_loads_the_saved_rules_when_there_are_some() {
        let fixture = Fixture::new();
        let saved = fixture.system.paths.host.firewall.clone();
        std::fs::write(&saved, "old").unwrap();
        fixture.runner().fail_next(TIMER, Some(3));

        assert_eq!(fixture.ask(apply(22)).await, HelperResponse::Done);

        let schedule = &fixture.ran()[2];
        assert!(schedule.ends_with(&format!("/usr/sbin/nft -f {}", saved.display())));
    }

    #[tokio::test]
    async fn a_second_change_waits_for_the_first_to_be_confirmed() {
        let fixture = Fixture::new();

        let response = fixture.ask(apply(22)).await;

        // is-active succeeded: the timer is still running.
        assert_eq!(response, failed(HelperFailure::FirewallPending));
        assert_eq!(fixture.ran(), [TIMER]);
        assert!(!pending_path(&fixture.system.paths.host.firewall).exists());
    }

    #[tokio::test]
    async fn rules_that_nft_refuses_are_neither_scheduled_nor_kept() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(TIMER, Some(3));
        fixture.runner().fail_next("nft -c", Some(1));

        let response = fixture.ask(apply(22)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert_eq!(fixture.ran().len(), 2);
        assert!(!pending_path(&fixture.system.paths.host.firewall).exists());
    }

    #[tokio::test]
    async fn a_failed_load_cancels_its_way_back() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(TIMER, Some(3));
        fixture.runner().fail_next("nft -f", Some(1));

        let response = fixture.ask(apply(22)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert_eq!(fixture.ran().last().unwrap(), STOP);
        assert!(!pending_path(&fixture.system.paths.host.firewall).exists());
    }

    #[tokio::test]
    async fn a_way_back_that_cannot_be_scheduled_stops_the_change() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(TIMER, Some(3));
        fixture.runner().fail_next("systemd-run", Some(1));

        let response = fixture.ask(apply(22)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        // The rules were never loaded.
        assert!(fixture.ran().iter().all(|line| !line.contains("nft -f")));
    }

    #[tokio::test]
    async fn confirming_saves_the_rules_and_cancels_the_way_back() {
        let fixture = Fixture::new();
        let saved = fixture.system.paths.host.firewall.clone();
        std::fs::write(pending_path(&saved), "rules").unwrap();

        let response = fixture.ask(HelperRequest::ConfirmFirewall).await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "rules");
        assert!(!pending_path(&saved).exists());
        assert_eq!(
            fixture.ran(),
            [
                TIMER,
                "/usr/bin/systemctl --no-ask-password --quiet enable rakitra-firewall.service",
                STOP
            ]
        );
    }

    #[tokio::test]
    async fn confirming_after_the_window_ran_out_is_refused() {
        let fixture = Fixture::new();
        let saved = fixture.system.paths.host.firewall.clone();
        std::fs::write(pending_path(&saved), "rules").unwrap();
        fixture.runner().fail_next(TIMER, Some(3));

        let response = fixture.ask(HelperRequest::ConfirmFirewall).await;

        assert_eq!(response, failed(HelperFailure::NothingPending));
        // The old rules are back, so these must not be saved.
        assert!(!saved.exists());
    }

    #[tokio::test]
    async fn confirming_with_nothing_loaded_is_refused() {
        let fixture = Fixture::new();

        let response = fixture.ask(HelperRequest::ConfirmFirewall).await;

        assert_eq!(response, failed(HelperFailure::NothingPending));
        assert_eq!(fixture.ran(), [TIMER]);
    }

    #[tokio::test]
    async fn sysctl_writes_fixed_settings_and_loads_them() {
        let fixture = Fixture::new();

        let response = fixture.ask(harden_request(HardenStep::Sysctl)).await;

        assert_eq!(response, HelperResponse::Done);
        let path = &fixture.system.paths.host.sysctl;
        assert_eq!(std::fs::read_to_string(path).unwrap(), SYSCTL_CONF);
        assert_eq!(
            fixture.ran(),
            [format!("/usr/sbin/sysctl -e -q -p {}", path.display())]
        );
        assert!(!SYSCTL_CONF.contains("ip_forward"));
    }

    #[tokio::test]
    async fn auto_updates_need_the_package() {
        let fixture = Fixture::new();

        let response = fixture.ask(harden_request(HardenStep::AutoUpdates)).await;

        assert_eq!(response, failed(HelperFailure::NotInstalled));
        assert!(!fixture.system.paths.host.apt.exists());
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn auto_updates_are_written_and_the_timers_started() {
        let fixture = Fixture::new();
        std::fs::write(&fixture.system.paths.host.unattended, "").unwrap();

        let response = fixture.ask(harden_request(HardenStep::AutoUpdates)).await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(
            std::fs::read_to_string(&fixture.system.paths.host.apt).unwrap(),
            APT_CONF
        );
        assert_eq!(
            fixture.ran(),
            [
                "/usr/bin/systemctl --no-ask-password --quiet enable --now apt-daily.timer apt-daily-upgrade.timer"
            ]
        );
    }

    #[tokio::test]
    async fn swap_is_made_once_and_put_in_fstab() {
        let fixture = Fixture::new();
        let host = fixture.system.paths.host.clone();
        std::fs::write(&host.fstab, "UUID=x / ext4 defaults 0 1").unwrap();

        assert_eq!(
            fixture.ask(harden_request(HardenStep::Swap)).await,
            HelperResponse::Done
        );

        let swap = host.swap.display().to_string();
        assert_eq!(
            std::fs::metadata(&host.swap).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fixture.ran(),
            [
                format!("/usr/bin/fallocate -l 1G {swap}"),
                format!("/usr/sbin/mkswap {swap}"),
                format!("/usr/sbin/swapon {swap}"),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(&host.fstab).unwrap(),
            format!("UUID=x / ext4 defaults 0 1\n{swap} none swap sw 0 0\n")
        );
        // Asking again changes nothing.
        assert_eq!(
            fixture.ask(harden_request(HardenStep::Swap)).await,
            HelperResponse::Done
        );
        assert_eq!(fixture.ran().len(), 3);
    }

    #[tokio::test]
    async fn swap_that_cannot_be_made_leaves_no_file_to_count_as_done() {
        let fixture = Fixture::new();
        fixture.runner().fail_next("mkswap", Some(1));

        let response = fixture.ask(harden_request(HardenStep::Swap)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert!(!fixture.system.paths.host.swap.exists());
        assert!(!fixture.system.paths.host.fstab.exists());
    }

    #[tokio::test]
    async fn swap_already_in_fstab_is_not_added_twice() {
        let fixture = Fixture::new();
        let host = fixture.system.paths.host.clone();
        let line = format!("{} none swap sw 0 0\n", host.swap.display());
        std::fs::write(&host.fstab, &line).unwrap();

        assert_eq!(
            fixture.ask(harden_request(HardenStep::Swap)).await,
            HelperResponse::Done
        );

        assert_eq!(std::fs::read_to_string(&host.fstab).unwrap(), line);
    }

    /// A passwd with a login whose home is `home`.
    fn login(fixture: &Fixture, uid: u32, shell: &str, keys: Option<&str>) {
        let home = fixture.dir.path().join(format!("home-{uid}"));
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        if let Some(keys) = keys {
            std::fs::write(home.join(".ssh/authorized_keys"), keys).unwrap();
        }
        fixture.passwd(&format!(
            "u{uid}:x:{uid}:{uid}::{}:{shell}\n",
            home.display()
        ));
    }

    #[tokio::test]
    async fn ssh_is_hardened_when_a_login_has_a_key() {
        let fixture = Fixture::new();
        login(
            &fixture,
            1000,
            "/bin/bash",
            Some("# note\nssh-ed25519 AAAA me\n"),
        );

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(
            std::fs::read_to_string(&fixture.system.paths.host.sshd).unwrap(),
            SSHD_CONF
        );
        assert_eq!(
            fixture.ran(),
            [
                "/usr/sbin/sshd -t",
                "/usr/bin/systemctl --no-ask-password --quiet reload ssh.service"
            ]
        );
    }

    #[tokio::test]
    async fn ssh_is_refused_without_a_key() {
        for keys in [
            None,
            Some(""),
            Some("# only a comment\n"),
            Some("password-looking line\n"),
        ] {
            let fixture = Fixture::new();
            login(&fixture, 1000, "/bin/bash", keys);

            let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

            assert_eq!(response, failed(HelperFailure::NoSshKey), "{keys:?}");
            assert!(!fixture.system.paths.host.sshd.exists());
            assert_eq!(fixture.ran(), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn keys_of_accounts_that_cannot_log_in_do_not_count() {
        for (uid, shell) in [
            (1000, "/usr/sbin/nologin"),
            (1000, "/bin/false"),
            (999, "/bin/bash"),
        ] {
            let fixture = Fixture::new();
            login(&fixture, uid, shell, Some("ssh-ed25519 AAAA me\n"));

            let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

            assert_eq!(response, failed(HelperFailure::NoSshKey), "{uid} {shell}");
        }
    }

    #[tokio::test]
    async fn a_key_file_that_is_a_symlink_does_not_count() {
        let fixture = Fixture::new();
        login(&fixture, 1000, "/bin/bash", None);
        let home = fixture.dir.path().join("home-1000/.ssh");
        let target = fixture.dir.path().join("elsewhere");
        std::fs::write(&target, "ssh-ed25519 AAAA me\n").unwrap();
        std::os::unix::fs::symlink(&target, home.join("authorized_keys")).unwrap();

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, failed(HelperFailure::NoSshKey));
    }

    #[tokio::test]
    async fn a_config_that_sshd_refuses_is_taken_back() {
        let fixture = Fixture::new();
        login(&fixture, 1000, "/bin/bash", Some("ssh-ed25519 AAAA me\n"));
        let path = fixture.system.paths.host.sshd.clone();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "old\n").unwrap();
        fixture.runner().fail_next("sshd -t", Some(255));

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old\n");
        assert_eq!(fixture.ran(), ["/usr/sbin/sshd -t"]);
    }

    #[tokio::test]
    async fn a_new_config_that_sshd_refuses_is_removed() {
        let fixture = Fixture::new();
        login(&fixture, 1000, "/bin/bash", Some("ssh-ed25519 AAAA me\n"));
        fixture.runner().fail_next("sshd -t", Some(255));

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
        assert!(!fixture.system.paths.host.sshd.exists());
    }

    #[tokio::test]
    async fn openrc_schedules_the_way_back_as_a_script() {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;
        fixture
            .runner()
            .fail_next("/sbin/start-stop-daemon", Some(3));

        let response = fixture.ask(apply(22)).await;

        assert_eq!(response, HelperResponse::Done);
        let script = std::fs::read_to_string(&fixture.system.paths.host.revert_script).unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("\nsleep 60\n"));
        assert!(script.ends_with("exec /usr/sbin/nft 'delete' 'table' 'inet' 'rakitra'\n"));
        assert_eq!(
            std::fs::metadata(&fixture.system.paths.host.revert_script)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let ran = fixture.ran();
        assert!(ran[0].starts_with("/sbin/start-stop-daemon --status --quiet --pidfile "));
        assert!(
            ran[2]
                .starts_with("/sbin/start-stop-daemon --start --quiet --background --make-pidfile")
        );
        assert!(ran[2].contains(" --exec /bin/sh -- "));
        assert!(ran.iter().all(|line| !line.contains("systemd")));
    }

    #[tokio::test]
    async fn openrc_confirms_by_adding_the_script_and_stopping_the_wait() {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;
        let pending = pending_path(&fixture.system.paths.host.firewall);
        std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
        std::fs::write(&pending, "rules").unwrap();

        let response = fixture.ask(HelperRequest::ConfirmFirewall).await;

        assert_eq!(response, HelperResponse::Done);
        let ran = fixture.ran();
        assert_eq!(ran[1], "/sbin/rc-update add rakitra-firewall default");
        assert!(ran[2].starts_with("/sbin/start-stop-daemon --stop --quiet --pidfile "));
    }

    #[tokio::test]
    async fn openrc_updates_come_from_a_daily_apk_upgrade() {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;

        let missing = fixture.ask(harden_request(HardenStep::AutoUpdates)).await;
        assert_eq!(missing, failed(HelperFailure::NotInstalled));

        std::fs::write(&fixture.system.paths.host.crond, "").unwrap();
        fixture.runner().fail_next("/sbin/rc-service", Some(3));
        let response = fixture.ask(harden_request(HardenStep::AutoUpdates)).await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(
            std::fs::read_to_string(&fixture.system.paths.host.periodic).unwrap(),
            PERIODIC_SCRIPT
        );
        assert_eq!(
            std::fs::metadata(&fixture.system.paths.host.periodic)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fixture.ran(),
            [
                "/sbin/rc-update add crond default",
                "/sbin/rc-service crond status",
                "/sbin/rc-service crond start",
            ]
        );
    }

    fn openrc() -> Fixture {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;
        fixture
    }

    fn with_firewall_window(fixture: Fixture) -> Fixture {
        fixture.runner().fail_next(TIMER, Some(3));
        fixture
    }

    fn pending_rules(fixture: Fixture) -> Fixture {
        let pending = pending_path(&fixture.system.paths.host.firewall);
        std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
        std::fs::write(&pending, "rules").unwrap();
        fixture
    }

    fn saved_rules(fixture: Fixture) -> Fixture {
        std::fs::write(&fixture.system.paths.host.firewall, "old").unwrap();
        with_firewall_window(fixture)
    }

    fn openrc_window() -> Fixture {
        let fixture = openrc();
        fixture
            .runner()
            .fail_next("/sbin/start-stop-daemon", Some(3));
        fixture
    }

    fn with_login() -> Fixture {
        let fixture = Fixture::new();
        login(&fixture, 1000, "/bin/bash", Some("ssh-ed25519 AAAA me\n"));
        fixture
    }

    fn openrc_login() -> Fixture {
        let mut fixture = with_login();
        fixture.system.init = Init::OpenRc;
        fixture
    }

    fn with_unattended() -> Fixture {
        let fixture = Fixture::new();
        std::fs::write(&fixture.system.paths.host.unattended, "").unwrap();
        fixture
    }

    fn with_crond() -> Fixture {
        let fixture = openrc();
        std::fs::write(&fixture.system.paths.host.crond, "").unwrap();
        fixture.runner().fail_next("/sbin/rc-service", Some(3));
        fixture
    }

    fn with_fstab() -> Fixture {
        let fixture = Fixture::new();
        std::fs::write(
            &fixture.system.paths.host.fstab,
            "UUID=x / ext4 defaults 0 1",
        )
        .unwrap();
        fixture
    }

    /// A request goes through the same steps on a clean run and when any
    /// one command fails to start, exits with a code or times out: it
    /// stops with an answer, never with `Done`, except for the commands
    /// that only ask a question the request is built to hear "no" to.
    #[tokio::test]
    async fn a_failing_command_stops_every_step_that_depends_on_it() {
        type Case = (
            &'static str,
            Box<dyn Fn() -> Fixture>,
            HelperRequest,
            Option<&'static str>,
        );
        let step = |step| harden_request(step);
        let cases: Vec<Case> = vec![
            (
                "apply",
                Box::new(|| with_firewall_window(Fixture::new())),
                apply(22),
                Some("is-active"),
            ),
            (
                "apply-saved",
                Box::new(|| saved_rules(Fixture::new())),
                apply(22),
                Some("is-active"),
            ),
            (
                "apply-openrc",
                Box::new(openrc_window),
                apply(22),
                Some("--status"),
            ),
            (
                "confirm",
                Box::new(|| pending_rules(Fixture::new())),
                HelperRequest::ConfirmFirewall,
                None,
            ),
            (
                "confirm-openrc",
                Box::new(|| pending_rules(openrc())),
                HelperRequest::ConfirmFirewall,
                None,
            ),
            (
                "sysctl",
                Box::new(Fixture::new),
                step(HardenStep::Sysctl),
                None,
            ),
            (
                "sysctl-openrc",
                Box::new(openrc),
                step(HardenStep::Sysctl),
                None,
            ),
            (
                "updates",
                Box::new(with_unattended),
                step(HardenStep::AutoUpdates),
                None,
            ),
            (
                "updates-openrc",
                Box::new(with_crond),
                step(HardenStep::AutoUpdates),
                Some("crond status"),
            ),
            ("swap", Box::new(with_fstab), step(HardenStep::Swap), None),
            ("ssh", Box::new(with_login), step(HardenStep::Ssh), None),
            (
                "ssh-openrc",
                Box::new(openrc_login),
                step(HardenStep::Ssh),
                None,
            ),
        ];
        for (name, setup, request, question) in cases {
            let (clean, walked) = Fixture::walk(setup, &request).await;
            assert_eq!(clean, HelperResponse::Done, "{name}");
            assert!(!walked.is_empty(), "{name}");
            for (line, response) in walked {
                let asks = question.is_some_and(|q| line.contains(q));
                assert_eq!(
                    response == HelperResponse::Done,
                    asks,
                    "{name}: {line}: {response:?}"
                );
            }
        }
    }

    /// A path below a regular file: every look at it fails with an error
    /// that is not "not found".
    fn below_a_file(fixture: &Fixture) -> PathBuf {
        let file = fixture.dir.path().join("a-file");
        std::fs::write(&file, "").unwrap();
        file.join("below")
    }

    #[tokio::test]
    async fn a_path_that_cannot_be_looked_at_is_an_error_not_an_absence() {
        let mut fixture = Fixture::new();
        let path = below_a_file(&fixture);

        let error = exists(path.clone()).await.unwrap_err();
        assert!(error.detail.contains("looking at"), "{error:?}");

        fixture.system.paths.host.sshd.clone_from(&path);
        login(&fixture, 1000, "/bin/bash", Some("ssh-ed25519 AAAA me\n"));
        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;
        assert_eq!(response, failed(HelperFailure::Io));
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_path_without_a_directory_or_name_is_refused_everywhere() {
        let root = Path::new("/");
        let error = write_text(root, String::new(), 0o600).await.unwrap_err();
        assert!(error.detail.contains("no directory or name"), "{error:?}");
        // Taking a file back that has no place is a no-op.
        restore(root, Some(b"old".to_vec())).await.unwrap();
        // A file that was not there and is not now cannot be removed.
        let fixture = Fixture::new();
        let missing = fixture.dir.path().join("none");
        restore(&missing, None).await.unwrap_err();
        let below = below_a_file(&fixture);
        let error = write_text(&below, String::new(), 0o600).await.unwrap_err();
        assert!(error.detail.contains("creating"), "{error:?}");
    }

    #[tokio::test]
    async fn fstab_is_made_read_and_appended_to_whatever_it_holds() {
        for (before, expected) in [
            (None, "SWAP none swap sw 0 0\n"),
            (Some("a\n"), "a\nSWAP none swap sw 0 0\n"),
            (Some("a"), "a\nSWAP none swap sw 0 0\n"),
        ] {
            let fixture = Fixture::new();
            let fstab = fixture.system.paths.host.fstab.clone();
            if let Some(text) = before {
                std::fs::write(&fstab, text).unwrap();
            }
            add_to_fstab(&fixture.system, PathBuf::from("SWAP"))
                .await
                .unwrap();
            assert_eq!(std::fs::read_to_string(&fstab).unwrap(), expected);
        }
        let mut fixture = Fixture::new();
        fixture.system.paths.host.fstab = PathBuf::from("/");
        let error = add_to_fstab(&fixture.system, PathBuf::from("SWAP"))
            .await
            .unwrap_err();
        assert!(error.detail.contains("reading"), "{error:?}");
        fixture.system.paths.host.fstab = PathBuf::new();
        let error = add_to_fstab(&fixture.system, PathBuf::from("SWAP"))
            .await
            .unwrap_err();
        assert!(error.detail.contains("no directory"), "{error:?}");
    }

    #[tokio::test]
    async fn a_swap_file_without_a_directory_is_made_where_it_is() {
        let mut fixture = Fixture::new();
        fixture.system.paths.host.swap = PathBuf::from("rakitra-test-swap-never-made");
        std::fs::write(&fixture.system.paths.host.fstab, "").unwrap();
        fixture.runner().fail_next("fallocate", Some(1));
        let response = fixture.ask(harden_request(HardenStep::Swap)).await;
        assert_eq!(response, failed(HelperFailure::CommandFailed));
    }

    #[tokio::test]
    async fn a_way_back_that_cannot_be_stopped_does_not_hide_the_failed_load() {
        let fixture = Fixture::new();
        fixture.runner().fail_next(TIMER, Some(3));
        fixture.runner().fail_next("nft -f", Some(1));
        fixture.runner().fail_next(STOP, Some(1));

        let response = fixture.ask(apply(22)).await;

        assert_eq!(response, failed(HelperFailure::CommandFailed));
    }

    #[tokio::test]
    async fn a_firewall_already_added_to_the_runlevel_is_not_added_again() {
        let fixture = pending_rules(openrc());
        let link = fixture.system.paths.runlevel.join(OPENRC_FIREWALL);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::fs::write(link, "").unwrap();

        let response = fixture.ask(HelperRequest::ConfirmFirewall).await;

        assert_eq!(response, HelperResponse::Done);
        assert!(!fixture.ran().iter().any(|line| line.contains("rc-update")));
    }

    #[tokio::test]
    async fn crond_that_runs_and_is_added_needs_neither_add_nor_start() {
        let fixture = openrc();
        std::fs::write(&fixture.system.paths.host.crond, "").unwrap();
        let link = fixture.system.paths.runlevel.join("crond");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::fs::write(link, "").unwrap();

        let response = fixture.ask(harden_request(HardenStep::AutoUpdates)).await;

        assert_eq!(response, HelperResponse::Done);
        assert_eq!(fixture.ran(), ["/sbin/rc-service crond status"]);
    }

    #[tokio::test]
    async fn only_real_logins_with_a_readable_key_file_count() {
        let fixture = Fixture::new();
        let home = |name: &str, keys: Option<&str>| {
            let home = fixture.dir.path().join(name);
            std::fs::create_dir_all(home.join(".ssh")).unwrap();
            if let Some(keys) = keys {
                std::fs::write(home.join(".ssh/authorized_keys"), keys).unwrap();
            }
            home
        };
        let unreadable = home("unreadable", Some("ssh-ed25519 AAAA me\n"));
        std::fs::set_permissions(
            unreadable.join(".ssh/authorized_keys"),
            std::fs::Permissions::from_mode(0o0),
        )
        .unwrap();
        let good = home("good", Some("ecdsa-sha2-nistp256 AAAA me\n"));
        let relative = "rel";
        fixture.passwd(&format!(
            "short:x:1\nnobody:x:abc:1::{0}:/bin/bash\nrel:x:1000:1000::{relative}:/bin/bash\n\
             u:x:1001:1001::{1}:/bin/bash\nroot:x:0:0::{2}:/bin/bash\n",
            good.display(),
            unreadable.display(),
            good.display()
        ));

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, HelperResponse::Done);
    }

    #[tokio::test]
    async fn a_passwd_that_cannot_be_read_stops_the_ssh_step() {
        let fixture = Fixture::new();
        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;
        assert_eq!(response, failed(HelperFailure::Io));
    }

    #[tokio::test]
    async fn openrc_uses_the_paths_of_alpine() {
        let mut fixture = Fixture::new();
        fixture.system.init = Init::OpenRc;

        let response = fixture.ask(harden_request(HardenStep::Sysctl)).await;

        assert_eq!(response, HelperResponse::Done);
        assert!(fixture.ran()[0].starts_with("/sbin/sysctl -e -q -p "));
    }

    #[test]
    fn the_real_places_are_fixed() {
        let host = HostPaths::system();

        assert_eq!(host.firewall, Path::new("/etc/rakitra/firewall.nft"));
        assert_eq!(
            host.sshd,
            Path::new("/etc/ssh/sshd_config.d/00-rakitra.conf")
        );
        assert_eq!(host.swap, Path::new("/var/swap/rakitra.swap"));
        assert_eq!(
            pending_path(&host.firewall),
            Path::new("/etc/rakitra/firewall.nft.pending")
        );
    }

    #[tokio::test]
    async fn a_key_far_down_a_long_authorized_keys_file_is_still_found() {
        let fixture = Fixture::new();
        // Past 2 KiB of comments, well inside the 64 KiB that are read.
        let keys = format!("{}ssh-ed25519 AAAA me\n", "# note\n".repeat(400));
        login(&fixture, 1000, "/bin/bash", Some(&keys));

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, HelperResponse::Done);
    }

    #[tokio::test]
    async fn an_sshd_config_that_cannot_be_read_stops_the_ssh_step() {
        let fixture = Fixture::new();
        login(&fixture, 1000, "/bin/bash", Some("ssh-ed25519 AAAA me\n"));
        // A directory where the file goes: reading it is an error, not absence.
        std::fs::create_dir_all(&fixture.system.paths.host.sshd).unwrap();

        let response = fixture.ask(harden_request(HardenStep::Ssh)).await;

        assert_eq!(response, failed(HelperFailure::Io));
        assert!(fixture.ran().is_empty(), "{:?}", fixture.ran());
    }

    #[test]
    fn a_directory_that_cannot_be_flushed_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        sync_parent(&dir.path().join("file")).unwrap();
        assert!(sync_parent(&dir.path().join("gone/file")).is_err());
        assert!(sync_parent(Path::new("/")).is_ok());
    }
}
