# 03 · rakitra-proxy

`rakitra-proxy` is not a general replacement for Traefik. It covers only what a platform in the class of Dokploy needs, and `rakitrad` configures it directly, without Docker labels or YAML files.

## Routing and traffic

- Routing by host and path prefix (optionally stripping the prefix)
- HTTP to HTTPS and `www` to non-`www` redirects
- HTTP/1.1, HTTP/2 and WebSocket
- Round robin load balancing across replicas, with health checks
- Serving static files directly (with precompressed gzip and brotli)
- Default security headers (HSTS, `X-Content-Type-Options` and others) and custom headers
- Basic auth, IP allow and deny lists, per-IP rate limiting, body size limit
- Maintenance and error pages
- Structured (JSON) access log readable from the UI

### What works today (5.1c)

The full rules are in [ADR 0017](adr/0017-proxy-config.md#route-matching). Details chosen during implementation:

**Listening and routing**

- The proxy listens for visitors on every `--listen` address (repeatable, default `0.0.0.0:80`). An address that fails to bind stops the start before `proxy.sock` is created.
- The host is chosen before the prefix. If an exact host has routes, wildcards are no longer used for that host, even when no prefix matches: `a.example.com` with only an `/api` route answers 404 for `/`, even though `*.example.com` has a `/` route.

**Errors**

- An upstream that refuses the connection or breaks the exchange is answered with 502. An upstream that does not connect within 5 seconds or does not send response headers within 60 seconds is answered with 504. The 60 second response time starts after the request body has been sent, so a long upload does not count. A request body cut off by the visitor is answered with 400, a too large one with 413, and one sent too slowly with 408. All three close the connection and do not count as an app failure. The pages are short text (`text/plain`, `nosniff`), the same for every host.
- App failures are logged as warnings at most once every 10 seconds per port; the rest go to the debug log, so visitors cannot flood the journal.

**Connection reuse and limits**

- A connection to an app is reused only after both the request body and the response body are complete, and never after a request with a body whose method is not `POST`, `PUT` or `PATCH`: the app may answer without reading the body, and the rest would be read as the next visitor's request. If the app closes a kept connection exactly when a request is about to be sent, the unsent request is retried once on another connection, so a stale connection does not cause a 502.
- The head (first line and all headers) is at most exactly 32 KiB and 100 headers, in both directions. A request over the limit is answered with 431, an app response over the limit with 502. Trailers have the same limit and are not forwarded.
- Requests that the proxy and the app could read differently are rejected before routing, and headers with underscores are dropped ([amendment 5.2a](adr/0017-proxy-config.md#amendment-52a)). The reason goes to the debug log without header contents.
- An app may trust only `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto` and `X-Real-IP`, which the proxy always writes. Other IP headers, such as `X-Client-IP`, `True-Client-IP` or `CF-Connecting-IP`, are passed through unchanged because they are legitimate behind a CDN, so a visitor connecting directly can forge them.
- The header read time (10 seconds) is counted from the start of a connection and from the first byte after an idle connection. The idle time (60 seconds) starts when the last response body has been handed to the connection. A request being served is affected by neither.
- At 1,024 connections the proxy stops accepting, so the next connections wait in the kernel backlog. The warning is logged at most once a minute per listen address, so a connection flood does not become a log flood.
- One IP address (for IPv6, one /64 network) may hold at most 256 of those connections; the excess is closed at once without a response ([amendment 5.2b](adr/0017-proxy-config.md#amendment-52b)). Visitors behind one NAT, or all visitors when a load balancer sits in front of the server, share one quota.
- A request body is at most 1 GiB for every app, and is streamed through without buffering. A larger `Content-Length` is answered with 413 before the app is contacted. A `chunked` body is counted as it passes and cut off once it crosses the limit.

**Slow visitors and slow apps**

- A visitor must send each next 8 KiB of body within 30 seconds. Only the time the proxy waits for the visitor counts, so an app that reads slowly does not disconnect visitors through this rule. While the app's response is still flowing, the body may stay silent for up to 1 hour, so two-way streams are not cut.
- A visitor must take each next 16 KiB of response within 60 seconds ([amendment 5.2d](adr/0017-proxy-config.md#amendment-52d)). Only the time the visitor's socket is full counts, so a slow app or a long silent stream does not disconnect the visitor. The rule still applies while the app is silent and while the visitor is still sending a body. The response is cut off, because its status has already been sent. After a fast download that grows the kernel buffers, the effective limit can rise to about 5.5 KiB per second.
- A response that starts before the request body has been read carries `Connection: close`: the rest of the body is still forwarded to the app and the response stays complete, but the next request needs a new connection ([amendment 5.2c](adr/0017-proxy-config.md#amendment-52c)).
- An app that has answered, or whose visitor has gone, but does not read the rest of the request body for 60 seconds loses that connection. Without this limit such a request would hold its slot for as long as the app kept the connection open.
- A request being served is closed if not a single byte passes (read from or written to the visitor) for 60 seconds, for example a client that stops sending its body or stops reading the response. This limit does not apply while the proxy waits for the app: for response headers (covered by the response time above) or for the next piece of response body, so streams such as Server-Sent Events that stay silent for a long time are not cut. An app that reads the request body very slowly can still trigger it. A visitor that does not take the response has its own limit above, which keeps running while the proxy waits for the app.

**WebSocket**

- Only an HTTP/1.1 `GET` without a body, with the token `upgrade` in `Connection` and `websocket` in `Upgrade` (case insensitive), is upgraded. Other upgrades, including `h2c`, are forwarded as ordinary requests without upgrade headers. A `101` from the app is accepted only for a requested WebSocket upgrade; otherwise the visitor gets 502. An app that refuses the upgrade (for example with 403) is answered normally and the connection stays HTTP.
- After `101`, bytes are copied both ways without inspection, with a 2 KiB buffer per direction so that an idle WebSocket stays cheap. A WebSocket connection to an app is never reused and still counts toward the limit of 1,024 connections until the tunnel ends. At most 512 WebSockets can be open at once; further upgrades are answered with `503` without contacting the app, so ordinary requests always have slots left.
- A tunnel is closed after 1 hour without a byte in either direction, or as soon as both sides close. When the proxy stops, tunnels are closed immediately without waiting 10 seconds, because a WebSocket can live for hours; clients are expected to reconnect.

**Shutdown**

On shutdown the proxy closes its listeners, closes idle connections, then waits at most 10 seconds for running requests.

### Panel (5.7c)

A route with the upstream `"panel"` (no `app_id`, no redirect, no strip, a single upstream; at most one per table) is forwarded to `panel.sock` in `--panel-dir` (default `/run/rakitra/panel`, the same as the `rakitrad` flag) ([ADR 0022](adr/0022-panel-mode.md)):

- HTTPS only. A plain HTTP request to the panel host is answered with a 308 to `https://` without contacting `rakitrad`.
- One connection per request: `rakitrad` answers one request and closes, so panel connections are never kept for reuse.
- The proxy writes `X-Real-IP` as for apps (a value from the client is discarded), and that is the IP `rakitrad` trusts on `panel.sock`.
- A missing or silent socket gives 502. A proxy run without a panel route opens no connection to that socket.
- `PROTOCOL_VERSION` became 12.

### The `rakitrad` side (5.1d)

The full rules are in [ADR 0017](adr/0017-proxy-config.md#the-rakitrad-side).

- `rakitrad` sends a route table only when given `--proxy-uid <UID>`, the UID of the `rakitra-proxy` user (`0` is rejected). Without it, the start logs that no table is sent, so no app is reachable through the proxy. The installer (6.1) fills it in. The proxy socket defaults to `/run/rakitra/proxy/proxy.sock` and can be moved with `--proxy-socket <PATH>` (absolute, without `.` or `..`). With `--proxy-uid`, `rakitrad` also opens `panel.sock` in `--panel-dir <DIR>` (default `/run/rakitra/panel`; directory `2750 rakitrad:rakitra-proxy`), which serves only the proxy uid ([ADR 0022](adr/0022-panel-mode.md)). Without `--proxy-uid`, that socket is not created.
- Each domain becomes one route for the whole host (prefix `/`, no strip) to the port of its app's live instance. A domain of an app without a live instance is still sent, without an upstream, so its visitors get 503 instead of 404.
- The table is sent at startup, shortly after a domain is added or removed, shortly after an instance goes live (deploy or rollback), and every 30 seconds. Deleting an app needs no push: an app that still has domains cannot be deleted, so the table does not change.
- The revision starts at 1 on every `rakitrad` start and increases only when the table content changes. A periodic push with the same content carries the same revision, and the proxy answers `changed: false`.
- A failed push (including a proxy that answers `failed`, a proxy with a different UID, or a database that cannot be read) is logged as a warning once per run of failures; further failures go to the debug log and the recovery is logged once. Retries wait 1, 2, 4, 8, 16, then 30 seconds. A domain change or deployment during a wait triggers a new attempt at once.
- A server holds at most 2,000 domains ([amendment 5.1d-1](adr/0017-proxy-config.md#amendment-51d-1)), so even a table with the longest hosts is only about 752 KiB, under the 1 MiB frame limit. If a table still cannot be sent (for example because domains were added directly to the database), the failure is logged like any other and the proxy keeps its last table.

### TLS (5.3b)

The full design is in [ADR 0018](adr/0018-proxy-tls.md). Certificates are stored and sent by `rakitrad` ([below](#certificate-delivery-from-rakitrad-53d)), but exist only after ACME (5.4).

- The proxy accepts HTTPS on every `--listen-tls` address (repeatable, default `0.0.0.0:443`), with the same bind rules as `--listen`. ALPN offers HTTP/2 and HTTP/1.1.
- Certificates are stored one file per domain in `certificates/` under `--state-dir`. The file contains the unencrypted private key, so the proxy's `--state-dir` must not be part of an unencrypted backup. A directory that the proxy does not own, that other users can open, or that is a symlink stops the start. A damaged or missing file, at startup or while running, is logged once and skipped, then requested from `rakitrad` again. A file that cannot be read because of a system problem (for example running out of file descriptors) is tried again for the next visitor and also requested from `rakitrad` again. When a write fails, the temporary file is removed; if the removal also fails, the log says so.
- Failed handshakes (unknown or empty SNI, old TLS version, not TLS at all) go only to the debug log, so scanners do not flood the journal.
- A handshake must finish within 10 seconds and uses a connection slot from the moment it is accepted. The header read time starts after it.
- A request for a host outside the connection's certificate is answered with 421 before a route is looked up. A `*.example.com` certificate covers only one label below it.
- A replaced certificate applies to the next connections; open connections are not cut.

### Certificate delivery from `rakitrad` (5.3d)

- The task that sends the route table also sends certificates, on the same triggers and only after the table has been accepted. Each round sends the complete list of hosts and certificate ids, then the certificates reported missing, one by one. A proxy that lost a certificate file gets a replacement at the latest in the next 30 second round.
- A domain change or deployment during delivery does not wait for the remaining certificates: the new table goes first, then delivery continues. Each round still sends at least one certificate.
- A private key is opened from the database only when its certificate is requested. A certificate whose private key cannot be opened, or that the proxy rejects, is logged once as a warning and not retried until the domain gets a new certificate or `rakitrad` restarts. Other certificates are still sent.
- Other failures (proxy unreachable, write failed, database unreadable) are logged and retried with the same delays as the route table, counted separately. A certificate that the proxy failed to write does not hold back the next one; after 8 consecutive failures the rest wait for the next round.

### HTTP/2 (5.3c)

The design and numbers are in [ADR 0018](adr/0018-proxy-tls.md#http2).

- HTTP/2 exists only over TLS. Its requests go through the same checks, routing and forwarding as HTTP/1.1, and apps still receive HTTP/1.1.
- Each stream has its own time limits: the next 8 KiB of body within 30 seconds, the next 16 KiB of response within 60 seconds, and 60 seconds without a single byte. As in HTTP/1.1, the last limit does not apply while the proxy waits for the app. A stream that breaks a limit is cancelled with `RST_STREAM`; other requests on the connection continue.
- A stream held back by another stream on its connection gets its time again:
  - a response waiting for its turn on a slow network, as long as the connection takes at least 16 KiB of responses in that time. Time is granted again at most five times in a row, so a paused response beside a fast download is still cut after about 6 minutes;
  - a body that gets no room because four other bodies have not been consumed by the app. Those four fill the connection's receive window (256 KiB). Being full briefly (under 1 second) does not count.
- `Expect: 100-continue` is not answered with `100` in HTTP/2, because hyper does not provide it. Clients such as curl send the body themselves after a short wait.
- A connection that takes no bytes at all from the proxy is closed entirely, because no message, including `RST_STREAM`, can reach it any more.
- A connection without requests is closed after 60 seconds with `GOAWAY`. Requests already on their way are still served. `PING` does not extend the time.
- At most 1,024 requests are served at once across the whole proxy, and 256 per IP address (for IPv6, one /64), HTTP/1.1 and HTTP/2 together. The excess is answered with 503, without a body in HTTP/2 so unread responses do not pile up, and logged as a warning at most once a minute. Visitors behind one NAT or load balancer share one quota.
- HTTP/2 responses waiting to be read by visitors are summed across the whole proxy. Once they reach 2 MiB, each request may hold only one piece of response at a time. Downloads slow down during that time, but nothing is cut off and no request waits for another.
- Requests cancelled by the visitor are counted per connection, and the count drops by one every second. At 200 cancellations the connection receives `GOAWAY`: running requests are still answered and the browser uses a new connection for the next ones. At 400 the connection is cut. The cancel code does not matter. A body cancelled halfway never reaches the app as a complete body, even with `NO_ERROR`. Requests cut by the proxy for breaking a time limit, or whose response was cut by the app, are not counted.
- Trailers from the app are not forwarded, so gRPC is not supported yet. Browsers still open WebSockets over an HTTP/1.1 connection.
- `just h2spec` runs [h2spec](https://github.com/summerwind/h2spec) in strict mode against the release binary over TLS.

### Redirects and security headers (5.3e)

The design is in [ADR 0018](adr/0018-proxy-tls.md#redirects).

- An HTTP request to a domain with a valid certificate is answered with a 308 to the same HTTPS address, without a port number, so HTTPS must be reachable by visitors on port 443. Path and query are kept as they are. Domains without a certificate, or whose certificate is not yet valid or has expired, are still served over HTTP. Without `--listen-tls` there is no redirect to HTTPS.
- A domain with `--redirect-to` is answered with a 308 to its target: to HTTPS if the target certificate is valid, otherwise to HTTP, on the port the visitor used (except 443, which does not serve HTTP). A visitor already on HTTPS is never sent to HTTP. While the target has no valid certificate, the app answers directly on the original domain.
- Redirects are sent with `Cache-Control: no-cache`, so browsers do not keep using an old target after a redirect is changed or removed.
- The redirect happens before the app is contacted, so a domain whose app is not running is redirected too. A WebSocket opened with `ws://` to a domain with a certificate also gets a 308, and the browser does not follow it. Apps must use `wss://`.
- A CDN or load balancer that accepts HTTPS and then connects to Rakitra over HTTP will loop forever once the domain has a certificate here. Configure it to use HTTPS to the server.
- `X-Content-Type-Options: nosniff` and `Referrer-Policy: strict-origin-when-cross-origin` are added to every response that does not already carry them, except `101` and `304`. `Strict-Transport-Security: max-age=31536000` is added only over HTTPS, for domains with a valid certificate, on app responses and redirects. Proxy error pages do not carry it. A value from the app is always used, including `max-age=0` to turn HSTS off. A redirected domain has no app response, so remove the redirect first to turn HSTS off there.
- A request that cannot be parsed as HTTP is answered directly by hyper (400 or 431, no body) and does not carry these headers.

### Static sites (5.5b, 5.5c)

A route with the upstream `{"site": "<release-id>"}` is served directly by the proxy from `--sites-dir` (default `/srv/rakitra/sites`), one directory per release ([ADR 0020](adr/0020-static-sites.md)).

- Only GET and HEAD; other methods get 405 with `Allow: GET, HEAD`.
- The path is percent-decoded once. Empty names, `.`, `..`, names starting with a dot (except `.well-known`), NUL, control characters, `\`, non UTF-8 bytes and paths longer than 1,024 bytes get 404. The query is ignored.
- A path ending in `/` is answered with that directory's `index.html`. A directory without a trailing `/` gets a 308 to the address with `/`. There is no directory listing and no implicit extension.
- Files are opened with `openat2` (`RESOLVE_BENEATH`, `NO_SYMLINKS`, `NO_MAGICLINKS`) from the release directory, then checked to be regular files. The proxy refuses to start if the kernel has no `openat2` (Linux 5.6).
- `Content-Type` comes from a fixed extension table; `Accept-Ranges: none`; `Cache-Control: no-cache`. Files are read 64 KiB at a time on a separate thread (at most 8 reads at once, bounded by a semaphore), so RAM does not grow with file size. A file that shrinks while being read cuts the connection instead of ending as if complete.
- Without a readable `--sites-dir`, or when a release directory is gone: 503.
- **Compression.** The proxy does not compress on the fly. If `x.br` or `x.gz` exists beside `x` and `Accept-Encoding` names `br` (or `gzip`) without `q=0`, that file is sent with `Content-Encoding` and the `Content-Type` of `x`; `br` comes first. `*` and quality order are not read. `x` must exist: `x.br` alone is not served. `Vary: Accept-Encoding` is sent whenever a compressed variant exists, even if the client did not ask for it. A file requested by its own name (`/x.br`) is served as it is.
- **Revalidation.** Every response carries a strong `ETag` (`"<size>-<mtime>"`, with `-br` or `-gz` for compressed variants) and `Last-Modified`. `If-None-Match` (weak comparison, `*` accepted) or, without it, an `If-Modified-Since` exactly equal to our date is answered with 304 without a body, with `ETag`, `Cache-Control` and `Vary`.
- **Cache-Control.** `public, max-age=31536000, immutable` when the file name has a hexadecimal part of 8 or more characters between `.` or `-` before the extension (`app.3f9a1c2e.js`); otherwise `no-cache`.
- **404.html.** If the release has `404.html` at its root (at most 256 KiB, measured on the file sent, so `.br` and `.gz` variants count with their own size), it is the 404 response for every path not found, with the same compression rules, without `ETag` and with `no-cache`. Otherwise the proxy's built-in page is used.

### Worker connections (7.2)

On the HTTPS port, the proxy peeks at each connection's ClientHello (without consuming it, at most 4 KiB and 10 seconds). If ALPN `rakitra-agent/1` is offered, the raw bytes of the connection are passed to `agent.sock` in `--agent-dir` (default `/run/rakitra/agent`) and the proxy does nothing else; TLS, certificates and messages are handled by `rakitrad` ([ADR 0027](adr/0027-agent-channel.md)). Other connections proceed as usual. Without that socket, worker connections are closed.

## ACME and certificates

- Automatic HTTPS through ACME (Let's Encrypt, ZeroSSL): HTTP-01, TLS-ALPN-01 and **DNS-01** (wildcards and domains that do not point to the server yet).
- DNS-01 providers in the MVP, through the `DnsProvider` trait (crate `rakitra-dns`): Cloudflare, AWS Route 53, DigitalOcean, Hetzner, Google Cloud DNS, Vultr, Linode (Akamai), deSEC.
- Universal fallbacks: **RFC 2136** (BIND, PowerDNS, Knot) and **acme-dns** (CNAME delegation), so registrars without an API can still be used.
- Provider credentials are stored encrypted and scoped narrowly (for example a Cloudflare token with only `Zone:DNS:Edit` for that zone).
- HTTP-01 and TLS-ALPN-01 exist since 5.4 ([ADR 0019](adr/0019-acme.md)); DNS-01 since 9.1 ([ADR 0042](adr/0042-dns-01.md)): a third type for ordinary names and the only one for wildcards. `rakitrad` creates the TXT record through the provider that holds the deepest zone, waits until every authoritative name server shows it, and removes it whatever the outcome. A wildcard domain without a provider stays `needs_dns01`.
- The proxy is not an ACME client. `rakitrad` sends the list of active challenges (`Challenges`, at most 16, in memory only, forgotten 10 minutes after the last push). HTTP-01 is answered on the HTTP port for `GET` and `HEAD` `/.well-known/acme-challenge/<token>` with exactly the same Host and token, before route matching and the redirect to HTTPS, with `Content-Type: application/octet-stream`. TLS-ALPN-01 is answered when a handshake offers ALPN `acme-tls/1` and the SNI name has a challenge: the proxy uses the challenge certificate and closes the connection. Without a matching challenge `acme-tls/1` is never selected.
- ACME is off until the operator agrees to the CA's terms, and it needs `--proxy-uid`, because the proxy is what answers the CA. The agreement comes from `rakitra setup` or `rakitra acme enable`, which store it in the database for Let's Encrypt and take effect without a restart ([ADR 0044](adr/0044-acme-consent-from-cli.md)), or from the flags below, which win.
- `rakitrad` flags: `--acme-terms-agreed` (without it and without a stored agreement there is no order, and without `--proxy-uid` either, because the proxy is what answers the CA), `--acme-directory <URL>` (`https://`; default Let's Encrypt production), `--acme-email <address>` (optional, sent only to the CA), `--acme-ca-file <PEM>` (extra root, for test CAs such as Pebble). The last three flags are valid only together with `--acme-terms-agreed`.
- Automatic renewal 30 days before expiry, with backoff on rate limits. Certificate status and failures appear in the UI and trigger notifications.

## Extra security features

- **Built-in forward auth:** any application can be protected with a Rakitra login (SSO, MFA) with one toggle, which suits internal tools.
- **Scanner guard:** automatic blocking of common scan patterns (`/.env`, `/wp-admin` on non-WordPress apps, `/.git`) with a temporary ban (like fail2ban, but in the proxy).
- The admin panel can be bound **only** to the WireGuard interface.
- Protection against request smuggling (`Content-Length` against `Transfer-Encoding`), ambiguous duplicate headers, oversized headers and slowloris (header and body timeouts).

## Stack

`tokio`, `hyper` and `rustls` (no OpenSSL). The ACME client (`instant-acme`) lives in `rakitrad`, not in the proxy ([ADR 0019](adr/0019-acme.md)); the proxy only answers challenges. Pingora is worth considering later if heavier features are needed, but for the 512 MB target, plain hyper is lighter and easier to control.

Maps keyed by data from requests (host, header, IP) **must** use a DoS-resistant hasher (the default `SipHash`).
