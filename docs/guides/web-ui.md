# Web UI

The web UI is part of `rakitrad`; there is nothing extra to install.

## Open it

While the panel is private, forward the server's local socket over SSH and open <http://localhost:8080>:

```sh
ssh -L 127.0.0.1:8080:/run/rakitra/rakitrad/api.sock user@your-server
```

The SSH user must be in the `rakitra` group.

To reach the panel on its own domain, point a DNS record at the server and run:

```sh
rakitra panel domain panel.example.com
rakitra panel mode public
rakitra panel confirm                      # through the panel domain, within 5 minutes
```

A public panel needs a valid certificate and at least one owner with TOTP. Without the confirmation the panel goes back to private by itself.

## What is on each page

| Page | What you do there |
|---|---|
| Overview | See the server's use of CPU, memory and disk |
| Projects | Create projects, environments and apps |
| An app | Deploy and roll back, watch build output and logs, and set domains, env vars, the Git source and connections |
| DNS providers | Add the providers that wildcard domains use |
| Containers | Docker and Podman of a server: containers, pods, images, volumes, networks, stacks, registries, secrets and configs, and a terminal inside a container |
| Services | The server's own services |
| Servers | The servers apps run on |
| Audit log | Who changed what |
| Settings | The panel's address and access |
| Account | Your password, TOTP and sessions |

The containers and services pages show only what the [server management](server-management.md) level allows. A level can be lowered from the panel, never raised.

## Source code

Rakitra is licensed under the AGPL-3.0. The panel links to the source of the running version.
