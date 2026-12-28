# Troubleshooting

## Start here

```sh
rakitra version
rakitra deployment list <app>
rakitra deployment show <id>
rakitra logs <app> -n 200
rakitra audit --help
```

Service logs on the server:

```sh
journalctl -u rakitrad -u rakitra-proxy -u rakitra-helper -n 200   # systemd
rc-service rakitrad status                                         # OpenRC
```

## Installation

| Message | Cause and fix |
|---|---|
| `run this as root` | Run it as root (`sudo sh`). |
| `unsupported distro` or `unsupported CPU` | See [platform support](../09-platform-support.md). |
| `this host does not run systemd` | Debian and Ubuntu need systemd. Containers without an init system are not supported. |
| `the signature of SHA256SUMS is not valid` or `does not match SHA256SUMS` | The download is corrupt or was altered. Nothing was installed. Try again, and if it repeats, report it to `security@rakitra.app`. |
| `no terminal to ask the token on` | When you join from a script, set `RAKITRA_JOIN_TOKEN`. |
| `the join failed` | The token was already used or has expired. Create the worker again and rerun the same command. |

On Alpine, **reboot once** after the first installation so that the `unified` cgroup hierarchy is active.

On Alpine, **Node.js apps cannot be built or run yet**. The Node.js binary Rakitra uses is built for glibc ([platform support](../09-platform-support.md)). Use Debian or Ubuntu for Node.js apps. Go, binary and static sites work on Alpine.

## Locked out of SSH

The firewall set by `rakitra setup` rolls back if you do not confirm it within 60 seconds. Wait a minute, reconnect, and run setup again with the correct `--ssh-port`.

## Signing in

| Symptom | Fix |
|---|---|
| `401` on the server as root, without signing in | Expected. Run `rakitra login`. |
| Too many attempts (429) | Wait for the time in `Retry-After`. |
| Forgotten password | As root: `rakitra user reset-password <name>`. |
| Lost TOTP device | Use a recovery code, or as root: `rakitra user reset-second-factor <name>`. |

## A deployment failed

1. Run `rakitra deployment show <id>` to see which step failed.
2. **Build ran out of memory:** a 512 MB server should have swap. `rakitra setup` creates it.
3. **Release is not healthy:** the app must listen on `$PORT`. If `[healthcheck]` is set, that path must answer with 2xx or 3xx. The previous release keeps serving.
4. **Go back:** `rakitra rollback <app>`.

## Containers cannot reach each other

If Docker and Podman are both installed and containers on a Podman network cannot reach each other or the internet, see [Docker and Podman on the same server](containers.md#docker-and-podman-on-the-same-server).

## A certificate was not issued

- `disabled` in `rakitra domain list` means nobody agreed to the CA's terms yet. Run `sudo rakitra acme enable` on the server.
- A browser warning after `--staging` is expected. Run `sudo rakitra acme enable` again without it, then delete the domain and add it again.
- Check that the domain's DNS points to the server and that ports 80 and 443 are open.
- Wildcards work only with DNS-01, so run `rakitra dns add` first.
- To request the certificate again, see `rakitra domain renew --help`.

## Report a bug

Include the version (`rakitra version`), the distribution, the command you ran and the logs. **Remove tokens, passwords and keys** before sending. Report security vulnerabilities through [SECURITY.md](../../SECURITY.md), not a public issue.
