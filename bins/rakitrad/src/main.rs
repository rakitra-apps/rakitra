//! Entry point; everything else lives in the library so it can be tested.

use std::process::ExitCode;

fn main() -> ExitCode {
    rakitrad::main_with_args(std::env::args_os().skip(1))
}
