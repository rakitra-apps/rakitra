# 0033 · Source uploads are streamed to a worker in chunks

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with the c-1 to c-4 split)

## Context

The source of a deployment has to be on the server where the app is built ([ADR 0032](0032-deploy-target.md)). Uploads come in through the API on the main server, so for an app on a worker the archive has to move to the worker. The channel limits one frame to 64 KiB ([ADR 0027](0027-agent-channel.md)) and disk work runs as a request and reply pair ([ADR 0031](0031-worker-disk-work.md)).

## Decision

1. **The main server does not unpack the archive of a worker app.** The `.tar.gz` content is forwarded as is; the worker unpacks it with `extract_tar_gz`, the limits `SOURCE_LIMITS` (2 GiB unpacked, 200,000 entries), and the same archive rules as an upload to the main server. The main server does not have to trust the worker for this limit, and the worker does not have to trust the main server: the limit is set on the worker itself.
2. **Four requests on the channel** (message version 5): `upload_begin`, `upload_chunk`, `upload_finish`, `upload_abort`. A chunk holds at most 24 KiB of archive as lowercase hex (it fits one frame with room to spare); hex was chosen because `Vec<u8>` in JSON is larger and there is no new dependency. Chunks are sent one by one, each waiting for the answer to the previous one, so order is kept and back pressure is natural.
3. **Limits on the worker.** At most 2 open uploads, one per deployment; total archive bytes no more than the API upload limit; a chunk that is not valid hex, or that comes without `upload_begin`, is rejected; an upload silent for 60 seconds is discarded (with its unpacked files) when the next upload starts.
4. **Archive failures are told apart from worker failures.** A reason starting with `archive: ` becomes `UploadError::Rejected` (the deployment fails `build_failed`, the API answers that the archive is invalid); others are `Internal` (deployment `interrupted`). Every failure on the main server calls `upload_abort`, which removes leftovers and may be called repeatedly.
5. Uploads for apps on the main server do not change.

## Consequences

- A 1 GiB upload to a worker needs about 43,000 round trips; fine on a local network, possibly noticeable on a slow one. A wider window waits for real measurements from a VM (10.2).
- If the main server dies in the middle of an upload, the leftovers on the worker are only cleaned by the next upload; there is no worker recovery yet ([ADR 0038](0038-worker-certificate-renewal.md)).
