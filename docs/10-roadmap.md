# 10 · Roadmap

Each phase has completion criteria. The next phase starts only after the criteria of the previous one are met and it has been released, unless the owner decides otherwise in an ADR.

## Phase 0: Foundations

- Cargo workspace following the layout in [01-architecture](01-architecture.md#repository-layout), `rust-toolchain.toml`, workspace lints
- `LICENSE` (AGPL-3.0), `SECURITY.md`, pull request and issue templates
- `rakitra-ipc` (versioned UDS protocol), initial SQLite schema, basic API
- `rakitra-helper` with a minimal allowlist
- `rakitra-testkit` and the fuzzing harness
- Complete CI following [dev/testing](dev/testing.md) and [dev/code-review](dev/code-review.md): fmt, clippy, tests, coverage of at least 95 %, mutation testing, `cargo deny`, changelog check
- `design/tokens.json` and the token generator

**Done when:** every CI gate runs and passes on `develop`, and `v0.1.0` is released.

## Phase 1: MVP (end-to-end native deployment, multi-server)

**Status:** complete, with no open debt (owner decision, 2026-12-27). `v0.2.0` was released on 2026-12-26. Details are in the [work plan](roadmap/fase-1.md).

- One-line installer (`get.rakitra.app`) and `rakitra setup` (`strict` and `standard` profiles, nftables)
- Tier 1 distributions: Debian, Ubuntu and Alpine, with `ServiceManager` for systemd **and** OpenRC plus `rakitra-run`, and system tests per distribution before a release ([gitflow](dev/gitflow.md#release))
- `rakitra-proxy`: routing, ACME HTTP-01 and **DNS-01 (all MVP providers, RFC 2136 and acme-dns)**, redirects, static files
- Native deployment: static, Node, Go and prebuilt binaries. Deploy from Git (GitHub and GitLab webhooks) and by upload
- **Multi-server:** main and agent roles, join tokens, mTLS, desired state cached on workers
- Encrypted environment variables, logs, zero-downtime deployment, rollback
- Authentication: password and TOTP, secure sessions, audit log
- Public and private panel modes (private through an SSH tunnel)
- Complete command line (a basic web UI follows in Phase 2)
- Minimum user documentation in `docs/` (installation, first deploy, troubleshooting)

Order of work inside the phase: single server on Debian and Ubuntu, then proxy and ACME, then installer and `rakitra setup`, then multi-server, then Alpine and OpenRC, then more DNS providers, then final testing, documentation and release. In this order each step is usable on its own.

**Done when:** on a 1 vCPU / 512 MB VPS, within the memory budgets, a Node app can be deployed to main and to a worker on Debian and Ubuntu, and a static site can be deployed to main on all three tier 1 distributions. Release `v0.2.0`.

Steps and progress: [roadmap/fase-1.md](roadmap/fase-1.md).

## Phase 2: Containers, server management, basic web UI

**Status:** released as `v0.3.0` on 2026-12-29. Containers come first (owner decision, 2026-12-27). Steps and progress: [roadmap/fase-2.md](roadmap/fase-2.md).

- Podman and Docker drivers, Dockerfile, Compose
- Connections between apps: declared app to app connections for native, Podman and Docker apps, with strict rules per app (optional, off by default)
- Management of Docker and Podman resources and of the native services of a server, with Rakitra's own encrypted secrets and configs and its own logs; Docker Swarm is left out
- Basic web UI (SvelteKit `adapter-static` in `web/`, assets embedded in `rakitrad` with a strict CSP, TypeScript client from OpenAPI, web lint gate and axe): login with TOTP, server overview, apps, deployments (live build logs), domains and TLS, env and secrets, servers, DNS, Docker and Podman resources, audit log, settings (panel access), active sessions, and a "Source" link (AGPL section 13)
- Terminal UI

## Phase 3: Full authentication and databases

Moved out of Phase 2 on 2026-12-27. Steps: [roadmap/fase-3.md](roadmap/fase-3.md). ADRs written before that date use the older phase numbers (their Phase 3 and later are now one higher).

- Passkeys, API tokens, RBAC
- Managed databases with S3 backups

## Phase 4: Remote access and SSO

- WireGuard server and `rakitra-vpn` (Linux and macOS)
- OIDC and GitHub SSO, device flow for the command line
- Forward auth in the proxy, scanner guard
- Tier 2 distributions (RHEL family, Fedora)

## Phase 5: Scale and ecosystem

- WireGuard mesh between servers, moving apps between servers
- One-click app templates, preview deployments per pull request
- Notifications (email, Telegram, Discord, webhook), monitoring and alerts
- Windows VPN client

## Phase 6: Landing page and documentation site

A public site at **rakitra.app**, built with the same stack (SvelteKit `adapter-static`) in `site/`, and deployed with Rakitra itself as a static site.

**Landing page (`rakitra.app`)**

- Hero: what Rakitra is and a one-line install command that can be copied
- The problem and an honest comparison (Dokploy, Coolify): only measured, reproducible numbers, with the method
- Main features: no mandatory Docker, security, multi-server, panel modes, VPN
- Screenshots of the web UI and terminal UI (light and dark)
- Security section: a short threat model and the vulnerability reporting policy
- Open source under AGPL-3.0, repository link, latest changelog
- Follows [07-web-ui-design](07-web-ui-design.md) and the logo system

**Documentation site (`docs.rakitra.app`)**

- Content source: Markdown in the repository (mdsvex), so documentation is reviewed in the same pull request as the code
- Sections: quick start, installation per distribution, concepts, guides (deploy, domains, DNS-01, databases, backups, multi-server, VPN), CLI reference (generated from `clap`), API reference (generated from OpenAPI), `rakitra.toml` reference, security, troubleshooting, changelog
- Documentation versioned per release (`/v0.2/`, `/latest/`)
- Offline search with Pagefind (static, no third-party service)
- English
- No third-party trackers. Analytics, if any, are self-hosted and cookie free

**Installer and releases**

- `get.rakitra.app` serves `install.sh` and its signature
- `releases.rakitra.app` serves binaries, checksums, signatures and SBOMs

**Done when:** Lighthouse scores 95 or higher in every category, axe reports no violations, every command example in the documentation is tested in CI (doc tests), and there are no dead links.
