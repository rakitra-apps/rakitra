//! Forward-only migrations, embedded in the binary.
//!
//! The schema version lives in `PRAGMA user_version`. Each migration runs
//! in one transaction together with the version bump, so a failure leaves
//! the database exactly as it was.

use rusqlite::{Connection, OptionalExtension as _};

use rakitra_core::failpoint;

use crate::DbError;

/// One step of the schema.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Migration {
    /// Its version: 1, 2, 3, … without gaps.
    pub(crate) version: i64,
    /// The SQL, run as one batch.
    pub(crate) sql: &'static str,
}

/// The schema version of a database migrated by this build: the version of
/// the last migration embedded in it (a test keeps the two equal).
pub const SCHEMA_VERSION: u32 = 36;

/// Every migration, in order. A released one never changes.
pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: include_str!("../migrations/0001_initial.sql"),
    },
    Migration {
        version: 2,
        sql: include_str!("../migrations/0002_workload.sql"),
    },
    Migration {
        version: 3,
        sql: include_str!("../migrations/0003_audit_retention.sql"),
    },
    Migration {
        version: 4,
        sql: include_str!("../migrations/0004_env_vars.sql"),
    },
    Migration {
        version: 5,
        sql: include_str!("../migrations/0005_accounts.sql"),
    },
    Migration {
        version: 6,
        sql: include_str!("../migrations/0006_sessions.sql"),
    },
    Migration {
        version: 7,
        sql: include_str!("../migrations/0007_deployments.sql"),
    },
    Migration {
        version: 8,
        sql: include_str!("../migrations/0008_app_cleanups.sql"),
    },
    Migration {
        version: 9,
        sql: include_str!("../migrations/0009_uploads.sql"),
    },
    Migration {
        version: 10,
        sql: include_str!("../migrations/0010_git_sources.sql"),
    },
    Migration {
        version: 11,
        sql: include_str!("../migrations/0011_git_tokens.sql"),
    },
    Migration {
        version: 12,
        sql: include_str!("../migrations/0012_git_webhooks.sql"),
    },
    Migration {
        version: 13,
        sql: include_str!("../migrations/0013_env_total.sql"),
    },
    Migration {
        version: 14,
        sql: include_str!("../migrations/0014_certificates.sql"),
    },
    Migration {
        version: 15,
        sql: include_str!("../migrations/0015_domain_redirects.sql"),
    },
    Migration {
        version: 16,
        sql: include_str!("../migrations/0016_acme.sql"),
    },
    Migration {
        version: 17,
        sql: include_str!("../migrations/0017_acme_orders.sql"),
    },
    Migration {
        version: 18,
        sql: include_str!("../migrations/0018_static_sites.sql"),
    },
    Migration {
        version: 19,
        sql: include_str!("../migrations/0019_release_health.sql"),
    },
    Migration {
        version: 20,
        sql: include_str!("../migrations/0020_panel_domain.sql"),
    },
    Migration {
        version: 21,
        sql: include_str!("../migrations/0021_worker_pki.sql"),
    },
    Migration {
        version: 22,
        sql: include_str!("../migrations/0022_worker_keys.sql"),
    },
    Migration {
        version: 23,
        sql: include_str!("../migrations/0023_dns_providers.sql"),
    },
    Migration {
        version: 24,
        sql: include_str!("../migrations/0024_cleanup_server.sql"),
    },
    Migration {
        version: 25,
        sql: include_str!("../migrations/0025_app_runtime.sql"),
    },
    Migration {
        version: 26,
        sql: include_str!("../migrations/0026_container_deployments.sql"),
    },
    Migration {
        version: 27,
        sql: include_str!("../migrations/0027_built_containers.sql"),
    },
    Migration {
        version: 28,
        sql: include_str!("../migrations/0028_compose_apps.sql"),
    },
    Migration {
        version: 29,
        sql: include_str!("../migrations/0029_app_connections.sql"),
    },
    Migration {
        version: 30,
        sql: include_str!("../migrations/0030_server_items.sql"),
    },
    Migration {
        version: 31,
        sql: include_str!("../migrations/0031_server_container_items.sql"),
    },
    Migration {
        version: 32,
        sql: include_str!("../migrations/0032_roles.sql"),
    },
    Migration {
        version: 33,
        sql: include_str!("../migrations/0033_api_tokens.sql"),
    },
    Migration {
        version: 34,
        sql: include_str!("../migrations/0034_passkeys.sql"),
    },
    Migration {
        version: 35,
        sql: include_str!("../migrations/0035_databases.sql"),
    },
    Migration {
        version: 36,
        sql: include_str!("../migrations/0036_backups.sql"),
    },
];

/// The migrations that rebuild a table other tables point at. SQLite cannot
/// change a column's NOT NULL, so the table is made again, which its
/// documentation does with foreign keys off: dropping the old table would
/// otherwise delete (`ON DELETE CASCADE`) or refuse. The runner switches
/// them off outside the transaction, and checks every key before it commits.
const REBUILDS: &[i64] = &[20, 26, 32];

/// The schema version a database has when every migration in `list` ran.
pub(crate) fn latest(list: &[Migration]) -> i64 {
    list.last().map_or(0, |migration| migration.version)
}

/// Brings `conn` up to the last of `list` and returns the version it was at.
///
/// When a database that already has data is behind, `before_upgrade` runs
/// first with the version found; an error from it stops the upgrade.
pub(crate) fn run(
    conn: &mut Connection,
    list: &[Migration],
    before_upgrade: impl FnOnce(&Connection, i64) -> Result<(), DbError>,
) -> Result<i64, DbError> {
    let found: i64 = failpoint::inject(
        "db.migrate.version",
        conn.pragma_query_value(None, "user_version", |row| row.get(0)),
        || rusqlite::Error::InvalidQuery,
    )?;
    let known = latest(list);
    if found > known {
        return Err(DbError::NewerSchema { found, known });
    }
    if found > 0 && found < known {
        before_upgrade(conn, found)?;
    }
    for migration in list.iter().filter(|migration| migration.version > found) {
        let failed = |source| DbError::Migration {
            version: migration.version,
            source,
        };
        let rebuild = REBUILDS.contains(&migration.version);
        if rebuild {
            conn.pragma_update(None, "foreign_keys", false)
                .map_err(failed)?;
        }
        let applied = apply(conn, migration, rebuild);
        if rebuild {
            // On again whatever happened: the connection goes on being used.
            let on = conn.pragma_update(None, "foreign_keys", true);
            applied.and(on)
        } else {
            applied
        }
        .map_err(failed)?;
    }
    Ok(found)
}

/// Runs `migration` in one transaction with the version bump. A rebuild
/// must leave every foreign key satisfied.
fn apply(
    conn: &mut Connection,
    migration: &Migration,
    rebuild: bool,
) -> Result<(), rusqlite::Error> {
    let tx = failpoint::inject("db.migrate.begin", conn.transaction(), || {
        rusqlite::Error::InvalidQuery
    })?;
    tx.execute_batch(migration.sql)?;
    if rebuild {
        let broken: Option<String> = tx
            .query_row("PRAGMA foreign_key_check", [], |row| row.get(0))
            .optional()?;
        if broken.is_some() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    tx.pragma_update(None, "user_version", migration.version)?;
    failpoint::inject("db.migrate.commit", tx.commit(), || {
        rusqlite::Error::InvalidQuery
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[expect(clippy::unnecessary_wraps, reason = "the shape run() expects")]
    fn none(_: &Connection, _: i64) -> Result<(), DbError> {
        Ok(())
    }

    fn v(version: i64, sql: &'static str) -> Migration {
        Migration { version, sql }
    }

    fn memory() -> Connection {
        Connection::open_in_memory().unwrap()
    }

    fn version(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    fn tables(conn: &Connection) -> Vec<String> {
        let mut statement = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
    fn fnv1a(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    #[test]
    fn released_migrations_never_change() {
        // Changing a released migration fails here. Add a new one instead.
        let released: &[(i64, u64)] = &[(1, 0xf655_70da_8678_2a6a)];

        let actual: Vec<(i64, u64)> = MIGRATIONS
            .iter()
            .map(|m| (m.version, fnv1a(m.sql)))
            .collect();

        assert_eq!(&actual[..released.len()], released);
    }

    #[test]
    fn versions_count_up_from_one_without_gaps() {
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(migration.version, i64::try_from(index).unwrap() + 1);
        }
        assert_eq!(latest(MIGRATIONS), i64::try_from(MIGRATIONS.len()).unwrap());
        assert_eq!(latest(&[]), 0);
    }

    #[test]
    fn schema_version_is_the_last_migration() {
        assert_eq!(i64::from(SCHEMA_VERSION), latest(MIGRATIONS));
    }

    #[test]
    fn a_rebuild_that_leaves_a_key_broken_changes_nothing() {
        let mut conn = memory();
        run(&mut conn, &MIGRATIONS[..19], none).unwrap();
        // A child whose domain is not there, which the old keys let in only
        // with enforcement off.
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.execute_batch(
            "INSERT INTO certificate_attempts VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e11', 1, 5, 'no', 6)",
        )
        .unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();

        let error = run(&mut conn, MIGRATIONS, none).unwrap_err();

        assert!(
            matches!(error, DbError::Migration { version: 20, .. }),
            "{error}"
        );
        assert_eq!(version(&conn), 19);
        assert!(tables(&conn).contains(&"domains".to_owned()));
        let on: i64 = conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .unwrap();
        assert_eq!(on, 1, "keys are enforced again");
    }

    #[test]
    fn rebuilding_deployments_keeps_its_rows_and_its_guards() {
        let mut conn = memory();
        run(&mut conn, &MIGRATIONS[..25], none).unwrap();
        conn.execute_batch(
            "INSERT INTO servers (id, name, role, created_at) VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-000000000001', 'main', 'main', 1); \
             INSERT INTO projects (id, name, created_at) VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-000000000002', 'shop', 1); \
             INSERT INTO environments (id, project_id, name, created_at) VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-000000000003', \
              '0190f3c4-7a1b-7c2d-8e3f-000000000002', 'production', 1); \
             INSERT INTO apps (id, environment_id, server_id, name, created_at) VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-000000000004', \
              '0190f3c4-7a1b-7c2d-8e3f-000000000003', \
              '0190f3c4-7a1b-7c2d-8e3f-000000000001', 'web', 1); \
             INSERT INTO deployments (id, app_id, kind, state, actor, created_at) VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-000000000005', \
              '0190f3c4-7a1b-7c2d-8e3f-000000000004', 'upload', 'queued', 'owner', 5); \
             INSERT INTO receiving_uploads (deployment_id) VALUES \
             ('0190f3c4-7a1b-7c2d-8e3f-000000000005')",
        )
        .unwrap();

        run(&mut conn, MIGRATIONS, none).unwrap();

        let kept: (String, Option<String>) = conn
            .query_row(
                "SELECT d.kind, d.image FROM deployments d \
                 JOIN receiving_uploads r ON r.deployment_id = d.id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(kept, ("upload".to_owned(), None));
        for wrong in ["kind = 'image'", "image = 'a.io/app'"] {
            let changed = conn.execute(&format!("UPDATE deployments SET {wrong}"), []);
            assert!(changed.is_err(), "{wrong}");
        }
        let triggers: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND name IN \
                 ('deployments_queue_at_most_10', 'receiving_uploads_queued', \
                  'receiving_uploads_stay_queued')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(triggers, 3);
    }

    #[test]
    fn fresh_database_gets_every_migration() {
        let mut conn = memory();

        assert_eq!(run(&mut conn, MIGRATIONS, none).unwrap(), 0);

        assert_eq!(version(&conn), latest(MIGRATIONS));
        assert_eq!(
            tables(&conn),
            [
                "acme_accounts",
                "acme_orders",
                "api_tokens",
                "app_cleanups",
                "apps",
                "audit_log",
                "backup_schedules",
                "backup_target",
                "backups",
                "ca",
                "certificate_attempts",
                "certificates",
                "cleanup_ports",
                "compose_releases",
                "connections",
                "credentials",
                "database_apps",
                "databases",
                "deployments",
                "dns_providers",
                "domains",
                "env_vars",
                "environments",
                "git_sources",
                "git_tokens",
                "git_webhooks",
                "grants",
                "image_releases",
                "instances",
                "join_tokens",
                "passkeys",
                "projects",
                "receiving_uploads",
                "release_args",
                "release_health",
                "releases",
                "restores",
                "server_container_items",
                "server_items",
                "servers",
                "sessions",
                "settings",
                "site_releases",
                "sites",
                "sqlite_sequence",
                "users",
                "webhook_deliveries",
                "worker_certificates",
                "worker_keys"
            ]
        );
    }

    #[test]
    fn running_again_changes_nothing() {
        let mut conn = memory();
        run(&mut conn, MIGRATIONS, none).unwrap();

        assert_eq!(
            run(&mut conn, MIGRATIONS, none).unwrap(),
            latest(MIGRATIONS)
        );
        assert_eq!(version(&conn), latest(MIGRATIONS));
    }

    #[test]
    fn data_survives_a_later_migration() {
        let v1 = Migration {
            version: 1,
            sql: "CREATE TABLE t (x TEXT NOT NULL) STRICT; INSERT INTO t VALUES ('old');",
        };
        let v2 = Migration {
            version: 2,
            sql: "ALTER TABLE t ADD COLUMN y INTEGER NOT NULL DEFAULT 7;",
        };
        let mut conn = memory();
        run(&mut conn, &[v1], none).unwrap();

        assert_eq!(run(&mut conn, &[v1, v2], none).unwrap(), 1);

        let row: (String, i64) = conn
            .query_row("SELECT x, y FROM t", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(row, ("old".to_owned(), 7));
        assert_eq!(version(&conn), 2);
    }

    #[test]
    fn a_failing_migration_is_rolled_back_whole() {
        let v1 = Migration {
            version: 1,
            sql: "CREATE TABLE kept (x);",
        };
        let broken = Migration {
            version: 2,
            sql: "CREATE TABLE half (x); INSERT INTO nowhere VALUES (1);",
        };
        let mut conn = memory();

        let error = run(&mut conn, &[v1, broken], none).unwrap_err();

        assert!(
            matches!(error, DbError::Migration { version: 2, .. }),
            "{error:?}"
        );
        assert_eq!(version(&conn), 1);
        assert_eq!(tables(&conn), ["kept"]);
    }

    #[test]
    fn a_database_from_a_newer_build_is_refused() {
        let mut conn = memory();
        conn.pragma_update(None, "user_version", 99).unwrap();

        let error = run(&mut conn, MIGRATIONS, none).unwrap_err();

        assert!(
            matches!(error, DbError::NewerSchema { found: 99, known } if known == latest(MIGRATIONS))
        );
        assert_eq!(
            error.to_string(),
            format!(
                "database schema version 99 is newer than the {} this build knows",
                latest(MIGRATIONS)
            )
        );
        assert_eq!(tables(&conn), Vec::<String>::new());
    }

    #[test]
    fn only_a_database_with_data_behind_is_announced() {
        let list = [v(1, "CREATE TABLE a (x);"), v(2, "CREATE TABLE b (x);")];
        let mut seen = Vec::new();
        let mut conn = memory();

        run(&mut conn, &list[..1], |_, found| {
            seen.push(found);
            Ok(())
        })
        .unwrap();
        run(&mut conn, &list, |_, found| {
            seen.push(found);
            Ok(())
        })
        .unwrap();
        run(&mut conn, &list, |_, found| {
            seen.push(found);
            Ok(())
        })
        .unwrap();

        assert_eq!(seen, [1]);
    }

    #[test]
    fn a_failing_announcement_stops_the_upgrade() {
        let list = [v(1, "CREATE TABLE a (x);"), v(2, "CREATE TABLE b (x);")];
        let mut conn = memory();
        run(&mut conn, &list[..1], none).unwrap();

        let error = run(&mut conn, &list, |_, _| Err(DbError::WriterStopped)).unwrap_err();

        assert!(matches!(error, DbError::WriterStopped), "{error:?}");
        assert_eq!(version(&conn), 1);
        assert_eq!(tables(&conn), ["a"]);
    }
}
