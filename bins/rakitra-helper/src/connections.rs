//! Puts in place the connections between apps and the strict rules
//! (ADR 0049).
//!
//! `rakitrad` sends the whole state of the server every time. From it the
//! helper writes one nftables table of its own, the variables each app reads
//! its connections from, and what keeps an app from starting while its rules
//! are not loaded. Every value in the table is a number or an address that
//! was parsed into its type; no name from a request goes into it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{ErrorKind, Read as _};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use rakitra_core::{AppName, ContainerEngine};
use rakitra_ipc::helper::HelperFailure;
use rakitra_ipc::network::{Network, NetworkApp, NetworkConnection, NetworkTarget};

use crate::containers::OPEN_LOOPBACK;
use crate::docker::{self, Bridge};
use crate::manager::Init;
use crate::openrc::make_private_dir;
use crate::runner::{NFT, Runner, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, user_name, write_atomic};
use crate::{unit, users};

/// The rules loaded at boot, in the helper's directory.
const RULES: &str = "connections.nft";

/// The rules being loaded.
const RULES_NEW: &str = "connections.nft.new";

/// The state the rules were made from, which writing a unit reads.
const STATE: &str = "connections.json";

/// The bridges of the Docker apps the rules were last made with.
const BRIDGES: &str = "bridges.json";

/// The variables of each app's connections.
pub(crate) const ENV_DIR_NAME: &str = "connect";

/// `OpenRC`: the chain each instance script looks for before it starts.
pub(crate) const MARKS_DIR_NAME: &str = "connections.d";

/// The drop-in of the instances of one app.
const DROP_IN: &str = "rakitra-connections.conf";

/// The names of the units that forward a Docker app's connections.
const SOCKET_PREFIX: &str = "rakitra-connect-";

/// What forwards the connections of a socket, shipped with systemd.
const SOCKET_PROXYD: &str = "/lib/systemd/systemd-socket-proxyd";

/// The most of the saved state that is read: more than a request can hold.
const MAX_STATE_LEN: u64 = 1024 * 1024;

/// The users of `rakitrad` (and of the agent), which check the apps' health,
/// and of the proxy, which sends them the requests of the sites.
const SYSTEM_USERS: [&str; 2] = ["rakitrad", "rakitra-proxy"];

/// Where `slirp4netns` shows the host's loopback to a container.
const SLIRP_HOST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);

/// The private and local IPv4 networks a strict app may not open
/// connections to.
const LOCAL_V4: &str =
    "10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, 100.64.0.0/10, 224.0.0.0/4";

/// The same for IPv6.
const LOCAL_V6: &str = "fc00::/7, fe80::/10, ff00::/8";

/// Where a connection leads on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Destination {
    /// A port on `127.0.0.1`.
    Local(u16),
    /// A port on another loopback address.
    Loopback(Ipv4Addr, u16),
    /// A private address, reached directly.
    Private(Ipv4Addr, u16),
    /// An app that has no live instance.
    Down,
}

fn destination(target: &NetworkTarget) -> Destination {
    match target {
        NetworkTarget::App { port, .. } => {
            port.map_or(Destination::Down, |port| Destination::Local(port.get()))
        }
        NetworkTarget::Address { address } => {
            let (ip, port) = (address.ip(), address.port());
            if ip == Ipv4Addr::LOCALHOST {
                Destination::Local(port)
            } else if ip.is_loopback() {
                Destination::Loopback(ip, port)
            } else {
                Destination::Private(ip, port)
            }
        }
    }
}

/// The user IDs the rules name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Uids {
    /// The users of the apps that have one.
    apps: BTreeMap<AppName, u32>,
    /// Root, `rakitrad` and the proxy, which reach every app.
    system: BTreeSet<u32>,
    /// The Podman apps with a unit that still opens the host's loopback.
    open: BTreeSet<AppName>,
}

/// `{ a, b }`.
fn set<T: std::fmt::Display>(items: impl IntoIterator<Item = T>) -> String {
    let items: Vec<String> = items.into_iter().map(|item| item.to_string()).collect();
    format!("{{ {} }}", items.join(", "))
}

/// The app has its own chain in the table: it is strict, or it is a Podman
/// app with a connection, whose container is shown the host's loopback. A
/// Docker app's chain is empty: it shows that the table has the app's rules.
fn has_chain(app: &NetworkApp, uids: &Uids) -> bool {
    match app.engine {
        Some(ContainerEngine::Podman) => {
            app.strict || !app.connections.is_empty() || uids.open.contains(&app.app)
        }
        None | Some(ContainerEngine::Docker) => app.strict,
    }
}

/// The users allowed to reach the strict app `target`.
fn sources(network: &Network, uids: &Uids, target: &AppName) -> BTreeSet<u32> {
    let mut allowed = uids.system.clone();
    allowed.extend(uids.apps.get(target));
    for app in network.apps() {
        let declares = app.connections.iter().any(|connection| {
            matches!(&connection.target, NetworkTarget::App { app, .. } if app == target)
        });
        if declares {
            allowed.extend(uids.apps.get(&app.app));
        }
    }
    allowed
}

/// The chain of one app: what it may open a connection to.
fn app_chain(app: &NetworkApp, uid: u32) -> String {
    let mut chain = format!("\tchain app_{uid} {{\n\t\tct direction reply accept\n");
    for connection in &app.connections {
        let port = connection.port.get();
        match destination(&connection.target) {
            Destination::Local(_) | Destination::Loopback(..) => {
                let _ = writeln!(
                    chain,
                    "\t\tmeta l4proto tcp ct status dnat ct original ip daddr 127.0.0.1 \
                     ct original proto-dst {port} accept"
                );
                // As with a private address, a declared address is also
                // open under its own port: a rootless Podman app pulls its
                // image from there as its own user.
                if let NetworkTarget::Address { address } = &connection.target {
                    let (ip, port) = (address.ip(), address.port());
                    let _ = writeln!(chain, "\t\tip daddr {ip} tcp dport {port} accept");
                }
            }
            Destination::Private(ip, port) => {
                let _ = writeln!(chain, "\t\tip daddr {ip} tcp dport {port} accept");
            }
            Destination::Down => {}
        }
    }
    if !app.ports.is_empty() {
        let ports = set(app.ports.iter().map(|port| port.get()));
        let _ = writeln!(chain, "\t\toifname \"lo\" tcp dport {ports} accept");
    }
    chain.push_str("\t\tmeta l4proto { tcp, udp } th dport 53 accept\n");
    chain.push_str("\t\toifname \"lo\" reject\n");
    if app.strict {
        let _ = writeln!(chain, "\t\tip daddr {{ {LOCAL_V4} }} reject");
        let _ = writeln!(chain, "\t\tip6 daddr {{ {LOCAL_V6} }} reject");
    }
    chain.push_str("\t}\n");
    chain
}

/// What goes into the chains that see the bridges of Docker apps.
#[derive(Debug, Default)]
struct BridgeRules {
    /// Keeps each gateway's connection ports to its own bridge.
    gateways: String,
    /// What a strict app's container may open on the host.
    input: String,
    /// What may not be forwarded into a strict app's bridge.
    inbound: String,
    /// What a strict app's container may reach through the host.
    forward: String,
    /// Who on the host may open a connection to a strict app's container.
    output: String,
}

/// The ports of the connections a Docker app reaches through its gateway.
fn gateway_ports(app: &NetworkApp) -> Vec<u16> {
    app.connections
        .iter()
        .filter(|connection| !matches!(destination(&connection.target), Destination::Private(..)))
        .map(|connection| connection.port.get())
        .collect()
}

impl BridgeRules {
    fn add(&mut self, app: &NetworkApp, bridge: &Bridge, system: &BTreeSet<u32>) {
        let (name, gateway) = (&bridge.interface, bridge.gateway);
        let ports = gateway_ports(app);
        if !ports.is_empty() {
            let _ = writeln!(
                self.gateways,
                "\t\tip daddr {gateway} tcp dport {} iifname != \"{name}\" reject",
                set(&ports)
            );
        }
        if !app.strict {
            return;
        }
        let from = format!("\t\tiifname \"{name}\"");
        let dns = "meta l4proto { tcp, udp } th dport 53 accept";
        let _ = writeln!(self.input, "{from} ct direction reply accept");
        let _ = writeln!(self.input, "{from} {dns}");
        if !ports.is_empty() {
            let _ = writeln!(
                self.input,
                "{from} ip daddr {gateway} tcp dport {} accept",
                set(&ports)
            );
        }
        let _ = writeln!(self.input, "{from} reject");
        let _ = writeln!(
            self.inbound,
            "\t\toifname \"{name}\" iifname != \"{name}\" ct direction original reject"
        );
        let _ = writeln!(self.forward, "{from} ct direction reply accept");
        let _ = writeln!(self.forward, "{from} oifname \"{name}\" accept");
        for connection in &app.connections {
            if let Destination::Private(ip, port) = destination(&connection.target) {
                let _ = writeln!(self.forward, "{from} ip daddr {ip} tcp dport {port} accept");
            }
        }
        let _ = writeln!(self.forward, "{from} {dns}");
        let _ = writeln!(self.forward, "{from} ip daddr {{ {LOCAL_V4} }} reject");
        let _ = writeln!(self.forward, "{from} ip6 daddr {{ {LOCAL_V6} }} reject");
        let _ = writeln!(
            self.output,
            "\t\toifname \"{name}\" ct direction original meta skuid != {} reject",
            set(system)
        );
    }
}

/// The whole table, which replaces the one loaded before in one step.
fn render(network: &Network, uids: &Uids, bridges: &BTreeMap<AppName, Bridge>) -> String {
    let mut dnat = String::new();
    let mut guarded = BTreeSet::new();
    let mut strict = String::new();
    let mut down = String::new();
    let mut jumps = String::new();
    let mut chains = String::new();
    let mut docker = BridgeRules::default();
    for app in network.apps() {
        if app.strict && !app.ports.is_empty() {
            guarded.extend(app.ports.iter().map(|port| port.get()));
            let ports = set(app.ports.iter().map(|port| port.get()));
            let allowed = sources(network, uids, &app.app);
            let _ = writeln!(
                strict,
                "\t\toifname \"lo\" ct direction original tcp dport {ports} \
                 meta skuid != {} reject",
                set(allowed)
            );
        }
        let Some(&uid) = uids.apps.get(&app.app) else {
            continue;
        };
        // The forwarders of a Docker app run as its user, so these lead
        // them to their targets too.
        for connection in &app.connections {
            let port = connection.port.get();
            let from = format!("meta skuid {uid} ip daddr 127.0.0.1 tcp dport {port}");
            match destination(&connection.target) {
                Destination::Local(target) => {
                    let _ = writeln!(dnat, "\t\t{from} redirect to :{target}");
                }
                Destination::Loopback(ip, target) => {
                    let _ = writeln!(dnat, "\t\t{from} dnat ip to {ip}:{target}");
                }
                Destination::Down => {
                    let _ = writeln!(down, "\t\t{from} reject");
                }
                Destination::Private(..) => {}
            }
        }
        if app.engine == Some(ContainerEngine::Docker) {
            if let Some(bridge) = bridges.get(&app.app) {
                docker.add(app, bridge, &uids.system);
                if has_chain(app, uids) {
                    let _ = writeln!(chains, "\tchain app_{uid} {{\n\t}}");
                }
            }
        } else if has_chain(app, uids) {
            let _ = writeln!(jumps, "\t\tmeta skuid {uid} jump app_{uid}");
            chains.push_str(&app_chain(app, uid));
        }
    }
    let guard = if guarded.is_empty() {
        String::new()
    } else {
        format!("\t\tiifname != \"lo\" tcp dport {} reject\n", set(guarded))
    };
    let BridgeRules {
        gateways,
        input,
        inbound,
        forward,
        output,
    } = docker;
    let forwarding = if forward.is_empty() {
        String::new()
    } else {
        format!(
            "\tchain docker_forward {{\n\
             \t\ttype filter hook forward priority -10; policy accept;\n\
             {inbound}{forward}\t}}\n"
        )
    };
    format!(
        "\
# Written by rakitra-helper (ADR 0049). Changes are overwritten.
table inet rakitra_apps
delete table inet rakitra_apps
table inet rakitra_apps {{
\tchain dnat_out {{
\t\ttype nat hook output priority -100; policy accept;
{dnat}\t}}
{chains}\tchain input_guard {{
\t\ttype filter hook input priority 0; policy accept;
{guard}{gateways}{input}\t}}
{forwarding}\tchain filter_out {{
\t\ttype filter hook output priority 0; policy accept;
{output}{strict}{down}{jumps}\t}}
}}
"
    )
}

/// The name of the variable an app reads a connection from.
pub(crate) fn variable(connection: &NetworkConnection) -> String {
    let name = connection.name.to_string();
    format!(
        "RAKITRA_CONNECT_{}",
        name.to_ascii_uppercase().replace('-', "_")
    )
}

/// The env file of one app's connections.
fn env_text(app: &NetworkApp, init: Init, bridge: Option<&Bridge>) -> String {
    let host = match (app.engine, init) {
        (Some(ContainerEngine::Docker), _) => {
            bridge.map_or(Ipv4Addr::LOCALHOST, |bridge| bridge.gateway)
        }
        (Some(ContainerEngine::Podman), Init::Systemd) => SLIRP_HOST,
        _ => Ipv4Addr::LOCALHOST,
    };
    let mut text = String::new();
    for connection in &app.connections {
        let (ip, port) = match destination(&connection.target) {
            Destination::Private(ip, port) => (ip, port),
            _ => (host, connection.port.get()),
        };
        let _ = writeln!(text, "{}=\"{ip}:{port}\"", variable(connection));
    }
    text
}

/// The apps that get variables or are kept off the host's loopback, and are
/// held back until their rules are loaded.
fn held<'a>(network: &'a Network, uids: &'a Uids) -> impl Iterator<Item = &'a NetworkApp> {
    network
        .apps()
        .iter()
        .filter(|app| app.strict || !app.connections.is_empty() || uids.open.contains(&app.app))
}

/// The apps with an instance unit that opens the host's loopback to its
/// container. It stays so until a deployment replaces the unit, also after
/// the app's last connection is removed (ADR 0049).
fn open_units(units: &Path) -> Result<BTreeSet<AppName>, Failure> {
    let entries = std::fs::read_dir(units).map_err(Failure::io_with("listing", units))?;
    let mut open = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", units))?;
        let name = entry.file_name();
        let instance = name
            .to_str()
            .and_then(|name| name.strip_prefix("rakitra-")?.strip_suffix(".service"))
            .and_then(|name| name.rsplit_once("--"));
        let Some(app) = instance.and_then(|(app, _)| app.parse::<AppName>().ok()) else {
            continue;
        };
        let path = entry.path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // Removed by another request since it was listed.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(Failure::io("reading", &path, &error)),
        };
        if text.contains(OPEN_LOOPBACK) {
            open.insert(app);
        }
    }
    Ok(open)
}

/// `network` with the apps of `open` that no longer have rules of their own.
fn with_open(network: &Network, open: &BTreeSet<AppName>) -> Result<Network, Failure> {
    let mut apps = network.apps().to_vec();
    apps.extend(
        open.iter()
            .filter(|name| network.app(name).is_none())
            .map(|name| NetworkApp {
                app: name.clone(),
                engine: Some(ContainerEngine::Podman),
                strict: false,
                ports: Vec::new(),
                connections: Vec::new(),
            }),
    );
    Network::try_from(apps).map_err(|error| Failure::new(HelperFailure::Io, error.to_string()))
}

/// The chain an app's instances wait for.
fn chain_name(app: &NetworkApp, uids: &Uids) -> String {
    match uids.apps.get(&app.app) {
        Some(uid) if has_chain(app, uids) => format!("app_{uid}"),
        _ => "dnat_out".to_owned(),
    }
}

/// The name of the drop-in directory every instance of `app` reads.
fn drop_in_dir(app: &AppName) -> String {
    format!("rakitra-{app}--.service.d")
}

/// The template unit that fails while the chain it is named after is not
/// loaded. A unit of its own: a command of an instance's unit gets the app's
/// environment, and one that runs as root must not.
const CHAIN_UNIT: &str = "rakitra-chain@.service";

fn chain_unit() -> String {
    format!(
        "\
# Written by rakitra-helper (ADR 0049). Changes are overwritten.
[Unit]
Description=Rakitra check that the rules of %i are loaded
Requires=rakitra-connections.service
After=rakitra-connections.service
StartLimitIntervalSec=0

[Service]
Type=oneshot
ExecStart={NFT} list chain inet rakitra_apps %i
"
    )
}

fn drop_in(chain: &str, sockets: &[String]) -> String {
    // Wants, not Requires: removing a connection stops its socket, which
    // must not stop the app.
    let wants = if sockets.is_empty() {
        String::new()
    } else {
        let sockets = sockets.join(" ");
        format!("Wants={sockets}\nAfter={sockets}\n")
    };
    format!(
        "\
# Written by rakitra-helper (ADR 0049). Changes are overwritten.
[Unit]
Requires=rakitra-connections.service rakitra-chain@{chain}.service
After=rakitra-connections.service rakitra-chain@{chain}.service
{wants}"
    )
}

/// The socket and service units that forward one connection of the Docker
/// app `app`, by name. The forwarder connects to the port on loopback as the
/// app's user, so the rules that lead and close that user lead and close it.
fn forwarder(app: &AppName, port: u16, gateway: Ipv4Addr) -> [(String, String); 2] {
    let unit = format!("{SOCKET_PREFIX}{app}-{port}");
    let header = "# Written by rakitra-helper (ADR 0049). Changes are overwritten.";
    let socket = format!(
        "\
{header}
[Unit]
Description=Rakitra connection of {app} on port {port}
Requires=rakitra-connections.service
After=rakitra-connections.service

[Socket]
ListenStream={gateway}:{port}
FreeBind=yes
"
    );
    let service = format!(
        "\
{header}
[Unit]
Description=Rakitra forwarder of {app} on port {port}
Requires={unit}.socket
After={unit}.socket

[Service]
User={user}
ExecStart={SOCKET_PROXYD} --exit-idle-time=5min 127.0.0.1:{port}
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
CapabilityBoundingSet=
",
        user = user_name(app),
    );
    [
        (format!("{unit}.socket"), socket),
        (format!("{unit}.service"), service),
    ]
}

/// Whether `unit` is a forwarder of `app`, or of any app when `None`.
fn is_forwarder(unit: &str, app: Option<&AppName>) -> bool {
    let Some(rest) = unit.strip_prefix(SOCKET_PREFIX).and_then(|rest| {
        rest.strip_suffix(".socket")
            .or_else(|| rest.strip_suffix(".service"))
    }) else {
        return false;
    };
    let Some((owner, port)) = rest.rsplit_once('-') else {
        return false;
    };
    port.len() == 5
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && app.is_none_or(|app| owner == app.as_str())
}

/// The forwarders in the unit directory, of `app` or of every app.
fn forwarders(units: &Path, app: Option<&AppName>) -> Result<Vec<String>, Failure> {
    let entries = std::fs::read_dir(units).map_err(Failure::io_with("listing", units))?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", units))?;
        if let Some(name) = entry.file_name().to_str()
            && is_forwarder(name, app)
        {
            found.push(name.to_owned());
        }
    }
    found.sort();
    Ok(found)
}

async fn systemctl_units<R: Runner>(
    system: &System<R>,
    verb: &str,
    units: &[String],
) -> Result<(), Failure> {
    if units.is_empty() {
        return Ok(());
    }
    let args = std::iter::once(verb).chain(units.iter().map(String::as_str));
    system
        .runner
        .run(&unit::systemctl(args))
        .await
        .map_err(|error| Failure::run(&format!("systemctl {verb}"), &error))
}

/// Makes the forwarder units `wanted` (by name) the only ones, and tells
/// whether systemd has to read the units again, and which sockets that ran
/// with another address to start once it has.
async fn write_forwarders<R: Runner>(
    system: &System<R>,
    wanted: BTreeMap<String, String>,
) -> Result<(bool, Vec<String>), Failure> {
    let units = system.paths.units.clone();
    let (dir, texts) = (units.clone(), wanted.clone());
    let (stale, changed) = blocking(move || {
        let found = forwarders(&dir, None)?;
        let mut stale = Vec::new();
        let mut changed = Vec::new();
        for name in found {
            match texts.get(&name) {
                None => stale.push(name),
                Some(text) => {
                    let path = dir.join(&name);
                    let old = std::fs::read(&path)
                        .map_err(|error| Failure::io("reading", &path, &error))?;
                    if old != text.as_bytes() {
                        changed.push(name);
                    }
                }
            }
        }
        Ok((stale, changed))
    })
    .await?;
    let stop: Vec<String> = stale.iter().chain(&changed).cloned().collect();
    systemctl_units(system, "stop", &stop).await?;
    let restart = changed
        .into_iter()
        .filter(|name| name.ends_with(".socket"))
        .collect();
    let reload = blocking(move || {
        let mut reload = !stale.is_empty();
        for name in &stale {
            remove_if_present(&units.join(name))?;
        }
        for (name, text) in &wanted {
            reload |= write_if_changed(&units, name, text, 0o644)?;
        }
        Ok(reload)
    })
    .await?;
    Ok((reload, restart))
}

/// Stops and removes the forwarders of `app`, which run as its user.
pub(crate) async fn remove_sockets<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<(), Failure> {
    if system.init != Init::Systemd {
        return Ok(());
    }
    let units = system.paths.units.clone();
    let (dir, owner) = (units.clone(), app.clone());
    let found = blocking(move || forwarders(&dir, Some(&owner))).await?;
    if found.is_empty() {
        return Ok(());
    }
    systemctl_units(system, "stop", &found).await?;
    blocking(move || {
        for name in &found {
            remove_if_present(&units.join(name))?;
        }
        Ok(())
    })
    .await?;
    unit::reload(system).await
}

/// Writes `dir/name` when it does not already hold `text`, and tells whether
/// it did.
fn write_if_changed(dir: &Path, name: &str, text: &str, mode: u32) -> Result<bool, Failure> {
    let path = dir.join(name);
    match std::fs::read(&path) {
        Ok(found) if found == text.as_bytes() => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Failure::io("reading", &path, &error)),
    }
    write_atomic(dir, name, text.as_bytes(), mode)?;
    Ok(true)
}

/// Removes the files of `dir` whose names are not in `keep`.
fn remove_others(dir: &Path, keep: &BTreeSet<String>) -> Result<(), Failure> {
    let entries = std::fs::read_dir(dir).map_err(Failure::io_with("listing", dir))?;
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", dir))?;
        if entry
            .file_name()
            .to_str()
            .is_none_or(|name| !keep.contains(name))
        {
            remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

/// Puts the systemd drop-ins of `wanted` (directory name to text) in place
/// and removes the others, telling whether anything changed.
fn write_drop_ins(units: &Path, wanted: &BTreeMap<String, String>) -> Result<bool, Failure> {
    let mut changed = false;
    for (name, text) in wanted {
        let dir = units.join(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(Failure::io("making", &dir, &error)),
        }
        changed |= write_if_changed(&dir, DROP_IN, text, 0o644)?;
    }
    let entries = std::fs::read_dir(units).map_err(Failure::io_with("listing", units))?;
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", units))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("rakitra-")
            || !name.ends_with("--.service.d")
            || wanted.contains_key(name)
        {
            continue;
        }
        let file: PathBuf = entry.path().join(DROP_IN);
        if file.exists() {
            remove_if_present(&file)?;
            changed = true;
            // Someone else's drop-ins keep the directory.
            let _ = std::fs::remove_dir(entry.path());
        }
    }
    Ok(changed)
}

/// The users the rules name, from the user database.
async fn uids<R: Runner>(
    system: &System<R>,
    network: &Network,
    open: BTreeSet<AppName>,
) -> Result<Uids, Failure> {
    let names = network.apps().iter().map(|app| app.app.clone()).collect();
    let (apps, mut others) = users::uids(&system.paths.passwd, names, &SYSTEM_USERS).await?;
    others.extend([0, system.rakitrad.uid]);
    Ok(Uids {
        apps,
        system: others,
        open,
    })
}

/// The bridge of each Docker app that is held.
async fn bridges<R: Runner>(
    system: &System<R>,
    network: &Network,
    uids: &Uids,
) -> Result<BTreeMap<AppName, Bridge>, Failure> {
    let path = system.paths.connections.join(BRIDGES);
    let last: BTreeMap<AppName, Bridge> = blocking(move || {
        // Without the file there is no rule to keep.
        Ok(std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default())
    })
    .await?;
    // An app without a user has never been deployed.
    let docker_apps: Vec<&AppName> = held(network, uids)
        .filter(|app| app.engine == Some(ContainerEngine::Docker))
        .filter(|app| uids.apps.contains_key(&app.app))
        .map(|app| &app.app)
        .collect();
    let mut bridges = BTreeMap::new();
    if docker_apps.is_empty() {
        return Ok(bridges);
    }
    // Asked once, and only when there is something to fall back on: a daemon
    // that hangs would otherwise cost a time limit for each app, longer than
    // rakitrad waits for the rules.
    let answers =
        !docker_apps.iter().any(|app| last.contains_key(*app)) || docker::answers(system).await;
    for app in docker_apps {
        // While the daemon does not answer, the app keeps the rules it had,
        // and those of other apps still change.
        let bridge = match last.get(app) {
            Some(bridge) if !answers => {
                tracing::warn!(app = %app, "Docker does not answer; keeping the app's last rules");
                bridge.clone()
            }
            _ => docker::bridge(system, app).await?,
        };
        bridges.insert(app.clone(), bridge);
    }
    Ok(bridges)
}

/// Loads the rules of `network` and keeps them for the next boot.
pub(crate) async fn apply<R: Runner>(system: &System<R>, network: &Network) -> Result<(), Failure> {
    let units = system.paths.units.clone();
    let open = match system.init {
        Init::Systemd => blocking(move || open_units(&units)).await?,
        // pasta only forwards the declared ports, which lead nowhere once
        // the connection is gone.
        Init::OpenRc => BTreeSet::new(),
    };
    let everyone = with_open(network, &open)?;
    let uids = uids(system, &everyone, open).await?;
    let bridges = bridges(system, &everyone, &uids).await?;
    let rules = render(&everyone, &uids, &bridges);
    let dir = system.paths.connections.clone();
    let staged = dir.join(RULES_NEW);
    let (to, text) = (dir.clone(), rules.clone());
    blocking(move || write_atomic(&to, RULES_NEW, text.as_bytes(), 0o600)).await?;
    system
        .runner
        .run(&SystemCommand::new(
            NFT,
            ["-f".into(), staged.clone().into_os_string()],
        ))
        .await
        .map_err(|error| Failure::run("nft -f", &error))?;

    let state = serde_json::to_string(network)
        .map_err(|error| Failure::new(HelperFailure::Io, format!("encoding the state: {error}")))?;
    let used = serde_json::to_string(&bridges).map_err(|error| {
        Failure::new(HelperFailure::Io, format!("encoding the bridges: {error}"))
    })?;
    let env: BTreeMap<String, String> = held(&everyone, &uids)
        .filter(|app| !app.connections.is_empty())
        .filter(|app| app.engine != Some(ContainerEngine::Docker) || bridges.contains_key(&app.app))
        .map(|app| {
            let text = env_text(app, system.init, bridges.get(&app.app));
            (format!("{}.env", app.app), text)
        })
        .collect();
    let marks: BTreeMap<String, String> = held(&everyone, &uids)
        .map(|app| (app.app.to_string(), chain_name(app, &uids)))
        .collect();
    let mut drop_ins = BTreeMap::new();
    let mut forwarding = BTreeMap::new();
    for app in held(&everyone, &uids) {
        let mut sockets = Vec::new();
        if let Some(bridge) = bridges.get(&app.app) {
            for port in gateway_ports(app) {
                let [socket, service] = forwarder(&app.app, port, bridge.gateway);
                sockets.push(socket.0.clone());
                forwarding.extend([socket, service]);
            }
        }
        drop_ins.insert(
            drop_in_dir(&app.app),
            drop_in(&chain_name(app, &uids), &sockets),
        );
    }
    let init = system.init;
    let units = system.paths.units.clone();
    let reload = blocking(move || {
        write_atomic(&dir, RULES, rules.as_bytes(), 0o600)?;
        write_atomic(&dir, STATE, state.as_bytes(), 0o600)?;
        write_atomic(&dir, BRIDGES, used.as_bytes(), 0o600)?;
        remove_if_present(&dir.join(RULES_NEW))?;
        let env_dir = dir.join(ENV_DIR_NAME);
        make_private_dir(&env_dir)?;
        for (name, text) in &env {
            write_if_changed(&env_dir, name, text, 0o600)?;
        }
        remove_others(&env_dir, &env.keys().cloned().collect())?;
        match init {
            Init::Systemd => {
                // Before the drop-ins that require it.
                let template = write_if_changed(&units, CHAIN_UNIT, &chain_unit(), 0o644)?;
                Ok(write_drop_ins(&units, &drop_ins)? || template)
            }
            Init::OpenRc => {
                let marks_dir = dir.join(MARKS_DIR_NAME);
                make_private_dir(&marks_dir)?;
                for (name, chain) in &marks {
                    write_if_changed(&marks_dir, name, chain, 0o600)?;
                }
                remove_others(&marks_dir, &marks.keys().cloned().collect())?;
                Ok(false)
            }
        }
    })
    .await?;
    let (forwarders_changed, restart) = match init {
        Init::Systemd => write_forwarders(system, forwarding).await?,
        Init::OpenRc => (false, Vec::new()),
    };
    if reload || forwarders_changed {
        unit::reload(system).await?;
    }
    systemctl_units(system, "start", &restart).await
}

/// The saved state's entry for `app`.
async fn saved<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Option<NetworkApp>, Failure> {
    let path = system.paths.connections.join(STATE);
    let app = app.clone();
    blocking(move || {
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Failure::io("reading", &path, &error)),
        };
        let mut text = String::new();
        file.take(MAX_STATE_LEN)
            .read_to_string(&mut text)
            .map_err(Failure::io_with("reading", &path))?;
        let network: Network = serde_json::from_str(&text).map_err(|error| {
            Failure::new(
                HelperFailure::Io,
                format!("{} is not readable: {error}", path.display()),
            )
        })?;
        Ok(network.app(&app).cloned())
    })
    .await
}

/// The names of the variables the saved state gives `app`.
pub(crate) async fn variables<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Vec<String>, Failure> {
    Ok(saved(system, app).await?.map_or_else(Vec::new, |app| {
        app.connections.iter().map(variable).collect()
    }))
}

/// Whether the saved state gives the Podman app `app` a connection that goes
/// through the host's loopback, and the ports of those connections.
pub(crate) async fn loopback_ports<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Vec<u16>, Failure> {
    Ok(saved(system, app)
        .await?
        .map_or_else(Vec::new, |app| gateway_ports(&app)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::AppPort;

    use super::*;
    use crate::system::tests::Fixture;

    fn name(text: &str) -> AppName {
        text.parse().unwrap()
    }

    fn to_app(connection: &str, port: u16, app: &str, live: Option<u16>) -> NetworkConnection {
        NetworkConnection {
            name: connection.parse().unwrap(),
            port: port.try_into().unwrap(),
            target: NetworkTarget::App {
                app: name(app),
                port: live.map(|port| AppPort::try_from(port).unwrap()),
            },
        }
    }

    fn to_address(connection: &str, port: u16, address: &str) -> NetworkConnection {
        NetworkConnection {
            name: connection.parse().unwrap(),
            port: port.try_into().unwrap(),
            target: NetworkTarget::Address {
                address: address.parse().unwrap(),
            },
        }
    }

    fn app(app: &str, port: u16, strict: bool, connections: Vec<NetworkConnection>) -> NetworkApp {
        NetworkApp {
            app: name(app),
            engine: None,
            strict,
            ports: vec![AppPort::try_from(port).unwrap()],
            connections,
        }
    }

    fn known(apps: &[(&str, u32)]) -> Uids {
        Uids {
            apps: apps.iter().map(|(app, uid)| (name(app), *uid)).collect(),
            system: BTreeSet::from([0, 990, 991]),
            open: BTreeSet::new(),
        }
    }

    #[test]
    fn a_connection_is_redirected_only_for_the_app_that_declares_it() {
        let network = Network::try_from(vec![app(
            "web",
            20000,
            false,
            vec![
                to_app("api", 30000, "api", Some(20002)),
                to_address("db", 30001, "127.0.0.1:5432"),
                to_address("cache", 30002, "127.0.0.2:6379"),
                to_address("search", 30003, "10.0.0.5:9200"),
                to_app("jobs", 30004, "jobs", None),
            ],
        )])
        .unwrap();

        let rules = render(&network, &known(&[("web", 1001)]), &BTreeMap::new());

        for line in [
            "meta skuid 1001 ip daddr 127.0.0.1 tcp dport 30000 redirect to :20002",
            "meta skuid 1001 ip daddr 127.0.0.1 tcp dport 30001 redirect to :5432",
            "meta skuid 1001 ip daddr 127.0.0.1 tcp dport 30002 dnat ip to 127.0.0.2:6379",
            "meta skuid 1001 ip daddr 127.0.0.1 tcp dport 30004 reject",
        ] {
            assert!(rules.contains(line), "{line}\n{rules}");
        }
        assert!(!rules.contains("30003"), "{rules}");
        assert!(!rules.contains("jump"), "{rules}");
    }

    #[test]
    fn a_strict_app_is_closed_both_ways_except_for_what_is_declared() {
        let network = Network::try_from(vec![
            app(
                "web",
                20000,
                false,
                vec![to_app("api", 30000, "api", Some(20002))],
            ),
            app(
                "api",
                20002,
                true,
                vec![to_address("search", 30001, "10.0.0.5:9200")],
            ),
            app("other", 20004, false, Vec::new()),
        ])
        .unwrap();

        let rules = render(
            &network,
            &known(&[("web", 1001), ("api", 1002), ("other", 1003)]),
            &BTreeMap::new(),
        );

        for line in [
            "iifname != \"lo\" tcp dport { 20002 } reject",
            "tcp dport { 20002 } meta skuid != { 0, 990, 991, 1001, 1002 } reject",
            "meta skuid 1002 jump app_1002",
            "ip daddr 10.0.0.5 tcp dport 9200 accept",
            "oifname \"lo\" tcp dport { 20002 } accept",
            "th dport 53 accept",
            "169.254.0.0/16",
        ] {
            assert!(rules.contains(line), "{line}\n{rules}");
        }
        assert!(!rules.contains("app_1001"), "{rules}");
    }

    #[test]
    fn a_podman_app_with_a_connection_is_kept_off_the_rest_of_loopback() {
        let mut web = app(
            "web",
            20000,
            false,
            vec![to_address("db", 30000, "127.0.0.1:5432")],
        );
        web.engine = Some(ContainerEngine::Podman);
        let network = Network::try_from(vec![web.clone()]).unwrap();

        let rules = render(&network, &known(&[("web", 1001)]), &BTreeMap::new());

        assert!(rules.contains("chain app_1001"), "{rules}");
        assert!(
            rules.contains("ct original proto-dst 30000 accept"),
            "{rules}"
        );
        assert!(!rules.contains("169.254.0.0/16"), "{rules}");
        // The declared address is open under its own port too, ahead of the
        // refusal of the rest of the loopback: the image is pulled from it.
        let direct = rules.find("ip daddr 127.0.0.1 tcp dport 5432 accept");
        let refused = rules.find("oifname \"lo\" reject");
        assert!(direct.is_some() && direct < refused, "{rules}");
        assert_eq!(
            env_text(&web, Init::Systemd, None),
            "RAKITRA_CONNECT_DB=\"10.0.2.2:30000\"\n"
        );
        assert_eq!(
            env_text(&web, Init::OpenRc, None),
            "RAKITRA_CONNECT_DB=\"127.0.0.1:30000\"\n"
        );
    }

    #[test]
    fn only_an_address_is_open_under_its_own_port() {
        let network = Network::try_from(vec![app(
            "web",
            20000,
            true,
            vec![
                to_app("api", 30000, "api", Some(20002)),
                to_address("cache", 30001, "127.0.0.2:6379"),
            ],
        )])
        .unwrap();

        let rules = render(&network, &known(&[("web", 1001)]), &BTreeMap::new());

        assert!(
            rules.contains("ip daddr 127.0.0.2 tcp dport 6379 accept"),
            "{rules}"
        );
        assert!(!rules.contains("dport 20002 accept"), "{rules}");
    }

    #[test]
    fn a_private_address_is_given_as_it_is_and_names_are_upper_case() {
        let web = app(
            "web",
            20000,
            false,
            vec![to_address("search-v2", 30000, "192.168.1.9:9200")],
        );

        assert_eq!(
            env_text(&web, Init::Systemd, None),
            "RAKITRA_CONNECT_SEARCH_V2=\"192.168.1.9:9200\"\n"
        );
    }

    fn docker_app(strict: bool, connections: Vec<NetworkConnection>) -> NetworkApp {
        let mut web = app("web", 20000, strict, connections);
        web.engine = Some(ContainerEngine::Docker);
        web
    }

    fn bridges() -> BTreeMap<AppName, Bridge> {
        BTreeMap::from([(
            name("web"),
            Bridge {
                interface: "br-0123456789ab".to_owned(),
                gateway: Ipv4Addr::new(172, 18, 0, 1),
            },
        )])
    }

    #[test]
    fn a_docker_app_reaches_its_connections_through_its_gateway() {
        let web = docker_app(
            false,
            vec![
                to_address("db", 30000, "127.0.0.1:5432"),
                to_address("search", 30001, "10.0.0.5:9200"),
            ],
        );
        let network = Network::try_from(vec![web.clone()]).unwrap();

        let rules = render(&network, &known(&[("web", 1001)]), &bridges());

        for line in [
            "meta skuid 1001 ip daddr 127.0.0.1 tcp dport 30000 redirect to :5432",
            "ip daddr 172.18.0.1 tcp dport { 30000 } iifname != \"br-0123456789ab\" reject",
        ] {
            assert!(rules.contains(line), "{line}\n{rules}");
        }
        assert!(!rules.contains("docker_forward"), "{rules}");
        assert!(!rules.contains("app_1001"), "{rules}");
        assert_eq!(
            env_text(&web, Init::Systemd, bridges().get(&web.app)),
            "RAKITRA_CONNECT_DB=\"172.18.0.1:30000\"\n\
             RAKITRA_CONNECT_SEARCH=\"10.0.0.5:9200\"\n"
        );
    }

    #[test]
    fn a_strict_docker_app_is_closed_on_its_bridge() {
        let web = docker_app(true, vec![to_address("search", 30001, "10.0.0.5:9200")]);
        let network = Network::try_from(vec![web]).unwrap();

        let rules = render(&network, &known(&[("web", 1001)]), &bridges());

        for line in [
            "iifname \"br-0123456789ab\" reject",
            "oifname \"br-0123456789ab\" iifname != \"br-0123456789ab\" ct direction original reject",
            "iifname \"br-0123456789ab\" ip daddr 10.0.0.5 tcp dport 9200 accept",
            "iifname \"br-0123456789ab\" ip daddr { 10.0.0.0/8",
            "oifname \"br-0123456789ab\" ct direction original meta skuid != { 0, 990, 991 } reject",
            "chain app_1001",
        ] {
            assert!(rules.contains(line), "{line}\n{rules}");
        }
        // Nothing of the app's is opened on the host.
        assert!(!rules.contains("ip daddr 172.18.0.1"), "{rules}");
    }

    #[test]
    fn a_docker_app_without_a_bridge_and_an_app_without_a_user_get_no_bridge_rules() {
        let web = docker_app(true, Vec::new());
        let gone = app(
            "gone",
            20002,
            false,
            vec![to_address("db", 30001, "127.0.0.1:5432")],
        );
        let network = Network::try_from(vec![web, gone]).unwrap();

        let rules = render(&network, &known(&[]), &BTreeMap::new());

        assert!(!rules.contains("br-"), "{rules}");
        assert!(!rules.contains("30001"), "{rules}");
        // Other local users still cannot reach the strict container.
        assert!(
            rules.contains("meta skuid != { 0, 990, 991 } reject"),
            "{rules}"
        );
    }

    #[test]
    fn a_forwarder_runs_as_the_apps_user_on_its_gateway_only() {
        let [(socket, listens), (service, runs)] =
            forwarder(&name("web"), 30000, Ipv4Addr::new(172, 18, 0, 1));

        assert_eq!(socket, "rakitra-connect-web-30000.socket");
        assert_eq!(service, "rakitra-connect-web-30000.service");
        assert!(
            listens.contains("\nListenStream=172.18.0.1:30000\n"),
            "{listens}"
        );
        assert!(
            runs.contains(&format!("\nUser={}\n", user_name(&name("web")))),
            "{runs}"
        );
        assert!(runs.contains(" 127.0.0.1:30000\n"), "{runs}");
    }

    #[test]
    fn a_forwarder_belongs_to_one_app_by_its_whole_name() {
        let web = name("web");

        assert!(is_forwarder("rakitra-connect-web-30000.socket", Some(&web)));
        assert!(is_forwarder("rakitra-connect-web-30000.service", None));
        for other in [
            "rakitra-connect-web-api-30000.socket",
            "rakitra-connect-webx-30000.socket",
            "rakitra-connections.service",
            "rakitra-connect-web-30000.timer",
        ] {
            assert!(!is_forwarder(other, Some(&web)), "{other}");
        }
    }

    #[test]
    fn an_empty_network_replaces_the_table_with_one_that_does_nothing() {
        let rules = render(&Network::default(), &known(&[]), &BTreeMap::new());

        assert!(rules.contains("delete table inet rakitra_apps"), "{rules}");
        assert!(!rules.contains("reject"), "{rules}");
        assert!(!rules.contains("redirect"), "{rules}");
    }

    fn fixture() -> Fixture {
        let fixture = Fixture::new();
        let web = name("web");
        fixture.passwd(&format!(
            "{}:x:1001:1001:{}:/nonexistent:/usr/sbin/nologin\n",
            user_name(&web),
            users::comment(&web)
        ));
        fixture
    }

    #[tokio::test]
    async fn apply_loads_the_rules_and_holds_the_app_until_they_are() {
        let fixture = fixture();
        let network = Network::try_from(vec![app(
            "web",
            20000,
            true,
            vec![to_address("db", 30000, "127.0.0.1:5432")],
        )])
        .unwrap();

        apply(&fixture.system, &network).await.unwrap();

        let dir = &fixture.system.paths.connections;
        assert!(dir.join(RULES).exists());
        assert!(!dir.join(RULES_NEW).exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("connect/web.env")).unwrap(),
            "RAKITRA_CONNECT_DB=\"127.0.0.1:30000\"\n"
        );
        let held = fixture
            .system
            .paths
            .units
            .join("rakitra-web--.service.d")
            .join(DROP_IN);
        let text = std::fs::read_to_string(&held).unwrap();
        assert!(
            text.contains("Requires=rakitra-connections.service rakitra-chain@app_1001.service")
                && !text.contains("Exec"),
            "{text}"
        );
        assert!(
            std::fs::read_to_string(fixture.system.paths.units.join(CHAIN_UNIT))
                .unwrap()
                .contains("list chain inet rakitra_apps %i")
        );
        assert_eq!(
            loopback_ports(&fixture.system, &name("web")).await.unwrap(),
            [30000]
        );

        apply(&fixture.system, &Network::default()).await.unwrap();

        assert!(!held.exists());
        assert!(!dir.join("connect/web.env").exists());
        assert_eq!(
            loopback_ports(&fixture.system, &name("web")).await.unwrap(),
            Vec::<u16>::new()
        );
    }

    #[tokio::test]
    async fn an_instance_that_still_opens_the_loopback_keeps_its_app_closed() {
        let fixture = fixture();
        let units = &fixture.system.paths.units;
        let unit = units.join("rakitra-web--20000.service");
        std::fs::write(&unit, format!("ExecStart=podman run {OPEN_LOOPBACK}\n")).unwrap();
        // Neither of these is an instance of an app.
        std::fs::write(units.join("rakitra-ctr-web.service"), OPEN_LOOPBACK).unwrap();
        std::fs::write(units.join("other.service"), OPEN_LOOPBACK).unwrap();

        // The last connection of the app is gone.
        apply(&fixture.system, &Network::default()).await.unwrap();

        let dir = &fixture.system.paths.connections;
        let rules = std::fs::read_to_string(dir.join(RULES)).unwrap();
        assert!(rules.contains("meta skuid 1001 jump app_1001"), "{rules}");
        assert!(rules.contains("oifname \"lo\" reject"), "{rules}");
        assert!(!rules.contains("proto-dst"), "{rules}");
        assert!(!dir.join("connect/web.env").exists());
        let held = units.join("rakitra-web--.service.d").join(DROP_IN);
        assert!(held.exists());

        // A deployment replaces the unit with a closed one.
        std::fs::write(&unit, "ExecStart=podman run\n").unwrap();
        apply(&fixture.system, &Network::default()).await.unwrap();

        let rules = std::fs::read_to_string(dir.join(RULES)).unwrap();
        assert!(!rules.contains("app_1001"), "{rules}");
        assert!(!held.exists());
    }

    #[tokio::test]
    async fn a_unit_that_cannot_be_read_fails_the_apply() {
        let fixture = fixture();
        let unit = fixture
            .system
            .paths
            .units
            .join("rakitra-web--20000.service");
        std::fs::create_dir_all(unit).unwrap();

        let applied = apply(&fixture.system, &Network::default()).await;

        assert_eq!(applied.unwrap_err().reason, HelperFailure::Io);
    }

    #[tokio::test]
    async fn a_unit_gone_since_it_was_listed_is_skipped() {
        let fixture = fixture();
        let units = &fixture.system.paths.units;
        let unit = units.join("rakitra-web--20000.service");
        // Listed like a unit, and not there when read.
        std::os::unix::fs::symlink(units.join("gone"), unit).unwrap();

        apply(&fixture.system, &Network::default()).await.unwrap();
    }

    /// What `docker network inspect` prints for the app's network.
    const INSPECTED: &str = "0123456789abcdef0123 172.18.0.1\n";

    /// The same after the network was made again.
    const MOVED: &str = "0123456789abcdef0123 172.19.0.1\n";

    const SOCKET: &str = "rakitra-connect-web-30000.socket";

    fn docker_fixture() -> Fixture {
        let fixture = fixture();
        std::fs::write(&fixture.system.paths.docker, "").unwrap();
        std::fs::create_dir_all(fixture.dir.path().join("etc-rakitra-env")).unwrap();
        fixture
    }

    fn docker_network() -> Network {
        let web = docker_app(true, vec![to_address("db", 30000, "127.0.0.1:5432")]);
        Network::try_from(vec![web]).unwrap()
    }

    async fn apply_at(fixture: &Fixture, inspected: &str) -> Result<(), Failure> {
        fixture
            .system
            .runner
            .print_next("network inspect", inspected);
        apply(&fixture.system, &docker_network()).await
    }

    #[tokio::test]
    async fn a_docker_apps_forwarders_follow_its_bridge_and_leave_with_it() {
        let fixture = docker_fixture();
        let socket = fixture.system.paths.units.join(SOCKET);

        apply_at(&fixture, INSPECTED).await.unwrap();
        let first = std::fs::read_to_string(&socket).unwrap();
        let before = fixture.system.runner.lines().len();
        apply_at(&fixture, MOVED).await.unwrap();
        let moved = fixture.system.runner.lines().split_off(before);

        assert!(first.contains("ListenStream=172.18.0.1:30000"), "{first}");
        assert!(
            moved
                .iter()
                .any(|line| line.ends_with(&format!("start {SOCKET}"))),
            "{moved:?}"
        );
        assert!(
            std::fs::read_to_string(&socket)
                .unwrap()
                .contains("172.19.0.1:30000")
        );

        remove_sockets(&fixture.system, &name("web")).await.unwrap();
        assert!(!socket.exists());
        // Nothing is left to stop.
        let before = fixture.system.runner.lines().len();
        remove_sockets(&fixture.system, &name("web")).await.unwrap();
        assert_eq!(fixture.system.runner.lines().len(), before);

        apply_at(&fixture, MOVED).await.unwrap();
        apply(&fixture.system, &Network::default()).await.unwrap();
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn a_command_that_fails_fails_the_apply_wherever_it_is() {
        for moved in [false, true] {
            let mut walked = false;
            for n in 0..30 {
                let fixture = docker_fixture();
                if moved {
                    apply_at(&fixture, INSPECTED).await.unwrap();
                }
                let before = fixture.system.runner.lines().len();
                fixture.system.runner.fail_after("", n, Some(1));

                let applied = apply_at(&fixture, MOVED).await;

                let lines = fixture.system.runner.lines();
                if lines.len() - before <= n {
                    applied.unwrap();
                    walked = true;
                    break;
                }
                // A daemon that does not say it is there is no failure while
                // the app has a bridge from before.
                if lines[before + n].ends_with(" version") {
                    assert!(moved);
                    applied.unwrap();
                    continue;
                }
                assert!(applied.is_err(), "moved {moved}, command {n}");
            }
            assert!(walked);
        }
    }

    #[tokio::test]
    async fn a_command_that_fails_keeps_the_forwarders_of_an_app() {
        for n in 0..2 {
            let fixture = docker_fixture();
            apply_at(&fixture, INSPECTED).await.unwrap();
            fixture.system.runner.fail_after("systemctl", n, Some(1));

            let removed = remove_sockets(&fixture.system, &name("web")).await;

            assert!(removed.is_err(), "{n}");
        }
    }

    #[tokio::test]
    async fn a_bridge_that_docker_does_not_name_is_refused() {
        for answer in [
            "",
            "short 172.18.0.1",
            "0123456789abXY none",
            "zzzzzzzzzzzz 1.2.3.4",
        ] {
            let fixture = docker_fixture();

            let applied = apply_at(&fixture, answer).await;

            assert_eq!(
                applied.unwrap_err().reason,
                HelperFailure::CommandFailed,
                "{answer:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_docker_that_does_not_answer_keeps_its_apps_rules_and_holds_up_no_other() {
        let fixture = docker_fixture();
        apply_at(&fixture, INSPECTED).await.unwrap();
        for command in ["network inspect", "version"] {
            fixture.system.runner.fail_next(command, Some(1));
        }

        let applied = apply_at(&fixture, INSPECTED).await;

        applied.unwrap();
        let path = fixture.system.paths.connections.join(RULES);
        let rules = std::fs::read_to_string(path).unwrap();
        assert!(rules.contains("172.18.0.1"), "{rules}");
        // Only the first apply asked for the bridge.
        let lines = fixture.system.runner.lines();
        let asked = lines.iter().filter(|line| line.contains("network inspect"));
        assert_eq!(asked.count(), 1, "{lines:?}");
    }

    #[tokio::test]
    async fn openrc_marks_the_apps_it_holds_and_writes_no_units() {
        let mut fixture = fixture();
        fixture.system.init = Init::OpenRc;
        let strict = Network::try_from(vec![app("web", 20000, true, Vec::new())]).unwrap();
        let mark = fixture
            .system
            .paths
            .connections
            .join(MARKS_DIR_NAME)
            .join("web");

        apply(&fixture.system, &strict).await.unwrap();
        assert_eq!(std::fs::read_to_string(&mark).unwrap(), "app_1001");
        remove_sockets(&fixture.system, &name("web")).await.unwrap();
        apply(&fixture.system, &Network::default()).await.unwrap();

        assert!(!mark.exists());
        let lines = fixture.system.runner.lines();
        assert!(
            !lines.iter().any(|line| line.contains("systemctl")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn a_saved_state_that_cannot_be_read_is_an_error_not_no_connections() {
        let fixture = fixture();
        let state = fixture.system.paths.connections.join(STATE);
        let web = name("web");
        assert_eq!(variables(&fixture.system, &web).await.unwrap().len(), 0);

        std::fs::create_dir_all(&fixture.system.paths.connections).unwrap();
        std::fs::write(&state, "not json").unwrap();
        let broken = variables(&fixture.system, &web).await;
        std::fs::remove_file(&state).unwrap();
        std::fs::create_dir(&state).unwrap();
        let unreadable = loopback_ports(&fixture.system, &web).await;

        assert_eq!(broken.unwrap_err().reason, HelperFailure::Io);
        assert_eq!(unreadable.unwrap_err().reason, HelperFailure::Io);
    }

    #[test]
    fn a_drop_in_directory_someone_else_uses_stays() {
        let units = tempfile::tempdir().unwrap();
        let wanted = BTreeMap::from([(drop_in_dir(&name("web")), "x".to_owned())]);
        assert!(write_drop_ins(units.path(), &wanted).unwrap());
        assert!(!write_drop_ins(units.path(), &wanted).unwrap());
        let theirs = units.path().join("rakitra-web--.service.d/theirs.conf");
        std::fs::write(&theirs, "y").unwrap();
        std::fs::create_dir(units.path().join("rakitra-api--.service.d")).unwrap();

        assert!(write_drop_ins(units.path(), &BTreeMap::new()).unwrap());

        assert!(theirs.exists());
        assert!(!theirs.with_file_name(DROP_IN).exists());
    }

    /// An app that reaches one with no instance, one that binds nothing and
    /// one of each engine, some of them without a user.
    fn mixed() -> Network {
        let engine = |name: &str, engine, port, strict, connections| NetworkApp {
            engine: Some(engine),
            ..app(name, port, strict, connections)
        };
        let mut quiet = app(
            "quiet",
            20004,
            true,
            vec![to_app("web", 30001, "web", None)],
        );
        quiet.ports.clear();
        Network::try_from(vec![
            app(
                "web",
                20000,
                true,
                vec![to_address("db", 30000, "10.0.0.2:5432")],
            ),
            quiet,
            engine(
                "pod",
                ContainerEngine::Podman,
                20001,
                false,
                vec![to_address("db", 30002, "127.0.0.2:5432")],
            ),
            engine("gone", ContainerEngine::Docker, 20002, true, Vec::new()),
        ])
        .unwrap()
    }

    #[test]
    fn an_app_without_ports_a_user_or_a_bridge_gets_only_what_applies_to_it() {
        let uids = known(&[("web", 1001), ("quiet", 1002), ("pod", 1003)]);

        let rules = render(&mixed(), &uids, &BTreeMap::new());

        assert!(rules.contains("chain app_1002"), "{rules}");
        assert!(rules.contains("chain app_1003"), "{rules}");
        assert!(rules.contains("dnat ip to 127.0.0.2:5432"), "{rules}");
        assert!(!rules.contains("chain forward"), "{rules}");
        assert_eq!(chain_name(&mixed().apps()[0], &known(&[])), "dnat_out");
    }

    #[test]
    fn only_a_unit_named_like_a_forwarder_is_one() {
        for unit in [
            "rakitra-web.socket",
            "other-connect-web-30000.socket",
            &format!("{SOCKET_PREFIX}web-30000.timer"),
            &format!("{SOCKET_PREFIX}web.socket"),
            &format!("{SOCKET_PREFIX}web-300.socket"),
            &format!("{SOCKET_PREFIX}web-3000x.socket"),
        ] {
            assert!(!is_forwarder(unit, None), "{unit}");
        }
        let ours = format!("{SOCKET_PREFIX}web-30000.service");
        assert!(is_forwarder(&ours, Some(&name("web"))));
        assert!(!is_forwarder(&ours, Some(&name("api"))));
    }

    #[test]
    fn names_that_are_not_text_or_not_ours_are_passed_over() {
        use std::os::unix::ffi::OsStrExt;
        let units = tempfile::tempdir().unwrap();
        let odd = std::ffi::OsStr::from_bytes(b"\xff");
        std::fs::write(units.path().join(odd), "").unwrap();
        std::fs::create_dir(units.path().join("other--.service.d")).unwrap();
        std::fs::create_dir(units.path().join("rakitra-x.service")).unwrap();

        assert_eq!(
            forwarders(units.path(), None).unwrap(),
            Vec::<String>::new()
        );
        assert!(!write_drop_ins(units.path(), &BTreeMap::new()).unwrap());
        remove_others(units.path(), &BTreeSet::new()).unwrap_err();
    }

    fn network_of_one() -> Network {
        Network::try_from(vec![app(
            "web",
            20000,
            true,
            vec![to_address("db", 30000, "127.0.0.1:5432")],
        )])
        .unwrap()
    }

    #[tokio::test]
    async fn a_file_where_apply_writes_fails_it() {
        /// What stands in the way, and whether it is a directory.
        const IN_THE_WAY: &[(&str, &str, bool)] = &[
            ("connections", RULES_NEW, true),
            ("connections", RULES, true),
            ("connections", STATE, true),
            ("connections", ENV_DIR_NAME, false),
            ("connections", "connect/web.env", true),
            ("connections", "connect/stale.env", true),
            ("units", "rakitra-web--.service.d", false),
            ("units", "rakitra-web--.service.d/10-server.conf", true),
        ];
        for (root, path, directory) in IN_THE_WAY {
            let fixture = fixture();
            let paths = &fixture.system.paths;
            let root = if *root == "units" {
                &paths.units
            } else {
                &paths.connections
            };
            let path = root.join(path.replace("10-server.conf", DROP_IN));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if *directory {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, "").unwrap();
            }

            let applied = apply(&fixture.system, &network_of_one()).await;

            assert_eq!(applied.unwrap_err().reason, HelperFailure::Io, "{path:?}");
        }
    }

    #[tokio::test]
    async fn what_stands_in_the_way_of_the_openrc_marks_fails_the_apply() {
        for (path, directory) in [(MARKS_DIR_NAME, false), ("held/web", true)] {
            let mut fixture = fixture();
            fixture.system.init = Init::OpenRc;
            let path = path.replace("held", MARKS_DIR_NAME);
            let path = fixture.system.paths.connections.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if directory {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, "").unwrap();
            }

            let applied = apply(&fixture.system, &network_of_one()).await;

            assert_eq!(applied.unwrap_err().reason, HelperFailure::Io, "{path:?}");
        }
    }

    #[tokio::test]
    async fn units_that_cannot_be_listed_or_read_fail_the_apply_and_the_removal() {
        let fixture = docker_fixture();
        std::fs::create_dir_all(fixture.system.paths.units.join(SOCKET)).unwrap();
        let unreadable = apply_at(&fixture, INSPECTED).await;
        assert_eq!(unreadable.unwrap_err().reason, HelperFailure::Io);
        let stuck = remove_sockets(&fixture.system, &name("web")).await;
        assert_eq!(stuck.unwrap_err().reason, HelperFailure::Io);

        std::fs::remove_dir_all(&fixture.system.paths.units).unwrap();
        let unlisted = remove_sockets(&fixture.system, &name("web")).await;
        assert_eq!(unlisted.unwrap_err().reason, HelperFailure::Io);
        let applied = apply_at(&fixture, INSPECTED).await;
        assert_eq!(applied.unwrap_err().reason, HelperFailure::Io);
    }

    #[tokio::test]
    async fn a_saved_state_that_cannot_be_opened_is_an_error() {
        let fixture = fixture();
        let dir = &fixture.system.paths.connections;
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(dir).ok();
        std::fs::write(dir, "").unwrap();

        let names = variables(&fixture.system, &"web".parse().unwrap()).await;

        assert!(names.is_err());
    }
}
