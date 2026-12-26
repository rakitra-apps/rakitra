# 0007 · `audit_log` retention and backup before migration

- **Status**: Accepted
- **Date**: 2026-12-10
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-10
- **Amendment**: approved by the owner, 2026-12-10, after step 1.3a was built (PR #31). See [Amendment 2026-12-10](#amendment-2026-12-10).

## Context

`audit_log` is currently strictly *append only*: triggers from migration `0001` reject every `UPDATE` and `DELETE` ([08-data](../08-data.md)). Without retention the table grows without limit on a 1 vCPU / 512 MB VPS with a small disk. One entry is about 200 to 800 bytes. A busy installation with 1,000 entries a day adds about 100 to 300 MB a year.

Backups taken before a migration (`<data>/rakitra-v<old version>-<unix ms>.db`) were also never deleted. Every upgrade that brings a migration adds a full copy of the database.

Constraints:
- The audit log is evidence. Retention may not become a way to cover tracks. The threats are a stolen owner session through the panel, a bug, or a wrong query. A root process that can change the database file directly is outside this protection (as already noted in 08-data).
- A deletion must be recorded in the log itself ([roadmap 1.3](../roadmap/fase-1.md#m1--domain-data-and-crypto)).
- There is only one writer. A large deletion may not hold up other writes for too long.
- No new dependency.

## Options considered

**Who enforces the deletion rules**

1. **Rust code only.** The `0001` triggers are removed and `rakitra-db` deletes entries past the age limit. Simple, but a bug or wrong query could delete anything, including yesterday's entries.
2. **New triggers that only allow specific deletions, plus Rust code for the policy.** The database itself refuses a deletion that breaks the basic rules, whatever query it comes from. Cons: the basic rules can only change through a new migration.
3. **An archive table or file rotation** (old entries moved to another file). Adds a new storage format and still needs a deletion policy for the archive. Too large for this problem.

**Where the age limit is set**

1. **A setting in the database** (`settings`), changeable through the API. A thief of an owner session could shorten retention and wait for the next purge.
2. **A `rakitrad` argument** in the root owned systemd or OpenRC unit, like `--data-dir`. Only someone with root access to the server can change it.

## Decision

New triggers (option 2) and a `rakitrad` argument (option 2).

### Basic rules in the database (migration `0003`)

The `audit_log_no_delete` trigger is replaced. An `audit_log` row may only be deleted if **both** conditions hold:

- **It is at least 90 days old** by the database clock: `OLD.at <= unixepoch('subsec') * 1000 - 90 days`. The 90 day limit is a hard floor. Changing it needs a new migration.
- **It is the oldest remaining row**: `OLD.seq = (SELECT min(seq) FROM audit_log)`. History can only be cut from the start, never holed in the middle. An incriminating entry cannot be deleted on its own while its neighbours stay.

A new trigger `audit_log_no_replace` rejects an `INSERT` whose `seq` or `id` already exists. Without it, `INSERT OR REPLACE` on an old entry could delete that entry and insert a forged version with the same number. The `audit_log_no_update` trigger stays as it is.

All of this was tried on SQLite 3.54 with `trusted_schema=OFF`. `unixepoch()` may be used in a trigger, and `min(seq)` uses the primary key so it is cheap. Migration tests lock in the behaviour.

### Policy in `rakitrad`

- Argument `--audit-retention-days <N>`, with N between 90 and 3650. Default **365**. A value outside the range is rejected at start with a message that names the range.
- `Database::purge_audit(retention)` in `rakitra-db` deletes the oldest entries older than the limit. Deletion stops at the first entry that is still too young, so it never creates a hole even if the clock once went backwards.
- Each batch holds at most 5,000 entries and runs in one transaction together with a new `audit.purge` entry:
  - actor `rakitrad`, source `retention`;
  - a target such as `1234 events, seq 1-1234`. The target only holds the count and number range, never the content of deleted entries.
- The `audit.purge` entry is the newest entry, so it is not deleted with them. If writing the audit entry fails, the deletion is rolled back.
- The next batch is a separate writer job, so other writes can get in between. If nothing needs deleting, no entry is written.
- `rakitrad` runs retention at start and then every 24 hours. A failure is recorded in the `rakitrad` log and does not stop the daemon. Data that was not deleted stays safe.

### Backups before migration

- After a migration **succeeds**, `rakitra-db` keeps the **3** most recent pre migration backups and deletes older ones. If a migration fails, nothing is deleted, because the backup is needed for recovery.
- Only files in the data directory are counted and deleted that:
  - are named exactly `rakitra-v<number>-<number>.db`;
  - are regular files owned by the process user, checked with `lstat` so a symlink is never followed.

  Other files are never touched.
- "Most recent" is taken from the millisecond number in the file name, not from the mtime, which other tools can change.
- Deletion runs while `rakitra.lock` is held. A failure to delete does not stop the database from opening. The failure is returned to `rakitrad` to be logged as a warning, without database content.

### What is and is not guaranteed

- **Guaranteed:** no entry younger than 90 days is lost through SQL. There is no hole in the middle of the history. Old entries cannot be overwritten. Every deletion leaves an `audit.purge` entry in the same transaction.
- **Depends on the system clock:** if the server clock jumps far ahead, entries can be considered old sooner. A clock going backwards only delays deletion. Servers are advised to use NTP (installation note in M6).
- **Copies remain:** deleted entries still exist in pre migration backups until those are rotated, and in the WAL file until a checkpoint. In the main file, `secure_delete=ON` overwrites deleted pages.
- **Out of reach:** processes with direct access to the database file, or root changing the `rakitrad` arguments. Exporting the audit log elsewhere is discussed together with S3 backups in Phase 2.

## Consequences

- Migration `0003` adds and replaces triggers. There are no new columns yet. Migration tests prove that:
  - deleting a young entry is refused;
  - deleting from the middle is refused;
  - `INSERT OR REPLACE` is refused;
  - cutting from the start is accepted.
- Step 1.3 is split into two pull requests:
  - **1.3a** in `rakitra-db`: migration `0003`, `purge_audit` and rotation of pre migration backups.
  - **1.3b** in `rakitrad`: the `--audit-retention-days` argument, the 24 hour schedule and warning logs.
- Updated documents:
  - [08-data](../08-data.md): the audit_log, migration and backup sections;
  - [04-security](../04-security.md): the audit log guarantees;
  - the Phase 1 roadmap;
  - CHANGELOG, because retention changes user visible behaviour.
- Changing the 90 day floor or the cut from the start rule later needs a new ADR and a new migration.

## Amendment 2026-12-10

Building and reviewing step 1.3a (PR #31) showed a few things that did not match the details above. The owner approved these changes. This section overrides the text above where they differ.

1. **Limit of the recording guarantee.** The database enforces three rules:
   - the 90 day floor;
   - cutting from the start;
   - no `UPDATE` or `REPLACE`.

   The `audit.purge` entry is written by `Database::purge_audit` in the same transaction, but the database does **not** enforce it. So the recording point under "Guaranteed" only applies to deletion through retention. Another `DELETE` that satisfies both trigger rules, for example because of a bug, leaves no trace. Mitigation: no other code deletes from `audit_log`, all SQL is constants in `sql.rs`, and every new `DELETE` is visible in review. Enforcing recording in the database would need a new column or table, and is only considered through a new ADR if needed.
2. **Clock used by purge.** Entry age is measured with the same SQLite clock expression as the trigger (`CAST(unixepoch('subsec') * 1000 AS INTEGER)`), not with the Rust clock. That way rounding or a difference between clock reads cannot make the trigger refuse a batch.
3. **Limit per call.** One `purge_audit` call runs at most 1,000 batches (5 million entries). The rest waits for the next schedule, so a call always finishes.
4. **The newest backup is always kept.** Of the 3 pre migration backups kept, one is the backup made by the migration just run. The other two are the most recent. An old backup dated in the future, because the clock was once too far ahead, cannot push out the new one.
5. **Entries from the future.** One entry written while the clock was too far ahead holds back all deletion behind it. Step 1.3b logs a warning for this case.
