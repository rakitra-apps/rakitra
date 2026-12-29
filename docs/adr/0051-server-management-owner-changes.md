# 0051 · Server management: no Swarm, Rakitra's own secrets, configs and logs

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: owner, details by Claude Code
- **Approved by**: owner, 2026-12-27

## Context

The work plan of M3 had Docker Swarm, the secrets and configs of the engines, and left logs to each engine. The owner changed all three on 2026-12-27. This record replaces the parts of [ADR 0048](0048-server-management-security.md) and [ADR 0050](0050-server-management-operations.md) about them.

## Decision

### No Docker Swarm

Rakitra's own workers are the only way to run more than one server. Swarm is not managed: no init, join, leave, nodes, services or overlay networks, and step 3.8 is removed.

Two cluster systems on one server would have two ways to join, two schedulers and two networks, and neither the connection rules of [ADR 0049](0049-app-connections.md) nor the levels of ADR 0048 could say anything about containers that Swarm places. A server that already is in a Swarm keeps working, and Rakitra shows its containers like any other.

### Secrets and configs are Rakitra's

The secrets and configs of Podman and Docker are not managed. Rakitra has its own, for the containers and stacks it creates:

- both are encrypted at rest with `rakitra-crypto`, each value bound to its name, and sealed to the key of a worker before it is sent there, as environment variables are;
- a secret can be written and never read back; a config can be read;
- a container gets them as read only files that are kept in memory on the server, never in the engine's store or in an image.

The format and the delivery are decided in detail in 3.7.

### Logs go through Rakitra

The output of a container Rakitra creates, with Docker or Podman, goes into the same log system as the output of apps (the journal on systemd, Rakitra's log files on OpenRC) and is read with the same API and commands, in the same form. A container that something else created keeps the logging it was given: Rakitra reads it from the engine and shows it in that same form.

## Options considered

- **Managing Swarm next to the workers**: two clusters to keep apart on one server. Rejected.
- **Moving multi server to Swarm**: Docker only, so no native or Podman apps on workers, and it replaces work that exists. Rejected.
- **The secrets of the engines**: Docker has them only in Swarm, and Podman's default store is not encrypted. Rejected.

## Consequences

- An owner who uses Swarm manages it with the `docker` command.
- A secret or config that already exists in an engine is not listed or changed by Rakitra.
- A container that something else created and that already uses an engine secret keeps using it.
