# 0036 · The join client on a worker: `rakitra join`

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with 7.5d and 7.5e through to the end)

## Context

The main server already issues join tokens and signs CSRs ([ADR 0026](0026-internal-ca-and-join.md)), and the agent reads its credentials from the state directory ([ADR 0028](0028-agent-role.md)). What is missing is the party that creates the keys on the worker, calls `POST /v1/agent/join` and writes those credential files. `rakitrad` has no TLS client for public domains (it does not load the system root CAs), while the `rakitra` CLI already does, and the instructions printed by `rakitra server add` already mention `rakitra join`.

## Decision

1. **`rakitra join <https://panel> --name <name> [--state-dir <dir>]`** lives in the CLI and uses the same `https://` transport as `rakitra login` (system root CAs, no option to skip verification). Any address that is not `https://` is rejected: the token must not travel another way. IPv6 addresses are rejected because the agent reads `main` as `host:port`.
2. **Run as the agent user, not root** (ADR 0028). Root is refused; the state directory (default `/var/lib/rakitra-agent`) is created 0700 if it does not exist, and refused if it is not a directory, is a link, belongs to another user or is writable by others.
3. **Keys are made on the worker**: the certificate key and CSR through `WorkerRequest::generate`, the X25519 box key through `WorkerSecretKey::generate` ([ADR 0029](0029-worker-secrets.md)). Only the CSR and the public part of the box key are sent.
4. **The token is not passed as an argument** (visible in `ps` and shell history): it is read from a prompt without echo, or one line of stdin. The token never appears in error messages.
5. **Files are written as new regular files** (`create_new`, without following links): `worker.key` and `box.key` mode 0600; `ca.pem`, `worker.pem` and `main` mode 0644; `main` is written last. If one write fails, the files already written are removed. A directory that already holds any of these files is refused, so joining again does not overwrite credentials that are still alive: the operator deletes them deliberately.
6. The answer from the main server is checked before writing: two certificate PEMs, each 64 KiB or less. Trust in `ca.pem` rests on TLS to the panel domain (trust on first use over a verified channel).

## Consequences

- The `rakitra` CLI now depends on `rakitra-pki` (rcgen, x509-parser) and `rakitra-crypto`, and `rustix` uses the `process` feature; there is no new external crate. The CLI binary gets larger; its budget has not been measured.
- The certificate name is not checked on the worker after join (the main server decides the name); that check follows with certificate renewal.
- The agent systemd unit and the `join` subcommand in the installer are in [ADR 0037](0037-agent-unit-installer.md).
