//! `rakitra passkey`: your own passkeys ([ADR 0060]). A passkey is registered
//! in the web panel, where the browser talks to the authenticator; here they
//! are listed and removed. Removing one takes sudo mode.
//!
//! [ADR 0060]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0060-passkeys.md

use clap::{Arg, ArgMatches, Command};
use rakitra_api::{ACCOUNT_PASSKEY_PATH, ACCOUNT_PASSKEYS_PATH, Passkeys};
use rakitra_core::PasskeyName;

use crate::call::{self, parse, path};
use crate::table::{Table, utc};
use crate::workloads::{Run, text};
use crate::{Context, Failure, Io, Options};

/// The subcommand `passkey`.
pub(crate) fn command() -> Command {
    Command::new("passkey")
        .about("Your passkeys, registered in the web panel")
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List your passkeys"))
        .subcommand(
            Command::new("delete")
                .about("Remove a passkey (asks for the password again)")
                .long_about(
                    "Remove a passkey. It asks for the password again, and signs you out \
                     everywhere else.",
                )
                .arg(Arg::new("name").value_name("NAME").required(true)),
        )
}

/// `rakitra passkey ...`.
pub(crate) fn passkey(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let mut run = Run::new(context, options, io)?;
    if action == "delete" {
        let name: PasskeyName = parse(text(sub, "name"), "NAME")?;
        run.call(&async |client| {
            let listed: Passkeys = client.get(ACCOUNT_PASSKEYS_PATH).await?;
            let found = listed
                .passkeys
                .into_iter()
                .find(|passkey| passkey.name == name.as_str())
                .ok_or_else(|| {
                    call::missing(format!(
                        "there is no passkey `{name}`; see them with: rakitra passkey list"
                    ))
                })?;
            client.delete(&path(ACCOUNT_PASSKEY_PATH, &found.id)?).await
        })?;
        return Ok(run.deleted(&format!("passkey {name}")));
    }
    let raw = run.call(&async |client| client.get_raw(ACCOUNT_PASSKEYS_PATH).await)?;
    run.list(&raw, |listed: Passkeys| {
        let mut table = Table::new(&["NAME", "DOMAIN", "ADDED (UTC)", "LAST USED (UTC)"]);
        for passkey in listed.passkeys {
            table.row([
                passkey.name,
                passkey.relying_party,
                utc(passkey.created_at_unix_ms),
                passkey
                    .last_used_at_unix_ms
                    .map_or_else(|| "never".to_owned(), utc),
            ]);
        }
        table
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
