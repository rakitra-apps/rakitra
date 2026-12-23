//! `rakitra panel` ([ADR 0022]): the panel's own address.
//!
//! - `domain` shows the panel's domain, and with a host sets it. The host
//!   is one exact hostname, never a wildcard, checked here as rakitrad
//!   checks it, so a mistake costs no request. Uppercase letters are read
//!   as lowercase.
//! - The domain changes only while the panel is private, and needs sudo
//!   mode like every change that decides who may reach the panel.
//! - `status` shows the mode and the switch that waits to be confirmed.
//! - `mode public|private` switches the mode. A switch is undone after 5
//!   minutes unless `confirm` arrives through the new path: through the
//!   panel domain after going public, from this server after going private.
//!   Root without a session may switch at once, from this server.
//!
//! [ADR 0022]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0022-panel-mode.md

use clap::{Arg, ArgMatches, Command};
use rakitra_api::{
    PANEL_CONFIRM_PATH, PANEL_DOMAIN_PATH, PANEL_MODE_PATH, PANEL_PATH, PanelDomain,
    PanelDomainRequest, PanelMode, PanelModeRequest, PanelStatus,
};
use rakitra_client::Error;
use rakitra_core::Hostname;

use crate::call::{self, parse};
use crate::domains::certificate_cell;
use std::fmt::Write as _;

use crate::table::utc;
use crate::workloads::{Run, decode};
use crate::{Context, Failure, Io, Options, json_line, sanitize};

/// The subcommand `panel`.
pub(crate) fn command() -> Command {
    Command::new("panel")
        .about("The panel's address and access")
        .subcommand_required(true)
        .subcommand(
            Command::new("domain")
                .about("Show the panel's domain, or set it while the panel is private")
                .arg(
                    Arg::new("host").value_name("HOST").help(
                        "The exact hostname to serve the panel at, such as panel.example.com",
                    ),
                ),
        )
        .subcommand(Command::new("status").about("Show the panel's mode and what waits"))
        .subcommand(
            Command::new("mode")
                .about("Switch the panel between public and private")
                .arg(
                    Arg::new("mode")
                        .value_name("MODE")
                        .required(true)
                        .value_parser(["public", "private"])
                        .help("public to serve the panel at its domain, private to close it"),
                ),
        )
        .subcommand(Command::new("confirm").about("Confirm the mode switch that waits"))
}

/// `rakitra panel ...`.
pub(crate) fn panel(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (name, sub) = matches.subcommand().unwrap_or(("domain", matches));
    match name {
        "status" => return status(context, options, io),
        "mode" => return mode(context, options, sub, io),
        "confirm" => return confirm(context, options, io),
        _ => {}
    }
    if let Some(typed) = sub.get_one::<String>("host") {
        let host: Hostname = parse(typed, "HOST")?;
        let mut run = Run::new(context, options, io)?;
        let body = PanelDomainRequest {
            host: host.to_string(),
        };
        let raw = run.call(&async |client| client.put_raw(PANEL_DOMAIN_PATH, &body).await)?;
        if run.options.json {
            return Ok(json_line(&raw));
        }
        let set: PanelDomain = decode(&raw)?;
        return Ok(format!("The panel's domain is {}.\n", sanitize(&set.host)).into_bytes());
    }
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| {
        let got = client.get_raw(PANEL_DOMAIN_PATH).await;
        if let Err(Error::Api { status: 404, .. }) = got {
            return Err(call::missing(
                "the panel has no domain; set one with: rakitra panel domain HOST".to_owned(),
            ));
        }
        got
    })?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    let shown: PanelDomain = decode(&raw)?;
    Ok(format!(
        "{}\ncertificate: {}\n",
        sanitize(&shown.host),
        certificate_cell(&shown.certificate)
    )
    .into_bytes())
}

/// The status as lines: the mode, the domain, and what waits.
fn describe(status: &PanelStatus) -> String {
    let word = |mode: PanelMode| match mode {
        PanelMode::Public => "public",
        PanelMode::Private => "private",
    };
    let mut text = format!("mode: {}\n", word(status.mode));
    if let Some(domain) = &status.domain {
        let _ = writeln!(text, "domain: {}", sanitize(domain));
    }
    if let Some(pending) = &status.pending {
        let _ = writeln!(
            text,
            "waiting: goes back to {} at {} UTC unless confirmed; run: rakitra panel confirm",
            word(pending.back_to),
            utc(pending.deadline_unix_ms)
        );
    }
    text
}

/// `rakitra panel status`.
fn status(context: &Context, options: &Options, io: &mut Io<'_>) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| client.get_raw(PANEL_PATH).await)?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    Ok(describe(&decode(&raw)?).into_bytes())
}

/// `rakitra panel mode public|private`.
fn mode(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap takes only these two values.
    let public = matches
        .get_one::<String>("mode")
        .is_some_and(|mode| mode == "public");
    let body = PanelModeRequest {
        mode: if public {
            PanelMode::Public
        } else {
            PanelMode::Private
        },
    };
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| client.put_raw(PANEL_MODE_PATH, &body).await)?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    Ok(describe(&decode(&raw)?).into_bytes())
}

/// `rakitra panel confirm`.
fn confirm(context: &Context, options: &Options, io: &mut Io<'_>) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| client.post_empty_raw(PANEL_CONFIRM_PATH).await)?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    Ok(describe(&decode(&raw)?).into_bytes())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
