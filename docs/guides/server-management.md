# Server management

Rakitra can also manage the containers, images, volumes and networks of Docker and Podman on a server, and the server's own services, including resources Rakitra did not create. Resources Rakitra created for its apps are read only here.

This is powerful. Full control of Docker can read and write any file of the server, so whoever controls your Rakitra account could control the server.

## Levels

Each server has one level, and it is `off` until you raise it in a shell on that server:

```sh
sudo rakitra server-management view
sudo rakitra server-management manage
sudo rakitra server-management full --for 30m
rakitra server-management                  # show the level
```

| Level | Allows |
|---|---|
| `off` | Nothing new. Rakitra manages only its own apps |
| `view` | Lists, details and usage. No environment values and no secret values |
| `manage` | Create, start, stop and remove containers, logs, images, volumes, networks, secrets and configs, without anything that reaches the host |
| `full` | Everything, including privileged containers, host mounts, the host network and native services |

`full` ends by itself after 1 hour by default, and after 24 hours at most. It cannot be raised from the panel or with `--remote`, and it does not work while the panel is public. The panel and the API can lower a level:

```sh
rakitra server level <SERVER> off
```

The web panel also requires the owner role with TOTP turned on. Removing things, creating them and opening a terminal ask for your password again.

## Containers, images and volumes

If a server has both engines, see [Docker and Podman on the same server](containers.md#docker-and-podman-on-the-same-server) before creating Podman networks or stacks.

Podman 3.4 of Ubuntu 22.04 cannot start a container on a network it created itself, because its network plugins are older than the configuration it writes. There, a container with `--network` and a stack on Podman fail and nothing is left behind. Create such containers on Docker, or without `--network`.

The commands name the server first. The engine is `docker` or `podman` (the one of root); lists also take `app:<name>`.

```sh
rakitra container list main docker
rakitra container logs main docker web
rakitra container restart main docker web
rakitra image pull main docker docker.io/library/redis:7
rakitra image prune main docker
rakitra volume list main podman
rakitra terminal main docker web
```

Removing and pruning ask first, unless you pass `--yes`.

To create a container:

```sh
rakitra container create main docker cache docker.io/library/redis:7 --publish 6379:6379 --volume data:/data
```

Ports listen on `127.0.0.1` unless you say otherwise. A host path as a volume, or a port open to other machines, needs `full`.

To create the services of a Compose file:

```sh
rakitra stack create main docker shop compose.yaml
```

## Secrets and configs

Rakitra keeps its own secrets and configs for the containers it creates. A secret is never an argument: it is asked for without echo, or read from stdin or a file.

```sh
rakitra secret set main db-password
rakitra config set main nginx-conf --from-file nginx.conf
rakitra container create main podman db docker.io/library/postgres:17 --secret db-password
```

The container reads them as `/run/secrets/<name>` and `/run/configs/<name>`. Secret values can never be read back.

## Native services

At level `full`:

```sh
rakitra service list main
rakitra service restart main nginx
rakitra service logs main nginx
```

Rakitra's own services cannot be changed, and SSH and the firewall cannot be stopped or disabled. Alpine keeps no log for a service.
