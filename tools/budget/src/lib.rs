//! `rakitra-budget`: measures a Rakitra binary against its RAM and size
//! budgets ([docs/02-runtime.md]) and fails when it goes over.
//!
//! It measures `rakitra-helper` today: the binary's size, its RSS once it
//! listens (idle), and its peak RSS after a burst of requests from as many
//! clients as it serves at once, including requests it must refuse.
//!
//! `rakitra-budget serve-helper <args>` runs the helper's own code. It
//! exists so this crate's tests can measure a real helper process; CI
//! measures the release binary itself. `--socket-dir` lets the tests stand
//! in for the helper's socket, to check how a measurement fails.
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

/// How long the measured process may take to start or to answer.
const DEFAULT_PATIENCE_MS: &str = "10000";

/// The fixture subcommand that runs the helper's own code.
const SERVE_HELPER: &str = "serve-helper";

/// The limits one run is held to, in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    max_rss_kib: u64,
    max_size_kib: u64,
}

fn command() -> Command {
    let kib = |name: &'static str, default: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .value_name("KIB")
            .help(help)
            .default_value(default)
            .value_parser(value_parser!(u64).range(1..))
    };
    Command::new("rakitra-budget")
        .about("Measures Rakitra binaries against their RAM and size budgets")
        .subcommand_required(true)
        .subcommand(
            Command::new("helper")
                .about("Measures rakitra-helper: binary size, idle RSS and peak RSS under load")
                .arg(kib(
                    "max-rss-kib",
                    HELPER_MAX_RSS_KIB,
                    "RSS budget, idle and under load",
                ))
                .arg(kib(
                    "max-size-kib",
                    HELPER_MAX_SIZE_KIB,
                    "binary size budget",
                ))
                .arg(
                    Arg::new("patience-ms")
                        .long("patience-ms")
                        .value_name("MS")
                        .help("how long the helper may take to start or to answer")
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
                        .help("the helper binary")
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
                ),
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
    // clap guarantees the subcommand: it is required, and there is one.
    let helper = matches
        .subcommand_matches("helper")
        .cloned()
        .unwrap_or_default();
    let (budget, patience) = settings(&helper);
    let program = helper
        .get_one::<OsString>("program")
        .cloned()
        .unwrap_or_default();
    let extra: Vec<OsString> = helper
        .get_many::<OsString>("args")
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let socket_dir = helper.get_one::<std::path::PathBuf>("socket-dir").cloned();
    match measure::helper(&program, &extra, socket_dir, patience) {
        Ok(measurement) => report(&measurement, budget, out),
        Err(fault) => {
            // A report that cannot be written still ends in the right exit
            // code.
            let _ = writeln!(out, "measurement failed: {fault}");
            ExitCode::FAILURE
        }
    }
}

fn settings(helper: &ArgMatches) -> (Budget, Duration) {
    // clap guarantees all three: each has a default.
    let get = |name: &str| helper.get_one::<u64>(name).copied().unwrap_or(1);
    let budget = Budget {
        max_rss_kib: get("max-rss-kib"),
        max_size_kib: get("max-size-kib"),
    };
    (budget, Duration::from_millis(get("patience-ms")))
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

fn report(measurement: &Measurement, budget: Budget, out: &mut dyn Write) -> ExitCode {
    let over = violations(measurement, budget);
    let verdict = if over.is_empty() {
        "within budget".to_owned()
    } else {
        format!("over budget: {}", over.join("; "))
    };
    let load = measurement.load;
    let text = format!(
        "rakitra-helper      used  budget (KiB)\n\
         \x20 binary size {:>8} {:>7}\n\
         \x20 idle RSS    {:>8} {:>7}\n\
         \x20 peak RSS    {:>8} {:>7}\n\
         load: {} answered, {} refused with a reason, {} closed over the connection cap\n\
         {verdict}\n",
        measurement.size_kib,
        budget.max_size_kib,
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
