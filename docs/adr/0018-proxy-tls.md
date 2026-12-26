# 0018 · `rakitra-proxy`: TLS, certificates, HTTP/2, redirects and security headers

- **Status**: Accepted
- **Date**: 2026-12-19
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-19, for the ten decisions in [Owner decisions](#owner-decisions). The backend in decision 1 was changed by the owner the same day, from `ring` to `aws-lc-rs`. The rest holds implementation details.
- **Updates**: [ADR 0017](0017-proxy-config.md) (`proxy.sock` messages, content of `--state-dir`, listen arguments, `X-Forwarded-Proto`, request limits), [02-runtime](../02-runtime.md#resource-budget) (proxy binary size)

## Context

Step 5.3 adds HTTPS and HTTP/2 to `rakitra-proxy`, on top of the HTTP/1.1 forwarding of [ADR 0017](0017-proxy-config.md). ACME certificates only arrive in 5.4, so this step prepares the path: where certificates are stored, how they reach the proxy and how they are used. To decide:

- the cryptographic backend for rustls, and the binary budget that holds it;
- where the private key is stored, and what happens to HTTPS when `rakitrad` is down;
- how to send up to 2,000 certificates over a link whose frames are at most 1 MiB;
- limits for HTTP/2, because every limit in ADR 0017 assumes one connection serves one request at a time;
- redirect rules and default headers.

Constraints in force:

- Proxy RAM budget at most 15 MB. Binary size before this step: 1,621 KiB of a 3 MiB limit.
- `rakitrad` has only a small remaining binary allowance ([ADR 0012](0012-builds-and-toolchains.md)), so TLS crates do not go there in this step.
- The proxy is the process most exposed to the internet. It has no master key and cannot read the database.

## Options considered

### A. rustls cryptographic backend

Measured with minimal TLS and HTTP/2 code, target `x86_64-unknown-linux-musl`, release profile:

| Option | Binary size | `cargo deny` |
|---|---|---|
| Before TLS | 1,621 KiB | green |
| `ring`, TLS 1.2 + 1.3 | 3,276 KiB | duplicate `getrandom` (0.2 and 0.4) |
| `ring`, TLS 1.3 only | 3,228 KiB | same |
| `ring`, `opt-level = "s"` | 2,576 KiB | same |
| `aws-lc-rs`, TLS 1.2 + 1.3 | 5,360 KiB | green |

Dropping TLS 1.2 only saves 48 KiB. `opt-level = "s"` fits the old limit, but trades speed on the path of every request for file size.

### B. The private key on the proxy side

1. **Only in proxy memory, sent by `rakitrad` at every start.** No key on the proxy disk. But if the proxy restarts while `rakitrad` is down, every HTTPS site goes down. This contradicts the *last known good config* goal.
2. **On the proxy disk, encrypted.** The key must be readable by the proxy too, so anyone who can read the certificate file can read the key. The protection only appears to exist.
3. **On the proxy disk, unencrypted, mode `0600` in a `0700` directory.** The same practice as Caddy, Traefik and certbot. A leaked disk copy leaks the key.

### C. How to send certificates

1. **Inside the route table.** Atomic, but 2,000 certificates (4 to 8 KiB each) do not fit in 1 MiB.
2. **One message per certificate, plus a list of all certificates in force.** A list of 2,000 entries with the longest hosts is about 650 KiB, so it fits. The proxy answers which certificates it does not have, and only those are sent.

## Owner decisions

1. **`aws-lc-rs`, TLS 1.2 and 1.3**, with the post quantum hybrid key exchange X25519MLKEM768 as first choice. The `rakitra-proxy` binary limit rises from 3 MiB to **6 MiB** (measured 4,943 KiB after TLS, before HTTP/2). Originally `ring` with a 4 MiB limit; the reason for the change is in [Rejected alternatives](#rejected-alternatives).
2. **New dependencies**: `rustls`, `tokio-rustls` and the `http2` feature of hyper (pulls in `h2`). `rcgen` for tests only, so no private key is in the repository. `deny.toml` needs no exception.
3. **The private key on the proxy disk without encryption** (B3), one file per certificate, mode `0600`. HTTPS stays up while `rakitrad` is down. The risk of a leaked disk copy is accepted.
4. **One IPC message per certificate** (C2). The proxy loads certificates from disk when needed, with a bounded cache.
5. **No manual certificate upload.** Users get HTTPS once ACME exists in 5.4. Step 5.3 is tested with certificates made by tests.
6. **An unknown SNI is refused**, without a default certificate. A request for a host outside the certificate of its connection is answered 421.
7. **HTTP/2**: 100 streams per connection, 1,024 concurrent requests for the whole proxy, and *rapid reset* protection. WebSocket stays on HTTP/1.1.
8. **Automatic HTTP to HTTPS redirect (308)**, only when the domain has a valid certificate. www and non www is chosen explicitly per domain, for example `--redirect-to example.com`.
9. **Default headers**: `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin`, and HSTS 1 year (only over HTTPS, without `includeSubDomains`, without `preload`). Values from the app always win. No `X-Frame-Options`, because legitimate apps may well be shown inside another site's frame.
10. **h2spec** with a pinned version and SHA-256, run through `just h2spec` and in CI for PRs into `main`.

## Details

### Certificates and their identity

- One domain (a `domains` row) has at most one certificate. A certificate is identified by the domain host (`DomainHost`, exact or wildcard). Renewal replaces the content in place, so there is no moment when the host is without a certificate.
- Every issuance has a `CertificateId` (UUIDv7). The same certificate means the same host and id. No digest has to be computed on both sides.
- It contains the PEM certificate chain (leaf first, at most 10 certificates and 64 KiB) and the PEM private key (at most 16 KiB).

### `proxy.sock` messages

- `{"certificates": [{"host": …, "id": …}, …]}` answers `{"certificates": {"missing": ["example.com", …]}}`. The complete list of certificates in force, at most 10,000 with unique hosts and fitting in one frame. The proxy deletes certificates for hosts not in the list, then answers the hosts it does not have or whose id differs. An old certificate with a different id is still used until its replacement arrives.
- `{"put_certificate": {"host": …, "id": …, "chain": …, "key": …}}` answers `"stored"`, `"refused"` when the certificate cannot be used, or `"failed"` when writing failed. The reason is only in the proxy log, and never includes key content.
- The proxy checks before storing: the PEM parses, the key matches the leaf, and the leaf is valid for that host. For a wildcard domain the leaf must contain the same wildcard name. The chain is not verified against public CAs, because judging that is the browser's job and the proxy does not carry a CA list.
- `rakitrad` sends the route table first, then the certificate list, then the missing certificates one by one, on the same triggers as the route table. A refused certificate does not hold back the route table or other certificates.
- The private key in a message does not appear in `Debug`, and its buffer is wiped after use as far as Rakitra code holds it. Copies inside serde, rustls and `aws-lc-rs` are out of reach.
- `PROTOCOL_VERSION` goes up.

### Storage in the proxy

- `certificates/` under `--state-dir`, mode `0700`, one `0600` file per certificate named by host. A `DomainHost` only contains letters, digits, `-`, `.` and a leading `*.`, so a file name cannot leave the directory. Writes follow the order of `routes.json`: temporary file, `fsync`, `rename`, directory `fsync`. A certificate is only used once it is on disk.
- At start the proxy reads all files with the same checks as `put_certificate` and keeps a small index (host, id, validity). A damaged file is logged as an error, not used, and included in the `missing` answer, so `rakitrad` sends it again. One damaged file does not stop the proxy.
- Certificates ready for use are kept in a cache of at most 128 entries; the least recently used is dropped. Reading from disk happens outside the async runtime.

### TLS

- Argument `--listen-tls <address>` (repeatable, default `0.0.0.0:443`). Port 443 uses the same `CAP_NET_BIND_SERVICE` as port 80.
- Cipher and group choice follow the rustls defaults for `aws-lc-rs`: X25519MLKEM768 first, then X25519 and NIST curves for clients that do not know it yet. No 0-RTT, because its data can be replayed by an attacker. Resumption uses the in memory rustls session cache (256 entries), without stateless tickets.
- The certificate is chosen from SNI: exact host first, then the wildcard one label above. Without SNI, with an SNI that is not a hostname, or without a certificate: the handshake is stopped with a TLS alert. There is no default certificate, so someone scanning IPs does not learn which domains are on the server.
- The handshake must finish within 10 seconds. Its connection uses the same slots as other connections (1,024 total, 256 per IP) from the moment it is accepted.
- An expired certificate is still served, because the browser gives a clearer message than a failed handshake. The redirect to HTTPS stops for that domain.
- The request host must be covered by the host of the certificate of its connection. Otherwise the answer is 421, and the browser retries on a new connection. This prevents an HTTP/2 connection for one domain being used for another.
- `X-Forwarded-Proto` contains `https` for requests over TLS.

### HTTP/2

- Only through ALPN `h2` on TLS. Port 80 stays HTTP/1.1, without `h2c`. To the app it stays HTTP/1.1.
- Per stream limits equal the HTTP/1.1 request limits in ADR 0017: 32 KiB head, 1 GiB body, upload and response rates, and the time to wait for the app. A stream that breaks a rate is ended on its own with `RST_STREAM`. A video paused in one tab therefore does not cut other requests on the same connection. A stream held up because of another stream gets its time back, within limits explained in [docs/03](../03-proxy.md#http2-53c).
- 1,024 concurrent requests are counted for the whole proxy, HTTP/1.1 and HTTP/2 together. One IP gets at most 256, the same as its connection allowance. Without that per IP limit, eleven HTTP/2 connections from one IP would be enough to use every slot. The excess is answered 503.
- Receive window 64 KiB per stream and 256 KiB per connection, send buffer 64 KiB per stream. The hyper defaults (1 MiB, 1 MiB and 400 KiB) are too large for a 15 MB budget. The connection window is not made as large as 100 full streams (6.4 MiB), because `h2` also raises the memory small frames may use in proportion to the window. These numbers are reviewed with measurements in `just budget`.
- Added 2026-12-20: a 64 KiB send buffer per stream still means 64 MiB for 1,024 requests whose responses are not read. The total of responses waiting in the whole proxy is therefore limited to 2 MiB. Above that every stream only holds one chunk, so no stream waits for another and a silent visitor cannot stall others. In the worst attack RAM still exceeds 15 MB ([measurement](../02-runtime.md#resource-budget)).
- *Rapid reset*: a connection is closed after too many streams that the client cancels before they are accepted or that are cancelled because of client errors, using the built in `h2` counter.
- Added 2026-12-20: the `h2` counter does not see a request cancelled after it was accepted, although each such request has already loaded the proxy and the app. The proxy counts these itself per connection, forgetting one per second: `GOAWAY` at 200, disconnect at 400. Two stages are used so a browser leaving two full pages in a row does not lose requests still running.
- `:authority` is forwarded as `Host`. A request with both and different values is answered 400. Multiple `Cookie` headers are joined with `; ` before going to the app ([RFC 9113](https://www.rfc-editor.org/rfc/rfc9113#section-8.2.3)).
- Extended CONNECT (WebSocket over HTTP/2) is not offered, so browsers open WebSockets on their own HTTP/1.1 connections. Trailers are not forwarded, so gRPC is not supported yet.

### `rakitrad`

- Migration `0014` adds the table `certificates`: one row per domain, holding `CertificateId`, the PEM chain, the private key sealed with the master key ([ADR 0008](0008-secret-encryption.md), a new key purpose, domain id in the AAD) and the validity. The row is removed with its domain.
- The writer of this table only arrives in 5.4. In 5.3 there is only the repository and the sender, tested with certificates made by tests.

### Redirects

- Order: request checks (5.2), route matching, then redirect. A host without a route is still 404.
- HTTP to HTTPS: 308 to `https://<host><path and query>` when the host is covered by a currently valid certificate. The port is not written, because the public port is 443. The path `/.well-known/acme-challenge/` is excluded in 5.4.
- A domain with `redirect_to` is answered 308 to the target domain, directly with its final scheme, so `http://www.example.com` moves only once. An HTTP target uses the port the visitor used, except 443. The target must be an exact domain of the same app that has no `redirect_to` of its own, so chains and loops cannot be made. A domain still used as a target cannot be removed.
- An HTTPS request is never redirected to HTTP. While the target domain has no valid certificate, an HTTPS request is served by the app as usual.
- `redirect_to` goes into the route table, so the API, CLI and `PROTOCOL_VERSION` change in 5.3e. In the table it is the number of the target route and not its name, so 2,000 domains with the longest names still fit in one 1 MiB frame. A table where the number does not point to an exact hostname of the same app without `redirect_to` is refused entirely.

### Default headers

- Added to every app response and proxy page that does not already have the header, except `101` and `304` responses. Browsers update stored page headers from a `304` response, so a default there would overwrite the app's value. An app sending `Strict-Transport-Security: max-age=0` can therefore still turn HSTS off.
- HSTS is only sent over HTTPS with a valid certificate, and only on app responses and redirects. Proxy error pages do not carry it, because that would turn HSTS back on after an app turned it off.

## Consequences

- **Easier**:
  - ACME in 5.4 only has to write a `certificates` row; delivery, storage and use already exist.
  - HTTPS sites stay up while `rakitrad` is down, and a proxy that lost its disk receives all certificates again within 30 seconds.
- **Harder**:
  - Anyone who reads the server disk as root or `rakitra-proxy`, or gets a copy of it, gets the TLS private keys. After such an event all certificates must be revoked and reissued. The proxy `--state-dir` must not be part of an unencrypted backup.
  - A compromised proxy can read every private key. That also holds for option B1, because the keys must be in its memory.
  - HSTS stays for 1 year in visitors' browsers. A domain moved from Rakitra to a server without HTTPS cannot be opened by returning visitors. The app can turn it off beforehand with `max-age=0`.
  - A browser may keep a 308 indefinitely. Redirects are therefore sent with `Cache-Control: no-cache`, so the browser asks again every time and the redirect direction can change without trapping returning visitors in a loop.
  - Clients without SNI and checkers opening `https://<IP>` always fail.
  - `aws-lc-rs` brings C and assembly code (AWS-LC), so building the proxy now needs a C compiler, and the musl build needs `musl-gcc` like `rakitrad`. The Rust memory safety guarantee does not cover that code. `ring` also contains C and assembly, so the two do not differ here.
- **Documents**: [03-proxy](../03-proxy.md), [02-runtime](../02-runtime.md#resource-budget), [08-data](../08-data.md), [coding-standards](../dev/coding-standards.md) and the [5.3 roadmap](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01) are updated with the step that changes them.
- **Tests and CI**:
  - Certificates: broken PEM, mismatched key, host not covered, chain too long, expired, symlink, damaged file at start and failed writes. A fuzz target for certificate messages.
  - TLS with a real rustls client: exact, wildcard, unknown and empty SNI; silent handshake; 421; certificate replacement without dropping connections.
  - HTTP/2: all per stream limits, rapid reset and h2spec. `testssl.sh` is run once locally and the result recorded, not a gate.
  - `just budget` measures RSS with TLS and HTTP/2 load, and binary size at most 6 MiB.

## Rejected alternatives

- **`ring`**: the binary is about 2 MiB smaller, and it was chosen for that at first. rustls marks its provider *deprecated* since 0.23.48, and `ring` has no post quantum key exchange, so traffic recorded today could be opened if a large enough quantum computer exists later. `ring` also pulls in `getrandom` 0.2 next to 0.4.
- **A default self signed certificate** for unknown SNI: the handshake succeeds, but browsers still refuse it and scanners get an answer.
- **HTTPS redirect for all domains from the start**: a domain whose certificate is not issued yet could not be opened.
