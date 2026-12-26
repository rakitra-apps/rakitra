# 0002 · IPC wire format: length prefixed JSON

- **Status**: Accepted
- **Date**: 2026-12-09
- **Proposed by**: project maintainers (format chosen by the owner while planning Phase 0)
- **Approved by**: owner, 2026-12-09

## Context

Rakitra binaries talk to each other over Unix domain sockets ([01-architecture](../01-architecture.md#communication-between-binaries)):

- `rakitrad` to `rakitra-helper`, which runs as root;
- `rakitrad` to `rakitra-proxy`.

The path to the helper is the most important privilege boundary in the system. So the format has to be:

- **Strict**: every message is parsed into a typed Rust enum, and unknown fields are rejected.
- **Bounded**: the receiver knows the size of a message before reading it, so a peer cannot make it hold unlimited memory. This matters because the helper's RAM budget is at most 3 MB.
- **Versioned**: binaries with different protocol versions, for example during a staggered upgrade, must refuse with a clear error. Misinterpretation must not happen.
- **Easy to inspect**: messages can be read while debugging, and fuzzed.
- **Light on dependencies**: only `serde` and `serde_json`, which are already used elsewhere.

## Options considered

1. **JSON with a u32 length prefix**: the payload length in 4 big endian bytes, then one JSON object.
   - Pros: human readable; size known before reading; the `serde_json` parser is well tested and has a depth limit (128).
   - Cons: larger and slightly slower than a binary format. IPC messages are small and rare, so this does not matter.
2. **Binary format (`postcard`/`bincode`)**:
   - Pros: small and fast.
   - Cons:
     - Field names are not stored. A change in field or variant order can silently be read as another message if the version is not checked.
     - Hard to read while debugging.
     - Adds a dependency.
3. **One JSON object per line (NDJSON)**:
   - Pros: simple.
   - Cons: the message size is only known when a newline appears, so the receiver must buffer data without knowing the limit.
4. **HTTP over a Unix socket**:
   - Pros: familiar.
   - Cons: an HTTP parser and the `hyper` dependency in the helper are too heavy for a 3 MB budget. The attack surface is also larger than needed.
5. **Protobuf or Cap'n Proto**:
   - Pros: mature schema evolution.
   - Cons: needs code generation and extra dependencies. The evolution features go unused, because all binaries are released together from one repository ([ADR 0001](0001-monorepo.md)).

## Decision

Option 1, with the rules below. The implementation is in `crates/rakitra-ipc`.

**Transport and connections**
- Unix domain socket (`SOCK_STREAM`).
- One connection carries exactly one request and one response, then closes. There is no multiplexing and no connection waiting for a next request. Opening a Unix socket connection is cheap, and this rule removes two problems at once: idle connections, and streams whose position is unclear after an error.

**Frames**
- A big endian `u32` payload length followed by a payload of that length.
- Each link sets its own limits through `Limits`: the maximum frame length (1 byte to at most 1 MiB) and a deadline. The helper uses a small limit (tens of KiB) to fit in its 3 MB RAM budget.
- A length of 0 or above the limit is rejected **before** the payload is read or memory allocated.
- The sender stops encoding once the payload passes the limit, so an oversized message never fills memory.
- Memory per connection at the receiver: the payload (at most the link limit) plus its decoded value, which can be larger than the JSON. The server limits how many connections it serves at once.

**Payload**
- One UTF-8 JSON object, in one of two shapes:
  - message: `{"v":1,"id":"<UUIDv7>","body":<message>}`;
  - rejection: `{"v":1,"rejected":"version_mismatch" | "invalid_frame" | "invalid_message"}`.
- Both shapes use `deny_unknown_fields`. A payload that is not an object is rejected, including the array form that `serde` would also accept.
- `Envelope` has no public `Deserialize`. The only way in is `Envelope::from_payload`, which checks the version first.

**Versions**
- `v` (`u16`) is the only field guaranteed to exist in every protocol version. The receiver reads `v` first and ignores the rest of the payload. If it differs from its own version, it reports `VersionMismatch { ours, theirs }`, not a parse error.
- Every change to the envelope or to any message type (field, variant or new type) increments `PROTOCOL_VERSION`.
  - This rule applies from the first release (v0.1.0). Before it there is no installed binary that could misinterpret anything, so messages added during Phase 0 (for example `rakitra_ipc::helper`) stay in version `1`. This clarification was approved by the owner on 2026-12-10.
- There is no negotiation: both sides must use exactly the same version.

**Rejections**
- A server that fails to accept a message because of its content (another version, an empty or oversized frame, an invalid message) replies with a rejection frame in its own version, then closes the connection. `Rejection::for_error` decides the reply.
- Connection problems (closed, timeout, socket error) get no reply.
- The client also reads `v` first. A client with another version sees `VersionMismatch`, while one with the same version sees `Rejected { reason }`. Both sides get a clear error.

**Request ID**
- `id` is a `RequestId` from `rakitra-core`. The response carries the same `id`, so `rakitrad` and helper logs can be linked. A rejection carries no `id`, because the rejected request may never have been readable.

**Rules for message types**

The envelope is already strict. The message types inside it are written by other crates and must follow these rules, because the default behaviour of `serde` is looser:
- Message enums use the default `serde` representation (externally tagged) with `rename_all = "snake_case"`, for example `"ping"` or `{"write_unit":{…}}`. Every struct and enum uses `deny_unknown_fields`.
- An `Option` field must still be written (it may be `null`): use `#[serde(deserialize_with = "Option::deserialize")]`. Without it a missing field silently becomes `None`.
- Maps (`HashMap`, `BTreeMap`) are not used in messages to the helper. If really needed, use a deserializer that rejects duplicate keys, because `serde_json` by default keeps the last value.
- Strings passed on to the operating system (paths, user names, arguments) are wrapped in newtypes that validate their content and reject NUL bytes.
- `serde` also accepts a struct inside a message as an array (`["hi"]` for `{"text":"hi"}`). This does not break types and is not considered a hole, but validation may not depend on field names.
- Secrets inside messages are wrapped in `SecretString` or `SecretBox`, because the `Debug` of `Envelope` prints the message content.

**Peer**
- Both sides check the other's UID with `require_peer_uid` (`SO_PEERCRED`) before reading or writing anything:
  - on `helper.sock`, the server accepts only the `rakitrad` UID, and `rakitrad` only talks to a server with UID 0;
  - on `proxy.sock`, `rakitrad` only talks to a server with the `rakitra-proxy` UID.
- The check on the client side stops `rakitrad` from sending sensitive data to another process that happens to use the same socket path.

**Deadlines**
- Every frame read and write has a deadline covering the whole frame: from waiting for the first byte to the last byte. A slow sending peer cannot hold the connection past it.
- Because one connection carries one request, there is no idle time to distinguish. The client's deadline for waiting on a response is set per call, matching the length of the operation.

**Cancel safety**
- The read and write functions are not cancel safe. After an error, timeout or cancelled future, the position in the stream is unknown, so the connection must be closed.

**Errors**
- A parse error only keeps the position (line and column), not the original `serde_json` message. The original message can quote values from the payload, and the payload can hold secrets that would end up in the log.

## Consequences

- **Easier**:
  - Messages can be read and written by hand for debugging.
  - A version mismatch is always detected, with a clear message on both sides.
  - Memory per connection is bounded by that link's frame limit.
- **Harder**:
  - Binary payloads (for example file content) have to be encoded, for example as base64, and stay under the link limit. Larger data is sent through a file in a directory with restricted access, and the IPC message only carries its path. Such needs are covered in their own ADR.
  - A small change to any message increments the version, so upgrades of the binaries must happen together.
  - Authors of message types must follow the rules above, because `serde` does not enforce them itself.
- **Documents**:
  - [01-architecture](../01-architecture.md#communication-between-binaries) refers to this ADR.
  - The [ADR index](README.md) lists it.
- **Tests and CI**:
  - `rakitra-ipc` tests:
    - frame limits (0, 1, the link limit, limit + 1, `u32::MAX`);
    - the connection closing at every byte position;
    - timeouts for a peer that stays silent, stops midway or sends a little at a time;
    - version mismatch, rejections, unknown fields, duplicate keys, very deep nesting, numbers written in various ways and invalid UTF-8;
    - the peer UID check.
  - Fuzz targets `ipc_envelope` and `ipc_frame` are in `fuzz/`.
  - Weekly mutation testing of the whole crate with a target of 100% ([testing](../dev/testing.md#mutation-testing)).
