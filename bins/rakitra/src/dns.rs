//! `rakitra dns` (step 9.4, [ADR 0042]): the DNS providers that answer the
//! DNS-01 challenge, which wildcard domains need.
//!
//! - `add` reads the credentials the way `rakitra git token set` reads a
//!   token: asked without echo at a terminal; otherwise the whole of stdin,
//!   or the file of `--from-file`. They are never an argument, which any
//!   user of the machine could read. rakitrad checks them against the
//!   provider before it stores them.
//! - The config, which holds nothing secret, is `--config` or the file of
//!   `--config-file`; it is a JSON object, and `{}` when left out.
//! - `list` never shows credentials: rakitrad never sends them back.
//!
//! [ADR 0042]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0042-dns-01.md

use std::path::PathBuf;

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_api::{
    DNS_PROVIDER_PATH, DNS_PROVIDERS_PATH, DnsProviderInfo, DnsProviders, NewDnsProviderRequest,
    Secret,
};
use secrecy::ExposeSecret;

use crate::app_config::read_file;
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line, sanitize, usage};

/// The longest credentials rakitrad keeps, in bytes.
const MAX_CREDENTIALS: usize = 4096;

/// The longest config rakitrad keeps, in bytes.
const MAX_CONFIG: usize = 2048;

/// The longest name, in bytes.
const MAX_NAME: usize = 63;

/// The kinds rakitrad knows, for the help text; rakitrad is the judge.
const KINDS: &str = "rfc2136, acme-dns, cloudflare, digitalocean, hetzner, vultr, linode, \
                     desec, route53, gcloud";

/// The subcommand `dns`.
pub(crate) fn command() -> Command {
    let name = || Arg::new("name").value_name("NAME").required(true);
    Command::new("dns")
        .about("List, add and remove the DNS providers that wildcard domains use")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List the DNS providers"))
        .subcommand(
            Command::new("add")
                .about("Add a DNS provider (asks for the password again)")
                .long_about(format!(
                    "Add a DNS provider (asks for the password again).\n\n\
                     KIND is one of: {KINDS}.\n\n\
                     The credentials are asked without echo at a terminal; otherwise \
                     they are the whole of stdin, or the file of --from-file, less one \
                     final newline. rakitrad checks them with the provider before it \
                     keeps them. The config says what is not secret, such as the zone \
                     or the server, as a JSON object."
                ))
                .arg(name())
                .arg(
                    Arg::new("kind")
                        .long("kind")
                        .value_name("KIND")
                        .required(true),
                )
                .arg(
                    Arg::new("config")
                        .long("config")
                        .value_name("JSON")
                        .conflicts_with("config-file")
                        .help("The config, a JSON object [default: {}]"),
                )
                .arg(
                    Arg::new("config-file")
                        .long("config-file")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf))
                        .help("Read the config from FILE"),
                )
                .arg(
                    Arg::new("from-file")
                        .long("from-file")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf))
                        .help("Read the credentials from FILE"),
                ),
        )
        .subcommand(
            Command::new("remove")
                .about("Remove a DNS provider and its credentials (asks for the password again)")
                .arg(name())
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .short('y')
                        .action(ArgAction::SetTrue)
                        .help("Remove without asking"),
                ),
        )
}

/// `rakitra dns ...`.
pub(crate) fn dns(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    match action {
        "add" => {
            let name = name_of(sub)?;
            let kind = kind_of(sub)?;
            let config = config_of(sub)?;
            let mut run = Run::new(context, options, io)?;
            let typed = match sub.get_one::<PathBuf>("from-file") {
                Some(file) => read_file(file, MAX_CREDENTIALS, true)?,
                None => run.input().secret_text(
                    &format!("Credentials for {name}: "),
                    "the credentials",
                    MAX_CREDENTIALS,
                )?,
            };
            if typed.expose_secret().is_empty() {
                return Err(usage("the credentials: they are empty".to_owned()));
            }
            let body = NewDnsProviderRequest {
                name: name.clone(),
                kind: kind.clone(),
                config,
                credentials: Secret::new(typed.expose_secret().to_owned()),
            };
            let raw = run.call(&async |client| client.post_raw(DNS_PROVIDERS_PATH, &body).await)?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let added: DnsProviderInfo = decode(&raw)?;
            Ok(format!(
                "Added DNS provider {} ({}). Its credentials were accepted and are kept sealed.\n",
                sanitize(&added.name),
                sanitize(&added.kind)
            )
            .into_bytes())
        }
        "remove" => {
            let name = name_of(sub)?;
            let mut run = Run::new(context, options, io)?;
            run.confirm(sub, &format!("Remove DNS provider {name}?"))?;
            let target = DNS_PROVIDER_PATH.replacen("{id}", &name, 1);
            run.call(&async |client| client.delete(&target).await)?;
            Ok(run.deleted(&format!("DNS provider {name}")))
        }
        _ => {
            let mut run = Run::new(context, options, io)?;
            let raw = run.call(&async |client| client.get_raw(DNS_PROVIDERS_PATH).await)?;
            run.list(&raw, |providers: DnsProviders| {
                let mut table = Table::new(&["NAME", "KIND", "ADDED (UTC)", "CONFIG"]);
                for provider in providers.providers {
                    table.row([
                        sanitize(&provider.name),
                        sanitize(&provider.kind),
                        utc(provider.created_at_unix_ms),
                        sanitize(&provider.config),
                    ]);
                }
                table
            })
        }
    }
}

/// The name, checked as rakitrad checks it, so it is safe in a path.
fn name_of(matches: &ArgMatches) -> Result<String, Failure> {
    let name = text(matches, "name");
    let edge = |c: Option<char>| c.is_some_and(|c| c == '-');
    let fine = !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !edge(name.chars().next())
        && !edge(name.chars().next_back());
    if fine {
        Ok(name.to_owned())
    } else {
        Err(usage(
            "NAME: 1 to 63 lowercase letters, digits and hyphens, none at either end".to_owned(),
        ))
    }
}

/// The kind, checked for its shape; rakitrad knows which kinds exist.
fn kind_of(matches: &ArgMatches) -> Result<String, Failure> {
    let kind = text(matches, "kind");
    let fine = !kind.is_empty()
        && kind.len() <= 32
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if fine {
        Ok(kind.to_owned())
    } else {
        Err(usage(format!("--kind: one of {KINDS}")))
    }
}

/// The config as typed or read: a JSON object of at most 2048 bytes.
fn config_of(matches: &ArgMatches) -> Result<String, Failure> {
    let config = if let Some(file) = matches.get_one::<PathBuf>("config-file") {
        let read = read_file(file, MAX_CONFIG, true)
            .map_err(|_| usage("--config-file: cannot read the file as a config".to_owned()))?;
        read.expose_secret().to_owned()
    } else {
        matches
            .get_one::<String>("config")
            .cloned()
            .unwrap_or_else(|| "{}".to_owned())
    };
    let object =
        serde_json::from_str::<serde_json::Value>(&config).is_ok_and(|value| value.is_object());
    if config.len() > MAX_CONFIG || !object {
        return Err(usage(
            "the config: a JSON object of at most 2048 bytes".to_owned(),
        ));
    }
    Ok(config)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
