# 00 · Overview

> Rakitra is a self-hosted PaaS (in the same class as Dokploy and Coolify) that is lightweight, secure by default, and **does not require Docker**.
> License: **AGPL-3.0** · Website: **rakitra.app** · Concept version: v0.3

This page describes the goals and the decisions behind the project. It describes the full product, including parts planned for later phases. For what exists today, see the [README](../README.md) and the [roadmap](10-roadmap.md).

## Vision

One platform to deploy and manage applications, databases, domains and TLS on your own servers. It must be comfortable on the smallest VPS (1 vCPU, 512 MB of RAM) and safe from the first installation.

## Design principles

1. **Secure by default.** The default configuration is safe. Anything looser has to be turned on deliberately.
2. **Lightweight.** Rakitra's own components use less than about 50 MB of RAM in total when idle. The rest belongs to your applications.
3. **Docker is optional.** Apps can run natively (systemd or OpenRC), in containers (Podman or Docker), or a mix of both.
4. **One API, three interfaces.** The command line, terminal UI and web UI use the same API, so their features stay equal.
5. **The data plane survives the control plane.** If `rakitrad` crashes or is being upgraded, the proxy and your apps keep serving traffic.
6. **Least privilege.** No large component runs as root.

## The problems Rakitra sets out to solve

| Aspect | Dokploy | Rakitra |
|---|---|---|
| Runtime | Docker (Swarm) is required | Native systemd or OpenRC, Podman or Docker, chosen per app |
| Internal database | PostgreSQL and Redis | Embedded SQLite (WAL) |
| Reverse proxy | Traefik, with far more features than are used | `rakitra-proxy`, only the features that are needed, configured directly by the control plane |
| Minimum requirements | About 2 GB of RAM recommended | Target of 1 vCPU and 512 MB of RAM |
| Panel access | Panel open on a public port (3000 by default) | Public mode (443 with strong authentication) or private mode (SSH tunnel or VPN only) |
| Privileges | The panel can reach the Docker socket, which is equivalent to root | Unprivileged control plane; root operations go through a small helper with an allowlist |
| Server hardening | Out of scope | Part of setup: firewall, SSH, automatic updates |
| Remote access | Web UI | Web UI, CLI or TUI over HTTPS, SSH tunnel or WireGuard, with one identity |

## Decisions

Product decisions approved by the owner. New decisions are recorded as [ADRs](adr/README.md).

| # | Topic | Decision |
|---|---|---|
| 1 | License | **AGPL-3.0**. Contributions use the **DCO** (`Signed-off-by`). Offering a commercial dual license later would require a CLA, which has to be decided before the first external contribution is accepted |
| 2 | Multi-server | **Part of the MVP** ([01-architecture](01-architecture.md#multi-server)) |
| 3 | DNS-01 providers | **Part of the MVP** ([03-proxy](03-proxy.md#acme-and-certificates)) |
| 4 | Distributions | **Cross-distribution**, including Alpine with OpenRC ([09-platform-support](09-platform-support.md)) |
| 5 | Domain | **rakitra.app** (replaced rakitra.org on 2026-12-10, DNS on Cloudflare): `get.rakitra.app` (installer), `docs.rakitra.app` (documentation), `releases.rakitra.app` (binaries and signatures) |
| 6 | Panel modes | **Public and private are both supported**, chosen at setup and changeable at any time. Defaults: `strict` is private, `standard` is public with MFA ([04-security](04-security.md#panel-modes-public-and-private)) |
| 7 | Process | Changes follow the [contribution rules](../CONTRIBUTING.md). The owner approves merges and releases |
| 8 | Branching | **Gitflow** ([dev/gitflow](dev/gitflow.md)) |
| 9 | Changelog | Every change that users need to know about is recorded in `CHANGELOG.md` ([dev/changelog](dev/changelog.md)) |
| 10 | Quality | Coverage of at least 95 %, all tests passing, positive, negative and edge case tests ([dev/testing](dev/testing.md)) |
| 11 | Landing page and docs site | Phase 5 ([10-roadmap](10-roadmap.md#phase-5-landing-page-and-documentation-site)) |
| 12 | Repository layout | **One repository without submodules** ([ADR 0001](adr/0001-monorepo.md)) |

## Glossary

| Term | Meaning |
|---|---|
| **Control plane** | `rakitrad`: keeps state, accepts commands, runs deployments |
| **Data plane** | `rakitra-proxy` and your apps: everything that serves traffic |
| **Main / worker** | The primary server (holds the database and the panel) and additional servers (agents) |
| **Panel** | The Rakitra web UI and API |
| **App** | An application you deploy (web, API or background worker) |
| **Release** | The immutable build result of one deployment |
| **ADR** | Architecture Decision Record, a note about one technical decision |
