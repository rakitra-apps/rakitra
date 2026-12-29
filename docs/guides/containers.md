# Containers

Rakitra runs native apps without any container engine. Use a container app when you want to run an image from a registry, a Dockerfile or a Compose file. This guide assumes Rakitra is [installed](installation.md) with `--containers` and that you have followed the [first deploy](first-deploy.md) guide far enough to have a project and an environment.

## Run an image from a registry

```sh
rakitra app create web -p shop -e production --image docker.io/library/nginx:1.27 --port 80
rakitra deploy web
```

The image name includes its registry. `--port` is the port the app listens on inside the container. To move to another image later:

```sh
rakitra deploy web --image docker.io/library/nginx:1.28
```

Each release records the image by digest, so a rollback runs exactly the same image.

## Build from a Dockerfile

Leave out `--image` and Rakitra builds from the source of the app, uploaded or from Git:

```sh
rakitra app create api -p shop -e production --container --port 8080
rakitra deploy api --dir .
```

A build has 1 GiB of memory and 30 minutes, and the app's container storage is limited to 5 GiB. To use a Dockerfile with another name, set `[container] dockerfile` in `rakitra.toml`.

## Run a Compose file

```sh
rakitra app create stack -p shop -e production --container --compose --port 8080
rakitra deploy stack --dir .
```

The source needs one Compose file at its top. The services share one pod, reach each other by service name, and keep named volumes until the app is deleted. An app with a volume is stopped before its next version starts, so it has a short downtime.

Rakitra accepts a subset of Compose: `image`, `build`, `command`, `environment`, named volumes and `depends_on`. It refuses anything else, including `ports`, and says which line ([ADR 0046](../adr/0046-compose.md)). Put secrets in the app's env vars: a value written under `environment` ends up in a file that local users can read.

## Use Docker instead of Podman

Podman is the default. If Docker is already installed on the server, you can run an app with it:

```sh
rakitra app create web -p shop -e production --image docker.io/library/nginx:1.27 --port 80 --engine docker
```

Compose and the options below are not available with Docker. Alpine does not support Docker.

### Docker and Podman on the same server

Docker sets the policy of the `FORWARD` firewall chain to drop. Podman's network program (netavark) may write its rules with nftables, as it does on Debian 13, and those cannot override that drop. Containers on a Podman network then cannot reach each other or the internet. On a server that has both, make Podman use iptables too:

```sh
sudo mkdir -p /etc/containers/containers.conf.d
printf '[network]\nfirewall_driver = "iptables"\n' | sudo tee /etc/containers/containers.conf.d/rakitra-docker.conf
sudo reboot
```

Rakitra does not change this setting for you.

## Limits and safety defaults

A container app runs as its own user, with no capability and a read-only root filesystem. Ports are published on `127.0.0.1` only; the proxy serves the domain. If an image needs more:

```sh
rakitra app container web --writable-root --cap NET_BIND_SERVICE
rakitra app container web                 # back to the defaults
```

The capabilities that can be added are `CHOWN`, `NET_BIND_SERVICE`, `SETGID` and `SETUID`. The change takes effect at the next deployment and is written to the audit log.

A container app cannot reach the server's loopback. To reach another app or a local database, declare a [connection](connections.md).

On Alpine a container app has less protection than on systemd, as [installation](installation.md) explains.
