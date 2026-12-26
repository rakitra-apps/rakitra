# 0028 · The agent role: `rakitrad --role agent` and desired state as versioned files

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to carry M7 through to the end, merges included)
- **Updates**: [ADR 0027](0027-agent-channel.md) (uses its channel from the worker side)

## Context

A worker must keep running its apps and proxy while the main server is down or unreachable, and must be lighter than the main server. It must not carry a database, API or Web UI.

## Decision

1. **`rakitrad --role agent`** (default `--role main`). The agent role does not open SQLite, does not create `api.sock`, does not serve a Web UI and does not need a master key (so `--key-dir` is not required). It still refuses to run as root.
2. **The state directory** `--agent-state-dir` (default `/var/lib/rakitra-agent`) holds `main` (one `host:port` line), `ca.pem`, `worker.pem`, `worker.key` and `desired/`. The key must be a regular file (not a symlink) owned by the agent user with a mode without group or other access; the other files must also be regular files of at most 64 KiB. Any one that does not qualify makes the agent refuse to start.
3. **Keeps connecting.** The agent connects to the main server through `rakitra-link` with `Backoff` from 1 to 60 seconds plus jitter, answers `ping` with `pong`, and reconnects when the channel drops. Running apps do not depend on the channel.
4. **Desired state is a versioned file** `desired/<20 digit version>.json`. Writing: temporary file, fsync, rename, directory fsync. Versions must rise strictly. The newest valid one is used; if the newest is broken, the agent falls back to the previous version. The last three versions are kept. A file is at most 1 MiB and must be JSON; it is opened with `O_NOFOLLOW`; its directory has mode 0700.
5. **Budget**: idle and peak RSS of 15 MiB or less, measured by `rakitra-budget agent` against a fake main server (`just budget`).

## Consequences

- The channel only carries the handshake and heartbeat. Desired state, secret (7.4), status and log messages, and writing the credential files (through `join`), follow in 7.5; `Store::commit` is not called until then.
- The systemd unit for the agent and the `join` command in the installer follow in 7.5. Until then the state directory is filled by hand.
- Worker certificates are not renewed yet (see ADR 0026).
- Not tested on a real VM yet (10.2).
