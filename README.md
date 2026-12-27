<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="design/brand/horizontal/logo-horizontal-dark.svg">
    <img src="design/brand/horizontal/logo-horizontal-light.svg" alt="Rakitra" width="320">
  </picture>
</p>

<p align="center">
  <strong>A self-hosted platform for deploying apps to your own servers, small ones included.</strong><br>
  Domains and TLS certificates are handled for you. Docker is not required.
</p>

<p align="center">
  <a href="docs/guides/installation.md">Installation</a> ·
  <a href="docs/guides/first-deploy.md">First deploy</a> ·
  <a href="docs/README.md">Documentation</a> ·
  <a href="docs/04-security.md">Security</a> ·
  <a href="docs/10-roadmap.md">Roadmap</a>
</p>

> [!IMPORTANT]
> Rakitra is in active development. `v0.2.0` is the first release with the features below, and there has been no third-party security audit. Try it on a test server, not on one you depend on.

## Why Rakitra

- **Fits a small server.** The target is 1 vCPU and 512 MB of RAM. SQLite is embedded, the reverse proxy is part of the project, and each component has a memory budget that is measured.
- **No Docker needed.** Apps run as native processes under systemd or OpenRC, each with its own system user and resource limits.
- **Secure by default.** The control plane does not run as root. Privileged work goes through a small helper with a fixed list of allowed operations. The panel can stay reachable only over SSH.
- **One API.** The command line uses the same HTTP API that any other client would.

## What it does today

| Area | Features |
|---|---|
| Deploy | Node.js, Go, prebuilt binaries and static sites, from Git or a local directory. Push-to-deploy with GitHub and GitLab webhooks |
| Release | Health checked, zero downtime switch to the new release, and rollback to an earlier one |
| Traffic | Built-in proxy with HTTP/1.1, HTTP/2 and WebSocket, automatic certificates over ACME, wildcard certificates through DNS-01 |
| Servers | A main server plus workers that connect to it over mutual TLS |
| Access | Password and TOTP sign-in, server-side sessions, audit log |
| Secrets | Environment variables encrypted at rest with XChaCha20-Poly1305 |

**Not there yet:** web UI, terminal UI, Docker and Podman containers, managed databases, teams and roles. They are planned for later phases of the [roadmap](docs/10-roadmap.md).

## A deploy, start to finish

```sh
rakitra project create shop
rakitra environment create shop production
rakitra app create web -p shop -e production --memory 256M
rakitra git set web https://github.com/you/shop.git --branch main
rakitra deploy web
rakitra domain add web shop.example.com     # the certificate is issued automatically
rakitra logs web -f
```

The full walkthrough is in [First deploy](docs/guides/first-deploy.md).

## Supported servers

| Distribution | Service manager |
|---|---|
| Debian 12 and 13 | systemd |
| Ubuntu 22.04 and 24.04 | systemd |
| Alpine 3.25 | OpenRC |

x86_64 is tested in virtual machines. aarch64 builds are planned for the release but have not been tested on real hardware. OpenRC offers weaker isolation than systemd; the differences are listed in [platform support](docs/09-platform-support.md#features-that-differ-on-openrc).

## Measured footprint

RAM used by the whole virtual machine while idle, operating system included (2026-12-26):

| Platform | 1 vCPU / 512 MiB | 2 vCPU / 2 GiB |
|---|---|---|
| Rakitra | 76 MiB | 218 to 223 MiB |
| Dokploy 0.32.0 | 321 to 323 MiB | 564 to 580 MiB |
| Coolify 4.7.13 | could not be used | 977 to 1,000 MiB |

These numbers come from our own lab on a single machine, over plain HTTP, with default settings. Rakitra does not win every test: its default limit of 256 connections per address refuses traffic that Traefik accepts. Read the [full comparison and its limits](docs/benchmark/comparison.md), which also shows how to repeat it.

## Security

- Rakitra's own code contains no `unsafe` Rust, and the compiler is set to forbid it. Dependencies are not covered by this.
- Release archives are signed with cosign, and the installer refuses to install anything it cannot verify.
- Parsers that face untrusted input are fuzzed.
- The [Phase 1 security report](docs/security/phase-1-report.md) lists what was tested, what was fixed, and the risks that remain.

Please report vulnerabilities privately, as described in the [security policy](SECURITY.md).

## Build from source

You need Git, a C toolchain and [rustup](https://rustup.rs). The Rust version is pinned in [rust-toolchain.toml](rust-toolchain.toml).

```sh
git clone https://github.com/rakitra-apps/rakitra.git
cd rakitra
git switch develop
cargo build --release
```

To install on a server, follow the [installation guide](docs/guides/installation.md).

## Documentation

| If you want to | Read |
|---|---|
| Install Rakitra | [Installation](docs/guides/installation.md) |
| Ship your first app | [First deploy](docs/guides/first-deploy.md) |
| Run containers | [Containers](docs/guides/containers.md) |
| Manage Docker, Podman and services | [Server management](docs/guides/server-management.md) |
| Fix a problem | [Troubleshooting](docs/guides/troubleshooting.md) |
| Understand the design and the decisions behind it | [Documentation index](docs/README.md) |
| See what changed | [Changelog](CHANGELOG.md) |

## Contributing

Bug reports, documentation fixes and code are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md), which explains the branch model, the commit format and the sign-off.

## License

Rakitra is licensed under [AGPL-3.0](LICENSE).
