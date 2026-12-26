//! Runs h2spec, which checks a server against the HTTP/2 and HPACK
//! standards, on the proxy over TLS (ADR 0018).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use super::{
    APP_HOST, Fault, certify, mount, private_parent, route_app, start_proxy, visitor_address,
};

/// Starts the proxy `program args…`, gives it a certificate for
/// [`APP_HOST`] and a route from there to a fake app, and runs `checker`
/// against it; returns how the checker ended. What the checker prints goes
/// straight to this process's own output.
///
/// The proxy refuses a visitor who names no host it has a certificate for,
/// and h2spec names the host it connects to. So the checker runs in a user
/// and mount namespace of its own, where `/etc/hosts` puts [`APP_HOST`] on
/// loopback.
pub(crate) fn run(
    checker: &OsStr,
    program: &OsStr,
    args: &[OsString],
    patience: Duration,
) -> Result<ExitStatus, Fault> {
    let parent = private_parent()?;
    let dir = parent.path().join("proxy");
    let (running, _) = start_proxy(program, args, parent.path(), &dir, patience)?;
    let address = visitor_address(&running.log, true)?;
    let socket = dir.join("proxy.sock");
    route_app(&socket, patience)?;
    certify(&socket, &[APP_HOST.to_owned()], patience)?;

    let hosts = parent.path().join("hosts");
    fs::write(&hosts, format!("{} {APP_HOST}\n", address.ip()))
        .map_err(Fault::io("writing the hosts file"))?;
    let me = std::env::current_exe().map_err(Fault::io("finding rakitra-budget itself"))?;
    Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--"])
        .arg(me)
        .arg(crate::ENTER_HOSTS)
        .arg(&hosts)
        .arg(checker)
        .args(["--host", APP_HOST, "--port"])
        .arg(address.port().to_string())
        // Over TLS, with a certificate nobody signed.
        .args(["--tls", "--insecure", "--strict"])
        .status()
        .map_err(Fault::io("starting unshare"))
}

/// Inside the namespace `unshare -Urm` made: puts `hosts` at `/etc/hosts`
/// and becomes `program args…`. Returns only when one of those steps fails.
pub(crate) fn enter(hosts: &OsStr, program: &OsStr, args: &[OsString]) -> Fault {
    match mount(
        &[OsStr::new("--bind"), hosts, OsStr::new("/etc/hosts")],
        "putting the hosts file in place",
    ) {
        Err(fault) => fault,
        Ok(()) => Fault::io(format!("running {}", program.display()))(
            Command::new(program).args(args).exec(),
        ),
    }
}
