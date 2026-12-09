//! Entry point; everything else lives in the library.

use std::process::ExitCode;

fn main() -> ExitCode {
    rakitra_budget::main_with_args(std::env::args_os().skip(1), &mut std::io::stdout().lock())
}
