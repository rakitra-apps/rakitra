//! `rakitra-budget`: measures a Rakitra binary against its RAM and size
//! budgets ([docs/02-runtime.md]) and fails when it goes over.
//!
//! For `rakitra-helper` and `rakitrad` it measures the binary's size, the
//! RSS once the process listens (idle), and the peak RSS after a burst of
//! requests from many clients at once, including requests it must refuse.
//! `rakitrad` has no size budget yet (docs/02-runtime.md), so its size is
//! reported but not checked unless `--max-size-kib` is given.
//!
//! `rakitra-budget serve-helper <args>` and `serve-rakitrad <args>` run the
//! binaries' own code. They exist so this crate's tests can measure real
//! processes; CI measures the release binaries themselves. `--socket-dir`
//! lets the tests stand in for a socket, to check how a measurement fails.
//!
//! [docs/02-runtime.md]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/02-runtime.md

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Arg, ArgMatches, Command, value_parser};

mod measure;
pub mod status;

use measure::Measurement;

/// `rakitra-helper`'s RSS budget in KiB, idle and under load: 3 MiB.
const HELPER_MAX_RSS_KIB: &str = "3072";

/// `rakitra-helper`'s binary size budget in KiB: 2 MiB.
const HELPER_MAX_SIZE_KIB: &str = "2048";

/// `rakitrad`'s RSS budget in KiB, idle and under load: 25 MiB.
const RAKITRAD_MAX_RSS_KIB: &str = "25600";

/// How long the measured process may take to start or to answer.
const DEFAULT_PATIENCE_MS: &str = "10000";

/// The fixture subcommand that runs the helper's own code.
const SERVE_HELPER: &str = "serve-helper";

/// The fixture subcommand that runs rakitrad's own code.
const SERVE_RAKITRAD: &str = "serve-rakitrad";

/// The limits one run is held to, in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    max_rss_kib: u64,
    /// `None` while the binary has no size budget: reported, not checked.
    max_size_kib: Option<u64>,
}

/// A binary this tool measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Helper,
    Rakitrad,
}

impl Target {
    const fn name(self) -> &'static str {
        match self {
            Self::Helper => "rakitra-helper",
            Self::Rakitrad => "rakitrad",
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
            Some(HELPER_MAX_SIZE_KIB),
        ))
        .subcommand(target(
            "rakitrad",
            "Measures rakitrad: binary size, idle RSS and peak RSS under load",
            RAKITRAD_MAX_RSS_KIB,
            None,
        ))
}

/// The subcommand for one binary, with its default budgets. Without a
/// default size budget, the size is only checked when one is given.
fn target(
    name: &'static str,
    about: &'static str,
    rss: &'static str,
    size: Option<&'static str>,
) -> Command {
    let kib = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .value_name("KIB")
            .help(help)
            .value_parser(value_parser!(u64).range(1..))
    };
    let size_arg = kib("max-size-kib", "binary size budget");
    let size_arg = match size {
        Some(default) => size_arg.default_value(default),
        None => size_arg.help("binary size budget; none is set yet, so the size is only reported"),
    };
    Command::new(name)
        .about(about)
        .arg(kib("max-rss-kib", "RSS budget, idle and under load").default_value(rss))
        .arg(size_arg)
        .arg(
            Arg::new("patience-ms")
                .long("patience-ms")
                .value_name("MS")
                .help("how long the process may take to start or to answer")
                .default_value(DEFAULT_PATIENCE_MS)
                .value_parser(value_parser!(u64).range(1..)),
        )
        .arg(
            Arg::new("socket-dir")
                .long("socket-dir")
                .value_name("DIR")
                .help("socket directory to pass on, instead of a fresh private one")
                .value_parser(value_parser!(std::path::PathBuf)),
        )
        .arg(
            Arg::new("program")
                .value_name("PROGRAM")
                .help("the binary to measure")
                .required(true)
                .value_parser(value_parser!(OsString)),
        )
        .arg(
            Arg::new("args")
                .value_name("ARGS")
                .help("arguments before the ones the measurement adds")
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
    // clap guarantees a subcommand: it is required, and both are known.
    let (target, sub) = match matches.subcommand() {
        Some(("rakitrad", sub)) => (Target::Rakitrad, sub.clone()),
        Some((_, sub)) => (Target::Helper, sub.clone()),
        None => (Target::Helper, ArgMatches::default()),
    };
    let (budget, patience) = settings(&sub);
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
    let socket_dir = sub.get_one::<std::path::PathBuf>("socket-dir").cloned();
    let measured = match target {
        Target::Helper => measure::helper(&program, &extra, socket_dir, patience),
        Target::Rakitrad => measure::rakitrad(&program, &extra, socket_dir, patience),
    };
    match measured {
        Ok(measurement) => report(target, &measurement, budget, out),
        Err(fault) => {
            // A report that cannot be written still ends in the right exit
            // code.
            let _ = writeln!(out, "measurement failed: {fault}");
            ExitCode::FAILURE
        }
    }
}

fn settings(sub: &ArgMatches) -> (Budget, Duration) {
    // clap guarantees the RSS budget and the patience: each has a default.
    let get = |name: &str| sub.get_one::<u64>(name).copied();
    let budget = Budget {
        max_rss_kib: get("max-rss-kib").unwrap_or(1),
        max_size_kib: get("max-size-kib"),
    };
    (
        budget,
        Duration::from_millis(get("patience-ms").unwrap_or(1)),
    )
}

/// Every figure over its budget, as "name used KiB > budget KiB".
fn violations(measurement: &Measurement, budget: Budget) -> Vec<String> {
    [
        ("binary size", measurement.size_kib, budget.max_size_kib),
        ("idle RSS", measurement.idle_kib, Some(budget.max_rss_kib)),
        ("peak RSS", measurement.peak_kib, Some(budget.max_rss_kib)),
    ]
    .into_iter()
    .filter_map(|(name, used, max)| Some((name, used, max?)))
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
    let size_budget = budget
        .max_size_kib
        .map_or_else(|| "-".to_owned(), |max| max.to_string());
    let text = format!(
        "{:<20}used  budget (KiB)\n\
         \x20 binary size {:>8} {:>7}\n\
         \x20 idle RSS    {:>8} {:>7}\n\
         \x20 peak RSS    {:>8} {:>7}\n\
         load: {} answered, {} refused with a reason, {} closed over the connection cap\n\
         {verdict}\n",
        target.name(),
        measurement.size_kib,
        size_budget,
        measurement.idle_kib,
        budget.max_rss_kib,
        measurement.peak_kib,
        budget.max_rss_kib,
        load.answered,
        load.rejected,
        load.refused,
    );
    // A report that cannot be written still ends in the right exit code.
    let _ = out.write_all(text.as_bytes());
    if over.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
