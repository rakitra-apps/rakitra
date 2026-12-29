# 0054 · Web UI: embedding, serving and private access

- **Status**: Proposed
- **Date**: 2026-12-28
- **Proposed by**: Claude Code
- **Approved by**: the owner approved the recommended options of M4 in advance (2026-12-28); this record was not reviewed on its own

## Context

[07-web-ui-design](../07-web-ui-design.md) fixes the stack. Still open: how `rakitrad` serves the pages, how the owner reaches them while the panel is private ([ADR 0022](0022-panel-mode.md)), and what a browser on `api.sock` changes.

## Decision

### Embedding and serving

- `web/` builds to `web/build`, which `rust-embed` puts into `rakitrad` with the `gzip` and `br` forms. A build of the Rust code without it works and serves no page, so `cargo` needs no Node. `just build` builds the pages first.
- A `GET` or `HEAD` that is no route and not under `/v1` gets the file of that name, else `index.html`. A missing file under `_app/` is `404`.
- Files under `_app/immutable/` are kept for a year, the rest are revalidated with an `ETag`. API answers stay `no-store`.
- The content security policy is the one the build writes into `index.html`, sent as a header too with `frame-ancestors 'none'`. It allows the panel's origin only: no inline script except the hashed start script, no inline style, no `eval`.

### Components

Components follow shadcn/ui in look and naming and are built on native elements (`<dialog>`, `<select>`, `<details>`). shadcn-svelte's base library, bits-ui, positions elements with `style` attributes, which the policy refuses. It is added only if a component cannot be built natively.

### Private access

While the panel is private, the browser reaches `api.sock` through SSH:

```
ssh -L 127.0.0.1:8080:/run/rakitra/rakitrad/api.sock user@server
```

The pages are then at `http://localhost:8080`. Browsers treat `localhost` as a secure context, so the `__Host-` session cookie works. The SSH user needs access to the socket (the `rakitra` group).

### Requests on `api.sock`

Root on this socket without a session is the emergency path. A tunnel lets a browser reach it, so `api.sock` now answers `403` when:

- `Host` is sent and is not `rakitra`, `localhost`, `127.0.0.1` or `[::1]`, with or without a port (a name that resolves to the loopback address, DNS rebinding);
- `Origin` is sent and is not `http://` followed by that `Host` (another site's page).

The CLI sends `Host: rakitra` and no `Origin`.

## Options considered

- **A TCP listener on `127.0.0.1`**: no SSH socket forwarding needed, but every user and process of the host could reach the API. Rejected.
- **A separate web server or process**: one more binary and unit for static files. Rejected.
- **Sessions required from root on a tunnelled request**: the server cannot tell a tunnel from the CLI. The header checks are what a browser cannot get around.

## Consequences

- A tunnel run as root puts the emergency operations within reach of anyone who can open the forwarded port on the owner's machine. Run it as a normal user in the `rakitra` group.
- Release builds need Node and pnpm.
