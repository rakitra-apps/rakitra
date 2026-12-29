# 0047 · Docker apps: the helper runs the `docker` command

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-27

## Context

[ADR 0045](0045-container-runtime.md) decided that Docker is supported beside rootless Podman, through the `docker` command and without adding `rakitrad` to the `docker` group. Step 1.6 has to fix what a Docker instance looks like under systemd, which user the container runs as, and how an image built by Podman reaches Docker.

## Decision

The owner approved these:

- The helper runs `/usr/bin/docker` with fixed arguments made from a typed spec. There is no client library and nothing else talks to the Docker socket.
- A container runs as the user and group IDs of `rk-<app>`, with every capability dropped and a network of its own app. An app cannot opt out: the writable root and added capabilities of Podman apps are refused.
- Docker runs images and Dockerfiles. Compose apps run on Podman only.
- Images are always built by rootless Podman, also for Docker apps.
- Rakitra neither installs nor configures Docker.

### How an instance runs

An instance is a systemd unit whose `ExecStart` is an attached `docker run --rm --init`. systemd starts, stops and restarts it, so Docker's restart policies are not used. The unit sends the app's output to the journal (`--log-driver=none`, so Docker keeps no second copy), publishes the port on `127.0.0.1` only, and sets the memory, CPU and process limits on the container. The unit runs as root, because only root may open the Docker socket; its own sandbox leaves it that socket and little else.

`docker` is always called with `--host=unix:///var/run/docker.sock` and `--config=/nonexistent`, so no context or credentials of the host's root user change what it does.

### Images

A pulled image is tagged `localhost/rakitra/<app>:pulled-<digest>` and the release runs that tag. An image built by Podman is piped from `podman save` into `docker load`, with no file between them that the app's user could change. Docker may give the loaded image another ID than Podman had, so the release records the ID Docker reports and runs `sha256:<id>`. Cleaning up removes only the app's own tags.

### Which apps use Docker

`rakitra app create … --engine docker` with `--image` or `--container`; the API takes `"engine": "docker"`. It cannot be changed later. A file `/etc/rakitra/env/<app>.docker` tells the helper that an app has something in Docker to remove.

These are defaults Claude Code took, which the owner may change: `--init` in every container, `--pids-limit=128`, `--memory-swap` equal to the memory limit, and no `rakitra.toml` key for the engine.

## Measurements (2026-12-27)

A unit written by hand, on Docker 29.1.3 (Ubuntu 24.04) and 20.10.24 (Debian 12): it restarts after `docker kill`, stops quickly, leaves no container behind, keeps multiline environment values, binds port 80 as a user other than root, and cannot reach the host's loopback. An instance costs about 8 to 12 MB for the `docker` client, 11 MB for `containerd-shim` and 3 to 4 MB for `docker-proxy`. The daemons take 80 to 110 MB on top. The helper's own code has not run against a Docker daemon yet, and there is no system test scenario for it; that has to happen before the release.

## Consequences

- An image must work as a user other than root with a read-only root filesystem.
- **Docker older than 28.0 lets other machines on the same network segment reach a port published on `127.0.0.1`** ([moby#45610](https://github.com/moby/moby/issues/45610)). Debian 12 ships 20.10. Use a firewall that drops forwarded traffic from outside, or a newer Docker.
- The `docker` client of an instance runs as root and holds the app's environment in its own. Names that would steer it (`DOCKER_*`, `PATH`, `HOME`, `LD_*` and others) are refused. The helper does not rely on the daemon for this: the unit reads a copy of the env file, `/etc/rakitra/env/docker/<app>.env`, from which the helper left those names out.
- A pull has no memory limit of its own, because the Docker daemon does it, and private registries are not supported.
- Rakitra does not limit the disk used under `/var/lib/docker`.
- Each app has a Docker network, and Docker's default address pools allow about 30.
