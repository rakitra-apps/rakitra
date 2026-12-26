# 0035 · Status and logs of worker apps are read over the channel

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with 7.5d and 7.5e through to the end)

## Context

Instance status is read with `systemctl show` by `rakitrad` itself, without privileges ([ADR 0010](0010-native-runtime-systemd.md)), while logs are read by the helper (`ReadLogs`). For an app on a worker, both reads have to happen on the worker.

## Decision

1. **Status**: a new disk request `status` (`app`, `port`) and a `status` answer (`state`, `sub_state`, `main_pid`, `restarts`; message version 7). The agent on the worker runs `systemctl show` for that instance unit, with the same time limit and output limit as on the main server. The state name is carried as text (`InstanceState::name`); unknown text becomes `other`.
2. **Logs**: no new messages. The agent may already forward `ReadLogs` to its helper (`may_relay`), and the answer is already limited to 48 KiB so it fits in one frame.
3. `Seat::status` and `Seat::logs` use those two paths for apps on a worker; nothing changes for apps on the main server. A worker that is not connected gives a `Remote` error that the caller can see.
4. **Metrics are not included.** Rakitra has no per app metrics on the main server yet, so there is nothing to send back; metrics arrive together with the metrics feature itself.
