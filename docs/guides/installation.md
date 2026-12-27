# Installation

This guide installs Rakitra on one server and connects your laptop to it. When you are done, continue with [your first deploy](first-deploy.md).

> There is no web panel yet, so every step here uses the `rakitra` command line.

## Server requirements

| Requirement | Supported |
|---|---|
| Distribution | Debian 12 or 13, Ubuntu 22.04 or 24.04 (systemd), Alpine 3.25 (OpenRC) |
| CPU | x86_64 or aarch64 |
| Size | At least 1 vCPU, 512 MB of RAM and 5 GB of free disk, not counting what your apps need ([platform support](../09-platform-support.md)) |
| Access | Root, preferably through SSH key login |
| Packages | Access to your distribution's package repositories |

The installer adds `git` and `nftables` if they are missing, plus `libatomic1` on Debian and Ubuntu (Node.js needs it).

> aarch64 has not been tested on real hardware yet. See the [Phase 1 security report](../security/phase-1-report.md).

## 1. Install

Run this on the server as root:

```sh
curl -fsSL https://get.rakitra.app | sh
```

Alpine does not always ship `curl`. Install it first with `apk add curl`, and reboot once after the installation.

The installer downloads the release archive and **verifies its cosign signature and checksum** before running anything from it. If verification fails, nothing is installed.

To pick a version, or to install without starting the services:

```sh
curl -fsSL https://get.rakitra.app | sh -s -- --version 0.2.0 --no-start
```

### Container apps (optional)

Native apps need no container engine. To run [container apps](../02-runtime.md), let the installer add rootless Podman (on Debian and Ubuntu: `podman`, `uidmap`, `slirp4netns` and `catatonit`; on Alpine: `podman`, `shadow-subids`, `shadow-uidmap`, `passt` and `catatonit`, plus the `tun` module):

```sh
curl -fsSL https://get.rakitra.app | sh -s -- --containers
```

It can be run again on a server that is already installed. A worker that runs container apps needs it too, together with `--role worker`. Rakitra does not install Docker; to run apps with it ([ADR 0047](../adr/0047-docker.md)), install it yourself. Their images are still built by Podman, so `--containers` is needed too.

On Alpine a container app has less protection than on systemd. `OpenRC` has no unit sandbox, and rootless Podman cannot start under `no_new_privs`, so no Landlock or seccomp rule of Rakitra surrounds it: the boundary is the app's own user, the container's user namespace and the cgroup limits ([ADR 0045](../adr/0045-container-runtime.md)). Docker is not supported on Alpine.

> **Back up the master key.** The installer prints where the key is when it finishes. Without it, no stored secret can be opened on a new server. Copy it off the server, then delete any temporary copy if the installer asks you to.

## 2. Secure the server and create the first owner

```sh
rakitra setup --admin your-name
```

`setup` configures the firewall, hardens the kernel, adds swap on small servers, turns on automatic security updates, disables SSH password login (only when an authorized key already exists) and creates the first owner account.

It also asks whether you agree to [Let's Encrypt's terms of service](https://letsencrypt.org/repository/). Answer `y` to get HTTPS certificates for your domains. When setup runs without a terminal, add `--acme-terms-agreed` to agree. To turn certificates on later:

```sh
sudo rakitra acme enable --email you@example.com   # the address is optional
sudo rakitra acme status
```

> **Keep your current SSH session open.** The firewall rules are **rolled back after 60 seconds** unless you confirm them from a new SSH session.

### Profiles

| Profile | Panel access |
|---|---|
| `strict` (default) | Reachable only over SSH |
| `standard` | Public, and a second factor (TOTP) is required |
| `custom` | You choose the steps with `--steps` |

If SSH listens on a port other than 22, add `--ssh-port`. Running `setup` again is safe.

## 3. Connect from your laptop

Install the `rakitra` command line on your laptop, then:

```sh
rakitra login ssh://user@your-server
rakitra version
```

To use the command line on the server itself without `sudo`, add your Linux user to the `rakitra` group:

```sh
sudo usermod -aG rakitra "$USER"   # takes effect after you log in again
rakitra login
```

Forgot the password or lost the second factor? Run one of these as root on the server:

```sh
rakitra user reset-password <name>
rakitra user reset-second-factor <name>
```

## Add a worker server (optional)

A worker runs apps for the main server. You need a panel domain first.

**On the main server**, create the worker. The token is printed once.

```sh
rakitra server add worker-a
```

The join request goes to the panel domain, so the panel must be **public** while workers join. In private mode the panel domain does not answer at all. Switch with `rakitra panel mode public`, then `rakitra panel confirm` (see [panel modes](../04-security.md)). After every worker has joined, you can switch back to private. The worker channel keeps working.

**On the new server**, as root:

```sh
curl -fsSL https://get.rakitra.app | sh -s -- join https://panel.example.com --name worker-a
```

The installer asks for the token without echoing it. A token works only once.

### Remove a worker

1. Delete the domains and apps on the worker while it is still connected.
2. Wait for its instances to stop. This takes about a minute at most.
3. Run `rakitra server remove <name>`.

Removing a server revokes the worker's certificate and discards cleanup work that is still pending.

> If the worker is offline, whatever runs on it **keeps running and serving traffic** until you clean up or reinstall that machine.
