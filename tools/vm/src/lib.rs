//! `rakitra-vm`: boots the pinned tier 1 cloud images in QEMU and runs
//! Rakitra's system tests in them ([ADR 0006]).
//!
//! - `rakitra-vm list`: the pinned images.
//! - `rakitra-vm fetch [IMAGE]...`: downloads and verifies images.
//! - `rakitra-vm smoke IMAGE --rakitrad PATH --helper PATH --proxy PATH
//!   --cli PATH --app PATH`: boots the image (1 vCPU, 512 MiB by default)
//!   and runs the `smoke` scenario, then on systemd images the `deploy`
//!   scenario.
//!
//! Everything goes under the work directory (`target/vm` by default):
//! `images/` (the verified images), `runs/` (one private directory per
//! run, removed afterwards) and `logs/<image>/` (console, QEMU and session
//! logs of the last run).
//!
//! [ADR 0006]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0006-system-test-vm.md

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

pub mod acme;
pub mod alpine;
pub mod app;
pub mod apt;
pub mod connections;
pub mod containers;
pub mod deploy;
pub mod exec;
pub mod guest;
pub mod image;
pub mod isolation;
pub mod managed;
pub mod mirror;
pub mod panel;
pub mod smoke;
pub mod tools;
pub mod units;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod fake;

use std::error::Error as _;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use thiserror::Error;

use acme::AcmeError;
use alpine::AlpineError;
use deploy::DeployError;
use exec::{Runner, System};
use guest::{Accel, Boot, Spec, Timeouts, Vm, VmError};
use image::{IMAGES, Image, ImageError};
use isolation::IsolationError;
use panel::PanelError;
use smoke::{Binaries, SmokeError};
use tools::Tools;

/// The work directory when none is given.
const DEFAULT_WORK_DIR: &str = "target/vm";

/// The device KVM is used through.
const KVM: &str = "/dev/kvm";

/// Why a command failed.
#[derive(Debug, Error)]
pub enum Error {
    /// A binary under test is not a file.
    #[error("{} is not a file; build it first (just build)", path.display())]
    Binary {
        /// The path given.
        path: PathBuf,
    },
    /// KVM cannot be used.
    #[error(
        "cannot use {}: add your user to the kvm group (sudo usermod -aG kvm \"$USER\") and log in again, or pass --tcg to emulate (many times slower)",
        device.display()
    )]
    Kvm {
        /// The device.
        device: PathBuf,
        /// Why it cannot be opened.
        #[source]
        source: io::Error,
    },
    /// A directory under the work directory cannot be made.
    #[error("cannot create {}", path.display())]
    Dir {
        /// The directory.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// An image cannot be fetched or verified.
    #[error(transparent)]
    Image(#[from] ImageError),
    /// The VM cannot be booted or shut down.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// The `smoke` scenario failed.
    #[error(transparent)]
    Smoke(#[from] SmokeError),
    /// The `deploy` scenario failed.
    #[error(transparent)]
    Deploy(#[from] DeployError),
    /// The `acme` scenario failed.
    #[error(transparent)]
    Acme(#[from] AcmeError),
    /// The `panel` scenario failed.
    #[error(transparent)]
    Panel(#[from] PanelError),
    /// The `isolation` scenario failed.
    #[error(transparent)]
    Isolation(#[from] IsolationError),
    /// The `alpine` scenario failed.
    #[error(transparent)]
    Alpine(#[from] AlpineError),
    /// The `containers` scenario failed.
    #[error(transparent)]
    Containers(#[from] containers::ContainersError),
    /// The `connections` scenario failed.
    #[error(transparent)]
    Connections(#[from] connections::ConnectionsError),
    /// The `managed` scenario failed.
    #[error(transparent)]
    Managed(#[from] managed::ManagedError),
    /// The guest's package mirror cannot be made.
    #[error(transparent)]
    Mirror(#[from] mirror::MirrorError),
}

/// What `smoke` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeRequest {
    /// The image.
    pub image: &'static Image,
    /// The work directory, absolute.
    pub work_dir: PathBuf,
    /// The `rakitrad` build.
    pub rakitrad: PathBuf,
    /// The `rakitra-helper` build.
    pub helper: PathBuf,
    /// The `rakitra-proxy` build.
    pub proxy: PathBuf,
    /// The CLI build, `rakitra`.
    pub cli: PathBuf,
    /// The test app build, `rakitra-vm-app`.
    pub app: PathBuf,
    /// The `rakitra-run` release build; the `isolation` scenario runs when
    /// it is given.
    pub run: Option<PathBuf>,
    /// The `packaging/` directory; the `alpine` scenario runs on `OpenRC`
    /// images when it is given.
    pub packaging: Option<PathBuf>,
    /// The VM's size and acceleration.
    pub spec: Spec,
    /// The KVM device to check, unless emulating.
    pub kvm_device: PathBuf,
}

fn command() -> Command {
    let work_dir = Arg::new("work-dir")
        .long("work-dir")
        .value_name("DIR")
        .help("where images, runs and logs go")
        .default_value(DEFAULT_WORK_DIR)
        .value_parser(value_parser!(PathBuf));
    let image = || {
        Arg::new("image")
            .value_name("IMAGE")
            .value_parser(PossibleValuesParser::new(
                IMAGES.iter().map(|image| image.name),
            ))
    };
    let file = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .value_name("PATH")
            .help(help)
            .required(true)
            .value_parser(value_parser!(PathBuf))
    };
    Command::new("rakitra-vm")
        .about("Boots official cloud images in QEMU and runs Rakitra's system tests in them")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("Lists the pinned images"))
        .subcommand(
            Command::new("fetch")
                .about("Downloads and verifies images (all when none is named)")
                .arg(image().num_args(0..).help("images to fetch"))
                .arg(work_dir.clone()),
        )
        .subcommand(
            Command::new("smoke")
                .about("Boots an image and runs the smoke scenario in it, then deploy on systemd")
                .arg(image().required(true).help("the image to boot"))
                .arg(file("rakitrad", "the rakitrad release build"))
                .arg(file("helper", "the rakitra-helper release build"))
                .arg(file("proxy", "the rakitra-proxy release build"))
                .arg(file("cli", "the rakitra (CLI) release build"))
                .arg(file("app", "the rakitra-vm-app release build"))
                .arg(
                    Arg::new("run")
                        .long("run")
                        .value_name("PATH")
                        .help("the rakitra-run release build: runs the isolation scenario")
                        .value_parser(value_parser!(PathBuf)),
                )
                .arg(
                    Arg::new("packaging")
                        .long("packaging")
                        .value_name("DIR")
                        .help("the packaging directory: runs the installer scenario (alpine on OpenRC, units on systemd)")
                        .value_parser(value_parser!(PathBuf)),
                )
                .arg(work_dir)
                .arg(
                    Arg::new("tcg")
                        .long("tcg")
                        .help("emulate the CPU instead of using KVM (many times slower)")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("cpus")
                        .long("cpus")
                        .value_name("N")
                        .help("virtual CPUs")
                        .default_value("1")
                        .value_parser(value_parser!(u8).range(1..=16)),
                )
                .arg(
                    Arg::new("memory-mib")
                        .long("memory-mib")
                        .value_name("MIB")
                        .help("RAM in MiB")
                        .default_value("512")
                        .value_parser(value_parser!(u32).range(256..=65536)),
                )
                .arg(
                    Arg::new("kvm-device")
                        .long("kvm-device")
                        .value_name("PATH")
                        .hide(true)
                        .default_value(KVM)
                        .value_parser(value_parser!(PathBuf)),
                ),
        )
}

/// The whole program: `args` without the program name; the report goes to
/// `out`.
pub fn main_with_args<I>(args: I, out: &mut dyn Write) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    cli(args, &mut System, &Tools::default(), out)
}

/// [`main_with_args`] with the processes it runs and the programs it finds
/// passed in, so a test can make sure none of them reaches the network.
fn cli<I>(args: I, runner: &mut dyn Runner, tools: &Tools, out: &mut dyn Write) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let matches = match command()
        .try_get_matches_from(std::iter::once(OsString::from("rakitra-vm")).chain(args))
    {
        Ok(matches) => matches,
        Err(error) => {
            // If even that write fails there is nowhere left to report it;
            // the exit code still tells.
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let result = match matches.subcommand() {
        Some(("fetch", sub)) => fetch(runner, tools, &chosen(sub), &work_dir(sub), out),
        // clap requires a pinned image, so there is always a request.
        Some(("smoke", sub)) => {
            smoke_request(sub).map_or(Ok(()), |request| smoke(runner, tools, &request, out))
        }
        // `list`; clap allows no other subcommand.
        _ => {
            list(out);
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(out, "error: {}", chain(&error));
            ExitCode::FAILURE
        }
    }
}

/// `error` and its sources, separated by `: `.
fn chain(error: &Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The images named in `sub`, or all of them.
fn chosen(sub: &ArgMatches) -> Vec<&'static Image> {
    let named: Vec<&'static Image> = sub
        .get_many::<String>("image")
        .into_iter()
        .flatten()
        .filter_map(|name| image::find(name))
        .collect();
    if named.is_empty() {
        IMAGES.iter().collect()
    } else {
        named
    }
}

/// The work directory, made absolute against the current directory.
fn work_dir(sub: &ArgMatches) -> PathBuf {
    let dir = sub
        .get_one::<PathBuf>("work-dir")
        .map_or(Path::new(DEFAULT_WORK_DIR), PathBuf::as_path);
    // Only an empty path cannot be made absolute; clap gives none.
    match std::path::absolute(dir) {
        Ok(absolute) => absolute,
        Err(_) => dir.to_owned(),
    }
}

/// The request in `sub`; `None` only for an image clap would not have let
/// through.
fn smoke_request(sub: &ArgMatches) -> Option<SmokeRequest> {
    let image = image::find(sub.get_one::<String>("image")?)?;
    let path = |name: &str| sub.get_one::<PathBuf>(name).cloned().unwrap_or_default();
    Some(SmokeRequest {
        image,
        work_dir: work_dir(sub),
        rakitrad: path("rakitrad"),
        helper: path("helper"),
        proxy: path("proxy"),
        cli: path("cli"),
        app: path("app"),
        run: sub.get_one::<PathBuf>("run").cloned(),
        packaging: sub.get_one::<PathBuf>("packaging").cloned(),
        spec: Spec {
            cpus: sub.get_one::<u8>("cpus").copied().unwrap_or(1),
            memory_mib: sub.get_one::<u32>("memory-mib").copied().unwrap_or(512),
            accel: if sub.get_flag("tcg") {
                Accel::Tcg
            } else {
                Accel::Kvm
            },
        },
        kvm_device: path("kvm-device"),
    })
}

fn list(out: &mut dyn Write) {
    for image in IMAGES {
        let init = match image.init {
            image::Init::Systemd => "systemd",
            image::Init::OpenRc => "openrc",
        };
        let _ = writeln!(out, "{:<14} {init:<8} {}", image.name, image.url);
    }
}

/// Downloads and verifies `images`, stopping at the first failure.
///
/// # Errors
///
/// [`Error::Image`] for the first image that fails.
pub fn fetch(
    runner: &mut dyn Runner,
    tools: &Tools,
    images: &[&'static Image],
    work_dir: &Path,
    out: &mut dyn Write,
) -> Result<(), Error> {
    let cache = work_dir.join("images");
    for image in images {
        let path = image::fetch(runner, tools, image, &cache)?;
        let _ = writeln!(out, "{}: verified {}", image.name, path.display());
    }
    Ok(())
}

/// Checks that `device` can be opened for reading and writing.
fn check_kvm(device: &Path) -> Result<(), Error> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(device)
        .map(drop)
        .map_err(|source| Error::Kvm {
            device: device.to_owned(),
            source,
        })
}

fn create_dir(path: &Path) -> Result<(), Error> {
    fs::create_dir_all(path).map_err(|source| Error::Dir {
        path: path.to_owned(),
        source,
    })
}

/// The scenarios after the smoke one, each of them on the booted `vm`:
/// the installer, isolation, deploy, ACME and panel, as the image allows.
fn scenarios(
    vm: &mut Vm,
    tools: &Tools,
    request: &SmokeRequest,
    assets: Option<&acme::Assets>,
    out: &mut dyn Write,
) -> Result<(), Error> {
    let name = request.image.name;
    // The installer comes first on OpenRC: it sets cgroup v2, which the
    // isolation scenario needs.
    if let (Some(packaging), image::Init::OpenRc) = (&request.packaging, request.image.init) {
        let release = alpine::Release {
            rakitrad: &request.rakitrad,
            helper: &request.helper,
            proxy: &request.proxy,
            cli: &request.cli,
            run: request.run.as_deref(),
            packaging,
        };
        let sent = mirror::provision(vm, tools, &request.work_dir.join("apk"))?;
        let _ = writeln!(out, "{name}: {sent} packages mirrored into the guest");
        for line in alpine::run(vm, &release)? {
            let _ = writeln!(out, "{name}: {line}");
        }
        let _ = writeln!(out, "{name}: alpine passed");
    }
    if let Some(launcher) = &request.run {
        let systemd = request.image.init == image::Init::Systemd;
        for line in isolation::run(vm, launcher, &request.app, systemd)? {
            let _ = writeln!(out, "{name}: {line}");
        }
        let _ = writeln!(out, "{name}: isolation passed");
    }
    if request.image.init == image::Init::Systemd {
        let binaries = deploy::Binaries {
            proxy: &request.proxy,
            cli: &request.cli,
            app: &request.app,
        };
        for line in deploy::run(vm, binaries)? {
            let _ = writeln!(out, "{name}: {line}");
        }
        let _ = writeln!(out, "{name}: deploy passed");
        if let Some(assets) = assets {
            for line in acme::run(vm, assets)? {
                let _ = writeln!(out, "{name}: {line}");
            }
            let _ = writeln!(out, "{name}: acme passed");
            for line in panel::run(vm)? {
                let _ = writeln!(out, "{name}: {line}");
            }
            let _ = writeln!(out, "{name}: panel passed");
            for line in containers::run(vm, tools, name, &request.work_dir.join("apt"))? {
                let _ = writeln!(out, "{name}: {line}");
            }
            let _ = writeln!(out, "{name}: containers passed");
            for line in connections::run(vm, tools, name, &request.work_dir.join("apt"))? {
                let _ = writeln!(out, "{name}: {line}");
            }
            let _ = writeln!(out, "{name}: connections passed");
            for line in managed::run(vm)? {
                let _ = writeln!(out, "{name}: {line}");
            }
            let _ = writeln!(out, "{name}: managed passed");
        }
        // Last: it replaces the test daemons with the installed services.
        if let Some(packaging) = &request.packaging {
            let release = alpine::Release {
                rakitrad: &request.rakitrad,
                helper: &request.helper,
                proxy: &request.proxy,
                cli: &request.cli,
                run: None,
                packaging,
            };
            for line in units::run(vm, &release)? {
                let _ = writeln!(out, "{name}: {line}");
            }
            let _ = writeln!(out, "{name}: units passed");
        }
    } else {
        let _ = writeln!(
            out,
            "{name}: deploy, acme and panel skipped: they start their daemons with systemd-run, which OpenRC does not have"
        );
    }
    Ok(())
}

/// Boots the image and runs the `smoke` scenario in it.
///
/// # Errors
///
/// [`enum@Error`] for whatever failed first; the logs under
/// `<work>/logs/<image>/` tell more.
pub fn smoke(
    runner: &mut dyn Runner,
    tools: &Tools,
    request: &SmokeRequest,
    out: &mut dyn Write,
) -> Result<(), Error> {
    for path in [
        &request.rakitrad,
        &request.helper,
        &request.proxy,
        &request.cli,
        &request.app,
    ]
    .into_iter()
    .chain(request.run.as_ref())
    {
        if !path.is_file() {
            return Err(Error::Binary { path: path.clone() });
        }
    }
    if request.spec.accel == Accel::Kvm {
        check_kvm(&request.kvm_device)?;
    }
    let name = request.image.name;
    let assets = if request.image.init == image::Init::Systemd {
        Some(acme::fetch_assets(
            runner,
            tools,
            &request.work_dir.join("pebble"),
        )?)
    } else {
        None
    };
    let image = image::fetch(
        runner,
        tools,
        request.image,
        &request.work_dir.join("images"),
    )?;
    let log_dir = request.work_dir.join("logs").join(name);
    let runs = request.work_dir.join("runs");
    create_dir(&log_dir)?;
    create_dir(&runs)?;
    // Private (0700) and removed when dropped: it holds this run's keys.
    let run_dir = tempfile::Builder::new()
        .prefix(name)
        .tempdir_in(&runs)
        .map_err(|source| Error::Dir {
            path: runs.clone(),
            source,
        })?;
    let boot = Boot {
        image: &image,
        run_dir: run_dir.path(),
        log_dir: &log_dir,
        spec: request.spec,
        timeouts: Timeouts::for_accel(request.spec.accel),
    };
    let _ = writeln!(
        out,
        "{name}: booting ({} vCPU, {} MiB)",
        request.spec.cpus, request.spec.memory_mib
    );
    let mut vm = Vm::boot(runner, tools, &boot)?;
    let binaries = Binaries {
        rakitrad: &request.rakitrad,
        helper: &request.helper,
    };
    let report = smoke::run(&mut vm, request.image, binaries)?;
    for line in report {
        let _ = writeln!(out, "{name}: {line}");
    }
    let _ = writeln!(out, "{name}: smoke passed");
    scenarios(&mut vm, tools, request, assets.as_ref(), out)?;
    vm.shutdown()?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::exec::{Cmd, ExecError, Output};
    use crate::fake::{FakeRunner, Life, failed, fake_tools, ok};
    use std::os::unix::fs::PermissionsExt;

    const VERSION: &str = env!("CARGO_PKG_VERSION");

    /// Runs the program with real processes but no host programs, so even a
    /// mutant that skips a check cannot download an image.
    fn run(args: &[&str]) -> (ExitCode, String) {
        run_with(args, &Tools::in_dirs(Vec::new()))
    }

    fn run_with(args: &[&str], tools: &Tools) -> (ExitCode, String) {
        let mut out = Vec::new();
        let code = cli(
            args.iter().map(OsString::from),
            &mut System,
            tools,
            &mut out,
        );
        (code, String::from_utf8(out).unwrap())
    }

    #[test]
    fn main_with_args_runs_the_program() {
        let mut out = Vec::new();
        let code = main_with_args([OsString::from("list")], &mut out);
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(
            String::from_utf8(out).unwrap().lines().count(),
            IMAGES.len()
        );
        assert_eq!(main_with_args([], &mut Vec::new()), ExitCode::from(2));
    }

    #[test]
    fn smoke_stops_at_a_missing_host_program() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let bin = dir.path().join("bin");
        fs::write(&bin, "").unwrap();
        let (code, out) = run(&[
            "smoke",
            "debian-12",
            "--rakitrad",
            bin.to_str().unwrap(),
            "--helper",
            bin.to_str().unwrap(),
            "--proxy",
            bin.to_str().unwrap(),
            "--cli",
            bin.to_str().unwrap(),
            "--app",
            bin.to_str().unwrap(),
            "--work-dir",
            dir.path().to_str().unwrap(),
            "--tcg",
        ]);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(out.contains("curl is not installed in "), "{out}");
    }

    #[test]
    fn list_prints_every_pinned_image() {
        let (code, out) = run(&["list"]);
        assert_eq!(code, ExitCode::SUCCESS);
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(lines.len(), IMAGES.len());
        assert!(
            lines[0].starts_with("debian-12      systemd  https://cloud.debian.org/"),
            "{}",
            lines[0]
        );
        assert!(
            lines[4].starts_with("alpine-3.25    openrc   https://dl-cdn.alpinelinux.org/"),
            "{}",
            lines[4]
        );
    }

    #[test]
    fn usage_errors_exit_2_and_help_exits_0() {
        assert_eq!(run(&[]).0, ExitCode::from(2));
        assert_eq!(run(&["boot"]).0, ExitCode::from(2));
        assert_eq!(
            run(&["smoke", "debian-11", "--rakitrad", "/a", "--helper", "/b"]).0,
            ExitCode::from(2)
        );
        assert_eq!(
            run(&["smoke", "debian-12", "--rakitrad", "/a"]).0,
            ExitCode::from(2)
        );
        assert_eq!(
            run(&[
                "smoke",
                "debian-12",
                "--rakitrad",
                "/a",
                "--helper",
                "/b",
                "--proxy",
                "/b",
                "--cli",
                "/b",
                "--app",
                "/b",
                "--cpus",
                "0"
            ])
            .0,
            ExitCode::from(2)
        );
        assert_eq!(
            run(&[
                "smoke",
                "debian-12",
                "--rakitrad",
                "/a",
                "--helper",
                "/b",
                "--proxy",
                "/b",
                "--cli",
                "/b",
                "--app",
                "/b",
                "--memory-mib",
                "255"
            ])
            .0,
            ExitCode::from(2)
        );
        assert_eq!(run(&["--help"]).0, ExitCode::SUCCESS);
    }

    #[test]
    fn smoke_refuses_missing_binaries_before_anything_else() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let work = dir.path().join("work");
        let (code, out) = run(&[
            "smoke",
            "debian-12",
            "--rakitrad",
            "/nonexistent/rakitrad",
            "--helper",
            "/nonexistent/helper",
            "--proxy",
            "/nonexistent/helper",
            "--cli",
            "/nonexistent/helper",
            "--app",
            "/nonexistent/helper",
            "--work-dir",
            work.to_str().unwrap(),
        ]);
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(
            out,
            "error: /nonexistent/rakitrad is not a file; build it first (just build)\n"
        );
        assert!(!work.exists());
    }

    #[test]
    fn smoke_explains_how_to_get_kvm() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let bin = dir.path().join("bin");
        fs::write(&bin, "").unwrap();
        let (code, out) = run(&[
            "smoke",
            "alpine-3.25",
            "--rakitrad",
            bin.to_str().unwrap(),
            "--helper",
            bin.to_str().unwrap(),
            "--proxy",
            bin.to_str().unwrap(),
            "--cli",
            bin.to_str().unwrap(),
            "--app",
            bin.to_str().unwrap(),
            "--work-dir",
            dir.path().to_str().unwrap(),
            "--kvm-device",
            "/nonexistent/kvm",
        ]);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(
            out.starts_with("error: cannot use /nonexistent/kvm: add your user to the kvm group"),
            "{out}"
        );
        assert!(
            out.ends_with(": No such file or directory (os error 2)\n"),
            "{out}"
        );
    }

    #[test]
    fn fetch_deletes_a_cached_image_that_is_not_the_pinned_one() {
        // Runs the real sha512sum, and only that: without curl, nothing
        // downloads.
        let dir = rakitra_testkit::private_dir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink("/usr/bin/sha512sum", bin.join("sha512sum")).unwrap();
        let cached = dir
            .path()
            .join("images")
            .join(image::find("debian-12").unwrap().file_name());
        fs::create_dir(dir.path().join("images")).unwrap();
        fs::write(&cached, "not debian").unwrap();
        let (code, out) = run_with(
            &[
                "fetch",
                "debian-12",
                "--work-dir",
                dir.path().to_str().unwrap(),
            ],
            &Tools::in_dirs(vec![bin]),
        );
        assert_eq!(code, ExitCode::FAILURE);
        assert!(
            out.contains("does not match its pinned SHA-512 and was deleted"),
            "{out}"
        );
        assert!(!cached.exists());
    }

    #[test]
    fn chosen_defaults_to_every_image() {
        let all = command()
            .try_get_matches_from(["rakitra-vm", "fetch"])
            .unwrap();
        assert_eq!(chosen(all.subcommand().unwrap().1).len(), IMAGES.len());
        let two = command()
            .try_get_matches_from(["rakitra-vm", "fetch", "ubuntu-24.04", "debian-13"])
            .unwrap();
        let names: Vec<_> = chosen(two.subcommand().unwrap().1)
            .iter()
            .map(|image| image.name)
            .collect();
        assert_eq!(names, ["ubuntu-24.04", "debian-13"]);
    }

    #[test]
    fn work_dir_is_made_absolute() {
        let matches = command()
            .try_get_matches_from(["rakitra-vm", "fetch"])
            .unwrap();
        let dir = work_dir(matches.subcommand().unwrap().1);
        assert_eq!(dir, std::env::current_dir().unwrap().join("target/vm"));
        let matches = command()
            .try_get_matches_from(["rakitra-vm", "fetch", "--work-dir", "/w"])
            .unwrap();
        assert_eq!(
            work_dir(matches.subcommand().unwrap().1),
            PathBuf::from("/w")
        );
    }

    #[test]
    fn smoke_request_reads_every_option() {
        let matches = command()
            .try_get_matches_from([
                "rakitra-vm",
                "smoke",
                "ubuntu-22.04",
                "--rakitrad",
                "/r",
                "--helper",
                "/h",
                "--proxy",
                "/p",
                "--cli",
                "/c",
                "--app",
                "/a",
                "--work-dir",
                "/w",
                "--tcg",
                "--cpus",
                "2",
                "--memory-mib",
                "1024",
                "--kvm-device",
                "/k",
            ])
            .unwrap();
        assert_eq!(
            smoke_request(matches.subcommand().unwrap().1).unwrap(),
            SmokeRequest {
                image: image::find("ubuntu-22.04").unwrap(),
                work_dir: "/w".into(),
                rakitrad: "/r".into(),
                helper: "/h".into(),
                proxy: "/p".into(),
                cli: "/c".into(),
                app: "/a".into(),
                run: None,
                packaging: None,
                spec: Spec {
                    cpus: 2,
                    memory_mib: 1024,
                    accel: Accel::Tcg
                },
                kvm_device: "/k".into(),
            }
        );
        let matches = command()
            .try_get_matches_from([
                "rakitra-vm",
                "smoke",
                "debian-13",
                "--rakitrad",
                "/r",
                "--helper",
                "/h",
                "--proxy",
                "/h",
                "--cli",
                "/h",
                "--app",
                "/h",
            ])
            .unwrap();
        let request = smoke_request(matches.subcommand().unwrap().1).unwrap();
        assert_eq!(request.spec, Spec::default());
        assert_eq!(request.kvm_device, PathBuf::from("/dev/kvm"));
        assert_eq!(request.image.name, "debian-13");
    }

    #[test]
    fn check_kvm_needs_read_and_write() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let device = dir.path().join("kvm");
        fs::write(&device, "").unwrap();
        check_kvm(&device).unwrap();
        fs::set_permissions(&device, fs::Permissions::from_mode(0o400)).unwrap();
        if rakitra_testkit::own_uid().unwrap() != 0 {
            assert!(matches!(check_kvm(&device), Err(Error::Kvm { .. })));
        }
    }

    /// What the panel's mode looks like to the fake VM.
    #[derive(Default)]
    struct PanelState {
        public: bool,
        waiting: bool,
    }

    /// The fake VM's answer to a `rakitra panel` or HTTPS sign-in line.
    fn panel_answer(line: &str, state: &mut PanelState) -> Option<Output> {
        Some(if line.ends_with("'panel' 'domain' 'panel.test'") {
            ok("panel.test  none\n")
        } else if line.ends_with("'panel' 'domain'") {
            ok("panel.test  valid until 2027-03-20 12:00 UTC\n")
        } else if line.contains("'panel' 'mode' 'public'") {
            if line.contains("panel-no-session") {
                state.public = true;
                ok("public\n")
            } else {
                failed(1, "rakitra: no owner has a second factor\n")
            }
        } else if line.contains("'panel' 'mode' 'private'") {
            state.public = false;
            state.waiting = true;
            ok("private\n")
        } else if line.ends_with("'panel' 'confirm'") {
            state.waiting = false;
            ok("confirmed\n")
        } else if line.ends_with("'panel' 'status'") {
            ok(&format!(
                "mode: {}\n{}",
                if state.public { "public" } else { "private" },
                if state.waiting {
                    "waiting: goes back to public\n"
                } else {
                    ""
                }
            ))
        } else if line.contains("'login' 'https://panel.test:8443'") {
            if line.contains("SSL_CERT_FILE") {
                failed(3, "rakitra: the username, password or code is wrong\n")
            } else {
                failed(1, "rakitra: the certificate is not trusted\n")
            }
        } else {
            return None;
        })
    }

    /// What `get` prints for the pages the fake host serves.
    fn page_answer(line: &str, deployed: bool, issued: bool) -> Option<Output> {
        Some(if line.ends_with("'get' '127.0.0.1:8080' 'web.test'") {
            ok(if issued {
                "308\n"
            } else if deployed {
                "200\nhello from the deployed app\n"
            } else {
                "503\n"
            })
        } else if line.contains("'get' '127.0.0.1:8080' 'docs.test'") {
            ok(if line.ends_with("'/'") {
                "200\n<h1>docs index</h1>\n"
            } else if line.ends_with("'/app.css'") {
                "200\nbody { margin: 0 }\n"
            } else if line.ends_with("'/app.css' 'gzip'") {
                "200\nstand-in for the gzip file\n"
            } else if line.ends_with("'/missing'") {
                "404\n<h1>docs not found</h1>\n"
            } else {
                "404\nnot found\n"
            })
        } else {
            return None;
        })
    }

    /// A healthy fake host for `image`: the cache holds the pinned image,
    /// the VM boots and the scenario passes. `ssh` may override answers.
    fn healthy(
        image: &'static Image,
        mut ssh: impl FnMut(&str) -> Option<Output> + 'static,
    ) -> FakeRunner {
        let mut deployed = false;
        let mut issued = false;
        let mut removed = false;
        let (mut strict, mut deleted) = (false, false);
        let mut managed = managed::tests::Fake::default();
        let mut panel = PanelState::default();
        FakeRunner::new(move |cmd: &Cmd| {
            let program = cmd
                .program()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            Ok(match program.as_str() {
                "sha512sum" => {
                    let name = cmd
                        .stdin_file()
                        .and_then(Path::file_name)
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                    let pinned = acme::ASSETS.iter().find(|asset| asset.file_name() == name);
                    ok(&format!(
                        "{}  -\n",
                        pinned.map_or(image.sha512, |a| a.sha512)
                    ))
                }
                "ssh-keygen" => {
                    let path = PathBuf::from(cmd.argv().last().unwrap());
                    fs::write(&path, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n").unwrap();
                    fs::write(path.with_extension("pub"), "ssh-ed25519 AAAA rakitra-vm\n").unwrap();
                    ok("")
                }
                "ssh" => {
                    let line = cmd.argv().last().unwrap().to_string_lossy().into_owned();
                    if let Some(answer) = ssh(&line) {
                        answer
                    } else if line == "'uname' '-r'" {
                        ok("6.1.0\n")
                    } else if line == "'test' '-d' '/run/openrc'" {
                        failed(1, "")
                    } else if let Some(binary) = line.strip_suffix("' '--version'") {
                        let name = binary.rsplit('/').next().unwrap();
                        ok(&format!("{name} {VERSION}\n"))
                    } else if line.starts_with("'id' ") {
                        ok("990\n")
                    } else if line.contains("'watch' '127.0.0.1:8080' 'web.test'") {
                        ok("900 requests, none failed\n")
                    } else if line.ends_with("'get' '127.0.0.1:8080' 'other.test'") {
                        ok("404\n")
                    } else if line.ends_with("'domain' 'list' 'web'") {
                        ok(if issued {
                            "web.test  valid until 2027-03-20 12:00 UTC\nalpn.test  valid until 2027-03-20 12:00 UTC\n"
                        } else {
                            "web.test  none\n"
                        })
                    } else if line.ends_with("'domain' 'renew' 'web' 'web.test'") {
                        failed(
                            1,
                            "rakitra: the certificate is valid for more than 30 days; it is renewed then\n",
                        )
                    } else if let Some(answer) = page_answer(&line, deployed, issued) {
                        answer
                    } else if let Some(answer) = managed::tests::answers(&line, &mut managed) {
                        answer
                    } else if let Some(answer) =
                        connections::tests::answers(&line, &mut strict, &mut deleted)
                    {
                        answer
                    } else if [
                        "box.test",
                        "'box",
                        "rakitra-box",
                        "rakitra-ctr-",
                        "apps/box",
                        "'/reach/",
                        "127.0.0.1:5000",
                        "'ss'",
                        "MemoryCurrent",
                        "'list-units'",
                    ]
                    .iter()
                    .any(|part| line.contains(part))
                    {
                        removed |= line.contains("'delete' 'box2'");
                        containers::tests::healthy(&line, removed)
                    } else if let Some(answer) = panel_answer(&line, &mut panel) {
                        answer
                    } else {
                        deployed |= line.contains("'deploy' 'web'");
                        issued |= line.contains("'--acme-terms-agreed'");
                        ok("")
                    }
                }
                "curl" => crate::fake::curl_writes(cmd),
                _ => ok(""),
            })
        })
    }

    struct Setup {
        _tools_dir: rakitra_testkit::PrivateDir,
        tools: Tools,
        dir: rakitra_testkit::PrivateDir,
        request: SmokeRequest,
    }

    fn setup(image: &'static Image) -> Setup {
        let (tools_dir, tools) = fake_tools();
        let dir = rakitra_testkit::private_dir().unwrap();
        let bin = dir.path().join("bin");
        fs::write(&bin, "ELF").unwrap();
        fs::create_dir(dir.path().join("images")).unwrap();
        fs::write(dir.path().join("images").join(image.file_name()), "image").unwrap();
        fs::create_dir(dir.path().join("pebble")).unwrap();
        for asset in acme::ASSETS {
            fs::write(dir.path().join("pebble").join(asset.file_name()), "pebble").unwrap();
        }
        let request = SmokeRequest {
            image,
            work_dir: dir.path().to_owned(),
            rakitrad: bin.clone(),
            helper: bin.clone(),
            proxy: bin.clone(),
            cli: bin.clone(),
            app: bin,
            run: None,
            packaging: None,
            spec: Spec {
                accel: Accel::Tcg,
                ..Spec::default()
            },
            kvm_device: "/nonexistent".into(),
        };
        Setup {
            _tools_dir: tools_dir,
            tools,
            dir,
            request,
        }
    }

    #[test]
    fn smoke_boots_runs_and_shuts_down() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let mut runner = healthy(image, |_| None);
        runner.process.borrow_mut().life = Life::PowersOff;
        let mut out = Vec::new();
        smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.starts_with("debian-12: booting (1 vCPU, 512 MiB)\ndebian-12: kernel 6.1.0: ok\n"),
            "{out}"
        );
        assert!(
            out.contains("debian-12: fact: nft installed\ndebian-12: smoke passed\n"),
            "{out}"
        );
        assert!(
            out.contains(
                "debian-12: web.test through rakitra-proxy: 200 from the app\ndebian-12: redeploy of web: 900 requests, none failed\ndebian-12: rollback of web: 900 requests, none failed\ndebian-12: docs.test: the index page served from files\ndebian-12: docs.test: app.css plain, and app.css.gz for a browser that takes gzip\ndebian-12: docs.test: 404 with the site's own 404.html\ndebian-12: docs.test: a path out of the site is refused\ndebian-12: deploy passed\ndebian-12: pebble: started\ndebian-12: rakitrad: restarted with the ACME flags\ndebian-12: web.test: certificate issued by pebble (HTTP-01)\ndebian-12: web.test through rakitra-proxy: 308 to HTTPS on 127.0.0.1:8443\ndebian-12: renewing a fresh certificate: refused as too early\ndebian-12: alpn.test: certificate issued by pebble (HTTP-01 refused, TLS-ALPN-01)\ndebian-12: acme passed\ndebian-12: panel.test: set as the panel's domain, certificate issued\ndebian-12: public: refused while no owner has a second factor\ndebian-12: public: set by root without a session, nothing to confirm\ndebian-12: https://panel.test:8443: trusted through https://127.0.0.1:15001/roots/0, sign-in refused without a second factor\ndebian-12: https://panel.test:8443: refused when its root is not trusted (127.0.0.1:8443)\ndebian-12: private: set by the owner, confirmed on the server's own socket\ndebian-12: panel passed\n"
            ),
            "{out}"
        );
        assert!(out.ends_with("debian-12: managed passed\n"), "{out}");
        assert!(s.dir.path().join("logs/debian-12/session.log").exists());
        let runs: Vec<_> = fs::read_dir(s.dir.path().join("runs")).unwrap().collect();
        assert!(
            runs.is_empty(),
            "the run directory with its keys is removed"
        );
        let qemu = &runner.started[0].0;
        assert!(qemu.argv().iter().any(|arg| arg == "q35,accel=tcg"));
        assert!(qemu.argv().iter().any(|arg| {
            arg.to_str()
                .unwrap()
                .ends_with("debian-12-genericcloud-amd64-20261209-2687.qcow2")
                || arg.to_str().unwrap().contains("disk.qcow2")
        }));
        assert_eq!(
            runner.timeouts.last(),
            Some(&Duration::from_mins(20)),
            "emulation gets the long timeouts"
        );
    }

    #[test]
    fn smoke_with_the_packaging_ends_with_the_installed_units() {
        let image = image::find("debian-12").unwrap();
        let mut s = setup(image);
        s.request.packaging = Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging"));
        let mut runner = healthy(image, |line| {
            if line.contains("NRestarts") {
                return Some(ok("0\n"));
            }
            if line.contains("'%a %U:%G' '/var/lib/rakitra-proxy/state'") {
                return Some(ok("700 rakitra-proxy:rakitra-proxy\n"));
            }
            line.contains("'%a %U:%G' '/var/lib/rakitra-proxy'")
                .then(|| ok("750 root:rakitra-proxy\n"))
        });
        runner.process.borrow_mut().life = Life::PowersOff;
        let mut out = Vec::new();
        smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.ends_with("debian-12: units passed\n"), "{out}");
    }

    use std::time::Duration;

    #[test]
    fn smoke_reports_a_scenario_failure() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let mut runner = healthy(image, |line| {
            (line == "'uname' '-r'").then(|| ok("4.19.0\n"))
        });
        let mut out = Vec::new();
        let error = smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap_err();
        assert!(matches!(error, Error::Smoke(SmokeError::Kernel { .. })));
        assert!(
            runner.process.borrow().dropped,
            "QEMU does not outlive a failed run"
        );
    }

    #[test]
    fn smoke_reports_a_vm_that_does_not_power_off() {
        let image = image::find("alpine-3.25").unwrap();
        let s = setup(image);
        let mut runner = healthy(image, |line| match line {
            "'test' '-d' '/run/openrc'" => Some(ok("")),
            "'test' '-d' '/run/systemd/system'" => Some(failed(1, "")),
            _ => None,
        });
        let mut out = Vec::new();
        let error = smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap_err();
        assert!(matches!(error, Error::Vm(VmError::Shutdown)));
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.ends_with(
                "alpine-3.25: smoke passed\nalpine-3.25: deploy, acme and panel skipped: they start their daemons with systemd-run, which OpenRC does not have\n"
            ),
            "{out}"
        );
        assert!(
            !runner.calls.iter().any(|cmd| cmd
                .argv()
                .iter()
                .any(|arg| arg.to_string_lossy().contains("systemd-run"))),
            "deploy does not run on OpenRC"
        );
    }

    #[test]
    fn smoke_reports_an_acme_failure() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let mut runner = healthy(image, |line| {
            (line == "'tar' '-xzf' '/opt/pebble/pebble.tar.gz' '-C' '/opt/pebble' '--strip-components=3'")
                .then(|| failed(2, "tar: bad archive"))
        });
        let mut out = Vec::new();
        let error = smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap_err();
        assert!(matches!(
            error,
            Error::Acme(AcmeError::Vm(VmError::Remote { code: Some(2), .. }))
        ));
        let out = String::from_utf8(out).unwrap();
        assert!(out.ends_with("debian-12: deploy passed\n"), "{out}");
    }

    #[test]
    fn smoke_fetches_pebble_before_booting_and_only_for_systemd() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        fs::remove_file(s.dir.path().join("pebble").join("key.pem")).unwrap();
        let mut runner = healthy(image, |_| None);
        let mut out = Vec::new();
        let error = smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap_err();
        // The fake curl writes nothing, so the download cannot be kept.
        assert!(matches!(error, Error::Image(_)), "{error:?}");
        assert!(out.is_empty(), "nothing was booted");
        assert_eq!(runner.started.len(), 0);
        let curls: Vec<_> = runner
            .calls
            .iter()
            .filter(|cmd| cmd.program().ends_with("curl"))
            .collect();
        assert_eq!(curls.len(), 1);
        assert!(curls[0].argv().iter().any(|arg| {
            arg.to_string_lossy()
                .ends_with("/test/certs/localhost/key.pem")
        }));

        // OpenRC never gets as far as Pebble.
        let image = image::find("alpine-3.25").unwrap();
        let s = setup(image);
        fs::remove_dir_all(s.dir.path().join("pebble")).unwrap();
        let mut runner = healthy(image, |line| match line {
            "'test' '-d' '/run/openrc'" => Some(ok("")),
            "'test' '-d' '/run/systemd/system'" => Some(failed(1, "")),
            _ => None,
        });
        let mut out = Vec::new();
        let _ = smoke(&mut runner, &s.tools, &s.request, &mut out);
        assert!(
            !runner
                .calls
                .iter()
                .any(|cmd| cmd.program().ends_with("curl"))
        );
    }

    #[test]
    fn smoke_reports_a_deploy_failure() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let mut runner = healthy(image, |line| {
            (line == "'groupadd' '--system' 'rakitra'").then(|| failed(9, "exists"))
        });
        let mut out = Vec::new();
        let error = smoke(&mut runner, &s.tools, &s.request, &mut out).unwrap_err();
        assert!(matches!(
            error,
            Error::Deploy(DeployError::Vm(VmError::Remote { code: Some(9), .. }))
        ));
        let out = String::from_utf8(out).unwrap();
        assert!(out.ends_with("debian-12: smoke passed\n"), "{out}");
        assert!(
            runner.process.borrow().dropped,
            "QEMU does not outlive a failed run"
        );
    }

    #[test]
    fn smoke_reports_a_boot_failure() {
        let image = image::find("debian-13").unwrap();
        let s = setup(image);
        let mut runner = healthy(image, |line| {
            (line == "'cloud-init' 'status' '--wait'").then(|| failed(1, "error"))
        });
        let error = smoke(&mut runner, &s.tools, &s.request, &mut Vec::new()).unwrap_err();
        assert!(matches!(error, Error::Vm(VmError::Remote { .. })));
    }

    #[test]
    fn smoke_reports_an_image_that_cannot_be_verified() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let mut runner = FakeRunner::new(|_| {
            Err(ExecError::NotAbsolute {
                program: "x".into(),
            })
        });
        let error = smoke(&mut runner, &s.tools, &s.request, &mut Vec::new()).unwrap_err();
        assert!(matches!(error, Error::Image(ImageError::Exec(_))));
    }

    #[test]
    fn smoke_reports_a_work_dir_it_cannot_use() {
        let image = image::find("debian-12").unwrap();
        for blocked in ["logs", "runs"] {
            let s = setup(image);
            fs::write(s.dir.path().join(blocked), "").unwrap();
            let mut runner = healthy(image, |_| None);
            let error = smoke(&mut runner, &s.tools, &s.request, &mut Vec::new()).unwrap_err();
            assert!(
                matches!(error, Error::Dir { ref path, .. } if path.starts_with(s.dir.path().join(blocked))),
                "{blocked}"
            );
        }
    }

    #[test]
    fn smoke_reports_a_run_dir_it_cannot_create() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let runs = s.dir.path().join("runs");
        fs::create_dir(&runs).unwrap();
        fs::set_permissions(&runs, fs::Permissions::from_mode(0o500)).unwrap();
        if rakitra_testkit::own_uid().unwrap() == 0 {
            return; // root writes anywhere
        }
        let mut runner = healthy(image, |_| None);
        let error = smoke(&mut runner, &s.tools, &s.request, &mut Vec::new()).unwrap_err();
        assert!(matches!(error, Error::Dir { ref path, .. } if *path == runs));
    }

    #[test]
    fn smoke_with_kvm_checks_the_device_first() {
        let image = image::find("debian-12").unwrap();
        let s = setup(image);
        let request = SmokeRequest {
            spec: Spec::default(),
            ..s.request.clone()
        };
        let mut runner = healthy(image, |_| None);
        let error = smoke(&mut runner, &s.tools, &request, &mut Vec::new()).unwrap_err();
        assert!(
            matches!(error, Error::Kvm { ref device, .. } if device == Path::new("/nonexistent"))
        );
        assert!(runner.calls.is_empty(), "nothing runs without KVM");
        let device = s.dir.path().join("kvm");
        fs::write(&device, "").unwrap();
        let request = SmokeRequest {
            kvm_device: device,
            ..request
        };
        runner.process.borrow_mut().life = Life::PowersOff;
        smoke(&mut runner, &s.tools, &request, &mut Vec::new()).unwrap();
    }

    #[test]
    fn fetch_verifies_each_image_and_stops_at_the_first_failure() {
        let (_tools_dir, tools) = fake_tools();
        let dir = rakitra_testkit::private_dir().unwrap();
        fs::create_dir(dir.path().join("images")).unwrap();
        let first = image::find("debian-12").unwrap();
        let second = image::find("debian-13").unwrap();
        for image in [first, second] {
            fs::write(dir.path().join("images").join(image.file_name()), "x").unwrap();
        }
        let mut runner = FakeRunner::new(move |_| Ok(ok(&format!("{}  -\n", first.sha512))));
        let mut out = Vec::new();
        let error = fetch(
            &mut runner,
            &tools,
            &[first, second, first],
            dir.path(),
            &mut out,
        )
        .unwrap_err();
        assert!(matches!(error, Error::Image(ImageError::Mismatch { .. })));
        assert_eq!(runner.calls.len(), 2);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out,
            format!(
                "debian-12: verified {}\n",
                dir.path().join("images").join(first.file_name()).display()
            )
        );
    }

    #[test]
    fn chain_joins_every_source() {
        let error = Error::Kvm {
            device: "/dev/kvm".into(),
            source: io::Error::other("denied"),
        };
        assert!(chain(&error).ends_with("or pass --tcg to emulate (many times slower): denied"));
        let error = Error::Binary { path: "/x".into() };
        assert_eq!(
            chain(&error),
            "/x is not a file; build it first (just build)"
        );
    }

    /// A request for an `OpenRC` image with both optional scenarios.
    fn openrc_request(dir: &Path) -> SmokeRequest {
        let bin = dir.join("bin");
        fs::write(&bin, "ELF").unwrap();
        SmokeRequest {
            image: image::find("alpine-3.25").unwrap(),
            work_dir: dir.to_owned(),
            rakitrad: bin.clone(),
            helper: bin.clone(),
            proxy: bin.clone(),
            cli: bin.clone(),
            app: bin.clone(),
            run: Some(bin),
            packaging: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging")),
            spec: Spec::default(),
            kvm_device: "/nonexistent".into(),
        }
    }

    fn openrc_answer(line: &str) -> Output {
        if line.contains("'--job'") {
            isolation::tests::healthy(line)
        } else {
            alpine::tests::healthy(line)
        }
    }

    #[test]
    fn scenarios_on_openrc_run_the_installer_then_isolation_and_skip_the_rest() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let request = openrc_request(dir.path());
        let mut out = Vec::new();
        let (result, _) = crate::fake::with_vm(
            |line, _| Ok(openrc_answer(line)),
            |vm| scenarios(vm, &fake_tools().1, &request, None, &mut out),
        );
        result.unwrap();
        let out = String::from_utf8(out).unwrap();
        let alpine = out.find("alpine-3.25: alpine passed").unwrap();
        let isolation = out.find("alpine-3.25: isolation passed").unwrap();
        assert!(alpine < isolation, "{out}");
        assert!(
            out.contains("alpine-3.25: main: the installer ran twice"),
            "{out}"
        );
        assert!(out.contains("deploy, acme and panel skipped"), "{out}");
    }

    #[test]
    fn a_failing_installer_or_sandbox_ends_the_scenarios_with_its_own_error() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let request = openrc_request(dir.path());
        let (result, _) = crate::fake::with_vm(
            |line, _| {
                if line.contains("install-files.sh") && line.contains("'sh'") {
                    return Ok(failed(1, "no"));
                }
                Ok(openrc_answer(line))
            },
            |vm| scenarios(vm, &fake_tools().1, &request, None, &mut Vec::new()),
        );
        assert!(matches!(
            result,
            Err(Error::Alpine(AlpineError::Install { .. }))
        ));
        let (result, _) = crate::fake::with_vm(
            |line, _| {
                if line.contains("'--job'") {
                    return Ok(failed(1, "no"));
                }
                Ok(openrc_answer(line))
            },
            |vm| scenarios(vm, &fake_tools().1, &request, None, &mut Vec::new()),
        );
        assert!(matches!(
            result,
            Err(Error::Isolation(IsolationError::Launch { .. }))
        ));
    }
}
