//! Entry point for `cargo xtask`; all logic lives in the library.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (mut out, mut err) = (std::io::stdout().lock(), std::io::stderr().lock());
    match std::env::current_dir() {
        Ok(root) => xtask::run(&args, &root, &mut out, &mut err),
        Err(e) => xtask::startup_failed(e, &mut err),
    }
}
