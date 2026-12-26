# 0037 · The agent unit and `install.sh join`

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with 7.5d and 7.5e through to the end)

## Context

The agent role ([ADR 0028](0028-agent-role.md)) and the join client ([ADR 0036](0036-worker-join-client.md)) exist, but a worker could not be installed: there was no systemd unit for the agent, its state directory was not created, and the installer only installed a main server.

## Decision

1. **`rakitra-agent.service`** runs `rakitrad --role agent --agent-state-dir /var/lib/rakitra-agent --proxy-uid <proxy uid>` as the same `rakitrad` user (no new user). Its hardening is the same as `rakitrad.service`, with `ReadWritePaths` only `/var/lib/rakitra-agent` and `/srv/rakitra`, and without the master key credential (the agent has no database). `Requires=rakitra-helper.service`, `Wants=rakitra-proxy.service`. `ConditionPathExists=/var/lib/rakitra-agent/main` holds back the start until the join has finished (`join` writes `main` last).
2. **tmpfiles**: `/var/lib/rakitra-agent` 0700 `rakitrad:rakitrad`.
3. **`install-files.sh --role main|worker`** (default `main`). The `worker` role creates no directory or master key for the main server, enables the helper, proxy and agent (not `rakitrad`), and refuses a host that already runs `rakitrad.service`: one host, one role.
4. **`install.sh join <https://panel> --name <name>`** runs the same five installer steps (including cosign verification) with the `worker` role, then asks for the token without echo from `/dev/tty` (or `RAKITRA_JOIN_TOKEN` for scripts), runs `rakitra join --no-input` as `rakitrad` with the token over stdin, and restarts `rakitra-agent`. The token is never an argument. If the join fails, the files stay installed and the same command can be repeated with a new token. `--no-start` only installs files: it does not join and does not start anything.
5. The agent unit is always installed, on the main server too, but is not enabled there.

## Consequences

- Certificates are renewed by the agent itself ([ADR 0038](0038-worker-certificate-renewal.md)).
- Not tested on a real VM yet (10.2); the `packaging/check.sh` and `installer/check.sh` checks only check the layout and unit syntax.
