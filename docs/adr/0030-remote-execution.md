# 0030 · Deploy to a worker: build on the worker, commands from the main server

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to finish 7.5, option "build on the worker")
- **Updates**: [ADR 0027](0027-agent-channel.md), [ADR 0028](0028-agent-role.md)

## Context

The deploy engine ([ADR 0011](0011-deployments-and-releases.md)) lives on the main server: it holds SQLite, the queue, releases and decisions. A worker has no database and must not have one. But builds, systemd units and release files have to be on the worker, because that is where the app runs. Running a second deploy engine on the worker means bringing a database there; building on the main server and then sending an artifact burdens the main server (1 vCPU / 512 MB).

## Decision

1. **There is still one deploy engine, on the main server.** What moves to the worker is the *work*: building, writing units, starting and stopping instances, placing files. The main server commands, and the worker does it with its own `rakitra-helper`, so builds run on the worker.
2. **Helper commands over the channel** (step 7.5a): `Call { id, request }` carries the same `HelperRequest` that rakitrad sends to a local helper, and `Reply { id, outcome }` carries the answer (`answered`, `unavailable`, `not_allowed`, `busy`). The message version rises to 2; a side speaking another version is rejected.
3. **Only the main server commands, and not everything.** The worker forwards requests to its helper, except host firewall and hardening (`ApplyFirewall`, `ConfirmFirewall`, `Harden`): these are confirmed from a second session on that host itself and must not go through the channel (`not_allowed`). The helper still validates every request as usual; the channel loosens nothing.
4. **Limits.** One channel carries at most 32 open calls (send queue 16); the worker runs at most 4 at once and answers `busy` for the rest, so a long build does not hold up the heartbeat. A call not answered within its time limit fails on the asking side; a worker that is not connected is immediately `Away`, and there is no queue for a worker that has gone.
5. **Order of work (7.5)**: a) helper calls over the channel; b) files: source (upload/Git), env file from sealed secrets ([ADR 0029](0029-worker-secrets.md)), releases; c) the deploy engine picks a target (`--server`), health check and proxy routes on the worker; d) status, logs and metrics back to the main server; e) the `join` installer, agent unit, join client on the worker, certificate renewal.

## Consequences

- A compromised main server can command the helpers on all workers, within the list in item 3. That is inherent already: the main server holds the CA and the secrets of every worker ([04-security](../04-security.md)).
- If the main server is down, apps on workers keep running, but nothing is deployed to that worker until the main server is back.
- With 7.5a alone, nothing calls this channel yet; the deploy engine uses it from 7.5b and 7.5c.
- Not tested on a real VM yet (10.2).
