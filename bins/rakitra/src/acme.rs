//! `rakitra acme` (ADR 0044): whether the server orders HTTPS certificates.
//!
//! - `enable` agrees to the CA's terms, at a terminal after asking or with
//!   `--acme-terms-agreed`. Nothing is ever agreed to on its own.
//! - `status` shows whether certificates are ordered, and from which CA.

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{ACME_TERMS_URL, AcmeCaName, AcmeRequest, AcmeStatus, HOST_ACME_PATH};

use crate::workloads::{Run, decode};
use crate::{Context, Failure, Io, Options, json_line, usage};

/// The flag that states the agreement, here and in `rakitra setup`.
pub(crate) const TERMS_FLAG: &str = "acme-terms-agreed";

/// The argument `--acme-terms-agreed`.
pub(crate) fn terms_arg() -> Arg {
    Arg::new(TERMS_FLAG)
        .long(TERMS_FLAG)
        .action(ArgAction::SetTrue)
        .help(format!(
            "Agree to the certificate authority's terms of service ({ACME_TERMS_URL})"
        ))
}

/// The subcommand `acme`.
pub(crate) fn command() -> Command {
    Command::new("acme")
        .about("HTTPS certificates from Let's Encrypt")
        .subcommand_required(true)
        .subcommand(
            Command::new("enable")
                .about("Agree to the CA's terms and order certificates")
                .arg(terms_arg())
                .arg(
                    Arg::new("email")
                        .long("email")
                        .value_name("ADDRESS")
                        .help("A contact address for notices, sent to the CA only"),
                )
                .arg(
                    Arg::new("staging")
                        .long("staging")
                        .action(ArgAction::SetTrue)
                        .help("Use the staging CA, whose certificates browsers refuse"),
                ),
        )
        .subcommand(Command::new("status").about("Show whether certificates are ordered"))
}

/// Whether the person at the terminal agrees to the CA's terms; only a
/// typed yes does.
pub(crate) fn asked(run: &mut Run<'_, '_, '_>) -> Result<bool, Failure> {
    let answer = run.input().visible(
        &format!(
            "HTTPS certificates come from Let's Encrypt. Do you agree to its terms of \
             service ({ACME_TERMS_URL})? [y/N] "
        ),
        "--acme-terms-agreed",
    )?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// What `GET /v1/host/acme` answers, and the answer as received.
pub(crate) fn current(run: &mut Run<'_, '_, '_>) -> Result<(AcmeStatus, Vec<u8>), Failure> {
    let raw = run.call(&async |client| client.get_raw(HOST_ACME_PATH).await)?;
    Ok((decode(&raw)?, raw.to_vec()))
}

/// Sends the agreement.
pub(crate) fn agree(
    run: &mut Run<'_, '_, '_>,
    staging: bool,
    email: Option<&String>,
) -> Result<(), Failure> {
    let body = AcmeRequest {
        terms_agreed: true,
        staging,
        email: email.cloned(),
    };
    run.call(&async |client| client.put(HOST_ACME_PATH, &body).await)?;
    Ok(())
}

/// The CA as a person reads it.
pub(crate) const fn ca_name(ca: AcmeCaName) -> &'static str {
    match ca {
        AcmeCaName::Production => "Let's Encrypt",
        AcmeCaName::Staging => "Let's Encrypt staging",
        AcmeCaName::Custom => "the CA of rakitrad's flags",
    }
}

/// `rakitra acme ...`.
pub(crate) fn acme(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    // clap requires a subcommand.
    match matches.subcommand() {
        Some(("enable", sub)) => enable(&mut run, sub),
        _ => status(&mut run),
    }
}

/// `rakitra acme enable`.
fn enable(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let refused = || {
        usage(
            "certificates are ordered only after you agree to the CA's terms; add \
             --acme-terms-agreed"
                .to_owned(),
        )
    };
    if !(matches.get_flag(TERMS_FLAG) || run.input().can_ask() && asked(run)?) {
        return Err(refused());
    }
    let staging = matches.get_flag("staging");
    agree(run, staging, matches.get_one::<String>("email"))?;
    let ca = if staging {
        AcmeCaName::Staging
    } else {
        AcmeCaName::Production
    };
    if run.options.json {
        let body = AcmeStatus {
            ca: Some(ca),
            set_by_flag: false,
        };
        let json = serde_json::to_vec(&body).unwrap_or_default();
        return Ok(json_line(&json));
    }
    let mut text = format!("Certificates are now ordered from {}.\n", ca_name(ca));
    if staging {
        text.push_str(
            "Browsers refuse staging certificates. To switch, run `rakitra acme enable` again; \
             certificates already issued stay until they are due, so delete and add a domain \
             to replace its certificate now.\n",
        );
    }
    Ok(text.into_bytes())
}

/// `rakitra acme status`.
fn status(run: &mut Run<'_, '_, '_>) -> Result<Vec<u8>, Failure> {
    let (status, raw) = current(run)?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    let text = match status.ca {
        None => "certificates: off; turn them on with: rakitra acme enable\n".to_owned(),
        Some(ca) => format!("certificates: ordered from {}\n", ca_name(ca)),
    };
    Ok(text.into_bytes())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
