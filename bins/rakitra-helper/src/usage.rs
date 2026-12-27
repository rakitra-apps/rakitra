//! What the host and an app's instances use now.
//!
//! Numbers only, read from `/proc` and the cgroups: nothing here runs a
//! program.

use std::path::Path;

use rakitra_core::AppName;
use rakitra_ipc::helper::{AppUsage, HelperFailure, HelperResponse, HostUsage, unit_prefix};

use crate::docker;
use crate::manager::Init;
use crate::system::{Failure, System, blocking};

fn read(path: &Path) -> Result<String, Failure> {
    std::fs::read_to_string(path).map_err(Failure::io_with("reading", path))
}

/// The load averages of a `/proc/loadavg`, in thousandths.
fn load(text: &str) -> Option<[u32; 3]> {
    let mut fields = text.split_ascii_whitespace();
    let mut milli = || -> Option<u32> {
        let (whole, part) = fields.next()?.split_once('.')?;
        let part: u32 = format!("{part:0<3}").get(..3)?.parse().ok()?;
        whole
            .parse::<u32>()
            .ok()?
            .checked_mul(1000)?
            .checked_add(part)
    };
    Some([milli()?, milli()?, milli()?])
}

/// The value of `name` in a `/proc/meminfo`, in bytes.
fn memory(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?
        .split_ascii_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// The whole seconds of a `/proc/uptime`.
fn uptime(text: &str) -> Option<u64> {
    text.split(['.', ' ']).next()?.parse().ok()
}

/// Answers [`rakitra_ipc::helper::HelperRequest::HostUsage`].
pub(crate) async fn host<R>(system: &System<R>) -> Result<HelperResponse, Failure> {
    let proc = system.paths.proc.clone();
    let apps = system.paths.apps.clone();
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    blocking(move || {
        let meminfo = read(&proc.join("meminfo"))?;
        let disk = rustix::fs::statvfs(&apps)
            .map_err(|error| Failure::io("measuring", &apps, &error.into()))?;
        let found = (|| {
            Some(HostUsage {
                cpus: u32::try_from(cpus).unwrap_or(u32::MAX),
                load_milli: load(&std::fs::read_to_string(proc.join("loadavg")).ok()?)?,
                memory_total: memory(&meminfo, "MemTotal")?,
                memory_available: memory(&meminfo, "MemAvailable")?,
                disk_total: disk.f_blocks.saturating_mul(disk.f_frsize),
                disk_free: disk.f_bavail.saturating_mul(disk.f_frsize),
                uptime_secs: uptime(&std::fs::read_to_string(proc.join("uptime")).ok()?)?,
            })
        })();
        found
            .map(|host| HelperResponse::HostUsage { host })
            .ok_or_else(|| Failure::new(HelperFailure::Io, "/proc could not be understood"))
    })
    .await
}

/// The number after `name` in a file of `name value` lines.
fn stat(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))?
        .trim()
        .parse()
        .ok()
}

/// Adds up the cgroups under `parent` whose names start with `prefix`: one
/// per running instance.
fn measure(parent: &Path, prefix: &str) -> Result<AppUsage, Failure> {
    let mut usage = AppUsage {
        instances: 0,
        memory_bytes: 0,
        cpu_usec: 0,
    };
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(usage),
        Err(error) => return Err(Failure::io("reading", parent, &error)),
    };
    for entry in entries.filter_map(Result::ok) {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(prefix))
        {
            continue;
        }
        let dir = entry.path();
        // An instance that stops while it is read is not running.
        let (Ok(memory), Ok(cpu)) = (
            std::fs::read_to_string(dir.join("memory.current")),
            std::fs::read_to_string(dir.join("cpu.stat")),
        ) else {
            continue;
        };
        usage.instances = usage.instances.saturating_add(1);
        usage.memory_bytes = usage
            .memory_bytes
            .saturating_add(memory.trim().parse().unwrap_or(0));
        usage.cpu_usec = usage
            .cpu_usec
            .saturating_add(stat(&cpu, "usage_usec").unwrap_or(0));
    }
    Ok(usage)
}

/// Answers [`rakitra_ipc::helper::HelperRequest::AppUsage`]. Docker puts
/// its containers outside the units' cgroups, so their use is not known.
pub(crate) async fn app<R>(system: &System<R>, app: &AppName) -> Result<HelperResponse, Failure> {
    if docker::is_marked(system, app) {
        return Ok(HelperResponse::AppUsage { usage: None });
    }
    // With systemd the units are in the system slice; on OpenRC the
    // instances are in Rakitra's own cgroup, named without its prefix.
    let (parent, prefix) = match system.init {
        Init::Systemd => (
            system.paths.cgroup.with_file_name("system.slice"),
            unit_prefix(app),
        ),
        Init::OpenRc => (system.paths.cgroup.clone(), format!("{app}--")),
    };
    let usage = blocking(move || measure(&parent, &prefix)).await?;
    Ok(HelperResponse::AppUsage { usage: Some(usage) })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
