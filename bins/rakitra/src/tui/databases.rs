//! Managed databases and backups: what the pages show and the changes
//! their keys ask for. Creating, attaching and schedules are for
//! `rakitra db`, `rakitra backup` and the web panel.

use rakitra_api::{
    BACKUPS_PATH, BackupInfo, BackupScheduleInfo, DATABASE_BACKUPS_PATH, DATABASE_PATH,
    DATABASE_RESTORE_PATH, DatabaseInfo, RestoreInfo, RestoreRequest,
};

use super::act::{Action, Verb};
use super::screen::{Content, DatabaseRef, Item, Row, Tone};
use crate::call::path;
use crate::table::{bytes, utc};

/// A database that is neither ready nor being worked on did not start.
const fn readiness(database: &DatabaseInfo) -> (&'static str, Tone) {
    if database.busy {
        ("working", Tone::Info)
    } else if database.ready {
        ("ready", Tone::Good)
    } else {
        ("failed", Tone::Bad)
    }
}

/// How the state of a backup or a restore reads.
fn tone(state: &str) -> Tone {
    match state {
        "stored" | "done" => Tone::Good,
        "running" => Tone::Info,
        _ => Tone::Bad,
    }
}

pub(super) fn databases(found: &[DatabaseInfo]) -> Content {
    let rows = found
        .iter()
        .map(|database| {
            let (word, state) = readiness(database);
            Row {
                cells: vec![
                    (database.name.clone(), Tone::Plain),
                    (database.engine.clone(), Tone::Muted),
                    (database.runtime.clone(), Tone::Muted),
                    (word.to_owned(), state),
                    (database.apps.len().to_string(), Tone::Muted),
                ],
                item: Item::Database(DatabaseRef {
                    id: database.id.clone(),
                    name: database.name.clone(),
                }),
            }
        })
        .collect();
    Content {
        lines: vec![(
            "Create and attach with `rakitra db` or the web panel.".to_owned(),
            Tone::Muted,
        )],
        header: &["NAME", "ENGINE", "RUNTIME", "STATE", "APPS"],
        rows,
    }
}

/// Backups, under the schedule and the last restore of what is shown.
pub(super) fn backups(
    found: &[BackupInfo],
    schedule: Option<BackupScheduleInfo>,
    restore: Option<&RestoreInfo>,
) -> Content {
    let schedule = schedule.map_or_else(
        || "No schedule.".to_owned(),
        |schedule| {
            format!(
                "Every {} hours, keeping {}.",
                schedule.interval_hours, schedule.keep
            )
        },
    );
    let mut lines = vec![(schedule, Tone::Muted)];
    if let Some(restore) = restore {
        let why = restore.error.as_deref().unwrap_or_default();
        lines.push((
            format!(
                "Last restore, {}: {} {why}",
                utc(restore.started_at_unix_ms),
                restore.state
            ),
            tone(&restore.state),
        ));
    }
    let rows = found
        .iter()
        .map(|backup| Row {
            cells: vec![
                (utc(backup.created_at_unix_ms), Tone::Plain),
                (backup.name.clone(), Tone::Muted),
                (backup.state.clone(), tone(&backup.state)),
                (
                    backup.size_bytes.map_or_else(|| "-".to_owned(), bytes),
                    Tone::Muted,
                ),
                (backup.error.clone().unwrap_or_default(), Tone::Bad),
            ],
            item: Item::Backup {
                id: backup.id.clone(),
                stored: backup.state == "stored",
            },
        })
        .collect();
    Content {
        lines,
        header: &["STARTED", "NAME", "STATE", "SIZE", "ERROR"],
        rows,
    }
}

pub(super) fn remove(database: &DatabaseRef) -> Result<(String, Action), String> {
    let name = &database.name;
    let path = path(DATABASE_PATH, &database.id).map_err(|error| error.to_string())?;
    Ok((
        format!("Delete the database {name} and everything in it?"),
        Action::new(Verb::Delete, path, format!("Deleting {name}.")),
    ))
}

/// A backup now, of `database` or else of Rakitra's own.
pub(super) fn back_up(database: Option<&DatabaseRef>) -> Result<Action, String> {
    let (path, name) = match database {
        Some(database) => (
            path(DATABASE_BACKUPS_PATH, &database.id).map_err(|error| error.to_string())?,
            database.name.as_str(),
        ),
        None => (BACKUPS_PATH.to_owned(), "Rakitra's database"),
    };
    Ok(Action::new(
        Verb::PostEmpty,
        path,
        format!("Backing up {name}."),
    ))
}

pub(super) fn restore(database: &DatabaseRef, backup: &str) -> Result<(String, Action), String> {
    let name = &database.name;
    let path = path(DATABASE_RESTORE_PATH, &database.id).map_err(|error| error.to_string())?;
    let body = RestoreRequest {
        backup_id: backup.to_owned(),
    };
    let action = Action::post(path, &body, format!("Restoring {name}."))
        .map_err(|error| error.to_string())?;
    Ok((
        format!("Replace everything in {name} with this backup?"),
        action,
    ))
}
