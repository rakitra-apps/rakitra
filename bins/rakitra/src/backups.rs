//! `rakitra backup`: where backups go, the backups and their schedules
//! ([ADR 0063]). The storage's secret key is asked without echo at a
//! terminal, else read from stdin, and is never shown.
//!
//! [ADR 0063]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0063-backups.md

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_api::{
    BACKUP_SCHEDULE_PATH, BACKUP_STORAGE_PATH, BACKUPS_PATH, BackupInfo, BackupScheduleInfo,
    BackupStorage, Backups, DATABASE_BACKUP_SCHEDULE_PATH, DATABASE_BACKUPS_PATH,
    DATABASE_RESTORE_PATH, DatabaseBackups, OwnBackupSchedule, RestoreInfo, RestoreRequest, Secret,
    SetBackupStorageRequest,
};
use rakitra_core::DatabaseName;
use secrecy::ExposeSecret as _;

use crate::call::{self, parse, path};
use crate::databases::database;
use crate::table::{Table, bytes, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, sanitize};

/// The subcommand `backup`.
pub(crate) fn command() -> Command {
    let name = || Arg::new("database").value_name("DATABASE").required(true);
    let name_or_own = || {
        Arg::new("database")
            .value_name("DATABASE")
            .required_unless_present("rakitra")
    };
    let own = || {
        Arg::new("rakitra")
            .long("rakitra")
            .action(ArgAction::SetTrue)
            .conflicts_with("database")
            .help("Rakitra's own database (owner only)")
    };
    let yes = || {
        Arg::new("yes")
            .long("yes")
            .action(ArgAction::SetTrue)
            .help("Do not ask")
    };
    let required = |long: &'static str| Arg::new(long).long(long).required(true);
    Command::new("backup")
        .about("Backups of managed databases in S3 compatible storage")
        .subcommand_required(true)
        .subcommand(
            Command::new("storage")
                .about("The storage backups go to (owner only)")
                .subcommand_required(true)
                .subcommand(Command::new("show").about("Show the storage"))
                .subcommand(
                    Command::new("set")
                        .about("Set the storage; the secret key is asked, or read from stdin")
                        .arg(
                            required("endpoint")
                                .value_name("URL")
                                .help("https://host[:port]"),
                        )
                        .arg(required("region"))
                        .arg(required("bucket"))
                        .arg(required("access-key-id").value_name("ID"))
                        .arg(
                            Arg::new("prefix")
                                .long("prefix")
                                .default_value("")
                                .help("What object names start with"),
                        ),
                )
                .subcommand(
                    Command::new("remove")
                        .about("Forget the storage; what is in it stays")
                        .arg(yes()),
                ),
        )
        .subcommand(
            Command::new("list")
                .about("List the backups of a database, or every backup (owner only)")
                .arg(Arg::new("database").value_name("DATABASE")),
        )
        .subcommand(
            Command::new("run")
                .about("Back a database up now")
                .arg(name_or_own())
                .arg(own()),
        )
        .subcommand(
            Command::new("restore")
                .about("Replace what a database holds with a backup")
                .arg(name())
                .arg(Arg::new("backup").value_name("BACKUP_ID").required(true))
                .arg(yes()),
        )
        .subcommand(
            Command::new("schedule")
                .about("Back a database up on a schedule")
                .arg(name_or_own())
                .arg(own())
                .arg(
                    required("every")
                        .value_name("HOURS")
                        .value_parser(value_parser!(u32).range(1..=720)),
                )
                .arg(
                    required("keep")
                        .value_name("COUNT")
                        .value_parser(value_parser!(u32).range(1..=365))
                        .help("How many backups stay; older ones are deleted"),
                ),
        )
        .subcommand(
            Command::new("unschedule")
                .about("Stop the scheduled backups of a database")
                .arg(name_or_own())
                .arg(own()),
        )
}

/// `rakitra backup ...`.
pub(crate) fn backup(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let mut run = Run::new(context, options, io)?;
    match action {
        "storage" => storage(&mut run, sub),
        "run" | "schedule" | "unschedule" if sub.get_flag("rakitra") => {
            own_backup(&mut run, action, sub)
        }
        "run" => {
            let name = database_name(sub)?;
            let raw = run.call(&async |client| {
                let found = database(client, &name).await?;
                client
                    .post_empty_raw(&path(DATABASE_BACKUPS_PATH, &found.id)?)
                    .await
            })?;
            if options.json {
                return Ok(crate::json_line(&raw));
            }
            let started: BackupInfo = decode(&raw)?;
            Ok(format!(
                "Backing up {name} as {}. `rakitra backup list {name}` shows how it went.\n",
                sanitize(&started.id)
            )
            .into_bytes())
        }
        "restore" => restore(&mut run, sub),
        "schedule" => {
            let name = database_name(sub)?;
            let body = schedule_of(sub);
            run.call(&async |client| {
                let found = database(client, &name).await?;
                client
                    .put(&path(DATABASE_BACKUP_SCHEDULE_PATH, &found.id)?, &body)
                    .await
            })?;
            Ok(done(
                options,
                format!(
                    "Backing up {name} every {} hours, keeping {}.\n",
                    body.interval_hours, body.keep
                ),
            ))
        }
        "unschedule" => {
            let name = database_name(sub)?;
            run.call(&async |client| {
                let found = database(client, &name).await?;
                client
                    .delete(&path(DATABASE_BACKUP_SCHEDULE_PATH, &found.id)?)
                    .await
            })?;
            Ok(done(
                options,
                format!("Stopped the scheduled backups of {name}.\n"),
            ))
        }
        _ => list(&mut run, sub),
    }
}

/// `run`, `schedule` and `unschedule` with `--rakitra`.
fn own_backup(
    run: &mut Run<'_, '_, '_>,
    action: &str,
    sub: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let options = run.options;
    match action {
        "run" => {
            let raw = run.call(&async |client| client.post_empty_raw(BACKUPS_PATH).await)?;
            if options.json {
                return Ok(crate::json_line(&raw));
            }
            let started: BackupInfo = decode(&raw)?;
            Ok(format!(
                "Backing up Rakitra's database as {}. `rakitra backup list` shows how it went.\n",
                sanitize(&started.id)
            )
            .into_bytes())
        }
        "schedule" => {
            let body = schedule_of(sub);
            run.call(&async |client| client.put(BACKUP_SCHEDULE_PATH, &body).await)?;
            Ok(done(
                options,
                format!(
                    "Backing up Rakitra's database every {} hours, keeping {}.\n",
                    body.interval_hours, body.keep
                ),
            ))
        }
        _ => {
            run.call(&async |client| client.delete(BACKUP_SCHEDULE_PATH).await)?;
            Ok(done(
                options,
                "Stopped the scheduled backups of Rakitra's database.\n".to_owned(),
            ))
        }
    }
}

fn schedule_of(sub: &ArgMatches) -> BackupScheduleInfo {
    let number = |id: &str| sub.get_one::<u32>(id).copied().unwrap_or_default();
    BackupScheduleInfo {
        interval_hours: number("every"),
        keep: number("keep"),
    }
}

fn storage(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("show", matches));
    let options = run.options;
    match action {
        "set" => {
            let secret = run
                .input()
                .secret("Secret access key: ", "the secret access key")?;
            let body = SetBackupStorageRequest {
                endpoint: text(sub, "endpoint").to_owned(),
                region: text(sub, "region").to_owned(),
                bucket: text(sub, "bucket").to_owned(),
                prefix: text(sub, "prefix").to_owned(),
                access_key_id: text(sub, "access-key-id").to_owned(),
                secret_access_key: Secret::new(secret.expose_secret().to_owned()),
            };
            run.call(&async |client| client.put(BACKUP_STORAGE_PATH, &body).await)?;
            Ok(done(
                options,
                "Set the backup storage. `rakitra backup run` checks that it works.\n".to_owned(),
            ))
        }
        "remove" => {
            call::confirm(
                &mut run.input(),
                sub.get_flag("yes"),
                "Forget the backup storage? Scheduled backups wait until one is set.",
            )?;
            run.call(&async |client| client.delete(BACKUP_STORAGE_PATH).await)?;
            Ok(done(options, "Removed the backup storage.\n".to_owned()))
        }
        _ => {
            let raw = run.call(&async |client| client.get_raw(BACKUP_STORAGE_PATH).await)?;
            if options.json {
                return Ok(crate::json_line(&raw));
            }
            let found: BackupStorage = decode(&raw)?;
            let Some(storage) = found.storage else {
                return Ok(b"No backup storage is set.\n".to_vec());
            };
            let mut table = Table::new(&["FIELD", "VALUE"]);
            table.row(["endpoint".to_owned(), sanitize(&storage.endpoint)]);
            table.row(["region".to_owned(), sanitize(&storage.region)]);
            table.row(["bucket".to_owned(), sanitize(&storage.bucket)]);
            table.row(["prefix".to_owned(), sanitize(&storage.prefix)]);
            table.row(["access key id".to_owned(), sanitize(&storage.access_key_id)]);
            Ok(table.render().into_bytes())
        }
    }
}

fn list(run: &mut Run<'_, '_, '_>, sub: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let Some(name) = sub.get_one::<String>("database") else {
        let raw = run.call(&async |client| client.get_raw(BACKUPS_PATH).await)?;
        let mut out = run.list(&raw, |found: Backups| table(found.backups))?;
        if !run.options.json {
            let own: OwnBackupSchedule =
                run.call(&async |client| client.get(BACKUP_SCHEDULE_PATH).await)?;
            out.extend(own_line(own.schedule).into_bytes());
        }
        return Ok(out);
    };
    let name: DatabaseName = parse(name, "DATABASE")?;
    let raw = run.call(&async |client| {
        let found = database(client, &name).await?;
        client
            .get_raw(&path(DATABASE_BACKUPS_PATH, &found.id)?)
            .await
    })?;
    let mut out = run.list(&raw, |found: DatabaseBackups| table(found.backups))?;
    if !run.options.json {
        let found: DatabaseBackups = decode(&raw)?;
        if let Some(restore) = found.restore {
            out.extend(restore_line(&restore).into_bytes());
        }
    }
    Ok(out)
}

fn restore(run: &mut Run<'_, '_, '_>, sub: &ArgMatches) -> Result<Vec<u8>, Failure> {
    let name = database_name(sub)?;
    let body = RestoreRequest {
        backup_id: text(sub, "backup").to_owned(),
    };
    call::confirm(
        &mut run.input(),
        sub.get_flag("yes"),
        &format!("Replace everything in {name} with the backup? What it holds now is lost."),
    )?;
    let raw = run.call(&async |client| {
        let found = database(client, &name).await?;
        client
            .post_raw(&path(DATABASE_RESTORE_PATH, &found.id)?, &body)
            .await
    })?;
    if run.options.json {
        return Ok(crate::json_line(&raw));
    }
    Ok(format!("Restoring {name}. `rakitra backup list {name}` shows how it went.\n").into_bytes())
}

/// The schedule of Rakitra's own database, under the list of every backup.
fn own_line(schedule: Option<BackupScheduleInfo>) -> String {
    schedule.map_or_else(
        || "Rakitra's own database has no backup schedule.\n".to_owned(),
        |schedule| {
            format!(
                "Rakitra's own database is backed up every {} hours, keeping {}.\n",
                schedule.interval_hours, schedule.keep
            )
        },
    )
}

/// How the last restore went, under the list of backups.
fn restore_line(restore: &RestoreInfo) -> String {
    let why = restore
        .error
        .as_deref()
        .map(|error| format!(": {}", sanitize(error)))
        .unwrap_or_default();
    format!(
        "Last restore: {} from {}, started {}{why}\n",
        sanitize(&restore.state),
        sanitize(&restore.backup_id),
        utc(restore.started_at_unix_ms),
    )
}

fn table(backups: Vec<BackupInfo>) -> Table {
    let mut table = Table::new(&["ID", "DATABASE", "STARTED (UTC)", "STATUS", "SIZE", "ERROR"]);
    for backup in backups {
        table.row([
            sanitize(&backup.id),
            sanitize(&backup.name),
            utc(backup.created_at_unix_ms),
            sanitize(&backup.state),
            backup.size_bytes.map_or_else(|| "-".to_owned(), bytes),
            backup.error.as_deref().map(sanitize).unwrap_or_default(),
        ]);
    }
    table
}

fn database_name(sub: &ArgMatches) -> Result<DatabaseName, Failure> {
    parse(text(sub, "database"), "DATABASE")
}

/// What a change that answers nothing prints.
fn done(options: &Options, said: String) -> Vec<u8> {
    if options.json {
        Vec::new()
    } else {
        said.into_bytes()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_of_one_database_or_of_rakitras_own() {
        let takes = |line: &str| {
            command()
                .try_get_matches_from(line.split_whitespace())
                .is_ok()
        };

        assert!(takes("backup run shop"));
        assert!(takes("backup run --rakitra"));
        assert!(takes("backup schedule --rakitra --every 24 --keep 7"));
        assert!(takes("backup unschedule --rakitra"));
        assert!(!takes("backup run"));
        assert!(!takes("backup run shop --rakitra"));
        assert!(!takes("backup schedule --every 24 --keep 7"));
        assert!(!takes("backup unschedule"));
    }
}
