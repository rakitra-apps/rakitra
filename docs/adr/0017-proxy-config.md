# 0017 · `rakitra-proxy`: route table, `proxy.sock` and HTTP/1.1 forwarding

- **Status**: Accepted
- **Date**: 2026-12-17
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-17, for three initial 5.1 decisions: HTTP/2 moves to 5.3 (together with TLS ALPN), atomic reload uses `std::sync::RwLock<Arc<…>>` without `arc-swap`, and the route table is bounded by the 1 MiB IPC frame. The rest of this ADR, including the `"failed"` answer and the 3 MiB binary limit in `just budget`, was approved by the owner on 2026-12-18.
- **Updates**: [01-architecture](../01-architecture.md#communication-between-binaries) (proxy config), [ADR 0002](0002-ipc-wire-format.md) (the `proxy.sock` link)

## Context

Step 5.1 builds the `rakitra-proxy` binary: the only process that accepts internet traffic and forwards it to apps listening on `127.0.0.1:<port>` ([02-runtime](../02-runtime.md)). [01-architecture](../01-architecture.md#communication-between-binaries) already set the direction: `rakitrad` pushes a complete, versioned route table through `/run/rakitra/proxy/proxy.sock`, the proxy keeps the *last known good config* on disk, and reload happens without dropping connections. [ADR 0002](0002-ipc-wire-format.md) already set the wire format and the peer UID check on that link. Still undecided:

- the content of the route table and its validation rules;
- the IPC messages on `proxy.sock`, and how `rakitrad` knows the proxy needs the table again;
- where and in what format the last config is stored on disk, and how the proxy behaves without a config;
- how a request is matched to a route, and which headers change on forwarding;
- the time limits and connection limits in force since 5.1.

Constraints:

- RAM budget of `rakitra-proxy` at most 15 MB ([02-runtime](../02-runtime.md#resource-budget)).
- No new dependency. 5.1 only uses hyper (features `http1`, `server`, `client`), `hyper-util`, `http-body-util` and the tokio already in `Cargo.lock`. HTTP/2 needs the `h2` crate and is only useful over TLS, so it moves to 5.3 (owner decision).
- Full protocol protection (request smuggling, duplicate headers, size limits, slowloris) is 5.2. 5.1 only sets basic limits so the proxy cannot be held indefinitely.
- Port 80 needs `CAP_NET_BIND_SERVICE`, granted by the systemd unit in 6.1. Until then the listen address can be set with an argument.

## Options considered

### A. Ordering of route tables

1. **The proxy refuses older revisions.** Protects against a stale table arriving late, but `rakitrad` must store the revision number persistently. If that number is lost or goes backwards (backup restore, new database), the proxy refuses every new table and routes are never updated again.
2. **One sender, last arrival wins.** `rakitrad` sends tables from a single task, one connection at a time, so send order is certain. The revision is only for logs and status. No state can get stuck.

### B. When `rakitrad` sends again

1. **Ask for status first, send if different.** Needs a comparator (revision or digest) that stays stable across restarts of both processes.
2. **Send the complete table on change, when `rakitrad` starts, and periodically every 30 seconds.** The proxy compares the incoming table with the active one, and does not swap or write to disk if the content is the same. A freshly restarted proxy uses the last config on disk, then receives the newest table within 30 seconds at the latest.

### C. Atomic reload

1. **`arc-swap`.** Lock free reads, but a new dependency.
2. **`std::sync::RwLock<Arc<RouteTable>>`.** Every request takes the read lock briefly to clone the `Arc`, then releases it before any `.await`. Writes only happen when the table changes. No new dependency (owner decision).

### D. Upstream addresses

1. **Free addresses (`host:port`).** Flexible, but a broken table or a compromised `rakitrad` could make the proxy connect to any address on the network (SSRF).
2. **Only `127.0.0.1` with a port from the app range (20000 to 29999).** The same place apps listen ([02-runtime](../02-runtime.md)). Other upstreams (Unix sockets, workers in 8.x) are added as new variants with their own ADR.

## Decision

Options A2, B2, C2 and D2, with the following rules.

### Route table

```json
{
  "revision": 42,
  "routes": [
    {
      "app_id": "0193…",
      "host": "example.com",
      "path_prefix": "/",
      "strip_prefix": false,
      "upstreams": [{"loopback": 20001}]
    },
    {
      "app_id": "0193…",
      "host": "*.example.com",
      "path_prefix": "/api",
      "strip_prefix": true,
      "upstreams": []
    }
  ]
}
```

- `revision` (`u64`) is chosen by `rakitrad`: a counter that grows every time the table changes, starting from 1 every time `rakitrad` starts. The proxy does not use it for ordering.
- `app_id` (`AppId`) is only for logs.
- `host` is a `DomainHost` spelled like the domain API: a canonical hostname (`example.com`) or a wildcard (`*.example.com`), matching the `domains` table ([08-data](../08-data.md)). A wildcard stands for exactly one leftmost label.
- `path_prefix` starts with `/`, is at most 256 bytes, and contains only letters, digits, `-`, `.`, `_`, `~` and `/`, with no `//`, no `.` or `..` segment, and no trailing `/` except for the prefix `/` itself. The `domains` table has no path column yet, so `rakitrad` in 5.1 always sends `/`. The model prepares path prefix routing in [03-proxy](../03-proxy.md).
- `strip_prefix` removes the prefix from the path before forwarding. An empty remaining path becomes `/`.
- `upstreams` holds 0 to 16 upstreams `{"loopback": <AppPort>}` without duplicates. A route without upstreams (an app without a live instance) is still sent, so visitors get 503 and not 404.
- `redirect_to` (optional, added in 5.3e) is the number of a target route in the same table, counted from 0 ([ADR 0018](0018-proxy-tls.md#redirects)).
- At most 10,000 routes, and each `(host, path_prefix)` pair must be unique. A table that breaks any rule is refused entirely. The proxy never uses part of a table.
- The table must fit in one 1 MiB frame (roughly 5,000 routes with long hosts). A `rakitrad` that builds a larger table logs a clear error and keeps using the previous table (owner decision).
- All structs use `deny_unknown_fields` and the message rules of [ADR 0002](0002-ipc-wire-format.md#decision). Validation rules are enforced during parsing (newtype `RouteTable`), so tables from IPC and from disk go through the same path.

### `proxy.sock`

- The proxy runs as user `rakitra-proxy`, so it cannot create anything in `/run/rakitra` (owned by root). The directory `/run/rakitra/proxy/` is created by the installer (tmpfiles.d, 6.1), owned by `rakitra-proxy:rakitrad` with mode `2750`, the same pattern as the `rakitrad` API directory ([01-architecture](../01-architecture.md#communication-between-binaries)). The setgid bit makes the socket (`0660`) inherit the `rakitrad` group without the proxy being a member.
- The proxy refuses to start if that directory is not its own, is reached through a symlink, is open to other users, is group writable, or grants the group permissions without setgid or to a group other than `rakitrad` (looked up in `/etc/group`). A directory the proxy creates itself (for development) has mode `0700`. There is a `--socket-dir` argument, a lock file `proxy.lock`, and only the socket it created itself is removed on stop.
- The proxy only serves the `rakitrad` UID (`--allowed-uid`; value `0` is refused), and `rakitrad` only talks to a server with the `rakitra-proxy` UID (`--proxy-uid`), as in [ADR 0002](0002-ipc-wire-format.md#decision).
- Link limits: frame 1 MiB, 5 second time limit per frame, and one IPC connection served at a time. The next connection waits in the socket backlog.
- Messages (`rakitra_ipc::proxy`):
  - `{"apply_routes": <route table>}` answers `{"applied": {"revision": …, "changed": true|false}}`. `changed: false` means the content equals the active table, so nothing was swapped or written.
  - `"status"` answers `{"status": {"revision": … | null, "routes": …}}`. For `just system`, tests and diagnosis. `null` means the proxy has no table yet.
  - `"failed"` answers an `apply_routes` whose table is valid but cannot be written to disk. The active table does not change, and `rakitrad` retries it like a failed send. The reason is only in the proxy log, so paths and file system errors do not leak through the socket.
- An invalid table is refused with the `invalid_message` rejection of ADR 0002. The active table does not change.

### The last config on disk

- File `routes.json` in `--state-dir` (default `/var/lib/rakitra-proxy/state`, owned by `rakitra-proxy`, mode `0700`, under a parent `root:rakitra-proxy` `0750`, created by the service unit in 6.1; the proxy creates it itself if it does not exist). The proxy refuses to start if the directory is not its own, is reached through a symlink, or is open to group or others, with the same path check as the socket directory. It holds the route table exactly as in IPC, with mode `0600`.
- Written before the new table is used: a temporary file in the same directory, `fsync`, `rename`, then `fsync` of the directory. If writing fails, the new table is still not used and `rakitrad` receives `"failed"`. The proxy never uses a table that is not on disk yet. The only gap occurs when the directory `fsync` fails after `rename`: the file already holds the new table while memory still holds the old one. Therefore, after a failed write, the next table is always written even if its routes equal the active table, and its revision is used too, so file and memory agree again.
- At start, the proxy reads the file without following symlinks, refuses anything that is not a regular file owned by the proxy or is larger than 1 MiB, then validates it with the same parser.
- A missing file means the proxy has no table. A damaged file is logged as an error and also treated as no table, without removing it (so it can be inspected). The proxy still starts, because refusing to start would take down every site.
- While there is no table, every request is answered 503.

### Route matching

- The host is taken from the `Host` header. A request without `Host`, with more than one `Host`, or with an absolute form URI whose authority differs from `Host` is answered 400.
- The port and trailing dot are removed, then the host is lowercased. A host that is not a valid `Hostname` (including an IP address) has no route.
- An exact host beats a wildcard. A wildcard matches exactly one extra label: `*.example.com` matches `a.example.com`, but not `example.com` or `a.b.example.com`.
- Among routes for that host, the longest prefix that matches on a segment boundary wins: `/api` matches `/api` and `/api/x`, but not `/apix`.
- The path is matched as it is, without percent decoding and without normalization. A prefix only contains characters that are never encoded, so encoded forms do not match and fall to another route. Path prefix routing is not an access boundary: access protection is in forward auth (a later phase).
- No matching route: 404. A route without upstreams: 503. An upstream that cannot be connected to or does not answer: 502 or 504. Error pages in 5.1 are short text, the same for all hosts, without route lists or upstream details. Better pages arrive in 5.5.
- The upstream is chosen round robin per route. Active health checks arrive in 5.6.

### Forwarding

- To the app it uses HTTP/1.1 over a TCP connection to `127.0.0.1:<port>`, with a small idle connection pool per upstream.
- Hop by hop headers (`Connection`, `Keep-Alive`, `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding`, `Upgrade`, and headers named in `Connection`) are removed before forwarding in both directions.
- `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto`, `X-Real-IP` and `Forwarded` from the client are removed. The proxy then writes `X-Forwarded-For` and `X-Real-IP` (the TCP peer IP), `X-Forwarded-Host` (the request host) and `X-Forwarded-Proto` (`http` in 5.1, `https` after 5.3). The proxy is the network edge, so no value from the client is trusted.
- `Host` is forwarded as it is.
- WebSocket: only a `GET` request with `Connection: upgrade` and `Upgrade: websocket` is upgraded. Other upgrades (including `h2c`) are forwarded as ordinary requests without the upgrade headers. After the app answers `101`, bytes are copied both ways.

### Basic limits

| Limit | Value |
|---|---|
| Reading request headers | 10 seconds |
| Idle client connection (keep alive) | 60 seconds |
| Connecting to the upstream | 5 seconds |
| Waiting for upstream response headers | 60 seconds |
| WebSocket with no traffic either way | 1 hour |
| Concurrent client connections | 1,024; further connections wait in the backlog |
| Concurrent client connections per IP (IPv6: per /64) | 256; the excess is closed ([amendment 5.2b](#amendment-52b)) |
| Request head and app response head | 32 KiB ([amendment 5.2a](#amendment-52a)) |
| Request body | 1 GiB ([amendment 5.2b](#amendment-52b)) |
| Minimum upload rate | 8 KiB per 30 seconds ([amendment 5.2b](#amendment-52b)) |
| Minimum rate for taking a response | 16 KiB per 60 seconds ([amendment 5.2d](#amendment-52d)) |
| Concurrent WebSockets | 512, within the 1,024 above; further upgrades are answered `503` ([amendment 5.1c-2](#amendment-51c-2)) |
| Idle connections per upstream | 8, dropped after 30 seconds |

### Process

- One binary `bins/rakitra-proxy` with a `current_thread` tokio runtime, fitting 1 vCPU and the RAM budget.
- Arguments: `--listen <address>` (repeatable, default `0.0.0.0:80`), `--socket-dir`, `--state-dir`, `--allowed-uid`. IPv6 is enabled with `--listen [::]:80`; the default is reviewed in 6.1 with the service unit.
- The proxy refuses to run as root. The right to bind port 80 comes from `CAP_NET_BIND_SERVICE` in the unit (6.1).
- Logs use `tracing`, in English. There is no JSON access log in 5.1.
- Maps whose keys come from requests use the std default hasher (SipHash), per [03-proxy](../03-proxy.md#stack).

### The `rakitrad` side

- One sender task receives a "table changed" signal through `tokio::sync::watch` (it cannot pile up). Triggers: a domain added or removed, the live instance changed (deploy, rollback), an app removed, and start.
- The table is built from `domains` and `instances` with `role = 'live'`, sorted so its content is stable. `next` instances are not sent yet; moving upstreams without downtime is in 5.6.
- A failed send (proxy down, socket not there yet) is logged once per failure streak, then retried with 1 to 30 seconds backoff. The periodic 30 second send continues.
- A proxy failure does not fail a deploy or a domain change. The deploy still succeeds, and the app becomes reachable as soon as the next table arrives.

## Consequences

- **Easier**:
  - The proxy keeps serving sites when `rakitrad` is down or being upgraded, and corrects itself within 30 seconds after a restart.
  - No persistent revision number can make routes stuck.
  - A broken table is never used partially. Validation is one path for IPC and disk, so one fuzz target covers both.
  - The proxy cannot be directed to an address outside loopback and the app port range.
- **Harder**:
  - The periodic send builds and sends the full table every 30 seconds. For 5,000 routes that is about 1 MiB per 30 seconds over a local socket, cheap enough. If it ever becomes heavy, option B1 can be added without changing the format.
  - Changing the route table, including adding an upstream variant, raises `PROTOCOL_VERSION`, so `rakitrad` and the proxy are upgraded together.
  - HTTP/2 visitors are only served from 5.3. Until then every client uses HTTP/1.1, which all browsers support.
- **Documents**:
  - [01-architecture](../01-architecture.md#communication-between-binaries): the proxy config uses `RwLock<Arc<…>>`, and `proxy.sock` follows the helper pattern.
  - [Roadmap 5.1](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01): HTTP/2 moves to 5.3, with sub-steps 5.1a to 5.1d.
  - [ADR README](README.md) lists this ADR.
- **Tests and CI**:
  - Route table validation: all rules above, positive and negative, including limits (10,000 routes, 16 upstreams, 256 bytes, 1 MiB), duplicates, duplicate keys and unknown fields. Fuzz target `proxy_routes` for the table parser.
  - Matching: exact host against wildcard, extra labels, port and trailing dot, uppercase, IP addresses, prefix on segment boundaries, encoded prefixes, and stripping a prefix down to nothing. Plus a property test that the result does not depend on the order of routes in the table.
  - Config on disk: missing, damaged, symlink, not owned by the proxy, too large, and failed writes (the old table stays active).
  - Forwarding, tested with fake upstreams on loopback: hop by hop headers and forged `X-Forwarded-*` removed, WebSocket, `h2c` not upgraded, dead upstream (502), slow upstream (504) and empty route (503).
  - `just budget` measures the RSS of `rakitra-proxy` after receiving a table and forwarding requests (at most 15 MB).
  - `just system` in the VM (5.1d): deploy an app, add a domain, then a request through the proxy reaching the app.

## Amendment 5.1c-2

Owner decision (2026-12-18), after a review found that silent WebSockets could take all 1,024 connection slots for an hour and make ordinary requests wait in the backlog:

- At most 512 WebSockets open at once. A slot is held from the moment the upgrade is requested until the tunnel ends, and released immediately if the app does not answer `101`.
- An upgrade request when the limit is full is answered `503` without contacting the app. Ordinary requests are still served, so at least 512 connection slots always remain for them.
- The proxy writes a warning at most once a minute when this limit is reached; other rejections go to the debug log.

## Amendment 5.1d-1

Owner decision (2026-12-19), after a review found that a user allowed to change one app could add domains until the route table passed the 1 MiB frame. After that no table would be sent again, so deploying any app would leave the proxy pointing at the old port:

- One server holds at most 2,000 domains (`rakitra_db::MAX_DOMAINS`). Further domains are refused with the new error code `409 domain_limit_reached`, and the route table does not change.
- With the longest hosts (253 bytes) and wildcards on every domain, a 2,000 route table is about 752 KiB, so it always fits in one frame. A test in `rakitrad` checks this limit.
- The limit is checked once, in the transaction that adds a domain, the only `INSERT` path into `domains`. Unlike the env var limit ([ADR 0015](0015-env-file-and-app-logs.md#env-file)), there is no migration trigger: a trigger does not help a database already edited outside Rakitra past the limit, and for that case `rakitrad` still logs the failed send as a warning while the proxy uses its last table. If another path that adds domains appears later (import, per app restore), it must use the same check or add a trigger.
- Removing an app does not trigger a table send, because an app that still has domains cannot be removed.

## Amendment 5.2a

Owner decision (2026-12-19). hyper already settles one framing per request: `Transfer-Encoding` wins over `Content-Length` and the connection is closed after the answer, differing `Content-Length` values are refused, and the proxy rewrites the whole head to the app. So the proxy has no head parser of its own. The rules below close what still gets through hyper:

- The request head and app response head are at most exactly 32 KiB. Beyond that: 431 for the visitor, 502 for the app response.
- `TRACE` and `CONNECT` are answered 501. `TRACE` reflects headers to the sender, and this proxy is not a forward proxy. 501 is used because 405 requires an `Allow` header, while the methods the app accepts are unknown to the proxy.
- Answered 400:
  - `Transfer-Encoding` other than exactly one `chunked`. hyper accepts `gzip, chunked`, while the proxy removes that header, so the app would receive a compressed body with no marker.
  - More than one `Authorization` or `Content-Type`, even with the same value. Duplicate `Host` is already refused since 5.1c.
  - `Connection` naming `Host`, `Content-Length` or `Transfer-Encoding`.
- Request headers with an underscore in their name are removed, like the nginx default. CGI, WSGI and PHP treat `X_Forwarded_For` the same as `X-Forwarded-For`, so the visitor IP could be forged. Apps that really use underscored header names must switch to hyphens.
- The rejections above, including for a missing, duplicate or mismatching `Host` with an absolute target, close the connection, so bytes after an ambiguous request are never read as a new request.
- The checks happen before a WebSocket slot is taken and before the route is looked up, so the answer is the same for every host.

Added during implementation, from review findings:

- All `X-Forwarded-*` headers from the client are removed, not only those the proxy rewrites, so `X-Forwarded-Port` or `X-Forwarded-Prefix` cannot be forged either.
- The `Proxy` header is removed, because CGI passes it on as the variable `HTTP_PROXY` (*httpoxy*).
- A `chunked` body is forwarded for all methods. Before, hyper sent such a `GET` or `HEAD` to the app without a body.
- A connection to the app is not reused after a request with a body using a method other than `POST`, `PUT` or `PATCH`. An app that answers without reading that body would read the rest as the next request on the same connection, which could belong to another visitor.

## Amendment 5.2b

Owner decision (2026-12-19):

- **Request body size: 1 GiB**, the same for every app. Per app settings come later. A body is never held whole in memory, so this limit protects the app and its disk, not the proxy RAM.
- **Minimum upload rate: 8 KiB per 30 seconds**. The clock only runs while the proxy is waiting for the visitor. The rule of 60 seconds without a single byte (5.1) can be bypassed by sending one byte a minute; this rule closes it.
- **256 connections per IP**, counted together across all listen addresses, including WebSockets. IPv6 is counted per /64, because one customer usually gets a whole /64.

Choices made during implementation:

- A `Content-Length` over the limit is answered 413 before the route is looked up, so the answer is the same for every host and the app is not contacted. A `chunked` body has no length up front, so the app has already received part of it before being cut off. The chunk that crosses the limit is not forwarded, and the app sees a body that never finishes.
- A body that is too slow is answered 408. Answers 400, 408 and 413 close the connection, because the rest of the body may still be sent.
- Limitation: a visitor still sending a large body when the connection closes may see the connection reset (RST) instead of the 413 page. Reading the rest to the end would mean accepting the very traffic being refused.
- The upload rate is not enforced while the app response is flowing, from its headers to the end of its body, so two way streams may pause. During that time a visitor can be silent for at most 1 hour, like a WebSocket. Once the response is finished, the rest of the body is subject to the minimum rate again. The 1 GiB limit still applies; if exceeded after the app answered, the response is cut because its status can no longer be changed.
- Limitation, present since 5.1: a visitor who reads the response very slowly (one small write every less than 60 seconds) keeps their connection. The next request head is also only subject to that 60 second limit, not 10 seconds, as long as an app that answered early has not read the rest of the previous body. Both are bounded by the 256 connections per IP allowance. (The head part was closed in 5.2c, and the slow reader in 5.2d.)
- Connections over the IP allowance are closed without an answer rather than left waiting, because the backlog is shared by all visitors. The warning is at most once a minute per listen address, and does not name the IP.
- Limitation: visitors behind one NAT share one allowance. A load balancer in front of the server also counts as one IP.

An accompanying fix, from the 5.2a review: a request body released after the next request has started no longer makes the connection count as idle while that request is being served.

## Amendment 5.2c

Proof for 5.2a and 5.2b, written as raw bytes and not through an HTTP client:

- A fake app reads requests with its own strict parser that does not use hyper. A smuggled request is recognized because it does not carry `X-Forwarded-*` and `X-Real-IP` from the proxy.
- The test set holds variations of `Transfer-Encoding` and `Content-Length`, broken `chunked` pieces, odd request lines and requests hidden inside bodies. Each input is sent whole and byte by byte.
- The fuzz target `proxy_request` uses the same harness. CI runs it, together with `proxy_routes`, when a PR touches the tested code.

What fuzzing found: if the app answers before reading the whole body, and the next request on that connection is broken, hyper writes its own 400 answer before the rest of the previous response body. The visitor receives a corrupted answer. This only happens on the visitor's own connection. The cause is two write queues in hyper (head and body separate). In hyper 1.13.0 used by the proxy, `100 Continue` for the next request could also precede that rest of the body. hyper 1.13.1 fixed `100 Continue` ([hyper #4300](https://github.com/hyperium/hyper/pull/4300)), but not the 400 answer. So a response that precedes the end of its request body now carries `Connection: close`. The rest of the body is still forwarded to the app and the response is still sent whole, then the connection is closed, so no request follows behind it. The limitation about the next request head in amendment 5.2b is closed too.

Rejected alternative: a single write buffer in hyper (`writev(false)`). The order is also correct, but that buffer can keep holding tens of KiB per idle connection after a large response, which does not fit the 15 MB RAM budget.

## Amendment 5.2d

Owner decision (2026-12-19): a visitor who takes a response too slowly is disconnected too, with the same minimum rate as uploads. This closes the limitation in amendment 5.2b.

- **A visitor must take every next 16 KiB within 60 seconds.** The clock only runs while the visitor socket is full, that is, while the kernel refuses the proxy's writes. A slow app and long silent streams are not counted.
- The 5.1 rule of 60 seconds without a single byte had three gaps, now closed: taking a little every less than 60 seconds, sending one body byte while not reading, and stopping reading while the app is silent in the middle of a response. The last one previously had no time limit at all.
- The count is per connection and does not restart with every request, so many small responses do not buy extra time. The deadline also applies to the end of a response still waiting for the visitor after the app has finished.
- The connection is closed mid response, because the status has been sent. The client sees an incomplete response.

Choices made during implementation: the rate equals the upload rate (8 KiB per 30 seconds), but the window is twice as long. The kernel only reports free space after most of the send buffer has been read, and that buffer can grow to 4 MiB. Measured on loopback: a visitor reading a steady 8 KiB per second, about 30 times the minimum rate, made the proxy wait up to 41 seconds between two writes. A 30 second window would have cut them off.

Limitations:

- Because of that delay, a visitor faster than the minimum rate can also be cut if their send buffer is already large. Computed from the measurement above, the real limit is about 5.5 KiB per second for a 4 MiB buffer, and approaches the minimum rate for small buffers. While the app is streaming the response, the 60 second rule of 5.1 already had the same effect; what is new is the time when the app is silent. Equalizing them would require a limit on the kernel send buffer size, which lowers download throughput on high latency networks.
- What is measured is bytes accepted by the kernel, not bytes the visitor has read. A response that fits in the kernel buffer is considered sent, and the kernel handles the rest after the connection closes.
- A client that only reads the response after finishing sending a large body is cut off if the app already answered with more than fits in the buffer and the client does not read for 60 seconds.
- WebSockets are not subject to this rule; their limit remains 1 hour without traffic and 512 tunnels.

## Addendum 2026-12-25: a root owned state parent

The `rakitra-proxy` unit cannot use `RestrictSUIDSGID=`: systemd then answers `openat2` with `ENOSYS`, while static sites are opened with `openat2`. Without that directive, a proxy under an attacker's control could create setuid files in its state directory, and another local user running them would get the `rakitra-proxy` uid (including the TLS private keys). So the state moved to `/var/lib/rakitra-proxy/state`, and its parent is owned by `root:rakitra-proxy` with mode `0750`: other users cannot enter, and the proxy cannot change the mode of its parent. The `units` system test checks both modes.

What is not covered: OpenRC has no sandbox, so a compromised proxy can still write setuid files in `/tmp` or `/var/tmp`, like any other service without a sandbox.
