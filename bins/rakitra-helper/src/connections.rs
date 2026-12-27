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

use crate::manager::Init;
use crate::openrc::make_private_dir;
use crate::runner::{NFT, Runner, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, write_atomic};
use crate::{unit, users};

/// The rules loaded at boot, in the helper's directory.
const RULES: &str = "connections.nft";

/// The rules being loaded.
const RULES_NEW: &str = "connections.nft.new";

/// The state the rules were made from, which writing a unit reads.
const STATE: &str = "connections.json";

/// The variables of each app's connections.
pub(crate) const ENV_DIR_NAME: &str = "connect";

/// `OpenRC`: the chain each instance script looks for before it starts.
pub(crate) const MARKS_DIR_NAME: &str = "connections.d";

/// The drop-in of the instances of one app.
const DROP_IN: &str = "rakitra-connections.conf";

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
}

/// `{ a, b }`.
fn set<T: std::fmt::Display>(items: impl IntoIterator<Item = T>) -> String {
    let items: Vec<String> = items.into_iter().map(|item| item.to_string()).collect();
    format!("{{ {} }}", items.join(", "))
}

/// The app has its own chain in the table: it is strict, or it is a Podman
/// app with a connection, whose container is shown the host's loopback.
fn has_chain(app: &NetworkApp) -> bool {
    match app.engine {
        None => app.strict,
        Some(ContainerEngine::Podman) => app.strict || !app.connections.is_empty(),
        Some(ContainerEngine::Docker) => false,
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
        if declares && app.engine != Some(ContainerEngine::Docker) {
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

/// The whole table, which replaces the one loaded before in one step.
fn render(network: &Network, uids: &Uids) -> String {
    let mut dnat = String::new();
    let mut guarded = BTreeSet::new();
    let mut strict = String::new();
    let mut down = String::new();
    let mut jumps = String::new();
    let mut chains = String::new();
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
        // A Docker app is handled on its bridge, not by its user (2.4).
        if app.engine == Some(ContainerEngine::Docker) {
            continue;
        }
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
        if has_chain(app) {
            let _ = writeln!(jumps, "\t\tmeta skuid {uid} jump app_{uid}");
            chains.push_str(&app_chain(app, uid));
        }
    }
    let guard = if guarded.is_empty() {
        String::new()
    } else {
        format!("\t\tiifname != \"lo\" tcp dport {} reject\n", set(guarded))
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
{guard}\t}}
\tchain filter_out {{
\t\ttype filter hook output priority 0; policy accept;
{strict}{down}{jumps}\t}}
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
fn env_text(app: &NetworkApp, init: Init) -> String {
    let host = match (app.engine, init) {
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

/// The apps that get variables and are held back until their rules are
/// loaded.
fn held(network: &Network) -> impl Iterator<Item = &NetworkApp> {
    network.apps().iter().filter(|app| {
        app.engine != Some(ContainerEngine::Docker) && (app.strict || !app.connections.is_empty())
    })
}

/// The chain an app's instances wait for.
fn chain_name(app: &NetworkApp, uids: &Uids) -> String {
    match uids.apps.get(&app.app) {
        Some(uid) if has_chain(app) => format!("app_{uid}"),
        _ => "dnat_out".to_owned(),
    }
}

/// The name of the drop-in directory every instance of `app` reads.
fn drop_in_dir(app: &AppName) -> String {
    format!("rakitra-{app}--.service.d")
}

fn drop_in(chain: &str) -> String {
    format!(
        "\
# Written by rakitra-helper (ADR 0049). Changes are overwritten.
[Unit]
Requires=rakitra-connections.service
After=rakitra-connections.service

[Service]
ExecStartPre=+{NFT} list chain inet rakitra_apps {chain}
"
    )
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
async fn uids<R: Runner>(system: &System<R>, network: &Network) -> Result<Uids, Failure> {
    let names = network.apps().iter().map(|app| app.app.clone()).collect();
    let (apps, mut others) = users::uids(&system.paths.passwd, names, &SYSTEM_USERS).await?;
    others.extend([0, system.rakitrad.uid]);
    Ok(Uids {
        apps,
        system: others,
    })
}

/// Loads the rules of `network` and keeps them for the next boot.
pub(crate) async fn apply<R: Runner>(system: &System<R>, network: &Network) -> Result<(), Failure> {
    let uids = uids(system, network).await?;
    let rules = render(network, &uids);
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
    let env: BTreeMap<String, String> = held(network)
        .filter(|app| !app.connections.is_empty())
        .map(|app| (format!("{}.env", app.app), env_text(app, system.init)))
        .collect();
    let marks: BTreeMap<String, String> = held(network)
        .map(|app| (app.app.to_string(), chain_name(app, &uids)))
        .collect();
    let drop_ins: BTreeMap<String, String> = held(network)
        .map(|app| (drop_in_dir(&app.app), drop_in(&chain_name(app, &uids))))
        .collect();
    let init = system.init;
    let units = system.paths.units.clone();
    let reload = blocking(move || {
        write_atomic(&dir, RULES, rules.as_bytes(), 0o600)?;
        write_atomic(&dir, STATE, state.as_bytes(), 0o600)?;
        remove_if_present(&dir.join(RULES_NEW))?;
        let env_dir = dir.join(ENV_DIR_NAME);
        make_private_dir(&env_dir)?;
        for (name, text) in &env {
            write_if_changed(&env_dir, name, text, 0o600)?;
        }
        remove_others(&env_dir, &env.keys().cloned().collect())?;
        match init {
            Init::Systemd => write_drop_ins(&units, &drop_ins),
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
    if reload {
        unit::reload(system).await?;
    }
    Ok(())
}

/// Whether the saved state gives the Podman app `app` a connection that goes
/// through the host's loopback, and the ports of those connections.
pub(crate) async fn loopback_ports<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Vec<u16>, Failure> {
    let path = system.paths.connections.join(STATE);
    let app = app.clone();
    blocking(move || {
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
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
        Ok(network.app(&app).map_or_else(Vec::new, |app| {
            app.connections
                .iter()
                .filter(|connection| {
                    !matches!(destination(&connection.target), Destination::Private(..))
                })
                .map(|connection| connection.port.get())
                .collect()
        }))
    })
    .await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::AppPort;

    use super::*;
    use crate::system::tests::Fixture;
    use crate::system::user_name;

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

        let rules = render(&network, &known(&[("web", 1001)]));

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

        let rules = render(&network, &known(&[("web", 1001)]));

        assert!(rules.contains("chain app_1001"), "{rules}");
        assert!(
            rules.contains("ct original proto-dst 30000 accept"),
            "{rules}"
        );
        assert!(!rules.contains("169.254.0.0/16"), "{rules}");
        assert_eq!(
            env_text(&web, Init::Systemd),
            "RAKITRA_CONNECT_DB=\"10.0.2.2:30000\"\n"
        );
        assert_eq!(
            env_text(&web, Init::OpenRc),
            "RAKITRA_CONNECT_DB=\"127.0.0.1:30000\"\n"
        );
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
            env_text(&web, Init::Systemd),
            "RAKITRA_CONNECT_SEARCH_V2=\"192.168.1.9:9200\"\n"
        );
    }

    #[test]
    fn a_docker_app_and_an_app_without_a_user_get_no_rules_of_their_own() {
        let mut docker = app(
            "web",
            20000,
            true,
            vec![to_address("db", 30000, "127.0.0.1:5432")],
        );
        docker.engine = Some(ContainerEngine::Docker);
        let gone = app(
            "gone",
            20002,
            false,
            vec![to_address("db", 30001, "127.0.0.1:5432")],
        );
        let network = Network::try_from(vec![docker, gone]).unwrap();

        let rules = render(&network, &known(&[("web", 1001)]));

        assert!(!rules.contains("meta skuid 1001"), "{rules}");
        assert!(!rules.contains("30001"), "{rules}");
        // Other local users still cannot reach the strict container.
        assert!(
            rules.contains("meta skuid != { 0, 990, 991, 1001 } reject"),
            "{rules}"
        );
    }

    #[test]
    fn an_empty_network_replaces_the_table_with_one_that_does_nothing() {
        let rules = render(&Network::default(), &known(&[]));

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
        assert!(
            std::fs::read_to_string(&held)
                .unwrap()
                .contains("list chain inet rakitra_apps app_1001")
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
}
