# 0052 · Server secrets and configs: storage and delivery

- **Status**: Proposed
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: the owner approved the recommended options of M3 in advance (2026-12-27); this record was not reviewed on its own

## Context

[ADR 0051](0051-server-management-owner-changes.md) decided that Rakitra has its own secrets and configs for the containers and stacks it creates, and left the format and the delivery to step 3.7.

## Decision

### Storage

- A secret or config belongs to one server and has a kind and a name: 1 to 63 lowercase letters, digits, `.`, `-` and `_`, starting with a letter or digit, so it is safe as a file name.
- The value is UTF-8 text of 1 to 32 KiB, which fits one API request. A server has at most 128 secrets and 128 configs.
- It lives in main's database, sealed by `rakitra-crypto` in format version 1 with its own HKDF `info` (`rakitra server-item v1`). The associated data holds the server, the kind and the name, so a value moved to another row does not open.
- Configs are sealed like secrets. They differ only in that the API answers a config's value and never a secret's.
- A rotation of the master key re-seals them. A missing key that seals one stops the start, as for environment variables, because the value cannot be made again.
- Setting and removing need the `ManageResources` permission (sudo mode) and are audited. They do not depend on the server's management level: nothing reaches the server until a container that uses the value is created, which needs `manage`.

### Delivery

- Main opens the value and sends it with the request that creates the container, sealed to the worker's key when the server is a worker ([ADR 0029](0029-worker-secrets.md)).
- The helper writes it to `/run/rakitra/items/<container>/`, which is in memory and closed to everyone but root on the host, and bind mounts the one file read only at `/run/secrets/<name>` or `/run/configs/<name>`. The mount is of the kind that fails when the file is missing, so a container never starts with an empty directory in its place.
- `/run` is empty after a reboot. `rakitrad` remembers which container uses which values, writes the files again and starts the containers that should run: those with the restart policy `always` or `unless_stopped`. A container with `on_failure` gets its files and stays stopped, because nothing says after a reboot whether it had failed, and a finished job must not run twice.
- A changed value reaches a container when Rakitra restarts or creates it, not while it runs.

## Options considered

- **One set for the whole installation**: every server would hold the same names, and a permission or a mistake would reach all of them. Rejected.
- **Environment variables**: visible in `inspect` output of the engine and to every process of the container. Rejected for secrets.
- **Files on disk next to the engine**: survives a reboot without `rakitrad`, but leaves the plaintext on the disk. Rejected.

## Consequences

- A container with secrets or configs comes up after a reboot only once `rakitrad` runs.
- Binary values, such as a PKCS#12 file, cannot be stored.
