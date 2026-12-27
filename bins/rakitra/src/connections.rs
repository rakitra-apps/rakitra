//! `rakitra app connect`, `disconnect`, `connections` and `strict`
//! ([ADR 0049]).
//!
//! [ADR 0049]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0049-app-connections.md

use clap::{Arg, ArgGroup, ArgMatches, Command};
use rakitra_api::{
    APP_CONNECTION_PATH, APP_CONNECTIONS_PATH, APP_STRICT_PATH, AppNetworkInfo,
    NewConnectionRequest, StrictRequest,
};
use rakitra_core::{AppName, ConnectionAddress, ConnectionName};

use crate::Failure;
use crate::call::{self, parse, path};
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{json_line, usage};

/// The subcommands this module adds to `rakitra app`.
pub(crate) fn commands() -> [Command; 4] {
    let app = || Arg::new("name").value_name("APP").required(true);
    let connection = || {
        Arg::new("connection")
            .value_name("CONNECTION")
            .required(true)
    };
    [
        Command::new("connect")
            .about("Let an app reach another app or an address")
            .arg(app())
            .arg(connection())
            .arg(
                Arg::new("to")
                    .long("to")
                    .value_name("APP")
                    .help("The app to reach, on the same server"),
            )
            .arg(
                Arg::new("address")
                    .long("address")
                    .value_name("IP:PORT")
                    .help("A loopback or private address (asks for the password again)"),
            )
            .group(
                ArgGroup::new("target")
                    .args(["to", "address"])
                    .required(true),
            ),
        Command::new("disconnect")
            .about("Remove a connection of an app")
            .arg(app())
            .arg(connection()),
        Command::new("connections")
            .about("Show the connections of an app and whether it is strict")
            .arg(app()),
        Command::new("strict")
            .about("Limit an app to the internet, DNS and its connections")
            .arg(app())
            .arg(
                Arg::new("mode")
                    .value_name("on|off")
                    .value_parser(["on", "off"])
                    .required(true)
                    .help("Turning it off asks for the password again"),
            ),
    ]
}

/// `rakitra app connect`.
pub(crate) fn connect(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "name"), "APP")?;
    let name: ConnectionName = parse(text(matches, "connection"), "CONNECTION")?;
    let to = matches
        .get_one::<String>("to")
        .map(|text| parse::<AppName>(text, "--to"))
        .transpose()?;
    let address = matches
        .get_one::<String>("address")
        .map(|text| parse::<ConnectionAddress>(text, "--address"))
        .transpose()?;
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let app_id = match &to {
            Some(to) => Some(call::app(client, to).await?.id),
            None => None,
        };
        let body = NewConnectionRequest {
            name: name.as_str().to_owned(),
            app_id,
            address: address.map(|address| address.to_string()),
        };
        client
            .post_raw(&path(APP_CONNECTIONS_PATH, &found.id)?, &body)
            .await
    })?;
    Ok(run.done(&raw, || {
        format!("Added connection {name} to app {app}. Deploy {app} again to use it.\n")
    }))
}

/// `rakitra app disconnect`.
pub(crate) fn disconnect(
    run: &mut Run<'_, '_, '_>,
    matches: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "name"), "APP")?;
    let name: ConnectionName = parse(text(matches, "connection"), "CONNECTION")?;
    run.call(&async |client| {
        let found = call::app(client, &app).await?;
        // A connection name is lowercase letters, digits and `-`: nothing
        // to escape.
        let path = path(APP_CONNECTION_PATH, &found.id)?.replacen("{name}", name.as_str(), 1);
        client.delete(&path).await
    })?;
    Ok(run.deleted(&format!("connection {name} of app {app}")))
}

/// `rakitra app connections`.
pub(crate) fn list(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "name"), "APP")?;
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        client
            .get_raw(&path(APP_CONNECTIONS_PATH, &found.id)?)
            .await
    })?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    let network: AppNetworkInfo = decode(&raw)?;
    let mut table = Table::new(&["NAME", "PORT", "TARGET", "CREATED (UTC)"]);
    for connection in network.connections {
        let target = connection
            .app_name
            .or(connection.address)
            .unwrap_or_default();
        table.row([
            connection.name,
            connection.port.to_string(),
            target,
            utc(connection.created_at_unix_ms),
        ]);
    }
    let strict = if network.strict { "on" } else { "off" };
    Ok(format!("strict: {strict}\n{}", table.render()).into_bytes())
}

/// `rakitra app strict`.
pub(crate) fn strict(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "name"), "APP")?;
    let strict = match text(matches, "mode") {
        "on" => true,
        "off" => false,
        other => return Err(usage(format!("`{other}` is not on or off"))),
    };
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        client
            .put_raw(
                &path(APP_STRICT_PATH, &found.id)?,
                &StrictRequest { strict },
            )
            .await
    })?;
    let mode = text(matches, "mode");
    Ok(run.done(&raw, || format!("Strict mode of app {app} is {mode}.\n")))
}
