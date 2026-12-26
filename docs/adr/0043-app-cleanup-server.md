# 0043 · Cleaning up a removed app follows the server it ran on

- **Status**: Accepted
- **Date**: 2026-12-25

## Context

Removing an app deletes its row and writes an `app_cleanups` row for the deploy engine to work through ([ADR 0011](0011-deployments-and-releases.md)). That row only stored the name. Once the app row is gone, the server it ran on cannot be known, so cleanup ran on the main server. For an app on a worker, the unit, process, data, env file and `rk-<app>` user were left behind, while its name and port were considered free.

## Decision

- Migration 0024 adds `app_cleanups.server_id`. `delete_app` fills it in the same transaction.
- The deploy engine cleans up on that server. While the worker is not connected, the row stays, so the name and port are not reused yet.
- Old rows (`server_id` NULL) are treated as before.
- `server remove` drops cleanups still waiting for that worker. Removing a worker is also how its access is revoked, so it must not be held up by a worker that is already gone.

## Consequences

- Removing an app on a worker that is off finishes once the worker returns.
- If a worker is removed before cleanup finishes, the leftovers on that machine are the operator's responsibility: clean or reinstall that machine before joining it again.
