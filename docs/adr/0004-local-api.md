# 0004 · Local `rakitrad` API over a Unix socket

- **Status**: Accepted. The "Access" part is superseded by [ADR 0009](0009-api-authentication.md) (2026-12-11).
- **Date**: 2026-12-10
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-10

## Context

Phase 0 in the [roadmap](../10-roadmap.md#phase-0-foundations) asks for a "basic API". [01-architecture](../01-architecture.md#communication-between-binaries) already sets the direction:
- The public API is REST/JSON with axum.
- The OpenAPI schema is generated from Rust code (utoipa).
- The local CLI uses `/run/rakitra/rakitrad/api.sock`.
- There is no internal TCP port.

Some things were not yet decided and shape the public API from the first release:
- who may use the socket;
- how it is versioned;
- the error format;
- resource limits per connection.

Authentication (password, TOTP, sessions) only arrives in Phase 1. Until then, the only protection is the identity of the process at the other end of the socket.

## Options considered

**Who may use the socket**
1. **Only the `rakitrad` user and root, checked through `SO_PEERCRED`.**
   - Pros: no other user gets in, even without authentication. Root can already do anything on the server.
   - Cons: the local CLI has to run with `sudo`.
2. **A `rakitra-admin` group may connect.**
   - Pros: more convenient for admins.
   - Cons: group members get full access without logging in, while Phase 0 has no authentication or per user audit yet.
3. **TCP on `127.0.0.1`.**
   - Cons: every local process, including user apps, can reach it. It also contradicts the architecture.

**Transport**
1. **HTTP/1.1 with axum and hyper, using our own `accept` loop.** The peer is checked before the connection gets a slot. Connection limits and all deadlines are our own.
2. **`axum::serve`.** Shorter, but it cannot check the peer before reading a request, and has no connection limit.
3. **The IPC frame protocol ([ADR 0002](0002-ipc-wire-format.md)).** It does not fit REST/OpenAPI, which the web UI will also use.

**OpenAPI document**
1. **`utoipa` 6.** `utoipa-gen` 6 uses `syn` 3, while `serde_derive` still uses `syn` 2, and `deny.toml` rejects duplicate versions. Without the `macros` feature, `utoipa` 6 does not compile (tested on 6.0.0).
2. **`utoipa` 5.5 with macros.** `utoipa-gen` 5.5 uses `syn` 2. This is the same reason `thiserror` is held at 2.0.18.
3. **Hand written with `serde_json`.** No dependency, but the schema can drift from the Rust types.

## Decision

**Access**: option 1.
- The peer must run as the `rakitrad` uid itself or as root (`0`). This is checked before the connection gets a slot and before a single byte is read.
- `rakitrad` refuses to run as root.
- Access for other users is opened in Phase 1, together with authentication, through a new ADR.

**Socket**:
- `/run/rakitra/rakitrad/` is created by the installer, owned by `rakitrad`, mode `0700`.
- `rakitrad` only checks that directory and never loosens or repairs it. A directory that it does not own, that other users can access, or that is a symlink makes it refuse to start.
- Every directory above it must be owned by root or `rakitrad` and not writable by other users (unless it has the sticky bit).
- `api.sock` and `api.lock` have mode `0600`. `api.lock` stops a second `rakitrad` from taking over a live socket. On shutdown, the socket is only removed if it is still the same file.

**Transport**: option 1, with these limits:

| Limit | Value |
|---|---|
| Concurrent connections (more are closed at once) | 64 |
| Requests per connection (no keep alive) | 1 |
| Request head buffer (hyper's minimum is 8 KiB) | 16 KiB |
| Time to send the headers | 5 seconds |
| Time to answer one request | 10 seconds (then `503 unavailable`) |
| Lifetime of one connection | 30 seconds |
| Time to wait for open connections at shutdown | 10 seconds |

- A request that declares a body (`Transfer-Encoding`, or a `Content-Length` other than `0`) is rejected with `413 payload_too_large` before routing. The body is never read.
- A broken request, or a head that is too large, never reaches a route. hyper itself answers `400` or `431`, or closes the connection at once. That answer carries neither a JSON body nor the security headers below. A client must be ready to receive those statuses without an `ErrorBody`.

**Shape of the API**:
- Every path starts with the major version (`/v1/...`). A breaking change means a new version.
- Phase 0 only has `GET /v1/health` and `GET /v1/version`.
  - `/v1/health` reads the schema version through a read only connection. It answers `200 {"status":"ok"}`, or `503` when the database cannot be read.
  - axum also answers `HEAD` for `GET` routes, except for env var values ([amendment 2.5e](#amendment-25e)).
- Every answer is JSON and carries `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.
- A failure always has the form `{"error":{"code","message"}}`:
  - `code` is stable and determines the HTTP status: `not_found` 404, `method_not_allowed` 405, `payload_too_large` 413, `internal` 500, `unavailable` 503.
  - `message` is fixed per code and never carries internal detail. Detail only goes to the log.
- Response types accept unknown fields, so a client keeps working when a newer `v1` server adds a field. Request types (none yet) use `deny_unknown_fields`.
- Enums in responses (`status`, `code`) may gain new values within `v1`. A client reads a value it does not know as `Unknown` and relies on the HTTP status. The server never sends `Unknown`, and the OpenAPI document does not list it.

**OpenAPI**: option 2, `utoipa` 5.5.
- The schema is derived from the types in `rakitra-api`, and the list of paths is written there too.
- The document is committed at `docs/api/openapi.json` and regenerated with `cargo xtask openapi`. A test fails when the file differs from the code, and when the types and their schema do not match.
- We move to `utoipa` 6 once `serde_derive` uses `syn` 3.

## Consequences

- In Phase 0, the local CLI is used through `sudo`. The service unit and tmpfiles from the installer must create `/run/rakitra/rakitrad` (`d /run/rakitra/rakitrad 0700 rakitrad rakitrad`).
- Updated documents:
  - [01-architecture](../01-architecture.md): rules of the API socket;
  - [02-runtime](../02-runtime.md#resource-budget): how to measure `rakitrad`;
  - [08-data](../08-data.md): `Database::check`;
  - [coding-standards](../dev/coding-standards.md): the `rakitrad` profile.
- The `rakitra-budget` gate now also measures `rakitrad`. The load is 16 clients × 250 requests over the socket, a tenth of them to a path that does not exist. The budget: RAM at most 25 MB and binary at most 4 MiB (set by the owner, 2026-12-10; the first musl x86_64 build was 3385 KiB). The owner raised the binary budget to 5 MiB on 2026-12-12 (step 2.5a), see the amendment below.
- The musl build of `rakitrad` needs `musl-gcc` (package `musl-tools`) because SQLite is bundled. The `resource budget` CI job installs it.
- The authorization matrix from OpenAPI ([testing](../dev/testing.md#authorization-matrix)) and Schemathesis come into use in Phase 1, once there are endpoints that need a session.

## Amendment 2.5a

The first endpoints that accept a body (login, reauthentication) arrive in step 2.5a. The rules above for bodies, answers and error codes change as follows:

- Only `POST`, `PUT` and `PATCH` may carry a body. Other methods that declare a body are still rejected with `413 payload_too_large` before routing, without reading it.
- A body is at most 64 KiB. A larger or unreadable `Content-Length` is rejected with `413` before routing. A chunked body is cut off while reading, then answered with `413`.
- A body must be sent with exactly one `Content-Type: application/json` (parameters such as `charset` are ignored). Otherwise the answer is `415 unsupported_media_type`. A body that cannot be parsed or has an unknown field is answered with `400 bad_request`. Request types in `rakitra-api` use `deny_unknown_fields`.
- Exception since step 3.5: a `POST` with `Content-Type: application/gzip` (upload to `/v1/apps/{id}/deployments`) may be up to 512 MiB, and its request and connection deadlines are extended after authorization ([ADR 0011, amendment 3.5a](0011-deployments-and-releases.md#amendment-35a)).
- Answers without content (`204`, for example logout) carry no body. Other answers remain JSON, and all of them carry the security headers.
- New error codes: `bad_request` 400; `unauthorized`, `sign_in_failed`, `second_factor_required` 401; `csrf_failed`, `forbidden`, `reauth_required` 403; `unsupported_media_type` 415; `too_many_requests` 429. A `401` answer carries `WWW-Authenticate: Bearer realm="rakitra"`, and a `429` answer carries `Retry-After` in seconds.
- Passwords, codes and tokens in API types use `Secret`, which `Debug` does not print. `rakitrad` moves them into `SecretString` at once.
- The OpenAPI document lists the security schemes `bearer` and `cookie`, used by operations that need a session.
- The `rakitrad` binary budget went from 4 MiB to 5 MiB (owner decision, 2026-12-12). Login makes Argon2id, TOTP, Unicode normalisation and request JSON parsing reachable from `main`, so the linker no longer drops them: the musl x86_64 build went from 3785 KiB to 4258 KiB. `opt-level = "s"` would cut it to 2881 KiB, but per package overrides do not apply under `lto = "fat"`, so Argon2id would be about 20% slower. The owner chose to keep `opt-level = 3`.

## Amendment 2.5b

The endpoints for one's own account (step 2.5b) add these error codes, under the same rules as above:

- `conflict` 409: the request does not fit the current state, for example confirming TOTP without a pending enrolment, or removing TOTP that is not active. The client reads its state again before retrying.
- `password_too_short`, `password_too_long`, `password_character` 422: the new password breaks the password rules.
- `code_rejected` 422: the TOTP code to confirm enrolment is wrong.
- A path with an id (for example `/v1/account/sessions/{id}`) answers an unreadable id with `404 not_found`, the same as an id that does not exist.

## Amendment 2.5c

The user endpoints (step 2.5c) add these rules:

- New error codes: `username_taken` and `last_owner` 409, `username_invalid` 422. The `not_found` message becomes "there is no such path, or nothing at it", because it is now also used for an id that does not exist.
- `POST /v1/users` answers `201` with the new user in the body.
- The emergency path operations (ADR 0009) list an empty security requirement next to `bearer` and `cookie` in the OpenAPI document: root on the socket may call them without a session.

## Amendment 2.5d

The project, environment, app and server endpoints (step 2.5d) add these rules:

- New error codes: `name_taken` and `in_use` 409, plus `name_invalid`, `memory_invalid` and `cpu_invalid` 422.
- Collection paths under a parent (`/v1/projects/{id}/environments`, `/v1/environments/{id}/apps`) answer `404 not_found` when the parent does not exist. An id in a body that does not exist (`server_id`) is also answered with `404`.
- A `POST` that creates something answers `201` with the created thing in the body. `DELETE` answers `204`.
- Every operation that accepts a body now lists `400 bad_request` in the OpenAPI document, not only login and reauthentication. The behaviour did not change; that answer used to be covered only by `default`.

## Amendment 2.5e

The domain and env var endpoints (step 2.5e) add these rules:

- New error codes: `domain_taken` and `too_many_env_vars` 409, plus `domain_invalid`, `env_name_invalid` and `env_value_invalid` 422.
- Env var paths take two parameters, the app `{id}` and the env var `{name}`. A name that breaks the rules points at nothing (`404`), except when setting it (`422 env_name_invalid`).
- An env var value only leaves through `GET /v1/apps/{id}/env/{name}`, which needs sudo mode and is recorded in the audit log. The env var list never contains values.
- `HEAD` on that path is answered with `405 method_not_allowed` and `Allow: GET, PUT, DELETE`, instead of behaving like `GET` without a body, so that no value is opened and logged without ever being shown. The session is still checked first, so without a session the answer is `401` as for other methods.

## Amendment 2.5f

- `GET /v1/audit` reads the audit log one page at a time, oldest first, with query parameters `after` (seq, default 0) and `limit` (1 to 1000, default 100). A query that holds anything besides these two, each at most once, separated by a single `&`, as plain decimal numbers in range, is answered with `400 bad_request`. An empty query (just `?`) means the defaults.
- The authorization matrix runs since 2.5f ([table](../api/authorization.md)). The owner postponed Schemathesis (2026-12-12), because installing it adds Python tooling to the toolchain and the CI gates.
