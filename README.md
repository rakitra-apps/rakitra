# Rakitra

Rakitra is a self-hosted platform for deploying applications to your own servers, with domains and TLS certificates handled for you. It is built for small machines (1 vCPU and 512 MB of RAM), ships with secure defaults, and **does not require Docker**.

> **Status:** `v0.2.0` is not released yet. The command line and API described here are implemented on the `develop` branch. The terminal UI, web UI, containers and managed databases are planned for later phases. See the [roadmap](docs/10-roadmap.md).

## What works today

- Deploy Node.js, Go, prebuilt binary and static site projects, from a Git repository or a local directory.
- Run apps natively under systemd or OpenRC.
- Deploy without downtime and roll back to an earlier release.
- Route traffic through Rakitra's own proxy, with certificates from ACME (HTTP-01 and DNS-01).
- Add worker servers that connect to the main server over mutual TLS.
- Sign in with a password and TOTP, with an audit log of administrative actions.

## Design goals

- **Docker is optional.** Native services come first; container runtimes are a later phase.
- **Small footprint.** SQLite is embedded and the proxy is part of the project. Each component has a memory budget that is measured, not assumed.
- **Secure from the first run.** The control plane does not run as root, privileged work goes through a small helper, and the panel can be kept reachable only over SSH.
- **One API.** Every client talks to the same API.

## Documentation

| If you want to | Read |
|---|---|
| Install Rakitra | [Installation](docs/guides/installation.md) |
| Ship your first app | [First deploy](docs/guides/first-deploy.md) |
| Fix a problem | [Troubleshooting](docs/guides/troubleshooting.md) |
| Understand the design | [Documentation index](docs/README.md) |
| Contribute | [Contributing](CONTRIBUTING.md) |
| See what changed | [Changelog](CHANGELOG.md) |
| Report a vulnerability | [Security policy](SECURITY.md) |

## License

[AGPL-3.0](LICENSE)
