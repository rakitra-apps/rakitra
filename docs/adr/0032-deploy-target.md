# 0032 · The deploy engine picks a target: the worker makes the build plan

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with the c-1 to c-4 split)

## Context

The deploy engine stays on the main server ([ADR 0030](0030-remote-execution.md)), but the source, toolchain and build are on the worker. The engine decides what to do from the result of `rakitra_build::detect` on the source; the main server cannot see that result when the source is on a worker.

## Decision

1. **The plan is made where the source is.** One function, `plan_source`, detects the project, installs the toolchain and assembles the build request. The engine at home and the agent on a worker use the same function, so a worker plans exactly like the main server.
2. **`plan` and `probe` on the channel** (message version 4). `plan { app, deployment }` is answered `planned { plan }`: a static site, a ready made program (`binary`), or a program to be built, with the start command and health path as text. `probe { port, path }` runs one health check to `127.0.0.1:<port>` on the worker, because a worker instance cannot be reached from the main server.
3. **The main server parses the plan again.** Paths, arguments and the health path from the worker are parsed with the same validated types; whatever does not pass fails the deploy. The build request uses the helper IPC type, which the worker's helper validates again.
4. **Split of 7.5c.** c-1 (this one): plan and probe. c-2: the engine picks a target per app server, helper through `Fleet::ask` and disk through `Fleet::work`; local apps do not change. c-3: uploads streamed in chunks. c-4: proxy routes and certificates on the worker.

## Consequences

- Static sites on a worker are postponed: `remove_site` and `prune_sites` do not carry an app, so the server that owns them is not known.
- The main server trusts the worker for the content of the plan, but every part of it is validated, and all follow up work still goes through the worker's helper, which limits itself.

## How c-2 was done

- The engine holds one `Seat` per job: `Home` uses the engine's driver and `Layout` as before, `Worker` sends the same operations through `Fleet::ask` (helper) and `Fleet::work` (disk). The place of an app is read from the database every time (`app.server_id`, then the server role); an unknown app falls to `Home`.
- Secrets are sent sealed to the worker's `box` key with the context of server name, app name and variable name, the same as the opener on the worker.
- Worker status and logs (`status`, `logs`) only exist in 7.5d, so a deploy to a worker cannot finish before that; static sites on a worker answer a clear error. Recovery at start, site pruning and leftovers of removed apps are still only for the main server.
