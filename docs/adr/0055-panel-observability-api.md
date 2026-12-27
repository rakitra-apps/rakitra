# ADR 0055: Usage and build logs for the panel

- Status: Proposed
- Date: 2026-12-28
- Deciders: owner approved the recommended options of M4 in advance

## Context

The web UI needs what the API did not have: the CPU and memory an app uses, what a server has left, and what a build prints while it runs. Build output went to the journal under systemd and was thrown away on OpenRC. The answer has to work on workers and stay within the memory budget of `rakitra-helper`.

## Decision

- Three helper requests, all read only: `HostUsage`, `AppUsage` and `ReadBuildLog`. A worker is asked through its agent, like any other request.
- `AppUsage` adds up `memory.current` and `cpu.stat` of the cgroups of the app's instances. It returns the processor time used so far; the caller divides the difference of two readings by the time between them, so the helper keeps no state and never waits.
- The helper reads build output itself (`systemd-run --pipe`, or the pipe of `rakitra-run`) and writes it to `/var/cache/rakitra-build/.logs/<app>/<deployment>.log`. The directory is root only: a build runs as the app's user and must not be able to redirect the helper's write. This replaces the journal for build output on both init systems.
- A log is bounded: 1 MiB, then the last 16 KiB of each step, since a failure is at the end. An app keeps 5.
- The panel polls `GET /v1/deployments/{id}/build-log?offset=N`. A stream was not added: a poll a second for the length of a build costs little and needs no connection state.

## Consequences

- `journalctl` no longer shows build output.
- Docker puts containers outside the unit's cgroup, so the use of a Docker app is not measured (`measured: false`).
- Anyone who may read apps may read their build logs. A build that prints a secret shows it there, as it did in the journal to root.
- Main and its workers must run the same version, as before.
