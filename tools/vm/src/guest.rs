//! One VM booted from a pinned image (ADR 0006): a fresh overlay disk, a
//! cloud-init seed with keys made for this run, user-mode networking that
//! reaches nothing but the forwarded SSH port, and SSH with a pinned host
//! key as the only way in.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::exec::{Cmd, ExecError, Output, Process, Runner};
use crate::tools::{ToolError, Tools};

/// How large a VM's disk may grow. The images' own sizes, from 0.4 to
/// 3.5 GiB, do not hold both Podman and Docker.
const DISK_SIZE: &str = "8G";

/// The label cloud-init's `NoCloud` source looks for on the seed disk.
const SEED_LABEL: &str = "CIDATA";

/// The user the harness logs in as.
const USER: &str = "root";

/// How the guest CPU runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accel {
    /// Hardware virtualisation through `/dev/kvm`.
    Kvm,
    /// Emulation: no KVM needed, many times slower.
    Tcg,
}

/// The VM's size and acceleration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// Virtual CPUs.
    pub cpus: u8,
    /// RAM in MiB.
    pub memory_mib: u32,
    /// How the CPU runs.
    pub accel: Accel,
}

impl Default for Spec {
    /// The target minimum server: 1 vCPU, 512 MiB (docs/09-platform-support.md).
    fn default() -> Self {
        Self {
            cpus: 1,
            memory_mib: 512,
            accel: Accel::Kvm,
        }
    }
}

/// How long each stage may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Attempts to log in while the VM boots.
    pub boot_attempts: u32,
    /// The pause between two of those attempts.
    pub retry: Duration,
    /// How often a scenario looks for something it waits on, with
    /// [`Vm::pause`] between: about two minutes with KVM.
    pub wait_attempts: u32,
    /// One login attempt.
    pub probe: Duration,
    /// Waiting for cloud-init to finish.
    pub ready: Duration,
    /// One command in the VM.
    pub command: Duration,
    /// Waiting for the VM to power off.
    pub shutdown: Duration,
}

impl Timeouts {
    /// The timeouts for `accel`: emulation gets ten times as long.
    #[must_use]
    pub const fn for_accel(accel: Accel) -> Self {
        let (boot_attempts, wait_attempts, ready, command, shutdown) = match accel {
            Accel::Kvm => (90, 60, 5, 2, 1),
            Accel::Tcg => (900, 600, 50, 20, 10),
        };
        Self {
            boot_attempts,
            wait_attempts,
            retry: Duration::from_secs(2),
            probe: Duration::from_secs(20),
            ready: Duration::from_mins(ready),
            command: Duration::from_mins(command),
            shutdown: Duration::from_mins(shutdown),
        }
    }
}

/// What a VM is booted from and where its files go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boot<'a> {
    /// The verified base image. It is never written to.
    pub image: &'a Path,
    /// A private directory for this run: keys, seed and overlay disk.
    pub run_dir: &'a Path,
    /// Where the console, QEMU and session logs are written.
    pub log_dir: &'a Path,
    /// Size and acceleration.
    pub spec: Spec,
    /// Stage timeouts.
    pub timeouts: Timeouts,
}

/// Why a VM could not be booted or used.
#[derive(Debug, Error)]
pub enum VmError {
    /// A host program is missing.
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// A host program could not be run.
    #[error(transparent)]
    Exec(#[from] ExecError),
    /// A host program failed.
    #[error("{command} failed ({code:?}): {stderr}")]
    Host {
        /// The command.
        command: String,
        /// Its exit code.
        code: Option<i32>,
        /// What it said.
        stderr: String,
    },
    /// A file of this run cannot be written or read.
    #[error("cannot use {}", path.display())]
    File {
        /// The file.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// A key file does not hold what ssh-keygen writes.
    #[error("{} is not an ssh-keygen ed25519 key file", path.display())]
    Key {
        /// The file.
        path: PathBuf,
    },
    /// A path QEMU cannot be given safely: not UTF-8, or with a comma,
    /// which QEMU's option syntax would read as a separator.
    #[error("{} cannot be passed to QEMU: it must be UTF-8 without commas", path.display())]
    Path {
        /// The path.
        path: PathBuf,
    },
    /// No local port could be reserved for SSH.
    #[error("cannot reserve a local port for SSH")]
    Port(#[source] io::Error),
    /// QEMU exited while the VM booted.
    #[error("QEMU exited while the VM booted; see {}", log.display())]
    QemuExited {
        /// Its log.
        log: PathBuf,
    },
    /// The VM did not answer SSH in time.
    #[error("the VM did not answer SSH after {attempts} attempts; see {}", log.display())]
    BootTimeout {
        /// The attempts made.
        attempts: u32,
        /// The console log.
        log: PathBuf,
    },
    /// An argument cannot be sent to the VM's shell.
    #[error("{arg:?} cannot be sent to the VM: it holds a NUL byte")]
    Arg {
        /// The argument.
        arg: String,
    },
    /// A command in the VM failed.
    #[error("`{command}` failed in the VM ({code:?}): {stderr}")]
    Remote {
        /// The command.
        command: String,
        /// Its exit code.
        code: Option<i32>,
        /// What it said.
        stderr: String,
    },
    /// The VM did not power off in time and was killed.
    #[error("the VM did not power off in time and was killed")]
    Shutdown,
}

/// `arg` quoted for a POSIX shell: inside single quotes, with each single
/// quote written as `'\''`. SSH hands the command line to the login shell
/// in the VM, so every argument goes through this.
///
/// # Errors
///
/// [`VmError::Arg`] for a NUL byte, which no shell argument can hold.
pub fn quote(arg: &str) -> Result<String, VmError> {
    if arg.contains('\0') {
        return Err(VmError::Arg {
            arg: arg.to_owned(),
        });
    }
    Ok(format!("'{}'", arg.replace('\'', r"'\''")))
}

/// The command line for `args`, every argument quoted.
fn command_line(args: &[&str]) -> Result<String, VmError> {
    Ok(args
        .iter()
        .map(|arg| quote(arg))
        .collect::<Result<Vec<_>, _>>()?
        .join(" "))
}

/// A path as QEMU option text.
fn qemu_path(path: &Path) -> Result<&str, VmError> {
    path.to_str()
        .filter(|text| !text.contains(','))
        .ok_or_else(|| VmError::Path {
            path: path.to_owned(),
        })
}

/// QEMU's arguments: nothing but the disks, the forwarded SSH port, a
/// random number source and a serial console into `console`. The QEMU
/// process is confined by its seccomp sandbox.
///
/// # Errors
///
/// [`VmError::Path`] when a path cannot be passed to QEMU.
pub fn qemu_args(
    spec: Spec,
    disk: &Path,
    seed: &Path,
    console: &Path,
    port: u16,
) -> Result<Vec<OsString>, VmError> {
    let (accel, cpu) = match spec.accel {
        Accel::Kvm => ("kvm", "host"),
        Accel::Tcg => ("tcg", "max"),
    };
    let args = [
        "-name".to_owned(),
        "rakitra-vm".to_owned(),
        "-machine".to_owned(),
        format!("q35,accel={accel}"),
        "-cpu".to_owned(),
        cpu.to_owned(),
        "-smp".to_owned(),
        spec.cpus.to_string(),
        "-m".to_owned(),
        spec.memory_mib.to_string(),
        "-nodefaults".to_owned(),
        "-no-user-config".to_owned(),
        // A reboot the harness did not ask for is a failure: QEMU exits
        // instead, and the boot stops at once.
        "-no-reboot".to_owned(),
        "-display".to_owned(),
        "none".to_owned(),
        // Debian 13's GRUB resets the machine when it finds no display
        // adapter; nothing is shown on it.
        "-vga".to_owned(),
        "std".to_owned(),
        "-sandbox".to_owned(),
        "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny".to_owned(),
        "-serial".to_owned(),
        format!("file:{}", qemu_path(console)?),
        "-drive".to_owned(),
        format!("if=virtio,format=qcow2,file={}", qemu_path(disk)?),
        "-drive".to_owned(),
        format!(
            "if=virtio,format=raw,readonly=on,file.driver=vvfat,file.dir={},file.label={SEED_LABEL}",
            qemu_path(seed)?
        ),
        "-netdev".to_owned(),
        format!("user,id=net0,restrict=on,hostfwd=tcp:127.0.0.1:{port}-:22"),
        "-device".to_owned(),
        "virtio-net-pci,netdev=net0".to_owned(),
        "-device".to_owned(),
        "virtio-rng-pci".to_owned(),
    ];
    Ok(args.into_iter().map(OsString::from).collect())
}

/// An OpenSSH public key line: `ssh-ed25519 <base64> [comment]`, reduced
/// to its first two fields.
fn public_key(text: &str) -> Option<String> {
    let mut fields = text.split_ascii_whitespace();
    let (kind, key) = (fields.next()?, fields.next()?);
    let base64 = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=');
    (kind == "ssh-ed25519" && key.bytes().all(base64)).then(|| format!("{kind} {key}"))
}

/// An OpenSSH private key file, checked to hold nothing but its armour
/// and base64 lines, so it can go into YAML as a literal block.
fn private_key(text: &str) -> Option<&str> {
    let body = text
        .strip_prefix("-----BEGIN OPENSSH PRIVATE KEY-----\n")?
        .strip_suffix("-----END OPENSSH PRIVATE KEY-----\n")?;
    let base64 = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'\n');
    (!body.is_empty() && body.bytes().all(base64)).then_some(text)
}

/// The `NoCloud` `user-data`: root may log in with `client` only, the SSH
/// host key is `host`, passwords are off.
///
/// `ssh_genkeytypes` names ed25519 because recent cloud-init refuses an
/// empty list; the ed25519 key is the one given, so none is generated.
/// Root's password is `*`: no password matches it, yet OpenSSH without PAM
/// (Alpine) does not count the account as locked, as it does for `!`.
/// Host keys are not printed to the console: they are pinned instead, and
/// Alpine's image lacks the helper that prints them.
#[must_use]
pub fn user_data(client: &str, host_private: &str, host_public: &str) -> String {
    let mut text = String::from(
        "#cloud-config\n\
         disable_root: false\n\
         ssh_pwauth: false\n\
         ssh_deletekeys: true\n\
         ssh_genkeytypes: [ed25519]\n\
         ssh:\n  emit_keys_to_console: false\n\
         ssh_keys:\n  ed25519_private: |\n",
    );
    for line in host_private.lines() {
        // Writing to a String cannot fail.
        let _ = writeln!(text, "    {line}");
    }
    let _ = write!(
        text,
        "  ed25519_public: {host_public}\n\
         users:\n  - name: {USER}\n    lock_passwd: false\n    hashed_passwd: \"*\"\n\
         \x20   ssh_authorized_keys:\n      - {client}\n"
    );
    text
}

/// The `NoCloud` `meta-data`.
#[must_use]
pub fn meta_data() -> &'static str {
    "instance-id: rakitra-vm\nlocal-hostname: rakitra-vm\n"
}

/// A free port on 127.0.0.1, for QEMU to forward to the VM's SSH.
fn free_port() -> Result<u16, VmError> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(VmError::Port)?;
    Ok(listener.local_addr().map_err(VmError::Port)?.port())
}

/// Runs a host command that must succeed.
fn host(runner: &mut dyn Runner, cmd: &Cmd, timeout: Duration) -> Result<(), VmError> {
    let output = runner.run(cmd, timeout)?;
    if output.success() {
        return Ok(());
    }
    Err(VmError::Host {
        command: cmd.display(),
        code: output.code,
        stderr: output.stderr_text().trim().to_owned(),
    })
}

/// Reads a file of this run.
fn read(path: &Path) -> Result<String, VmError> {
    fs::read_to_string(path).map_err(|source| VmError::File {
        path: path.to_owned(),
        source,
    })
}

/// Writes a file of this run.
fn write(path: &Path, text: &str) -> Result<(), VmError> {
    fs::write(path, text).map_err(|source| VmError::File {
        path: path.to_owned(),
        source,
    })
}

/// A booted VM. Dropping it kills QEMU.
pub struct Vm<'r> {
    runner: &'r mut dyn Runner,
    qemu: Box<dyn Process>,
    /// How QEMU was started and where it logs, to start it again.
    command: (Cmd, PathBuf),
    ssh: Cmd,
    session: File,
    console: PathBuf,
    timeouts: Timeouts,
}

impl std::fmt::Debug for Vm<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vm")
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
    }
}

impl<'r> Vm<'r> {
    /// Boots a VM and waits until it can be used: SSH answers and
    /// cloud-init is done.
    ///
    /// # Errors
    ///
    /// [`VmError`] for whichever stage failed; the logs in `boot.log_dir`
    /// tell more.
    pub fn boot(
        runner: &'r mut dyn Runner,
        tools: &Tools,
        boot: &Boot<'_>,
    ) -> Result<Self, VmError> {
        let quick = boot.timeouts.command;
        let keygen = tools.find("ssh-keygen")?;
        for name in ["client", "host"] {
            let cmd = Cmd::new(&keygen)
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "rakitra-vm", "-f"])
                .arg(boot.run_dir.join(name));
            host(runner, &cmd, quick)?;
        }
        let key = |name: &str| boot.run_dir.join(name);
        let client = public_key(&read(&key("client.pub"))?).ok_or_else(|| VmError::Key {
            path: key("client.pub"),
        })?;
        let host_public = public_key(&read(&key("host.pub"))?).ok_or_else(|| VmError::Key {
            path: key("host.pub"),
        })?;
        let host_private = read(&key("host"))?;
        let host_private =
            private_key(&host_private).ok_or_else(|| VmError::Key { path: key("host") })?;

        let seed = boot.run_dir.join("seed");
        fs::create_dir(&seed).map_err(|source| VmError::File {
            path: seed.clone(),
            source,
        })?;
        write(&seed.join("meta-data"), meta_data())?;
        write(
            &seed.join("user-data"),
            &user_data(&client, host_private, &host_public),
        )?;

        let disk = boot.run_dir.join("disk.qcow2");
        let image = qemu_path(boot.image)?;
        let overlay = Cmd::new(tools.find("qemu-img")?)
            .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", image])
            .arg(&disk)
            .arg(DISK_SIZE);
        host(runner, &overlay, quick)?;

        let port = free_port()?;
        let known_hosts = boot.run_dir.join("known_hosts");
        write(&known_hosts, &format!("[127.0.0.1]:{port} {host_public}\n"))?;
        let console = boot.log_dir.join("console.log");
        let qemu = Cmd::new(tools.find("qemu-system-x86_64")?)
            .args(qemu_args(boot.spec, &disk, &seed, &console, port)?);
        let ssh = Cmd::new(tools.find("ssh")?)
            .args(["-F", "/dev/null", "-i"])
            .arg(key("client"))
            .args(["-p", &port.to_string()])
            .args(["-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes"])
            .args([
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
            ])
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", known_hosts.display()))
            .args([
                "-o",
                "HostKeyAlgorithms=ssh-ed25519",
                "-o",
                "ConnectTimeout=5",
            ])
            .args(["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"])
            .args(["-o", "LogLevel=ERROR"])
            .arg(format!("{USER}@127.0.0.1"))
            .arg("--");
        let session_path = boot.log_dir.join("session.log");
        let session = File::create(&session_path).map_err(|source| VmError::File {
            path: session_path,
            source,
        })?;

        let qemu_log = boot.log_dir.join("qemu.log");
        let process = runner.start(&qemu, &qemu_log)?;
        let mut vm = Self {
            runner,
            qemu: process,
            command: (qemu, qemu_log),
            ssh,
            session,
            console,
            timeouts: boot.timeouts,
        };
        let qemu_log = vm.command.1.clone();
        vm.wait_for_ssh(&qemu_log)?;
        vm.check_within(&["cloud-init", "status", "--wait"], vm.timeouts.ready)?;
        Ok(vm)
    }

    /// Tries to log in until it works, QEMU exits or the attempts run out.
    fn wait_for_ssh(&mut self, qemu_log: &Path) -> Result<(), VmError> {
        let probe = self.ssh.clone().arg(quote("true")?);
        for _ in 0..self.timeouts.boot_attempts {
            if self.qemu.has_exited()? {
                return Err(VmError::QemuExited {
                    log: qemu_log.to_owned(),
                });
            }
            match self.runner.run(&probe, self.timeouts.probe) {
                Ok(output) if output.success() => return Ok(()),
                // Refused or timed out: the VM is still booting.
                Ok(_) | Err(ExecError::TimedOut { .. }) => {}
                Err(error) => return Err(error.into()),
            }
            self.runner.pause(self.timeouts.retry);
        }
        Err(VmError::BootTimeout {
            attempts: self.timeouts.boot_attempts,
            log: self.console.clone(),
        })
    }

    /// Runs `cmd` on the host, for a scenario that has to fetch something
    /// while the VM is up.
    ///
    /// # Errors
    ///
    /// [`VmError`] when the program cannot be run or takes too long.
    pub fn host(&mut self, cmd: &Cmd, timeout: Duration) -> Result<Output, VmError> {
        Ok(self.runner.run(cmd, timeout)?)
    }

    /// Runs `args` in the VM as root and returns how it ended, whatever
    /// its exit code. `stdin`, when given, is fed to it.
    ///
    /// # Errors
    ///
    /// [`VmError`] when SSH cannot be run or an argument cannot be sent.
    pub fn exec(&mut self, args: &[&str], stdin: Option<&Path>) -> Result<Output, VmError> {
        self.exec_with(args, stdin, self.timeouts.command)
    }

    fn exec_with(
        &mut self,
        args: &[&str],
        stdin: Option<&Path>,
        timeout: Duration,
    ) -> Result<Output, VmError> {
        let line = command_line(args)?;
        let mut cmd = self.ssh.clone().arg(&line);
        if let Some(path) = stdin {
            cmd = cmd.stdin(path);
        }
        let output = self.runner.run(&cmd, timeout)?;
        // The session log is for people reading a failure; one that cannot
        // be written must not turn a passing run into a failing one.
        let _ = write!(
            self.session,
            "$ {line}\n[exit {:?}]\n{}{}",
            output.code,
            output.stdout_text(),
            output.stderr_text()
        );
        Ok(output)
    }

    /// Runs `args` in the VM, which must succeed, and returns its stdout.
    ///
    /// # Errors
    ///
    /// [`VmError::Remote`] when it fails, or as [`Vm::exec`].
    pub fn check(&mut self, args: &[&str]) -> Result<String, VmError> {
        self.check_within(args, self.timeouts.command)
    }

    pub(crate) fn check_within(
        &mut self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, VmError> {
        let output = self.exec_with(args, None, timeout)?;
        if output.success() {
            return Ok(output.stdout_text());
        }
        Err(VmError::Remote {
            command: args.join(" "),
            code: output.code,
            stderr: output.stderr_text().trim().to_owned(),
        })
    }

    /// Runs a test such as `test -d <dir>` in the VM: exit 0 is true,
    /// exit 1 false.
    ///
    /// # Errors
    ///
    /// [`VmError::Remote`] for any other exit, or as [`Vm::exec`].
    pub fn probe(&mut self, args: &[&str]) -> Result<bool, VmError> {
        let output = self.exec(args, None)?;
        match output.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            code => Err(VmError::Remote {
                command: args.join(" "),
                code,
                stderr: output.stderr_text().trim().to_owned(),
            }),
        }
    }

    /// Copies the local file `local` to `remote` in the VM, as an
    /// executable (`0755`).
    ///
    /// # Errors
    ///
    /// [`VmError`] when the copy or the `chmod` fails.
    pub fn upload(&mut self, local: &Path, remote: &str) -> Result<(), VmError> {
        self.put(local, remote, "0755")
    }

    /// Copies the local file `local` to `remote` in the VM, with `mode`.
    ///
    /// # Errors
    ///
    /// [`VmError`] when the copy or the `chmod` fails.
    pub fn put(&mut self, local: &Path, remote: &str, mode: &str) -> Result<(), VmError> {
        let target = format!("of={remote}");
        let output = self.exec(&["dd", &target, "bs=65536"], Some(local))?;
        if !output.success() {
            return Err(VmError::Remote {
                command: format!("dd {target}"),
                code: output.code,
                stderr: output.stderr_text().trim().to_owned(),
            });
        }
        self.check(&["chmod", mode, remote])?;
        Ok(())
    }

    /// Waits as long as between two login attempts while booting, before a
    /// scenario tries again.
    pub fn pause(&mut self) {
        self.runner.pause(self.timeouts.retry);
    }

    /// How often a scenario looks for something before giving up, with
    /// [`Vm::pause`] between.
    #[must_use]
    pub const fn wait_attempts(&self) -> u32 {
        self.timeouts.wait_attempts
    }

    /// Powers the VM off, starts it again from the same disk and waits
    /// until it can be logged in to. QEMU runs with `-no-reboot`, so that a
    /// reset nobody asked for ends the run; a wanted reboot is this.
    ///
    /// # Errors
    ///
    /// [`VmError::Shutdown`] when it does not power off, or as
    /// [`Vm::boot`].
    pub fn reboot(&mut self) -> Result<(), VmError> {
        self.power_off()?;
        let (command, log) = self.command.clone();
        self.qemu = self.runner.start(&command, &log)?;
        self.wait_for_ssh(&log)?;
        self.check_within(&["cloud-init", "status", "--wait"], self.timeouts.ready)?;
        Ok(())
    }

    fn power_off(&mut self) -> Result<(), VmError> {
        // The connection usually drops while poweroff runs, so its result
        // says nothing; whether QEMU exits does.
        let _ = self.exec(&["poweroff"], None);
        if self.qemu.wait(self.timeouts.shutdown)? {
            return Ok(());
        }
        self.qemu.kill()?;
        Err(VmError::Shutdown)
    }

    /// Powers the VM off, and kills QEMU if it does not exit in time.
    ///
    /// # Errors
    ///
    /// [`VmError::Shutdown`] when QEMU had to be killed.
    pub fn shutdown(mut self) -> Result<(), VmError> {
        self.power_off()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::fake::{FakeRunner, Life, failed, fake_tools, ok};
    use rakitra_testkit::strategy::WEIRD;

    const CLIENT_PUB: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIClient+/= rakitra-vm\n";
    const HOST_PUB: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHost rakitra-vm\n";
    const HOST_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk=\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";

    #[test]
    fn quote_wraps_in_single_quotes() {
        assert_eq!(quote("ls").unwrap(), "'ls'");
        assert_eq!(quote("").unwrap(), "''");
        assert_eq!(quote("it's").unwrap(), r"'it'\''s'");
        assert_eq!(
            quote("$(id); `x` | y && z\n").unwrap(),
            "'$(id); `x` | y && z\n'"
        );
    }

    #[test]
    fn quote_survives_the_weird_input_catalogue_in_a_real_shell() {
        // What /bin/sh makes of each quoted sample must be the sample.
        for sample in WEIRD.iter().filter(|sample| !sample.contains('\0')) {
            let output = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("printf %s {}", quote(sample).unwrap())])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                *sample,
                "{sample:?}"
            );
        }
    }

    #[test]
    fn quote_refuses_a_nul_byte() {
        assert!(matches!(quote("a\0b"), Err(VmError::Arg { ref arg }) if arg == "a\0b"));
        assert!(command_line(&["ok", "a\0b"]).is_err());
    }

    #[test]
    fn command_line_quotes_every_argument() {
        assert_eq!(
            command_line(&["test", "-d", "/run/x y"]).unwrap(),
            "'test' '-d' '/run/x y'"
        );
        assert_eq!(command_line(&[]).unwrap(), "");
    }

    #[test]
    fn qemu_args_isolate_the_vm() {
        let args = qemu_args(
            Spec::default(),
            Path::new("/r/disk.qcow2"),
            Path::new("/r/seed"),
            Path::new("/l/console.log"),
            40022,
        )
        .unwrap();
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "-name",
                "rakitra-vm",
                "-machine",
                "q35,accel=kvm",
                "-cpu",
                "host",
                "-smp",
                "1",
                "-m",
                "512",
                "-nodefaults",
                "-no-user-config",
                "-no-reboot",
                "-display",
                "none",
                "-vga",
                "std",
                "-sandbox",
                "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny",
                "-serial",
                "file:/l/console.log",
                "-drive",
                "if=virtio,format=qcow2,file=/r/disk.qcow2",
                "-drive",
                "if=virtio,format=raw,readonly=on,file.driver=vvfat,file.dir=/r/seed,file.label=CIDATA",
                "-netdev",
                "user,id=net0,restrict=on,hostfwd=tcp:127.0.0.1:40022-:22",
                "-device",
                "virtio-net-pci,netdev=net0",
                "-device",
                "virtio-rng-pci",
            ]
        );
    }

    #[test]
    fn qemu_args_emulate_without_kvm_and_take_the_size() {
        let spec = Spec {
            cpus: 2,
            memory_mib: 1024,
            accel: Accel::Tcg,
        };
        let args = qemu_args(spec, Path::new("/d"), Path::new("/s"), Path::new("/c"), 1).unwrap();
        let text: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            &text[2..10],
            [
                "-machine",
                "q35,accel=tcg",
                "-cpu",
                "max",
                "-smp",
                "2",
                "-m",
                "1024"
            ]
        );
    }

    #[test]
    fn qemu_args_refuse_paths_qemu_would_misread() {
        use std::os::unix::ffi::OsStrExt;
        let comma = Path::new("/r/a,file=/etc/shadow");
        let not_utf8 = Path::new(std::ffi::OsStr::from_bytes(b"/r/\xff"));
        for (disk, seed, console) in [
            (comma, Path::new("/s"), Path::new("/c")),
            (Path::new("/d"), comma, Path::new("/c")),
            (Path::new("/d"), Path::new("/s"), comma),
            (not_utf8, Path::new("/s"), Path::new("/c")),
        ] {
            let error = qemu_args(Spec::default(), disk, seed, console, 1).unwrap_err();
            assert!(
                matches!(error, VmError::Path { .. }),
                "{disk:?} {seed:?} {console:?}"
            );
        }
    }

    #[test]
    fn public_key_keeps_type_and_key_only() {
        assert_eq!(
            public_key(CLIENT_PUB).unwrap(),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIClient+/="
        );
        assert_eq!(public_key("ssh-ed25519 AAAA").unwrap(), "ssh-ed25519 AAAA");
    }

    #[test]
    fn public_key_refuses_other_types_and_odd_text() {
        for text in [
            "",
            "ssh-ed25519",
            "ssh-rsa AAAA",
            "ssh-ed25519 AAAA\nssh-ed25519 BBBB",
            "ssh-ed25519 AA:AA",
            "ssh-ed25519 AA\u{202e}AA",
            "ssh-ed25519 AA'AA",
        ] {
            if text == "ssh-ed25519 AAAA\nssh-ed25519 BBBB" {
                // Two lines: the second becomes the comment and is dropped.
                assert_eq!(public_key(text).unwrap(), "ssh-ed25519 AAAA");
                continue;
            }
            assert_eq!(public_key(text), None, "{text:?}");
        }
    }

    #[test]
    fn private_key_accepts_armoured_base64_only() {
        assert_eq!(private_key(HOST_KEY), Some(HOST_KEY));
        for text in [
            "",
            "-----BEGIN OPENSSH PRIVATE KEY-----\n-----END OPENSSH PRIVATE KEY-----\n",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----\n",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAA: x\n-----END OPENSSH PRIVATE KEY-----\n",
        ] {
            assert_eq!(private_key(text), None, "{text:?}");
        }
    }

    #[test]
    fn user_data_pins_the_host_key_and_authorises_only_the_client() {
        let text = user_data(
            "ssh-ed25519 CLIENT",
            "-----BEGIN X-----\nAAAA\n-----END X-----\n",
            "ssh-ed25519 HOST",
        );
        assert_eq!(
            text,
            "#cloud-config\n\
             disable_root: false\n\
             ssh_pwauth: false\n\
             ssh_deletekeys: true\n\
             ssh_genkeytypes: [ed25519]\n\
             ssh:\n  emit_keys_to_console: false\n\
             ssh_keys:\n  ed25519_private: |\n    -----BEGIN X-----\n    AAAA\n    -----END X-----\n\
             \x20 ed25519_public: ssh-ed25519 HOST\n\
             users:\n  - name: root\n    lock_passwd: false\n    hashed_passwd: \"*\"\n    ssh_authorized_keys:\n      - ssh-ed25519 CLIENT\n"
        );
        assert_eq!(
            meta_data(),
            "instance-id: rakitra-vm\nlocal-hostname: rakitra-vm\n"
        );
    }

    #[test]
    fn free_port_is_a_bindable_local_port() {
        let port = free_port().unwrap();
        assert_ne!(port, 0);
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    }

    #[test]
    fn timeouts_give_emulation_ten_times_as_long() {
        let kvm = Timeouts::for_accel(Accel::Kvm);
        let tcg = Timeouts::for_accel(Accel::Tcg);
        assert_eq!(kvm.boot_attempts, 90);
        assert_eq!(tcg.boot_attempts, 900);
        assert_eq!(kvm.wait_attempts, 60);
        assert_eq!(tcg.wait_attempts, 600);
        assert_eq!(kvm.ready, Duration::from_mins(5));
        assert_eq!(tcg.ready, Duration::from_mins(50));
        assert_eq!(kvm.command, Duration::from_mins(2));
        assert_eq!(tcg.command, Duration::from_mins(20));
        assert_eq!(kvm.shutdown, Duration::from_mins(1));
        assert_eq!(tcg.shutdown, Duration::from_mins(10));
        assert_eq!(kvm.retry, tcg.retry);
        assert_eq!(kvm.probe, tcg.probe);
    }

    #[test]
    fn spec_default_is_the_minimum_server() {
        assert_eq!(
            Spec::default(),
            Spec {
                cpus: 1,
                memory_mib: 512,
                accel: Accel::Kvm
            }
        );
    }

    /// SSH that logs in and runs anything.
    fn up(_: &Cmd) -> Output {
        ok("")
    }

    /// SSH that cannot connect.
    fn refused(_: &Cmd) -> Output {
        failed(255, "refused")
    }

    /// A fake host where ssh-keygen writes keys, qemu-img succeeds, and
    /// ssh answers through `ssh`.
    fn host_with(mut ssh: impl FnMut(&Cmd) -> Output + 'static) -> FakeRunner {
        FakeRunner::new(move |cmd| {
            let program = cmd.program().file_name().unwrap().to_str().unwrap();
            match program {
                "ssh-keygen" => {
                    let path = PathBuf::from(cmd.argv().last().unwrap());
                    let public = if path.ends_with("client") {
                        CLIENT_PUB
                    } else {
                        HOST_PUB
                    };
                    fs::write(&path, HOST_KEY).unwrap();
                    fs::write(path.with_extension("pub"), public).unwrap();
                    Ok(ok(""))
                }
                "qemu-img" => Ok(ok("")),
                "ssh" => Ok(ssh(cmd)),
                other => panic!("unexpected {other}"),
            }
        })
    }

    struct Dirs {
        tools_dir: rakitra_testkit::PrivateDir,
        tools: Tools,
        run: rakitra_testkit::PrivateDir,
        log: rakitra_testkit::PrivateDir,
    }

    fn dirs() -> Dirs {
        let (tools_dir, tools) = fake_tools();
        Dirs {
            tools_dir,
            tools,
            run: rakitra_testkit::private_dir().unwrap(),
            log: rakitra_testkit::private_dir().unwrap(),
        }
    }

    fn boot_of(dirs: &Dirs) -> Boot<'_> {
        Boot {
            image: Path::new("/images/base.qcow2"),
            run_dir: dirs.run.path(),
            log_dir: dirs.log.path(),
            spec: Spec::default(),
            timeouts: Timeouts {
                boot_attempts: 3,
                ..Timeouts::for_accel(Accel::Kvm)
            },
        }
    }

    /// The command line SSH was asked to run: its last argument.
    fn remote(cmd: &Cmd) -> String {
        cmd.argv().last().unwrap().to_string_lossy().into_owned()
    }

    /// Boots a VM whose SSH refuses twice, then drops it; the runner, to
    /// see what happened.
    fn boot_after_two_refusals(dirs: &Dirs) -> FakeRunner {
        let mut attempts = 0_u32;
        let mut runner = host_with(move |cmd| {
            if remote(cmd) == "'true'" {
                attempts = attempts.saturating_add(1);
                return if attempts < 3 {
                    failed(255, "refused")
                } else {
                    ok("")
                };
            }
            ok("status: done\n")
        });
        let vm = Vm::boot(&mut runner, &dirs.tools, &boot_of(dirs)).unwrap();
        drop(vm);
        runner
    }

    #[test]
    fn boot_makes_keys_and_an_overlay_then_retries_login_and_waits_for_cloud_init() {
        let dirs = dirs();
        let runner = boot_after_two_refusals(&dirs);
        let run = dirs.run.path();
        let names: Vec<_> = runner
            .calls
            .iter()
            .map(|cmd| cmd.program().file_name().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            [
                "ssh-keygen",
                "ssh-keygen",
                "qemu-img",
                "ssh",
                "ssh",
                "ssh",
                "ssh"
            ]
        );
        assert_eq!(
            runner.calls[0].argv(),
            [
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "rakitra-vm",
                "-f",
                run.join("client").to_str().unwrap()
            ]
        );
        assert_eq!(
            runner.calls[1].argv().last().unwrap(),
            run.join("host").as_os_str()
        );
        assert_eq!(
            runner.calls[2].argv(),
            [
                "create",
                "-q",
                "-f",
                "qcow2",
                "-F",
                "qcow2",
                "-b",
                "/images/base.qcow2",
                run.join("disk.qcow2").to_str().unwrap(),
                "8G"
            ]
        );
        assert_eq!(remote(&runner.calls[6]), "'cloud-init' 'status' '--wait'");
        assert_eq!(runner.timeouts[6], Duration::from_mins(5));
        assert_eq!(runner.timeouts[3], Duration::from_secs(20));
        assert_eq!(
            runner.pauses,
            [Duration::from_secs(2), Duration::from_secs(2)]
        );

        assert!(
            runner.process.borrow().dropped,
            "dropping the VM drops, so kills, QEMU"
        );
        let session = fs::read_to_string(dirs.log.path().join("session.log")).unwrap();
        assert_eq!(
            session,
            "$ 'cloud-init' 'status' '--wait'\n[exit Some(0)]\nstatus: done\n"
        );
    }

    #[test]
    fn boot_writes_a_seed_with_this_runs_keys() {
        let dirs = dirs();
        drop(boot_after_two_refusals(&dirs));
        let run = dirs.run.path();
        let user = fs::read_to_string(run.join("seed/user-data")).unwrap();
        assert!(user.contains("      - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIClient+/=\n"));
        assert!(user.contains("  ed25519_public: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHost\n"));
        assert_eq!(
            fs::read_to_string(run.join("seed/meta-data")).unwrap(),
            meta_data()
        );
    }

    #[test]
    fn boot_pins_the_host_key_and_logs_in_with_isolated_ssh() {
        let dirs = dirs();
        let runner = boot_after_two_refusals(&dirs);
        let run = dirs.run.path();
        let (qemu, log) = &runner.started[0];
        assert!(qemu.program().ends_with("qemu-system-x86_64"));
        assert_eq!(*log, dirs.log.path().join("qemu.log"));
        let forward = qemu
            .argv()
            .iter()
            .find(|arg| arg.to_str().unwrap().starts_with("user,"))
            .unwrap()
            .to_str()
            .unwrap();
        let port = forward
            .strip_prefix("user,id=net0,restrict=on,hostfwd=tcp:127.0.0.1:")
            .unwrap()
            .strip_suffix("-:22")
            .unwrap();
        assert_eq!(
            fs::read_to_string(run.join("known_hosts")).unwrap(),
            format!("[127.0.0.1]:{port} ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHost\n")
        );

        let ssh = &runner.calls[3];
        let argv: Vec<_> = ssh.argv().iter().map(|arg| arg.to_str().unwrap()).collect();
        let known = format!("UserKnownHostsFile={}", run.join("known_hosts").display());
        let key = run.join("client");
        assert_eq!(
            argv,
            [
                "-F",
                "/dev/null",
                "-i",
                key.to_str().unwrap(),
                "-p",
                port,
                "-o",
                "BatchMode=yes",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                &known,
                "-o",
                "HostKeyAlgorithms=ssh-ed25519",
                "-o",
                "ConnectTimeout=5",
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "LogLevel=ERROR",
                "root@127.0.0.1",
                "--",
                "'true'",
            ]
        );
    }

    #[test]
    fn boot_gives_up_when_qemu_exits() {
        let dirs = dirs();
        let mut runner = host_with(refused);
        runner.process.borrow_mut().life = Life::Exited;
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(
            matches!(error, VmError::QemuExited { ref log } if *log == dirs.log.path().join("qemu.log"))
        );
        assert_eq!(runner.calls.len(), 3, "no login was tried");
    }

    #[test]
    fn boot_gives_up_after_the_attempts_and_names_the_console() {
        let dirs = dirs();
        let mut runner = host_with(refused);
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(
            matches!(error, VmError::BootTimeout { attempts: 3, ref log } if *log == dirs.log.path().join("console.log"))
        );
        assert_eq!(runner.calls.len(), 3 + 3);
        assert_eq!(runner.pauses.len(), 3);
        assert!(
            runner.process.borrow().dropped,
            "QEMU does not outlive a failed boot"
        );
    }

    #[test]
    fn boot_keeps_trying_after_a_login_that_timed_out() {
        let dirs = dirs();
        let mut tries = 0_u32;
        let mut runner = FakeRunner::new(move |cmd| {
            let program = cmd
                .program()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            match program.as_str() {
                "ssh-keygen" => {
                    let path = PathBuf::from(cmd.argv().last().unwrap());
                    let public = if path.ends_with("client") {
                        CLIENT_PUB
                    } else {
                        HOST_PUB
                    };
                    fs::write(&path, HOST_KEY).unwrap();
                    fs::write(path.with_extension("pub"), public).unwrap();
                    Ok(ok(""))
                }
                "ssh" => {
                    tries = tries.saturating_add(1);
                    if tries == 1 {
                        Err(ExecError::TimedOut {
                            program: cmd.program().to_owned(),
                            after: Duration::from_secs(1),
                        })
                    } else {
                        Ok(ok(""))
                    }
                }
                _ => Ok(ok("")),
            }
        });
        Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap();
        assert_eq!(runner.pauses.len(), 1);
    }

    #[test]
    fn boot_stops_on_an_ssh_that_cannot_run() {
        let dirs = dirs();
        let mut runner = FakeRunner::new(|cmd| {
            let program = cmd
                .program()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            match program.as_str() {
                "ssh-keygen" => {
                    let path = PathBuf::from(cmd.argv().last().unwrap());
                    fs::write(&path, HOST_KEY).unwrap();
                    fs::write(path.with_extension("pub"), HOST_PUB).unwrap();
                    Ok(ok(""))
                }
                "ssh" => Err(ExecError::NotAbsolute {
                    program: cmd.program().to_owned(),
                }),
                _ => Ok(ok("")),
            }
        });
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(
            error,
            VmError::Exec(ExecError::NotAbsolute { .. })
        ));
        assert!(
            runner.pauses.is_empty(),
            "no retry after an ssh that cannot run"
        );
    }

    #[test]
    fn boot_reports_a_qemu_state_it_cannot_read() {
        let dirs = dirs();
        let mut runner = host_with(up);
        runner.process.borrow_mut().state_errors = 1;
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(error, VmError::Exec(_)));
    }

    #[test]
    fn boot_fails_when_cloud_init_fails() {
        let dirs = dirs();
        let mut runner = host_with(|cmd| {
            if remote(cmd) == "'true'" {
                ok("")
            } else {
                failed(1, "status: error")
            }
        });
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(
            error,
            VmError::Remote { ref command, code: Some(1), ref stderr } if command == "cloud-init status --wait" && stderr == "status: error"
        ));
    }

    #[test]
    fn boot_fails_when_qemu_cannot_start() {
        let dirs = dirs();
        let mut runner = host_with(up);
        runner.start_fails = true;
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(error, VmError::Exec(_)));
    }

    #[test]
    fn boot_fails_when_a_host_program_fails() {
        for failing in ["ssh-keygen", "qemu-img"] {
            let dirs = dirs();
            let mut runner = FakeRunner::new(move |cmd| {
                let program = cmd
                    .program()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                if program == failing {
                    return Ok(failed(1, "no space left\n"));
                }
                let path = PathBuf::from(cmd.argv().last().unwrap());
                fs::write(&path, HOST_KEY).unwrap();
                fs::write(path.with_extension("pub"), HOST_PUB).unwrap();
                Ok(ok(""))
            });
            let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
            assert!(
                matches!(error, VmError::Host { ref command, code: Some(1), ref stderr } if command.contains(failing) && stderr == "no space left"),
                "{failing}: {error}"
            );
            assert!(runner.started.is_empty(), "QEMU is not started");
        }
    }

    #[test]
    fn boot_refuses_keys_ssh_keygen_did_not_write() {
        for (file, content) in [
            ("client.pub", "ssh-rsa AAAA\n"),
            ("host.pub", "nonsense\n"),
            ("host", "not a key\n"),
        ] {
            let dirs = dirs();
            let run = dirs.run.path().to_owned();
            // Let keygen run, then spoil one file before it is read.
            let mut inner = host_with(up);
            let mut keygens = 0_u32;
            let mut runner = FakeRunner::new(move |cmd| {
                let result = inner.run(cmd, Duration::ZERO);
                if cmd.program().ends_with("ssh-keygen") {
                    keygens = keygens.saturating_add(1);
                    if keygens == 2 {
                        fs::write(run.join(file), content).unwrap();
                    }
                }
                result
            });
            let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
            assert!(
                matches!(error, VmError::Key { ref path } if path.ends_with(file)),
                "{file}"
            );
        }
    }

    #[test]
    fn boot_reports_a_missing_key_file() {
        let dirs = dirs();
        let mut runner = FakeRunner::silent();
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(error, VmError::File { ref path, .. } if path.ends_with("client.pub")));
    }

    #[test]
    fn boot_reports_a_seed_it_cannot_create() {
        let dirs = dirs();
        fs::write(dirs.run.path().join("seed"), "").unwrap();
        let mut runner = host_with(up);
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(error, VmError::File { ref path, .. } if path.ends_with("seed")));
    }

    #[test]
    fn boot_reports_a_run_file_it_cannot_write() {
        let dirs = dirs();
        fs::create_dir(dirs.run.path().join("known_hosts")).unwrap();
        let mut runner = host_with(up);
        let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
        assert!(matches!(error, VmError::File { ref path, .. } if path.ends_with("known_hosts")));
        assert!(runner.started.is_empty(), "QEMU is not started");
    }

    #[test]
    fn boot_reports_a_session_log_it_cannot_create() {
        let dirs = dirs();
        let mut runner = host_with(up);
        let boot = Boot {
            log_dir: Path::new("/nonexistent/logs"),
            ..boot_of(&dirs)
        };
        let error = Vm::boot(&mut runner, &dirs.tools, &boot).unwrap_err();
        assert!(matches!(error, VmError::File { ref path, .. } if path.ends_with("session.log")));
        assert!(runner.started.is_empty(), "QEMU is not started");
    }

    #[test]
    fn boot_refuses_an_image_path_qemu_would_misread() {
        let dirs = dirs();
        let mut runner = host_with(up);
        let boot = Boot {
            image: Path::new("/images/a,b.qcow2"),
            ..boot_of(&dirs)
        };
        let error = Vm::boot(&mut runner, &dirs.tools, &boot).unwrap_err();
        assert!(matches!(error, VmError::Path { .. }));
    }

    #[test]
    fn boot_needs_every_host_program() {
        for missing in ["ssh-keygen", "qemu-img", "qemu-system-x86_64", "ssh"] {
            let dirs = dirs();
            fs::remove_file(dirs.tools_dir.path().join(missing)).unwrap();
            let mut runner = host_with(up);
            let error = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap_err();
            assert!(
                matches!(error, VmError::Tool(ref tool) if tool.name == missing),
                "{missing}"
            );
        }
    }

    /// A booted VM over a fake host whose SSH answers through `ssh`.
    fn booted(dirs: &Dirs, runner: &mut FakeRunner) -> Vm<'static> {
        let boot = boot_of(dirs);
        // The fake outlives the VM in every test below.
        let runner: &'static mut FakeRunner =
            Box::leak(Box::new(std::mem::replace(runner, FakeRunner::silent())));
        Vm::boot(runner, &dirs.tools, &boot).unwrap()
    }

    #[test]
    fn exec_check_and_probe_read_the_exit_code() {
        let dirs = dirs();
        let mut runner = host_with(|cmd| match remote(cmd).as_str() {
            "'test' '-d' '/no'" => failed(1, ""),
            "'test' '-d' '/odd'" => failed(2, "test: bad\n"),
            "'uname' '-r'" => ok("6.1.0\n"),
            "'false'" => failed(1, "nope\n"),
            _ => ok(""),
        });
        let mut vm = booted(&dirs, &mut runner);
        assert!(vm.probe(&["test", "-d", "/yes"]).unwrap());
        assert!(!vm.probe(&["test", "-d", "/no"]).unwrap());
        assert!(matches!(
            vm.probe(&["test", "-d", "/odd"]),
            Err(VmError::Remote { ref command, code: Some(2), ref stderr }) if command == "test -d /odd" && stderr == "test: bad"
        ));
        assert_eq!(vm.check(&["uname", "-r"]).unwrap(), "6.1.0\n");
        assert!(matches!(
            vm.check(&["false"]),
            Err(VmError::Remote { code: Some(1), .. })
        ));
        assert_eq!(vm.exec(&["false"], None).unwrap().code, Some(1));
        assert!(matches!(vm.exec(&["a\0"], None), Err(VmError::Arg { .. })));
        let session = fs::read_to_string(dirs.log.path().join("session.log")).unwrap();
        assert!(
            session.contains("$ 'uname' '-r'\n[exit Some(0)]\n6.1.0\n"),
            "{session}"
        );
        assert!(
            session.contains("$ 'false'\n[exit Some(1)]\nnope\n"),
            "{session}"
        );
    }

    #[test]
    fn upload_streams_the_file_to_dd_then_makes_it_executable() {
        let dirs = dirs();
        let local = dirs.run.path().join("binary");
        fs::write(&local, "ELF").unwrap();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let record = std::rc::Rc::clone(&seen);
        let mut runner = host_with(move |cmd| {
            record
                .borrow_mut()
                .push((remote(cmd), cmd.stdin_file().map(Path::to_owned)));
            ok("")
        });
        let mut vm = booted(&dirs, &mut runner);
        vm.upload(&local, "/usr/local/bin/x y").unwrap();
        let seen = seen.borrow();
        let tail = &seen[seen.len() - 2..];
        assert_eq!(
            tail[0],
            (
                "'dd' 'of=/usr/local/bin/x y' 'bs=65536'".to_owned(),
                Some(local.clone())
            )
        );
        assert_eq!(
            tail[1],
            ("'chmod' '0755' '/usr/local/bin/x y'".to_owned(), None)
        );
    }

    #[test]
    fn upload_fails_when_dd_or_chmod_fails() {
        for failing in ["'dd'", "'chmod'"] {
            let dirs = dirs();
            let local = dirs.run.path().join("binary");
            fs::write(&local, "ELF").unwrap();
            let mut runner = host_with(move |cmd| {
                if remote(cmd).starts_with(failing) {
                    failed(1, "read-only\n")
                } else {
                    ok("")
                }
            });
            let mut vm = booted(&dirs, &mut runner);
            let error = vm.upload(&local, "/bin/x").unwrap_err();
            assert!(
                matches!(error, VmError::Remote { code: Some(1), ref stderr, .. } if stderr == "read-only"),
                "{failing}"
            );
        }
    }

    #[test]
    fn shutdown_waits_for_qemu_to_exit() {
        let dirs = dirs();
        let mut runner = host_with(up);
        let state = std::rc::Rc::clone(&runner.process);
        state.borrow_mut().life = Life::PowersOff;
        let vm = booted(&dirs, &mut runner);
        vm.shutdown().unwrap();
        assert_eq!(state.borrow().waits, [Duration::from_secs(60)]);
    }

    #[test]
    fn shutdown_kills_a_vm_that_stays_up() {
        let dirs = dirs();
        let mut runner = host_with(|cmd| {
            if remote(cmd) == "'poweroff'" {
                failed(255, "closed")
            } else {
                ok("")
            }
        });
        let state = std::rc::Rc::clone(&runner.process);
        let vm = booted(&dirs, &mut runner);
        assert!(matches!(vm.shutdown(), Err(VmError::Shutdown)));
        assert!(state.borrow().killed);
    }

    #[test]
    fn vm_debug_shows_the_ssh_command_only() {
        let dirs = dirs();
        let mut runner = host_with(up);
        let vm = booted(&dirs, &mut runner);
        let text = format!("{vm:?}");
        assert!(text.starts_with("Vm { ssh: Cmd {"), "{text}");
        assert!(text.ends_with(".. }"), "{text}");
    }

    #[test]
    fn reboot_powers_off_and_starts_qemu_again_the_same_way() {
        let dirs = dirs();
        let mut runner = host_with(|_| ok(""));
        runner.process.borrow_mut().life = Life::PowersOff;
        {
            let mut vm = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap();
            vm.reboot().unwrap();
        }
        assert_eq!(runner.started.len(), 2);
        assert_eq!(runner.started[0].0.argv(), runner.started[1].0.argv());
        assert_eq!(runner.started[0].1, runner.started[1].1);
    }

    #[test]
    fn reboot_fails_when_the_vm_does_not_power_off() {
        let dirs = dirs();
        let mut runner = host_with(|_| ok(""));
        let error = {
            let mut vm = Vm::boot(&mut runner, &dirs.tools, &boot_of(&dirs)).unwrap();
            vm.reboot().unwrap_err()
        };
        assert!(matches!(error, VmError::Shutdown), "{error:?}");
        assert!(runner.process.borrow().killed);
        assert_eq!(runner.started.len(), 1, "no second QEMU");
    }
}
