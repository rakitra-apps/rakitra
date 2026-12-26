# 0031 · Disk work on a worker over the channel

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to finish 7.5, option "build on the worker")

## Context

[ADR 0030](0030-remote-execution.md) keeps the deploy engine on the main server and moves its work to the worker. The helper can already be commanded (7.5a), but the deploy engine also works directly on disk: copying a build into a release, moving `current`, removing sources, placing the env file. On a worker, all of that happens on the worker's disk, by the unprivileged `rakitrad`, not by the helper.

## Decision

1. **New messages `work` and `worked`** (the channel message version rises to 3). `work { id, request }` holds one `DiskRequest`; `worked { id, outcome }` holds the answer. The list of operations is exactly the `Layout` operations the deploy engine uses at home (pointing `current`, removing a release or source, copying a fetch, build or source into a release, listing apps, releases and units, removing env), plus `stage_env`. There is no generic "write a file" or "run a command" operation.
2. **The worker does it with its own `Layout`**, as the ordinary `rakitrad` user. A request can do no more than what the deploy engine on the main server does itself, and it does not bypass the helper.
3. **Names are parsed again on the worker.** App, release, deployment and env var names are sent as text and parsed with the same validated types; whatever does not pass is rejected (`failed`). Paths never come from the main server.
4. **Copy limits belong to the worker.** The main server sends byte and entry limits, but the worker uses the smaller of those and its own (2 GiB, 200,000 entries, the same as a build on the main server).
5. **Env file from sealed secrets** ([ADR 0029](0029-worker-secrets.md)). `stage_env` carries the worker name, app and env vars already sealed to the worker's public key. The worker opens them with its private key (`box.key` in the state directory, 64 hex digits, mode 0600, owned by the `rakitrad` user), with the context of worker name, app and variable, then writes the env file as usual (0600, replaced at once through rename). One value that does not open rejects the whole file: half an environment is worse than none. A worker without `box.key` rejects all secrets. A failure reason never contains a value.
6. **Channel limits.** `work` shares the limit of 4 concurrent jobs with `call`; the excess is answered `busy`. The main side answers `Closed` and drops the channel if the worker answers with the wrong kind (`reply` for `work`, or the reverse).

## Consequences

- Upload sources do not go over the channel yet: uploads are streamed in chunks in 7.5c, together with target selection by the deploy engine. Git sources need no bytes over the channel: the worker's helper fetches them itself, then `copy_fetch` copies them.
- The worker name in `stage_env` comes from the request; the sealed box context binds the value to that name, so a value sealed for another worker does not open, but the worker does not check the name against its own certificate. This gap is not closed yet ([ADR 0038](0038-worker-certificate-renewal.md)).
- The `box.key` key is only protected by mode 0600 and the `rakitrad` user; anyone who becomes that user on the worker can read the secrets of apps placed there. That is the same as the master key on the main server.

## Addendum 2026-12-25: env is sent in parts

`stage_env` held one app's whole env in one message, while a channel frame is limited to 64 KiB. An app with more than about 18 KiB of env could not be deployed to a worker, and an oversized message dropped the whole channel. Since channel protocol version 9:

- `stage_env` carries `part` (starting at 0) and `last`. The main server splits env so that each message fits in one frame; one value may be split across two parts. The worker collects them (at most 2 MiB, 1,024 variables, 16 apps at once) and writes the env file after the last part. An unexpected part discards the whole collection.
- A message that still does not fit (for example a very large route table) only fails its own call; the channel stays up.
- The frame limit is not raised.
