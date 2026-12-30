//! `rakitra-budget`: measures a Rakitra binary against its RAM and size
//! budgets ([docs/02-runtime.md]) and fails when it goes over.
//!
//! For `rakitra-helper` and `rakitrad` it measures the binary's size, the
//! RSS once the process listens (idle), and the peak RSS after a burst of
//! requests from many clients at once, including requests it must refuse.
//!
//! For `rakitra-proxy` it does the same on its control socket: the load is
//! route tables that each fill a whole frame, pushed and written to disk
//! one after another, with status requests and requests it must refuse in
//! between. Then it routes a host to a fake app on loopback, and visitors
//! send requests through the proxy while each holds a WebSocket open, whose
//! messages the app echoes. Then it gives the proxy a certificate for each
//! of 129 hosts, and as many visitors do the same over TLS. Last, as many
//! visitors come over HTTP/2, each with several requests open at once.
//!
//! For `rakitrad --role agent` it starts a fake main with a throwaway CA and
//! pings the agent over the real channel; the load is the pongs it answered.
//!
//! For `rakitra` it measures the binary's size and `rakitra bridge`: its RSS
//! once a probe request went through it (idle), and its peak RSS after a
//! request with 32 MiB of body went through it and back, each over a
//! connection of its own. The bridge takes no socket path, so it runs in a user and
//! mount namespace of its own (`unshare -Urm`, then the `enter-bridge`
//! step), where its fixed path holds an echo socket.
//!
//! `rakitra-budget serve-helper <args>`, `serve-rakitrad <args>`,
//! `serve-proxy <args>` and `serve-rakitra <args>` run the binaries' own
//! code. They exist so this crate's tests can measure real
//! processes; CI measures the release binaries themselves. `--socket-dir`
//! lets the tests stand in for a socket, to check how a measurement fails.
//!
//! `rakitra-budget h2spec --checker <h2spec> <rakitra-proxy>` measures
//! nothing: it runs h2spec, the HTTP/2 conformance checker, against the proxy
//! over TLS (`just h2spec`), and fails when a check does.
//!
//! [docs/02-runtime.md]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/02-runtime.md

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Arg, ArgMatches, Command, value_parser};

mod measure;
pub mod status;

use measure::{Fault, Measurement, h2spec};

/// `rakitra-helper`'s RSS budget in KiB, idle and under load: 3 MiB.
const HELPER_MAX_RSS_KIB: &str = "3072";

/// `rakitra-helper`'s binary size budget in KiB: 2.5 MiB (raised from
/// 2 MiB in phase 2, when the server management operations joined).
const HELPER_MAX_SIZE_KIB: &str = "2560";

/// `rakitrad`'s RSS budget in KiB, idle and under load: 30 MiB (raised from
/// 25 MiB in step 10.2, when the acceptance run on real servers peaked just
/// above it; owner decision 2026-12-26).
const RAKITRAD_MAX_RSS_KIB: &str = "30720";

/// `rakitrad`'s binary size budget in KiB: 22 MiB (raised from 4 MiB in
/// step 2.5a, when sign-in made the auth stack reachable, from 5 MiB in
/// step 3.3b, when the deploy engine and the runtime crate joined, and
/// from 6 MiB in step 3.5a, when uploads brought gzip and tar in, from
/// 7 MiB in step 5.4d, when the ACME client joined, from 12 MiB at the
/// end of phase 1, after workers and DNS-01 joined, from 15 MiB in
/// phase 2, when server management and the web UI joined, and from
/// 20 MiB in phase 3, when users, passkeys, managed databases and backups
/// joined; ADR 0019).
const RAKITRAD_MAX_SIZE_KIB: &str = "22528";

/// `rakitra-proxy`'s RSS budget in KiB, idle and under load: 15 MiB.
const PROXY_MAX_RSS_KIB: &str = "15360";

/// `rakitra-proxy`'s binary size budget in KiB: 6 MiB (raised from
/// 3 MiB in step 5.3b, when TLS joined; ADR 0018).
const PROXY_MAX_SIZE_KIB: &str = "6144";

/// `rakitrad --role agent`'s RSS budget in KiB, idle and under load: 15 MiB.
const AGENT_MAX_RSS_KIB: &str = "15360";

/// `rakitra bridge`'s RSS budget in KiB, idle and under load: 4 MiB.
const BRIDGE_MAX_RSS_KIB: &str = "4096";

/// `rakitra`'s binary size budget in KiB: 10.5 MiB (raised from 6 MiB in
/// step 5.7e, when TLS joined for `https://` remotes, ADR 0022, from
/// 8 MiB in phase 2, when the terminal UI joined, and from 10 MiB in
/// phase 3, when the database, backup and member pages joined).
const RAKITRA_MAX_SIZE_KIB: &str = "10752";

/// How long the measured process may take to start or to answer.
const DEFAULT_PATIENCE_MS: &str = "10000";

/// The fixture subcommand that runs the helper's own code.
const SERVE_HELPER: &str = "serve-helper";

/// The fixture subcommand that runs rakitrad's own code.
const SERVE_RAKITRAD: &str = "serve-rakitrad";

/// The fixture subcommand that runs rakitra-proxy's own code.
const SERVE_PROXY: &str = "serve-proxy";

/// The fixture subcommand that runs rakitra's own code.
const SERVE_RAKITRA: &str = "serve-rakitra";

/// The step that runs inside the bridge's namespace: `enter-bridge <dir>
/// <program> <args>…`.
pub(crate) const ENTER_BRIDGE: &str = "enter-bridge";

/// The step that runs inside the namespace of the HTTP/2 check:
/// `enter-hosts <hosts file> <program> <args>…`.
pub(crate) const ENTER_HOSTS: &str = "enter-hosts";

/// The subcommand that runs h2spec against the proxy.
const H2SPEC: &str = "h2spec";

/// The limits one run is held to, in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    max_rss_kib: u64,
    max_size_kib: u64,
}

/// A step inside a namespace: sets it up with a path, and becomes the
/// program with those arguments. It returns only the reason it could not.
type Enter = fn(&OsStr, &OsStr, &[OsString]) -> Fault;

/// A binary this tool measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Helper,
    Rakitrad,
    Proxy,
    Bridge,
    Agent,
}

impl Target {
    const fn name(self) -> &'static str {
        match self {
            Self::Helper => "rakitra-helper",
            Self::Rakitrad => "rakitrad",
            Self::Proxy => "rakitra-proxy",
            Self::Bridge => "rakitra bridge",
            Self::Agent => "rakitrad agent",
        }
    }
}

fn command() -> Command {
    Command::new("rakitra-budget")
        .about("Measures Rakitra binaries against their RAM and size budgets")
        .subcommand_required(true)
        .subcommand(target(
            "helper",
            "Measures rakitra-helper: binary size, idle RSS and peak RSS under load",
            HELPER_MAX_RSS_KIB,
            HELPER_MAX_SIZE_KIB,
        ))
        .subcommand(target(
            "rakitrad",
            "Measures rakitrad: binary size, idle RSS and peak RSS under load",
            RAKITRAD_MAX_RSS_KIB,
            RAKITRAD_MAX_SIZE_KIB,
        ))
        .subcommand(target(
            "proxy",
            "Measures rakitra-proxy: binary size, idle RSS and peak RSS under load",
            PROXY_MAX_RSS_KIB,
            PROXY_MAX_SIZE_KIB,
        ))
        .subcommand(target(
            "bridge",
            "Measures rakitra: binary size, and the RSS of rakitra bridge idle and under load",
            BRIDGE_MAX_RSS_KIB,
            RAKITRA_MAX_SIZE_KIB,
        ))
        .subcommand(target(
            "agent",
            "Measures rakitrad --role agent against a fake main: binary size, idle RSS and peak RSS",
            AGENT_MAX_RSS_KIB,
            RAKITRAD_MAX_SIZE_KIB,
        ))
        .subcommand(process(
            Command::new(H2SPEC)
                .about("Checks rakitra-proxy against the HTTP/2 standard with h2spec, over TLS")
                .arg(
                    Arg::new("checker")
                        .long("checker")
                        .value_name("H2SPEC")
                        .help("the h2spec binary")
                        .required(true)
                        .value_parser(value_parser!(OsString)),
                ),
        ))
}

/// The subcommand for one binary, with its default budgets.
fn target(
    name: &'static str,
    about: &'static str,
    rss: &'static str,
    size: &'static str,
) -> Command {
    let kib = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .value_name("KIB")
            .help(help)
            .value_parser(value_parser!(u64).range(1..))
    };
    process(
        Command::new(name)
            .about(about)
            .arg(kib("max-rss-kib", "RSS budget, idle and under load").default_value(rss))
            .arg(kib("max-size-kib", "binary size budget").default_value(size))
            .arg(
                Arg::new("socket-dir")
                    .long("socket-dir")
                    .value_name("DIR")
                    .help("socket directory to pass on, instead of a fresh private one")
                    .value_parser(value_parser!(std::path::PathBuf)),
            ),
    )
}

/// `command` with the arguments that say which process to start, and how
/// long to wait for it.
fn process(command: Command) -> Command {
    command
        .arg(
            Arg::new("patience-ms")
                .long("patience-ms")
                .value_name("MS")
                .help("how long the process may take to start or to answer")
                .default_value(DEFAULT_PATIENCE_MS)
                .value_parser(value_parser!(u64).range(1..)),
        )
        .arg(
            Arg::new("program")
                .value_name("PROGRAM")
                .help("the binary to start")
                .required(true)
                .value_parser(value_parser!(OsString)),
        )
        .arg(
            Arg::new("args")
                .value_name("ARGS")
                .help("arguments before the ones this tool adds")
                .num_args(0..)
                .allow_hyphen_values(true)
                .trailing_var_arg(true)
                .value_parser(value_parser!(OsString)),
        )
}

/// The whole program: `args` without the program name; the report goes to
/// `out`.
pub fn main_with_args<I>(args: I, out: &mut dyn Write) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter().peekable();
    if args.next_if(|first| first == SERVE_HELPER).is_some() {
        return rakitra_helper::main_with_args(args);
    }
    if args.next_if(|first| first == SERVE_RAKITRAD).is_some() {
        return rakitrad::main_with_args(args);
    }
    if args.next_if(|first| first == SERVE_PROXY).is_some() {
        return rakitra_proxy::main_with_args(args);
    }
    if args.next_if(|first| first == SERVE_RAKITRA).is_some() {
        return rakitra::main_with_args(args);
    }
    let enter: Option<Enter> = if args.next_if(|first| first == ENTER_BRIDGE).is_some() {
        Some(measure::enter_bridge)
    } else if args.next_if(|first| first == ENTER_HOSTS).is_some() {
        Some(h2spec::enter)
    } else {
        None
    };
    if let Some(enter) = enter {
        let (path, program) = (
            args.next().unwrap_or_default(),
            args.next().unwrap_or_default(),
        );
        let rest: Vec<OsString> = args.collect();
        let fault = enter(&path, &program, &rest);
        // Whoever started this step shows its stderr as the reason.
        let _ = writeln!(std::io::stderr(), "{fault}");
        return ExitCode::FAILURE;
    }

    let matches = match command()
        .try_get_matches_from(std::iter::once(OsString::from("rakitra-budget")).chain(args))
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
    // clap guarantees a subcommand: it is required, and each is known.
    let none = ArgMatches::default();
    let (name, sub) = matches.subcommand().unwrap_or(("helper", &none));
    let program = sub
        .get_one::<OsString>("program")
        .cloned()
        .unwrap_or_default();
    let extra: Vec<OsString> = sub
        .get_many::<OsString>("args")
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    if name == H2SPEC {
        let checker = sub
            .get_one::<OsString>("checker")
            .cloned()
            .unwrap_or_default();
        return match h2spec::run(&checker, &program, &extra, patience(sub)) {
            Ok(status) if status.success() => ExitCode::SUCCESS,
            Ok(status) => failed(&format!("h2spec ended with {status}"), out),
            Err(fault) => failed(&format!("h2spec could not run: {fault}"), out),
        };
    }
    let target = match name {
        "rakitrad" => Target::Rakitrad,
        "proxy" => Target::Proxy,
        "bridge" => Target::Bridge,
        "agent" => Target::Agent,
        _ => Target::Helper,
    };
    let (budget, patience) = (budget(sub), patience(sub));
    let socket_dir = sub.get_one::<std::path::PathBuf>("socket-dir").cloned();
    let measured = match target {
        Target::Helper => measure::helper(&program, &extra, socket_dir, patience),
        Target::Rakitrad => measure::rakitrad(&program, &extra, socket_dir, patience),
        Target::Proxy => measure::proxy(&program, &extra, socket_dir, patience),
        Target::Bridge => measure::bridge(&program, &extra, socket_dir, patience),
        Target::Agent => measure::agent(&program, &extra, socket_dir, patience),
    };
    match measured {
        Ok(measurement) => report(target, &measurement, budget, out),
        Err(fault) => failed(&format!("measurement failed: {fault}"), out),
    }
}

/// Says why a run failed.
fn failed(reason: &str, out: &mut dyn Write) -> ExitCode {
    // A reason that cannot be written still ends in the right exit code.
    let _ = writeln!(out, "{reason}");
    ExitCode::FAILURE
}

/// A number from the command line; clap guarantees it, for each has a
/// default.
fn number(sub: &ArgMatches, name: &str) -> u64 {
    sub.get_one::<u64>(name).copied().unwrap_or(1)
}

fn budget(sub: &ArgMatches) -> Budget {
    Budget {
        max_rss_kib: number(sub, "max-rss-kib"),
        max_size_kib: number(sub, "max-size-kib"),
    }
}

fn patience(sub: &ArgMatches) -> Duration {
    Duration::from_millis(number(sub, "patience-ms"))
}

/// Every figure over its budget, as "name used KiB > budget KiB".
fn violations(measurement: &Measurement, budget: Budget) -> Vec<String> {
    [
        ("binary size", measurement.size_kib, budget.max_size_kib),
        ("idle RSS", measurement.idle_kib, budget.max_rss_kib),
        ("peak RSS", measurement.peak_kib, budget.max_rss_kib),
    ]
    .into_iter()
    .filter(|&(_, used, max)| used > max)
    .map(|(name, used, max)| format!("{name} {used} KiB > {max} KiB"))
    .collect()
}

fn report(
    target: Target,
    measurement: &Measurement,
    budget: Budget,
    out: &mut dyn Write,
) -> ExitCode {
    let over = violations(measurement, budget);
    let verdict = if over.is_empty() {
        "within budget".to_owned()
    } else {
        format!("over budget: {}", over.join("; "))
    };
    let load = measurement.load;
    let load = match target {
        Target::Bridge => format!("{} pieces of 64 KiB echoed through it", load.answered),
        Target::Agent => format!("{} pings answered with a pong", load.answered),
        Target::Proxy => format!(
            "{} full route tables written and applied, {} status requests answered, \
             {} refused with a reason, {} closed; {} requests forwarded to an app, \
             {} WebSocket messages echoed, {} certificates stored, {} TLS handshakes, \
             {} requests answered over HTTP/2",
            load.applied,
            load.answered,
            load.rejected,
            load.refused,
            load.forwarded,
            load.tunneled,
            load.stored,
            load.handshakes,
            load.multiplexed
        ),
        Target::Helper | Target::Rakitrad => {
            format!(
                "{} answered, {} refused with a reason, {} closed over the connection cap",
                load.answered, load.rejected, load.refused
            )
        }
    };
    let text = format!(
        "{:<20}used  budget (KiB)\n\
         \x20 binary size {:>8} {:>7}\n\
         \x20 idle RSS    {:>8} {:>7}\n\
         \x20 peak RSS    {:>8} {:>7}\n\
         load: {load}\n\
         {verdict}\n",
        target.name(),
        measurement.size_kib,
        budget.max_size_kib,
        measurement.idle_kib,
        budget.max_rss_kib,
        measurement.peak_kib,
        budget.max_rss_kib,
    );
    // A report that cannot be written still ends in the right exit code.
    let _ = out.write_all(text.as_bytes());
    if over.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
