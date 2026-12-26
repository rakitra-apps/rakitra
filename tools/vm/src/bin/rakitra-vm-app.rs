//! The test app of the `deploy` scenario; everything lives in
//! `rakitra_vm::app`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let port = std::env::var("PORT").ok();
    rakitra_vm::app::main_with_args(&args, port.as_deref(), &mut std::io::stdout().lock())
}
