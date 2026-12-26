# 0015 · The env file at deploy time and app logs

- **Status**: Accepted
- **Date**: 2026-12-15
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-13 (step 3.7: total env vars at most 1 MiB per app and applied at the next deploy, including rollback; logs read through the helper request `read_logs { app, cursor, max }`, which only calls `journalctl` for that app's units with limits; follow through SSE with `rakitrad` asking the helper about once a second using a cursor; `rakitrad` never joins the `systemd-journal` group). Other details chosen by the maintainers with the safest default.
- **Updates**: [ADR 0010](0010-native-runtime-systemd.md) (env file content, new helper request), [ADR 0002](0002-ipc-wire-format.md) (IPC protocol version 4), [08-data](../08-data.md#env-vars-migrations-0004-and-0013)

## Context

Up to step 3.6, an app's env vars are stored sealed ([ADR 0008](0008-secret-encryption.md)) and the app unit already has `EnvironmentFile=/etc/rakitra/env/<app>.env` ([ADR 0010](0010-native-runtime-systemd.md)). But `rakitrad` only installs an empty env file, and app logs cannot be read from the API.

Constraints:

- `rakitrad` runs without root and may not read the system journal: the journal holds logs of all services and all apps.
- A helper IPC frame is at most 64 KiB ([ADR 0010](0010-native-runtime-systemd.md)).
- systemd reads an env file as root and parses it with its own quoting rules. Env var values may contain newlines, quotes and `$` ([ADR 0008](0008-secret-encryption.md)), so writing must be exact, or part of a value is lost without a message.
- The helper refuses an env file larger than 2 MiB (`MAX_ENV_FILE_LEN`).
- No new dependency.

## Options considered

### A. When env vars take effect

1. **At the next deploy**, including rollback. Changing env vars does not touch running instances.
2. **Immediately**, by restarting instances. A restart without blue green means downtime, and changing several variables causes several restarts.

### B. Total env var limit

1. **Counted like a process environment**: each variable counts `name length + value length + 2` (`=` and the closing NUL), with a total of at most 1 MiB per app. The env file written from them is never more than twice the total, so it always fits in 2 MiB.
2. **Only the sum of values.** Names and escapes could push the env file over 2 MiB, and the deploy would fail in the helper.

### C. Who reads the journal

1. **The helper**, with a `read_logs` request that can only name an app. The helper is already root, and its choice of units is derived from the app name, not from input.
2. **`rakitrad` in the `systemd-journal` group.** A compromised `rakitrad` could read the logs of all services.

### D. Follow

1. **SSE, with `rakitrad` asking the helper about once a second** using the last cursor. One helper request per second per stream, and the number of streams is limited.
2. **The helper keeps `journalctl --follow`** and streams lines. One IPC connection stays open during the stream, and the IPC protocol has to move away from one request one answer.

## Decision

A1, B1, C1, D1.

### Env file

- The B1 total is enforced twice: in the transaction that writes env vars (`409 env_too_large`, computed from the sealed value length minus 45 bytes of header, nonce and tag, without opening the value) and by triggers of migration `0013` on `INSERT` and `UPDATE` of `env_vars`. Variables stored before the migration are not changed.
- When a deploy or rollback reaches the start stage, `rakitrad` opens all env vars of the app and writes the env file. Each variable becomes one line `NAME="value"`, sorted by name. Inside double quotes, `\`, `"`, `` ` `` and `$` get a backslash; other characters, including newlines, are written as they are. This rule matches the systemd env file parser since version 238, so values reach the app unchanged. An app without env vars still gets an empty env file.
- The env file content is assembled in a buffer that is wiped (zeroized) after use. The staging file is written to a temporary `0600` file and renamed, so the helper never reads a half written file. After the helper installs it, the staging file is removed: the only plaintext copy is in `/etc/rakitra/env/<app>.env`, owned by root. A leftover staging file (after a crash, or because removal failed and was logged) is removed when `rakitrad` starts.
- An env var that cannot be opened (missing key, damaged value), or an app whose env vars still exceed 1 MiB from before migration `0013`, fails the deploy with `start_failed`, before the new unit is written. The total is checked before a single value is opened, so `rakitrad` never opens up to 16 MiB of values. Running instances are not touched.

### Helper request `read_logs`

`read_logs { app, after, max }`, IPC protocol version 4:

- `after` is the journal cursor from the previous answer, or empty for the last lines. The cursor type `LogCursor` is 1 to 256 characters of `A-Z`, `a-z`, `0-9`, `;` and `=`. Its internal layout (`s=…;i=…;b=…`) belongs to journald and is not inspected: a broken cursor is refused by `journalctl` and answered `command_failed`. Cursors from clients in 3.7c are treated by the same rule. `max` is 1 to 200.
- The helper looks up user `rk-<app>` in `/etc/passwd` line by line and stops at that user's line. If the user does not exist, the app never had an instance, and the answer is empty with cursor `after`. A user with the same name not created by Rakitra is refused with `not_rakitra`. Then the helper runs `/usr/bin/journalctl --no-pager --quiet --all --output=json --output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT --lines=<max> [--after-cursor=<after>] -- _UID=<uid> RAKITRA_APP=<app>`, with `env_clear`, empty stdin and a 10 second timeout. Instance units carry `LogExtraFields=RAKITRA_APP=<app>` ([ADR 0010](0010-native-runtime-systemd.md#amendment-37b)), so the two fields together only match the app's instance entries: build and fetch entries of the same user are not counted by `--lines`. The match is on `_UID`, not `--unit=rakitra-<app>--*.service`: a `--unit` pattern that matches no unit in the journal yet makes `journalctl` fail (systemd 259: "Failed to add filter for units"), and that pattern also picks up systemd's own messages about the unit, which would count toward `--lines` and then be discarded. `--all` is needed because without it `journalctl` writes fields over 4096 bytes as `null`, so long messages would be lost rather than truncated.
- The helper reads stdout line by line and only holds one line, at most 64 KiB (enough for the longest line journald accepts from program output, 48 KiB, as plain text). A longer line is never held whole: its pieces are passed on one by one only to find the cursor. One read uses about 250 KiB (line, read buffer, the message being parsed, answer entries and the answer frame). At most 2 reads run at the same time; a third is refused with `in_use` and `rakitrad` tries again in the next round. So log reading uses at most about 0.5 MB of the 3 MB budget and never exhausts the 8 helper connection slots that deploys also use.
- Each JSON line is checked again: only entries whose `_SYSTEMD_UNIT` is exactly `rakitra-<app>--<port>.service` are returned. `_UID` and `_SYSTEMD_UNIT` are filled by journald and cannot be written by the app. `RAKITRA_APP` can be written by the app itself through the native journal socket, but such an entry still has to pass `_UID` and `_SYSTEMD_UNIT`. This check also filters entries of an old user that once had the same uid.
- Entries without `MESSAGE`, from another unit, or with an unreadable time are not returned, but the cursor still moves past them. Lines that are not JSON or lack a valid cursor are skipped.
- Lines over 64 KiB are not returned, but the cursor moves past them. The order of fields in `journalctl` JSON is not fixed (systemd 259 can write `MESSAGE` before `__CURSOR`), so the cursor is searched in the whole line as its pieces pass: the text `"__CURSOR":"` only appears at the start of that field, because inside a JSON string every `"` is escaped, so message content cannot forge it. Without this, one giant entry (for example through the native journal socket) would make every round start before the same entry and the app's logs would stop forever. The total output limit stays at 4 MiB per read. Output cut at that limit is answered successfully with the entries already read, and a cut entry is skipped if its cursor has already passed. If its cursor lies beyond the cut, the next round starts before that entry again, and the app's logs are held up. Only the app itself can write an entry over 4 MiB, and only its own logs are held up. A larger limit would not help: each round would read that entry again, and if the 10 seconds ran out first, entries already read would be lost too.
- The `journalctl` JSON must be compact, without spaces around `:`, as systemd 259 writes it (checked locally). An older systemd writing `"__CURSOR" : "…"` would make every line skipped because no cursor is found, giving empty logs rather than a leak. Versions on all targets are checked in M6.
- Answer: `logs { entries, cursor }`. Each entry holds the time (Unix microseconds), instance port, syslog priority if present (0 to 7; other values are dropped without dropping the entry) and the message. A message that is not UTF-8 (the journal sends it as a byte array) is converted with U+FFFD replacements, then cut at 4 KiB. Entries stop being added before the answer passes 48 KiB, so it fits in a 64 KiB frame. `cursor` is the cursor of the last entry read, including filtered entries, or `after` if there is no new entry. When the 48 KiB limit is reached, the cursor stops at the last entry in the answer, so the next round starts at the first entry left behind.

### Log API

- `GET /v1/apps/{id}/logs?lines=<n>&after=<cursor>`: JSON `{ entries, cursor }`. `lines` 1 to 200, default 100.
- `GET /v1/apps/{id}/logs/stream?after=<cursor>`: `text/event-stream`. Each entry is one `log` event with `id:` holding the cursor, so `Last-Event-ID` resumes the stream after a dropped connection. `rakitrad` asks the helper once a second, sends a keep alive comment every 15 seconds, and closes the stream after 1 hour or when the session ends (checked every round). At most 4 concurrent streams on one `rakitrad`; a fifth is answered `429 too_many_log_streams`.
- Permissions are the same as `GET /v1/apps/{id}/deployments`: without sudo mode. Logs may contain sensitive data written by the app itself, but Rakitra never writes env var values to logs.

Details set during implementation (3.7c):

- `after` in the query may be percent encoded (`%3D` for `=`, `%3B` for `;`), as HTTP clients commonly do. The result must still be a valid cursor. Unknown keys, repeated keys, empty values and `lines` outside 1 to 200 (including `+5`) are answered `400`. The stream does not accept `lines`.
- In the stream, `Last-Event-ID` takes priority over `after`, because that is what a browser sends when reconnecting. An invalid header, or more than one, is answered `400`.
- Only the last event of each round carries `id:`, because the helper cursor only points at the last entry. A client disconnected mid round may receive some entries of that round again, but loses none. Event data is one line of JSON, so newlines in app messages cannot create fake fields or events.
- The first read of a stream takes the last 100 entries (or 100 entries after the cursor). Later rounds take at most 200.
- The session is read again before each round without recording use. An open stream does not keep the session alive; the stream ends after the session has been idle 30 minutes, was revoked, or was signed out. A failed database read also ends the stream.
- Each round extends the connection timeout by 30 seconds, so the stream is not cut by the ordinary connection limit. The stream ends cleanly (final chunk sent) when its lifetime is over.
- Each round also looks up the app again. The stream ends as soon as the app is deleted, so it never continues into the logs of a new app that later takes the same name.
- A client that left is noticed when the stream next writes to its connection, at the latest at the next keep alive (15 seconds). Until then its stream slot is still taken, so a browser reloading a page with 4 open streams can get `429` for a while. A client that stops reading (stream buffer full for one keep alive) is ended too.
- A `journalctl` failure while resuming from a cursor is logged by `rakitrad` at debug level only, because any caller can send a cursor the journal does not know.
- Because one round is at most 48 KiB (plus JSON escaping) and each send gets one keep alive of time, a client needs a read speed of about 4 KB/s when an app logs very heavily. A slower client is ended and can reconnect with `Last-Event-ID`.
- Error mapping: the helper already reading two logs (`in_use`) is answered `503`; mid stream, that round is skipped. A `journalctl` failure while resuming from a cursor means the cursor is unknown, answered `400`. Other failures are logged by `rakitrad` and answered `503`; mid stream, the stream ends. Without a runtime the answer is `503`. A missing app is answered `404` before a stream slot is taken.
- When `rakitrad` stops, streams still open are cut after the drain limit (5 seconds), like other connections.

## Consequences

- Positive:
  - Env var values reach the app exactly as stored, and the only plaintext copy is in a root owned file.
  - `rakitrad` still cannot read the system journal. At most a compromised `rakitrad` reads app logs, which it could already do through the API.
  - No new dependency: SSE is written on top of `hyper::body::Body`.
- Negative:
  - Changing env vars needs a new deploy (or rollback) to take effect. UI and CLI must say so.
  - The env file belongs to the app, not the instance. An old instance restarted by systemd after a deploy that failed halfway reads the new env file.
  - Logs update at most once a second, and one round carries at most 200 entries. An app writing more than that per second falls behind, but loses no lines, because the next round resumes from the cursor.
  - systemd `Started`/`Stopped` messages are not included, because their `_SYSTEMD_UNIT` is `init.scope`.
  - An instance whose unit was written before `LogExtraFields` existed has no logs in the API until the next deploy.
  - An app name reused after the old app was deleted inherits the old app's logs still in the journal.
- Work to do:
  - 3.7a: total env var limit (migration `0013`, error code `env_too_large`), env file with values at deploy.
  - 3.7b: helper request `read_logs`, protocol version 4, type `LogCursor`, fuzz target `helper_logs`.
  - 3.7c: log endpoints and SSE stream, rows in the [authorization matrix](../api/authorization.md).
  - System tests in the VM (M6): values with newlines, quotes and `$` reach the app unchanged; `journalctl` on Debian 12 and Ubuntu 22.04/24.04 answers `_UID=<uid> RAKITRA_APP=<app>` without entries with nothing and status 0, accepts `--all` together with `--output-fields`, and `--lines=<n>` with `--after-cursor` gives the *first* n entries after the cursor, not the last n; the cursor of an entry over 64 KiB is found wherever it is; instance units give `RAKITRA_APP` to every entry; the JSON is compact.
