//! The native services of the server (ADR 0053), with `systemctl` or
//! `rc-service`. Everything here needs the `full` level.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::Path;

use rakitra_core::ManagementLevel;
use rakitra_ipc::helper::{HelperFailure, HelperResponse};
use rakitra_ipc::{
    ContainerLogLine, MAX_CONTAINER_LOG_LINES, MAX_INVENTORY_BYTES, MAX_INVENTORY_ITEMS,
    UnitAction, UnitInfo, UnitName,
};

use super::{LOG_OUTPUT, MAX_MESSAGE, TIME_LIMIT};
use crate::inventory::{clean, state};
use crate::manager::Init;
use crate::runner::{JOURNALCTL, Line, RC_SERVICE, RC_UPDATE, Runner, SYSTEMCTL, SystemCommand};
use crate::system::{Failure, System, blocking};

/// The end of the name of a systemd service.
const SUFFIX: &str = ".service";

/// Why changes to a service are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Rakitra's own, and what it runs for apps.
    Own,
    /// SSH and the firewall: never stopped or disabled.
    Lifeline,
    /// It powers the server off or stops everything.
    Power,
}

const LIFELINES: [&str; 8] = [
    "ssh",
    "sshd",
    "dropbear",
    "nftables",
    "ufw",
    "firewalld",
    "iptables",
    "ip6tables",
];

const POWER: [&str; 16] = [
    "systemd-poweroff",
    "systemd-reboot",
    "systemd-halt",
    "systemd-kexec",
    "systemd-soft-reboot",
    "systemd-suspend",
    "systemd-hibernate",
    "systemd-hybrid-sleep",
    "systemd-suspend-then-hibernate",
    "emergency",
    "rescue",
    "reboot",
    "poweroff",
    "halt",
    "killprocs",
    "mount-ro",
];

fn kept(name: &str) -> Option<Kept> {
    let name = name.strip_suffix(SUFFIX).unwrap_or(name);
    // A template's instances are the template.
    let base = name.split_once('@').map_or(name, |(base, _)| base);
    if base.starts_with("rakitra") || base.starts_with("rk-") {
        Some(Kept::Own)
    } else if LIFELINES.contains(&base) || base == "netfilter-persistent" {
        Some(Kept::Lifeline)
    } else if POWER.contains(&base) {
        Some(Kept::Power)
    } else {
        None
    }
}

/// Whether `action` on a service kept as `kept` is refused.
fn refuses(kept: Option<Kept>, action: UnitAction) -> bool {
    match kept {
        None => false,
        Some(Kept::Own | Kept::Power) => true,
        Some(Kept::Lifeline) => matches!(action, UnitAction::Stop | UnitAction::Disable),
    }
}

async fn full<R: Runner>(system: &System<R>, ceiling: ManagementLevel) -> Result<(), Failure> {
    if state(system).await.level.min(ceiling) < ManagementLevel::Full {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "native services need the full level",
        ));
    }
    Ok(())
}

fn command(program: &'static str, args: &[&str]) -> SystemCommand {
    SystemCommand::new(program, args.iter().copied()).with_timeout(TIME_LIMIT)
}

/// The lines a command prints, cleaned.
async fn lines<R: Runner>(
    system: &System<R>,
    command: &SystemCommand,
) -> Result<Vec<String>, Failure> {
    let mut all = Vec::new();
    system
        .runner
        .read_lines(command, LOG_OUTPUT, |line| {
            if let Line::Whole(bytes) | Line::Long(bytes) = line {
                all.push(String::from_utf8_lossy(bytes).into_owned());
            }
            ControlFlow::Continue(())
        })
        .await
        .map_err(|error| Failure::run("reading the services", &error))?;
    Ok(all)
}

/// The names in `dir`, none when there is no directory.
fn names_in(dir: &Path) -> Result<Vec<String>, Failure> {
    let failed = |error| Failure::io("reading", dir, &error);
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| {
                Ok(entry
                    .map_err(failed)?
                    .file_name()
                    .to_string_lossy()
                    .into_owned())
            })
            .collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(failed(error)),
    }
}

/// `(state, boot)` by service name.
type Found = BTreeMap<String, (String, String)>;

async fn found_by_systemd<R: Runner>(system: &System<R>) -> Result<Found, Failure> {
    let mut found = Found::new();
    let files = [
        "list-unit-files",
        "--type=service",
        "--no-legend",
        "--no-pager",
    ];
    for line in lines(system, &command(SYSTEMCTL, &files)).await? {
        let mut words = line.split_whitespace();
        let (Some(unit), Some(boot)) = (words.next(), words.next()) else {
            continue;
        };
        if let Some(name) = unit.strip_suffix(SUFFIX)
            && !name.ends_with('@')
        {
            found.insert(name.to_owned(), ("inactive".to_owned(), clean(boot)));
        }
    }
    let units = [
        "list-units",
        "--type=service",
        "--all",
        "--plain",
        "--no-legend",
        "--no-pager",
    ];
    for line in lines(system, &command(SYSTEMCTL, &units)).await? {
        let mut words = line.split_whitespace();
        let (Some(unit), Some(load), Some(active)) = (words.next(), words.next(), words.next())
        else {
            continue;
        };
        // What is only named by another unit is no service of the server.
        if load == "not-found" {
            continue;
        }
        if let Some(name) = unit.strip_suffix(SUFFIX) {
            found
                .entry(name.to_owned())
                .or_insert_with(|| (String::new(), String::new()))
                .0 = clean(active);
        }
    }
    Ok(found)
}

/// Reads what `OpenRC` keeps in its directories.
async fn found_by_openrc<R: Runner>(system: &System<R>) -> Result<Found, Failure> {
    let scripts = system.paths.init_d.clone();
    let running = system.paths.openrc_state.clone();
    let runlevels = system.paths.runlevels.clone();
    blocking(move || {
        let mut found: Found = names_in(&scripts)?
            .into_iter()
            .map(|name| (name, ("stopped".to_owned(), "disabled".to_owned())))
            .collect();
        for state in ["starting", "started", "stopping", "inactive", "failed"] {
            for name in names_in(&running.join(state))? {
                if let Some(entry) = found.get_mut(&name) {
                    state.clone_into(&mut entry.0);
                }
            }
        }
        for level in names_in(&runlevels)? {
            for name in names_in(&runlevels.join(level))? {
                if let Some(entry) = found.get_mut(&name) {
                    "enabled".clone_into(&mut entry.1);
                }
            }
        }
        Ok(found)
    })
    .await
}

/// Answers with a page of the services, by name.
pub(crate) async fn list_services<R: Runner>(
    system: &System<R>,
    offset: u32,
    ceiling: ManagementLevel,
) -> Result<HelperResponse, Failure> {
    full(system, ceiling).await?;
    let found = match system.init {
        Init::Systemd => found_by_systemd(system).await?,
        Init::OpenRc => found_by_openrc(system).await?,
    };
    let skip = usize::try_from(offset).unwrap_or(usize::MAX);
    let mut all = found
        .into_iter()
        .filter(|(name, _)| name.parse::<UnitName>().is_ok())
        .skip(skip)
        .peekable();
    let mut services = Vec::new();
    let mut size = 0_usize;
    while let Some((name, (state, boot))) = all.peek() {
        let service = UnitInfo {
            name: name.clone(),
            state: state.clone(),
            boot: boot.clone(),
            protected: kept(name).is_some(),
        };
        let length = serde_json::to_vec(&service)
            .map_or(MAX_INVENTORY_BYTES, |json| json.len().saturating_add(1));
        size = size.saturating_add(length);
        if services.len() >= MAX_INVENTORY_ITEMS || size > MAX_INVENTORY_BYTES {
            break;
        }
        services.push(service);
        all.next();
    }
    let next = all
        .peek()
        .and_then(|_| u32::try_from(skip.saturating_add(services.len())).ok());
    Ok(HelperResponse::Services { services, next })
}

fn missing() -> Failure {
    Failure::new(HelperFailure::NotFound, "no service has the name")
}

/// The service `name` stands for, and every name it goes by. An alias is
/// judged by what it points to.
async fn resolve<R: Runner>(
    system: &System<R>,
    name: &UnitName,
) -> Result<(String, Vec<String>), Failure> {
    let given = name.as_str();
    let bare = given.strip_suffix(SUFFIX).unwrap_or(given);
    if bare.ends_with('@') {
        return Err(missing());
    }
    match system.init {
        Init::Systemd => {
            let unit = format!("{bare}{SUFFIX}");
            let show = ["show", "--property=Id,Names,LoadState", "--", &unit];
            let shown = lines(system, &command(SYSTEMCTL, &show)).await?;
            let value = |key: &str| {
                shown
                    .iter()
                    .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                    .unwrap_or_default()
            };
            let id = value("Id");
            if value("LoadState") == "not-found" || id.parse::<UnitName>().is_err() {
                return Err(missing());
            }
            let names = value("Names")
                .split_whitespace()
                .chain([id, unit.as_str()])
                .map(str::to_owned)
                .collect();
            Ok((id.to_owned(), names))
        }
        Init::OpenRc => {
            let script = system.paths.init_d.join(bare);
            let target =
                blocking(move || std::fs::canonicalize(script).map_err(|_| missing())).await?;
            // Such as `net.eth0`, a link to `net.lo`.
            let target = target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or_else(missing)?;
            Ok((bare.to_owned(), vec![bare.to_owned(), target]))
        }
    }
}

/// Starts, stops, restarts, enables or disables a service.
pub(crate) async fn control_service<R: Runner>(
    system: &System<R>,
    name: &UnitName,
    action: UnitAction,
    ceiling: ManagementLevel,
) -> Result<(), Failure> {
    full(system, ceiling).await?;
    let (service, names) = resolve(system, name).await?;
    if names.iter().any(|name| refuses(kept(name), action)) {
        return Err(Failure::new(
            HelperFailure::Protected,
            "the service is protected",
        ));
    }
    let verb = match action {
        UnitAction::Start => "start",
        UnitAction::Stop => "stop",
        UnitAction::Restart => "restart",
        UnitAction::Enable => "enable",
        UnitAction::Disable => "disable",
    };
    let command = match (system.init, action) {
        (Init::Systemd, _) => command(SYSTEMCTL, &[verb, "--", &service]),
        (Init::OpenRc, UnitAction::Enable) => command(RC_UPDATE, &["add", &service, "default"]),
        (Init::OpenRc, UnitAction::Disable) => command(RC_UPDATE, &["del", &service, "default"]),
        // Without the services that need it, such as SSH needing the network.
        (Init::OpenRc, UnitAction::Stop | UnitAction::Restart) => {
            command(RC_SERVICE, &["--nodeps", &service, verb])
        }
        (Init::OpenRc, UnitAction::Start) => command(RC_SERVICE, &[&service, verb]),
    };
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("changing a service", &error))
}

/// A line of `journalctl --output=short-unix`: seconds with a fraction, a
/// space, the host, the program and the message.
fn journal_line(line: &str) -> Option<ContainerLogLine> {
    let (time, rest) = line.split_once(' ')?;
    let (seconds, fraction) = time.split_once('.')?;
    let micros = seconds
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(
            fraction
                .parse::<u64>()
                .ok()
                .filter(|_| fraction.len() == 6)?,
        )?;
    // The host is the server itself.
    let message = rest.split_once(' ').map_or(rest, |(_, message)| message);
    let mut clean = String::new();
    for character in message.chars().filter(|c| *c == '\t' || !c.is_control()) {
        if clean.len().saturating_add(character.len_utf8()) > MAX_MESSAGE {
            break;
        }
        clean.push(character);
    }
    Some(ContainerLogLine {
        time: micros,
        message: clean,
    })
}

/// Answers with the newest journal lines of a service that fit one answer.
/// `OpenRC` keeps no log per service.
pub(crate) async fn service_logs<R: Runner>(
    system: &System<R>,
    name: &UnitName,
    count: u32,
    ceiling: ManagementLevel,
) -> Result<HelperResponse, Failure> {
    full(system, ceiling).await?;
    if system.init == Init::OpenRc {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            "OpenRC keeps no log per service",
        ));
    }
    let (service, _) = resolve(system, name).await?;
    let unit = format!("--unit={service}");
    let count = format!("--lines={}", count.clamp(1, MAX_CONTAINER_LOG_LINES));
    let args = [
        unit.as_str(),
        count.as_str(),
        "--output=short-unix",
        "--quiet",
        "--no-pager",
    ];
    let mut kept: Vec<ContainerLogLine> = Vec::new();
    for line in lines(system, &command(JOURNALCTL, &args)).await? {
        kept.extend(journal_line(&line));
    }
    let mut size = 0_usize;
    let fits = kept
        .iter()
        .rev()
        .take_while(|line| {
            let length = serde_json::to_vec(line)
                .map_or(MAX_INVENTORY_BYTES, |json| json.len().saturating_add(1));
            size = size.saturating_add(length);
            size <= MAX_INVENTORY_BYTES
        })
        .count();
    Ok(HelperResponse::ContainerLog {
        lines: kept.split_off(kept.len().saturating_sub(fits)),
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn what_keeps_the_server_reachable_is_not_stopped() {
        for (name, action, refused) in [
            ("nginx.service", UnitAction::Stop, false),
            ("ssh.service", UnitAction::Stop, true),
            ("sshd@1-2.service", UnitAction::Disable, true),
            ("sshd", UnitAction::Restart, false),
            ("nftables", UnitAction::Stop, true),
            ("rakitra-helper.service", UnitAction::Restart, true),
            ("rk-web", UnitAction::Start, true),
            ("systemd-poweroff.service", UnitAction::Start, true),
            ("systemd-resolved.service", UnitAction::Stop, false),
        ] {
            assert_eq!(refuses(kept(name), action), refused, "{name} {action:?}");
        }
    }

    #[test]
    fn a_journal_line_gives_its_time_and_message() {
        let line = journal_line("1700000000.000001 host nginx[1]: ready").unwrap();
        assert_eq!(line.time, 1_700_000_000_000_001);
        assert_eq!(line.message, "nginx[1]: ready");
        for bad in ["", "-- Reboot --", "1.5 host x", "x.000001 host y"] {
            assert_eq!(journal_line(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_name_is_kept_for_what_it_stands_for() {
        assert!(matches!(kept("rk-web.service"), Some(Kept::Own)));
        assert!(matches!(kept("netfilter-persistent"), Some(Kept::Lifeline)));
        assert!(kept("nginx@one.service").is_none());
    }

    #[test]
    fn a_directory_that_is_missing_has_no_names_and_a_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();

        assert_eq!(
            names_in(&dir.path().join("missing")).unwrap(),
            Vec::<String>::new()
        );
        assert!(names_in(&file).is_err());
    }
}
