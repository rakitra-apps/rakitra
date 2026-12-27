# Rakitra documentation

This folder is the source of truth for Rakitra's design. Code follows the documents. When code has to differ, update the document (or write an ADR) in the same pull request.

## User guides

| Guide | What it covers |
|---|---|
| [Installation](guides/installation.md) | Install on a server, secure it, connect the command line, add workers |
| [First deploy](guides/first-deploy.md) | Apps, sources, environment variables, domains, rollback |
| [Containers](guides/containers.md) | Images, Dockerfiles, Compose, Docker, safety defaults |
| [Connections between apps](guides/connections.md) | Which app may reach which, strict mode |
| [Server management](guides/server-management.md) | Docker, Podman and the server's services |
| [Web UI](guides/web-ui.md) | Open the panel and what each page does |
| [Terminal UI](guides/terminal-ui.md) | `rakitra tui` and its keys |
| [Troubleshooting](guides/troubleshooting.md) | Common failures and how to fix them |

## Product and architecture

| No. | Document | What it covers |
|---|---|---|
| 00 | [Overview](00-overview.md) | Vision, design principles, decisions |
| 01 | [Architecture](01-architecture.md) | Binaries, how they communicate, multi-server, repository layout |
| 02 | [Runtime](02-runtime.md) | Native and container runtimes, deployment, resource budgets |
| 03 | [Proxy](03-proxy.md) | `rakitra-proxy`, ACME, DNS-01 |
| 04 | [Security](04-security.md) | Server hardening, authentication, authorization, secrets, supply chain |
| 05 | [Remote access](05-remote-access.md) | HTTPS, SSH tunnel, WireGuard |
| 06 | [Interfaces](06-interfaces.md) | Command line, terminal UI, configuration as code |
| 07 | [Web UI design](07-web-ui-design.md) | Design tokens, typography, logo, components, accessibility |
| 08 | [Data](08-data.md) | SQLite, schema, migrations, backups |
| 09 | [Platform support](09-platform-support.md) | Distributions, init systems, CPU architectures |
| 10 | [Roadmap](10-roadmap.md) | Phases 0 to 6 |
| 11 | [Risks](11-risks.md) | Risks and how they are reduced |
| - | [Phase 1 plan](roadmap/fase-1.md) | Steps, checklist and progress |
| - | [Decision records](adr/README.md) | Architecture decision records (ADRs) |

## Development process

| Document | What it covers |
|---|---|
| [Contributing](../CONTRIBUTING.md) | Roles, workflow, communication, sign-off |
| [Git workflow](dev/gitflow.md) | Branches, commits, merges, releases, versioning |
| [Changelog policy](dev/changelog.md) | When and how to record a change |
| [Coding standards](dev/coding-standards.md) | Rust, Svelte and TypeScript, shell, dependencies |
| [Testing](dev/testing.md) | Coverage target, test layers, the catalogue of edge cases |
| [Code review](dev/code-review.md) | Automated gates, self-review, owner approval |

## Language

Everything in this repository is written in English. Interface text in the command line, terminal UI and web UI is designed for translation from the start.
