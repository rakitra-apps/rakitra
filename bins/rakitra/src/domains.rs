//! `rakitra domain` ([ADR 0016]): the hostnames an app answers for.
//!
//! - A domain is written as a hostname (`shop.example.com`) or a wildcard
//!   (`*.example.com`), checked here as rakitrad checks it, so a mistake
//!   costs no request. Uppercase letters are read as lowercase.
//! - `delete` names the domain, not its id: the app's domains are listed
//!   and the one with that host is deleted.
//! - `renew` names the domain too, and asks rakitrad to order its
//!   certificate now instead of at the next scheduled try.
//! - `add --redirect-to` adds a domain that sends its visitors to another
//!   domain of the app, such as `www.example.com` to `example.com`.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{
    APP_DOMAINS_PATH, CertificateInfo, CertificateState, DOMAIN_PATH, DOMAIN_RENEW_PATH,
    DomainInfo, Domains, NewDomainRequest,
};
use rakitra_core::{AppName, DomainHost, Hostname};

use crate::call::{self, parse, path};
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line, sanitize};

/// The subcommand `domain`.
pub(crate) fn command() -> Command {
    let app = || Arg::new("app").value_name("APP").required(true);
    let host = || {
        Arg::new("host")
            .value_name("HOST")
            .required(true)
            .help("A hostname, such as shop.example.com, or a wildcard, such as *.example.com")
    };
    Command::new("domain")
        .about("List, add, delete and renew the domains of an app")
        .subcommand_required(true)
        .subcommand(
            Command::new("list")
                .about("List the domains of an app")
                .arg(app()),
        )
        .subcommand(
            Command::new("add")
                .about("Add a domain to an app")
                .arg(app())
                .arg(host())
                .arg(
                    Arg::new("redirect-to")
                        .long("redirect-to")
                        .value_name("HOST")
                        .help(
                            "Send its visitors to this hostname, which the app must already have",
                        ),
                ),
        )
        .subcommand(
            Command::new("renew")
                .about("Order the certificate of a domain now, when it is due")
                .arg(app())
                .arg(host()),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a domain of an app")
                .arg(app())
                .arg(host())
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .short('y')
                        .action(ArgAction::SetTrue)
                        .help("Delete without asking"),
                ),
        )
}

/// `rakitra domain ...`.
pub(crate) fn domain(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let app: AppName = parse(text(sub, "app"), "APP")?;
    match action {
        "add" => {
            let host: DomainHost = parse(text(sub, "host"), "HOST")?;
            let target: Option<Hostname> = sub
                .get_one::<String>("redirect-to")
                .map(|typed| parse(typed, "--redirect-to"))
                .transpose()?;
            let mut run = Run::new(context, options, io)?;
            let body = NewDomainRequest {
                host: host.to_string(),
                redirect_to: target.map(|target| target.to_string()),
            };
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client
                    .post_raw(&path(APP_DOMAINS_PATH, &found.id)?, &body)
                    .await
            })?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let added: DomainInfo = decode(&raw)?;
            let host = sanitize(&added.host);
            let line = match &added.redirect_to {
                Some(target) => format!(
                    "Added domain {host} to app {app}; it redirects to {}.\n",
                    sanitize(target)
                ),
                None => format!("Added domain {host} to app {app}.\n"),
            };
            Ok(line.into_bytes())
        }
        "renew" => {
            let host: DomainHost = parse(text(sub, "host"), "HOST")?;
            let mut run = Run::new(context, options, io)?;
            let wanted = host.to_string();
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                let domains: Domains = client.get(&path(APP_DOMAINS_PATH, &found.id)?).await?;
                let domain = domains
                    .domains
                    .into_iter()
                    .find(|domain| domain.host == wanted)
                    .ok_or_else(|| {
                        call::missing(format!(
                            "app {app} has no domain {host}; see them with: \
                             rakitra domain list {app}"
                        ))
                    })?;
                client
                    .post_empty_raw(&path(DOMAIN_RENEW_PATH, &domain.id)?)
                    .await
            })?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let asked: DomainInfo = decode(&raw)?;
            Ok(format!(
                "Asked for a certificate for {} of app {app}; follow it with: \
                 rakitra domain list {app}\n",
                sanitize(&asked.host)
            )
            .into_bytes())
        }
        "delete" => {
            let host: DomainHost = parse(text(sub, "host"), "HOST")?;
            let mut run = Run::new(context, options, io)?;
            run.confirm(sub, &format!("Delete domain {host} of app {app}?"))?;
            let wanted = host.to_string();
            run.call(&async |client| {
                let found = call::app(client, &app).await?;
                let domains: Domains = client.get(&path(APP_DOMAINS_PATH, &found.id)?).await?;
                let domain = domains
                    .domains
                    .into_iter()
                    .find(|domain| domain.host == wanted)
                    .ok_or_else(|| {
                        call::missing(format!(
                            "app {app} has no domain {host}; see them with: \
                             rakitra domain list {app}"
                        ))
                    })?;
                client.delete(&path(DOMAIN_PATH, &domain.id)?).await
            })?;
            Ok(run.deleted(&format!("domain {host} of app {app}")))
        }
        _ => {
            let mut run = Run::new(context, options, io)?;
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.get_raw(&path(APP_DOMAINS_PATH, &found.id)?).await
            })?;
            run.list(&raw, |domains: Domains| {
                let mut table =
                    Table::new(&["HOST", "ID", "ADDED (UTC)", "CERTIFICATE", "REDIRECTS TO"]);
                for domain in domains.domains {
                    table.row([
                        domain.host,
                        domain.id,
                        utc(domain.created_at_unix_ms),
                        certificate_cell(&domain.certificate),
                        domain.redirect_to.unwrap_or_default(),
                    ]);
                }
                table
            })
        }
    }
}

/// Where a certificate stands, in a few words: what the server calls its
/// state, the end when there is one, and how the last orders went.
fn certificate_cell(certificate: &CertificateInfo) -> String {
    let ends = certificate.not_after_unix_ms.map_or_else(String::new, utc);
    let mut cell = match certificate.state {
        CertificateState::None => "none".to_owned(),
        CertificateState::Valid => format!("valid until {ends}"),
        CertificateState::Expiring => format!("expiring {ends}"),
        CertificateState::Expired => format!("expired {ends}"),
        CertificateState::NeedsDns01 => "needs DNS-01".to_owned(),
        CertificateState::Disabled => "disabled".to_owned(),
        _ => "unknown".to_owned(),
    };
    if let (true, Some(next)) = (certificate.failures > 0, certificate.next_attempt_unix_ms) {
        cell.push_str(", ");
        cell.push_str(&certificate.failures.to_string());
        cell.push_str(" failed, next try ");
        cell.push_str(&utc(next));
    }
    cell
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
