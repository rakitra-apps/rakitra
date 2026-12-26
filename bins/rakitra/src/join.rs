//! `rakitra join`: make a worker's credentials and have the main server
//! sign them ([ADR 0036]).
//!
//! It runs on the worker, as the user of the agent (never root), and
//! writes the state directory `rakitrad --role agent` reads (ADR 0028):
//! `main`, `ca.pem`, `worker.pem`, `worker.key` and `box.key`. Both
//! private keys are made here and never leave the machine; the join token
//! is read from the prompt or stdin, never from an argument, so `ps` does
//! not show it.
//!
//! [ADR 0036]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0036-worker-join-client.md

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use clap::{Arg, ArgMatches, Command};
use rakitra_api::{AGENT_JOIN_PATH, JoinRequest, JoinResponse};
use rakitra_core::ServerName;
use rakitra_crypto::WorkerSecretKey;
use rakitra_pki::WorkerRequest;
use secrecy::ExposeSecret;

use crate::call::parse;
use crate::remote::Address;
use crate::session::Input;
use crate::transport::request;
use crate::workloads::{decode, text};
use crate::{Context, Failure, Io, Options, usage};

/// Where the agent keeps its credentials unless `--state-dir` says
/// otherwise (ADR 0028).
const DEFAULT_STATE_DIR: &str = "/var/lib/rakitra-agent";

/// The largest certificate chain taken from the main server.
const MAX_PEM: usize = 64 * 1024;

/// The files `join` writes, `main` last: a directory without it is not
/// taken for a joined one.
const FILES: [&str; 5] = ["box.key", "worker.key", "ca.pem", "worker.pem", "main"];

/// The subcommand `join`.
pub(crate) fn command() -> Command {
    Command::new("join")
        .about("Join this machine to a Rakitra installation as a worker")
        .long_about(
            "Join this machine to a Rakitra installation as a worker.\n\n\
             Run it as the user of the agent, not as root, with the address of the \
             panel (https://host[:port]) and the name `rakitra server add` printed. \
             The one-time token is asked without echo on a terminal; otherwise it is \
             read from stdin. The keys are made here and never leave this machine.",
        )
        .arg(
            Arg::new("address")
                .value_name("ADDRESS")
                .required(true)
                .help("The panel of the installation: https://host[:port]"),
        )
        .arg(
            Arg::new("name")
                .long("name")
                .value_name("NAME")
                .required(true)
                .help("The name this worker was added with"),
        )
        .arg(
            Arg::new("state-dir")
                .long("state-dir")
                .value_name("DIR")
                .default_value(DEFAULT_STATE_DIR)
                .help("Where the credentials are kept"),
        )
}

/// `rakitra join ...`.
pub(crate) fn join(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    if rustix::process::geteuid().is_root() {
        return Err(usage(
            "join runs as the user of the agent, not as root".to_owned(),
        ));
    }
    let address: Address = parse(text(matches, "address"), "ADDRESS")?;
    let name: ServerName = parse(text(matches, "name"), "--name")?;
    let dir = PathBuf::from(text(matches, "state-dir"));
    let Address::Https(https) = &address else {
        return Err(usage(
            "ADDRESS must be https://host[:port]: the token is not sent any other way".to_owned(),
        ));
    };
    let host = https.host();
    // The agent reads `main` as host:port and takes a name, not an IPv6 literal.
    if host.contains(':') {
        return Err(usage(
            "ADDRESS must name a host, not an IPv6 address".to_owned(),
        ));
    }
    let main = format!("{host}:{}\n", https.port());
    check_dir(&dir)?;
    let mut input = Input {
        io,
        no_input: options.no_input,
    };
    let token = input.secret("Join token: ", "the join token")?;
    perform(context, &address, &name, token.expose_secret(), &dir, &main)?;
    Ok(format!(
        "Joined as {name}. Credentials are in {}.\n\
         Start the agent: systemctl enable --now rakitra-agent\n\
         (on Alpine: rc-service rakitra-agent start)\n",
        dir.display()
    )
    .into_bytes())
}

/// Makes the keys, asks `address` to sign, and writes what came back.
fn perform(
    context: &Context,
    address: &Address,
    name: &ServerName,
    token: &str,
    dir: &Path,
    main: &str,
) -> Result<(), Failure> {
    let worker = WorkerRequest::generate(name).map_err(|error| local(&error))?;
    let box_key = WorkerSecretKey::generate().map_err(|error| local(&error))?;
    let body = JoinRequest {
        token: token.to_owned(),
        csr_pem: worker.csr_pem.clone(),
        box_public_key: box_key.public().map_err(|error| local(&error))?.to_hex(),
    };
    let raw = request(context, address, None, async |client| {
        client.post_raw(AGENT_JOIN_PATH, &body).await
    })?;
    let answer: JoinResponse = decode(&raw)?;
    for (label, pem) in [
        ("certificate", &answer.certificate_pem),
        ("CA certificate", &answer.ca_pem),
    ] {
        if !is_certificate(pem) {
            return Err(local(&format!("the server sent no valid {label}")));
        }
    }
    let box_hex = zeroize::Zeroizing::new(hex_of(&box_key.to_bytes()[..]));
    write_all(
        dir,
        &[
            ("box.key", box_hex.as_str(), 0o600),
            ("worker.key", worker.key_pem.as_str(), 0o600),
            ("ca.pem", &answer.ca_pem, 0o644),
            ("worker.pem", &answer.certificate_pem, 0o644),
            ("main", main, 0o644),
        ],
    )
}

/// Whether `pem` looks like one certificate and no more than that.
fn is_certificate(pem: &str) -> bool {
    pem.len() <= MAX_PEM
        && pem.starts_with("-----BEGIN CERTIFICATE-----")
        && pem.trim_end().ends_with("-----END CERTIFICATE-----")
}

fn hex_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

/// A failure of this machine, not of the server.
fn local(error: &dyn std::fmt::Display) -> Failure {
    Failure {
        exit: crate::EXIT_FAILURE,
        code: "join_failed".to_owned(),
        message: error.to_string(),
    }
}

/// Makes `dir` (0700) when it is not there; refuses a directory that is
/// not ours, is a link, or already holds credentials.
fn check_dir(dir: &Path) -> Result<(), Failure> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(local(&format!("{} is not a directory", dir.display())));
            }
            if meta.uid() != rustix::process::geteuid().as_raw() {
                return Err(local(&format!("{} belongs to another user", dir.display())));
            }
            if meta.mode() & 0o022 != 0 {
                return Err(local(&format!("{} is writable by others", dir.display())));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(0o700)
                .create(dir)
                .map_err(|error| local(&format!("cannot create {}: {error}", dir.display())))?;
        }
        Err(error) => {
            return Err(local(&format!("cannot read {}: {error}", dir.display())));
        }
    }
    for file in FILES {
        if fs::symlink_metadata(dir.join(file)).is_ok() {
            return Err(local(&format!(
                "{} already holds {file}: this machine has joined; remove the \
                 files to join again",
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Writes each `(name, content, mode)` as a new regular file; when one
/// fails, those already written are removed.
fn write_all(dir: &Path, files: &[(&str, &str, u32)]) -> Result<(), Failure> {
    let mut written = Vec::new();
    for (name, content, mode) in files {
        let path = dir.join(name);
        // `create_new` is O_EXCL: a link planted there is not followed.
        let result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(*mode)
            .open(&path)
            .and_then(|mut file| {
                written.push(path.clone());
                file.write_all(content.as_bytes())?;
                file.sync_all()
            });
        if let Err(error) = result {
            for path in &written {
                let _ = fs::remove_file(path);
            }
            return Err(local(&format!("cannot write {}: {error}", path.display())));
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
