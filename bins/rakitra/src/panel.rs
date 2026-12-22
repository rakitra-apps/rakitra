//! `rakitra panel` ([ADR 0022]): the panel's own address.
//!
//! - `domain` shows the panel's domain, and with a host sets it. The host
//!   is one exact hostname, never a wildcard, checked here as rakitrad
//!   checks it, so a mistake costs no request. Uppercase letters are read
//!   as lowercase.
//! - The domain changes only while the panel is private, and needs sudo
//!   mode like every change that decides who may reach the panel.
//!
//! [ADR 0022]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0022-panel-mode.md

use clap::{Arg, ArgMatches, Command};
use rakitra_api::{PANEL_DOMAIN_PATH, PanelDomain, PanelDomainRequest};
use rakitra_client::Error;
use rakitra_core::Hostname;

use crate::call::{self, parse};
use crate::domains::certificate_cell;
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
}

/// `rakitra panel ...`.
pub(crate) fn panel(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand, and has only this one.
    let sub = matches.subcommand().map_or(matches, |(_, sub)| sub);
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
