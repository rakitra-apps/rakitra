# 0020 · Static sites: served by the proxy from a read only copy

- **Status**: Accepted
- **Date**: 2026-12-21
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-21, for the 5.5 plan and three choices inside it: files copied by the helper to `/srv/rakitra/sites`, the public folder being the source root with an optional `[static] dir`, and the scope "core + ETag/304 + `404.html`" ([Owner decisions](#owner-decisions)). Limit numbers, file name rules and table shapes are proposals of the maintainers inside that plan; the owner can correct them through an amendment.
- **Updates**: [ADR 0010](0010-native-runtime-systemd.md) (new helper requests), [ADR 0011](0011-deployments-and-releases.md) (deploys without instances), [ADR 0013](0013-rakitra-toml.md) (`[static]`), [ADR 0017](0017-proxy-config.md) (upstream kind), [02-runtime](../02-runtime.md)

## Context

[02-runtime](../02-runtime.md) promises that a static site needs no process: files are served by `rakitra-proxy`, so it costs 0 MB of RAM. That promise is not met yet. Detection recognizes `index.html` as type `static`, but the deploy engine refuses it ("comes in M5"), and the go live flow requires an instance with a port. Step 5.5 closes that gap. To decide:

- where site files live, and who may read them;
- how a static deploy goes live without an instance, and how rollback and retention work;
- how a route points to files instead of a port;
- serving rules: paths, compression, caching and error pages.

Constraints in force:

- The proxy is the process most exposed to the internet and runs as user `rakitra-proxy`. It may not read app source, env or data ([04-security](../04-security.md)).
- `/srv/rakitra/apps/<app>` is owned by `rakitrad` with group `rk-<app>` and mode `0750` ([ADR 0010](0010-native-runtime-systemd.md#amendment-app-directory-isolation)). The proxy is not a member of any app group.
- Proxy RAM at most 15 MB and binary at most 6 MiB still apply ([ADR 0018](0018-proxy-tls.md)).
- No `unsafe` ([CLAUDE.md](../../CLAUDE.md)). Outside paths are only used after being parsed into validated types.

## Options considered

### A. Where the proxy reads files from

1. **Directly from `releases/<id>`.** The proxy joins the `rk-<app>` group of every app. No new helper request, but the proxy can read the whole release (including non public files), and a new group only applies after the proxy restarts.
2. **A copy in `/srv/rakitra/sites/<app>/<release-id>`**, made by the helper, owned by root with group `rakitra-proxy`, read only. The proxy only sees the public folder. Needs one new helper request and disk space for the copy.

### B. Which folder is served

1. **The source root**, with an optional `[static] dir` in `rakitra.toml`.
2. **The source root only.** Source files outside the site become public too.

### C. Serving scope

1. **Core, ETag/304 and the site's own `404.html`.**
2. **Plus SPA fallback and Range.** More code and attack surface.
3. **Core only.**

## Decision

Options **A2, B1 and C1**. Details below.

### Layout

```
/srv/rakitra/sites/                     # root:rakitra-proxy, 0750, created by the installer (6.1) and by the helper if missing
  <release-id>/                         # root:rakitra-proxy, directories 0750, files 0640, never changes again
  .<release-id>.part/                   # a copy being made
```

- Only `root` and the `rakitra-proxy` group can enter. User `rk-<app>` and `rakitrad` cannot read or change it. `rakitrad` can only change it through the helper.
- The content of `<release-id>` is the content of the public folder (`dir`, or the source root), without other folders from the source.

### Helper requests

The helper allowlist gains two requests ([ADR 0010](0010-native-runtime-systemd.md)):

| Request | What the helper does |
|---|---|
| `publish_site { app, deployment, release, dir }` | Copies `/srv/rakitra/apps/<app>/sources/<deployment>/<dir>` to `sites/.<release>.part`, sets owner and mode, then `rename`s to `sites/<release>`. Idempotent: a leftover `.part` is removed first, and an existing release counts as success. |
| `remove_site { release }` | Removes `sites/<release>`. When an app is removed, `rakitrad` calls it for every static release of that app recorded in the database. |

- `app` is an `AppName`, `deployment` and `release` are typed ids, and `dir` is a `ReleasePath` ([06-interfaces](../06-interfaces.md)). The helper builds the path itself from those typed values.
- **The copy resists symlinks.** The source is opened from the app directory with `openat` and `O_NOFOLLOW` on every component. Only regular files and directories are copied. A symlink, an extra hard link, a device, FIFO or socket in the source fails the publish with `site_invalid`, not skipped silently. The source is read as root but owned by `rakitrad`, so this shape is what stops a compromised `rakitrad` from putting a symlink to `/etc/shadow` there.
- **Limits**: 2 GiB and 200,000 entries as for release copies ([ADR 0012](0012-builds-and-toolchains.md)), file names at most 255 bytes, depth at most 32, names without control characters. Violations fail the publish with `site_too_large` or `site_invalid`.
- File modification times are copied too (used for ETag and `Last-Modified`). A `dir` that does not exist or is not a directory fails the publish.
- `dir` is `null` when the public folder is the source root. The result is `Done`, or `Failed` with `site_invalid`, `site_too_large`, `not_rakitra` (the `sites` folder is not the helper's) or `io`. The `rakitra-proxy` group is read from `/etc/group` on every publish; without that group the publish fails with `io`.
- File names must be UTF-8, at most 255 bytes, without control characters. A file with another hard link is refused (`site_invalid`), as are sockets and FIFOs. FIFOs are opened with `O_NONBLOCK` so they are not waited on.
- `PROTOCOL_VERSION` rises to 10; `publish_site` uses a 600 second answer limit and one slot (`in_use` when busy): 5.5b already raised it and there is no release in between. Every request has a fuzz target for its message parsing ([ADR 0010](0010-native-runtime-systemd.md)).

### Data (migration `0018`)

| Table | Columns | Rules |
|---|---|---|
| `site_releases` | `release_id`, `dir` | Marks a release as static. Primary key, references `releases` with `ON DELETE CASCADE`. `releases.program` holds `index.html` (the detection marker file), without `args`. The `releases` table is not changed, because the `CHECK` on `program_kind` can only be changed by rebuilding a table referenced by other tables. |
| `sites` | `app_id`, `release_id`, `switched_at` | Replaces `instances` for static apps: the release currently live. `app_id` is the primary key. The public folder is in `site_releases.dir` ([amendment 5.5d-2](#amendment-55d-2)). |

- One app never has both `sites` and a `live` instance. The switch transaction ([ADR 0011](0011-deployments-and-releases.md)) replaces one with the other: a static deploy going live removes the `live` instance row (the instance is stopped after the switch, like an ordinary old instance), and a deploy with processes removes the `sites` row. So an app may change type between deploys.
- Rollback to a static release that was live before updates `sites` in one transaction without copying anything, because its directory still exists. A rollback across types uses the target type's path.

### Static deploy

The state machine stays ([ADR 0011](0011-deployments-and-releases.md)), but `starting` is skipped: `queued → building → switching → live`.

1. `building`: detect, read `rakitra.toml`, check that `<dir>/index.html` exists and is a regular file, create the `releases` row (and `site_releases`), then ask the helper to `publish_site`. A failure here is `build_failed` (invalid site content) or `helper_failed`. The `.part` copy is cleaned up.
2. `switching`: one transaction replaces `sites` and marks the deployment `live` ([ADR 0011](0011-deployments-and-releases.md#state-machine)).
3. Afterwards: a "table changed" signal to the route table sender, and retention removes old releases.

- **Retention** is the same as for ordinary apps (the last 5 releases that were live, plus the live one). For static releases, the helper `remove_site` removes the directory in `sites/`.
- **Recovery at start**: directories in `sites/` without a `releases` row, and all `.part`, are removed through the helper. A `sites` row whose directory is missing is logged as an error and its route is sent without upstreams (503), not a misleading 404.
- **`rakitra.toml`**: a new table `[static]` with one key, `dir` (`ReleasePath`, default the source root). `[static]` is only valid for type `static`, as `[node]` and `[go]` are for their types. A `dir` that is not a directory, or has no `index.html`, is refused at detection with a message naming the path. With `build = "auto"`, the presence of `[static]` selects type `static` when `<dir>/index.html` exists.
- There is no build: static source is the finished result. Static sites that need a build (bundler) use type `node` and its build output folder, and using `dir` for that is a separate proposal outside 5.5.

### Route: the `files` upstream

A new upstream kind in the route table ([ADR 0017](0017-proxy-config.md#route-table)):

```json
"upstreams": [{"site": "0193a0b8-7c00-7000-8000-0000000000aa"}]
```

- `site` holds a release id (`ReleaseId`, a `Copy` type like the other `Upstream` variants). The proxy builds the path `<sites-dir>/<release>` itself, so no path comes over the wire. `--sites-dir` (default `/srv/rakitra/sites`) is used by the proxy.
- A route with a `site` upstream holds exactly that one upstream, not mixed with `loopback`. `strip_prefix` must be `true` (file paths are computed from the prefix). A table that violates this is refused entirely like other rules.
- A static route without a live release is still sent without upstreams, so visitors get 503 ([ADR 0017](0017-proxy-config.md#route-table)).
- `PROTOCOL_VERSION` rises.
- On the `rakitrad` side: the table is built from `domains`, `instances` (`live`) and `sites`. A static deploy going live and a rollback to a static release trigger the "table changed" signal.

### Serving rules in the proxy

**Methods and paths**

- Only `GET` and `HEAD`. Other methods are answered `405` with `Allow: GET, HEAD`. `HEAD` is the same as `GET` without the body.
- The path is percent decoded once. A result with a NUL byte, `\`, invalid UTF-8 or more than 1,024 bytes is answered `404`. Empty, `.` and `..` segments after decoding are answered `404`: paths are never normalized, only refused.
- A segment starting with `.` is answered `404` (dotfiles), except `.well-known`.
- Query and fragment are ignored when looking up files.
- A path ending in `/` serves `index.html` in that directory. A path pointing at a directory without `/` is answered `308` to the path with `/`. There is no directory listing.
- There is no implicit extension (`/about` does not open `/about.html`).

**Opening files**

- A file is opened with `openat2` from the release directory file descriptor with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS`, then checked with `fstat`: it must be a regular file. There is no fallback path. If the kernel refuses `openat2` (`ENOSYS`), the proxy refuses to start with a clear message rather than falling back to unprotected opening. Kernel 5.6 or newer, which every tier 1 distro satisfies.
- This check is layered on top of a copy that has no symlinks anyway. The `sites/` directory is root owned, but the proxy still does not trust it.
- File reads are limited by a semaphore (8 concurrent reads, 64 KiB buffer) on top of the runtime's blocking pool, so the limiter does not take the thread pool from other users and proxy RAM does not depend on the number of connections. The numbers are locked in `just budget` in 5.5b.

**Response headers**

- `Content-Type` from a fixed extension table (about 40 common extensions: html, css, js, mjs, json, svg, png, jpg, webp, avif, gif, ico, woff2, woff, ttf, txt, xml, wasm, pdf, mp4, webm, mp3 and the like). Text types use `; charset=utf-8`. Other extensions: `application/octet-stream`. The proxy does not sniff content, and `X-Content-Type-Options: nosniff` is already the default ([ADR 0018](0018-proxy-tls.md)).
- `Content-Length` is always present. `Accept-Ranges: none`, and the `Range` header is ignored (full `200` answer).
- A strong `ETag` from size and modification time (`"<size-hex>-<mtime-hex>"`, with suffix `-br` or `-gz` for compressed variants) and `Last-Modified`. `If-None-Match` takes priority over `If-Modified-Since`. A match means `304` without a body, with `ETag`, `Cache-Control` and `Vary`.
- `Cache-Control`: `public, max-age=31536000, immutable` when the file name contains a hexadecimal segment of 8 or more characters separated by `.` or `-` before the extension (`app.3f9a1c2e.js`, `main-3f9a1c2e.css`). Otherwise `no-cache`, meaning always revalidated with the ETag. The heuristic is deliberately narrow: wrongly treating a hashed looking name as unchanging costs more than the reverse.

**Compression**

- The proxy does not compress on the fly (RAM and CPU). It only picks files the site already compressed: for `x`, if `x.br` exists and `Accept-Encoding` allows `br`, `x.br` is used. Otherwise `x.gz` for `gzip`. Otherwise `x` as it is.
- `.br` or `.gz` files must be regular files in the same directory. The answer uses the `Content-Type` of `x`, `Content-Encoding` and `Vary: Accept-Encoding`. `Vary` is sent whenever a compressed variant of `x` exists, including when the client did not ask.
- `q=0` refuses, and `identity` or no header means no compression. A direct request for `x.br` or `x.gz` is served as an ordinary file.

**Error pages**

- `404.html` at the root of the public folder, if present, is served with status `404` for paths not found, with the same header and compression rules. Otherwise the proxy's built in error page ([ADR 0017](0017-proxy-config.md)).
- `405`, `400`, `414` and `500` use the proxy's built in pages. `404.html` is limited to 256 KiB, and a larger one is ignored (built in page).
- A read failure in the middle of a response (file gone, I/O) drops the connection and is logged, rather than producing a truncated answer that looks valid.

**Limits and common headers**

- Limits, timeouts, minimum write rate and default headers ([ADR 0017](0017-proxy-config.md), [ADR 0018](0018-proxy-tls.md)) apply as for app responses.
- The access log uses the same recording as ordinary routes and does not include the query.

### Deliberately not there yet

- Range requests, SPA fallback and implicit extensions (owner decision; added through an amendment if asked).
- On the fly compression, directory listings, per site headers (`_headers`) and per site redirects.
- Static sites with a build step.

## Consequences

- A static site uses no process, port or app RAM. The cost: one copy per release on disk (at most 6 releases times the public folder size).
- Privilege boundary: the helper gets two new requests that read a `rakitrad` owned tree as root. Symlink free copying and size limits are requirements, and both have negative tests (symlink, hard link, device, odd names, tree too large) and fuzz targets.
- The proxy cannot read anything outside `sites/`, and cannot write there.
- A static deploy does not touch `releases/<id>`, `current` or systemd units, so the 3.3 recovery is unchanged for ordinary apps.
- The installer (6.1) must create `/srv/rakitra/sites` and the `rakitra-proxy` group. Until then, the helper creates the `sites` directory if missing and fails with a clear message if the group does not exist.
- Documents updated with the code (5.5b to 5.5e), not with this ADR: [02-runtime](../02-runtime.md) (layout, deploy flow), [06-interfaces](../06-interfaces.md) (`[static]`, names and paths), [08-data](../08-data.md) (new tables), [04-security](../04-security.md) (helper and proxy surface).

## Amendment 5.5b

While writing the code it turned out that `AppName` is not `Copy` (it wraps a `Box<str>`), while `Upstream` must be `Copy` so the router can pick it without allocating. Because release ids are already unique across the installation, the app name does not need to be in the path. The changes:

- The layout becomes flat: `sites/<release-id>`. The `remove_site` request only holds `release`.
- The upstream becomes `{"site": "<release-id>"}`. No path comes over the wire, as before.
- The proxy refuses to start if the kernel has no `openat2` (Linux 5.6+), because that is the only way to open files without following symlinks and without leaving the release.
- The proxy uses `rustix` (feature `fs`) for `openat2`. The crate is already in the dependency graph and `unsafe` stays forbidden, so this is the way to make the call without `unsafe`. Adding it as a proxy dependency and enabling the `fs` feature was approved by the owner (2026-12-21), together with the `proxy_site_path` fuzz entry in CI and two mutation exclusions in `.cargo/mutants.toml`.
- A request to a route prefix without a trailing `/` (`/docs` for a site at `/docs`) and to a directory without `/` is answered 308 to the same address with `/`.

## Amendment 5.5d-2

While writing the data layer, two things changed the sketch above:

- `dir` lives in `site_releases`, not in `sites`. A rollback to an old release must know the folder of each release, while `sites` only points at the live one. `sites` holds `app_id`, `release_id`, `switched_at`. `dir` is NULL when the public folder is the source root, and uses the same path `CHECK` as `releases.program`. The foreign key `sites.release_id` references `site_releases` with `RESTRICT`, so a program release cannot be served as a site.
- The `switching` state is not added. Adding a value to the `CHECK` on `deployments.state` means rebuilding a table referenced by others. A static deploy uses `starting` for the gap between its release being stored (`site_built`) and the switch (`go_live_site`): `queued → building → starting → live`. The behaviour is the same, with one name fewer.
- Retention never removes a release being served by `sites`, as with releases run by instances. `go_live_site` reports the pruned releases so `rakitrad` asks the helper to remove them.

## Amendment 5.5d-3

- `site_releases` rows disappear when the app is removed (`ON DELETE CASCADE`), so `rakitrad` no longer knows which releases' files should be removed. A third request closes that gap: `prune_sites { keep }` removes everything in `sites` that is not in `keep` (at most 1024 ids, more are refused at parse time), including leftover `.<release>.part` and entries that are not release directories. Symlinks are removed without being followed. The helper uses the same slot as `publish_site` and `remove_site` (`in_use` when busy); a `sites` folder that does not exist yet counts as done. `PROTOCOL_VERSION` rises to 11.
- `rakitrad` calls it once at the end of recovery at start, with all ids in `site_releases` as the keep list. That reclaims files left by a crash between copying and recording, and files of apps removed since the last start. While running, `prune_sites` is not called: a publish that has finished but is not recorded yet would be removed. As a result, a removed app's site files are only freed at the next start.
- Nothing is removed when the keep list cannot be read, exceeds 1024, or is empty: a new database or one of another installation knows no sites at all, and removing on a guess would take down live sites. The last site's files are only freed once another site exists.
- The sentence above "the route is sent without upstreams when the folder is missing" cannot be fulfilled by `rakitrad`, because the `sites` folder is unreadable to it. The route is still sent and `rakitra-proxy` answers 503 for a missing release folder.

## Owner decisions

- 2026-12-21: files are copied by the helper to `/srv/rakitra/sites` (not read from `releases/`), the public folder is the source root with an optional `[static] dir`, and the 5.5 scope is the core, ETag/304 and the site's own `404.html`. Range and SPA fallback are deferred.
