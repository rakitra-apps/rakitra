# rakitra-vm: system tests in virtual machines

`rakitra-vm` boots the official cloud images of the tier 1 distributions in QEMU and runs Rakitra's system tests inside them. The decision behind it is recorded in [ADR 0006](../../docs/adr/0006-system-test-vm.md), and [testing](../../docs/dev/testing.md#system-tests) explains where it fits in the development workflow.

## Requirements

- `qemu-system-x86_64` and `qemu-img` (Debian or Ubuntu: `apt install qemu-system-x86 qemu-utils`)
- The OpenSSH client: `ssh` and `ssh-keygen`
- `curl` and `sha512sum` (coreutils). `curl` also downloads Pebble for the `acme` scenario.
- Read and write access to `/dev/kvm`, usually through the `kvm` group: `sudo usermod -aG kvm "$USER"`, then sign in again. Without KVM, `--tcg` emulates the CPU, but it is much slower and meant only for emergencies.

Programs are looked up only in `/usr/local/bin`, `/usr/bin`, and `/bin`, not through `PATH`.

## Usage

```sh
just system debian-12        # build musl x86_64, then run the scenarios on Debian 12
just system-all              # every tier 1 image, stopping at the first failure

cargo run -p rakitra-vm -- list            # the pinned images
cargo run -p rakitra-vm -- fetch           # download and verify every image
cargo run -p rakitra-vm -- smoke alpine-3.25 --rakitrad <path> --helper <path> \
    --proxy <path> --cli <path> --app <path> [--cpus N] [--memory-mib N] [--tcg]
```

All files live in `target/vm/`:

| Path | Contents |
|---|---|
| `images/` | Verified images. Their SHA-512 is checked again on every use, and a mismatch is deleted |
| `runs/<image>XXXX/` | The private directory (`0700`) of one run: SSH keys, cloud-init seed, overlay disk (8 GiB, filled as it is written). Removed after the run |
| `logs/<image>/` | Logs of the last run: `console.log` (the VM serial console), `qemu.log`, and `session.log` (every command run in the VM with its exit code and output) |

## The `smoke` scenario

Checks that an image meets the [minimum requirements](../../docs/09-platform-support.md#minimum-requirements) and that the release binaries run there:

- kernel 5.15 or newer;
- the init system matches the pin (systemd or OpenRC, never both);
- the kernel supports cgroup v2 (`/proc/filesystems`);
- the statically linked musl builds of `rakitrad` and `rakitra-helper` run and report the version of this build.

Facts that later steps need are recorded without failing the run: whether cgroup v2 is already the hierarchy at `/sys/fs/cgroup`, which LSMs are active (Landlock), and whether `nft` is present. A mounted cgroup v2 is not required, because OpenRC on Alpine mounts a hybrid hierarchy by default. `rakitra setup` changes it to `unified` (step 8.4).

## The `alpine` scenario

Runs after `smoke` on **OpenRC** images when `--packaging <dir>` is given (`just system` passes it), and before `isolation`. It runs the real `packaging/install-files.sh` ([ADR 0041](../../docs/adr/0041-alpine-installer.md)) on the binaries and OpenRC scripts uploaded to `/root/release`:

1. **Main server:** the installer runs twice. `rakitra-helper`, `rakitra-proxy`, and `rakitrad` must be `started`; the `/run/rakitra/*` directories must have the mode and owner that the daemons check; the `master-1.key` key must be owned by `rakitrad` with mode `0400` and stay unchanged on the second run; `rakitra-proxy` must have the `cap_net_bind_service` file capability.
2. **cgroup v2:** the installer sets `rc_cgroup_mode="unified"`. If the image booted with a hybrid hierarchy, the VM is rebooted, then `/sys/fs/cgroup` must be `cgroup2fs` and all three services must come up on their own from the `default` runlevel.
3. **Worker:** the main role is removed (`rc-service stop`, `rc-update del rakitrad`) and the installer runs with `--role worker`. The helper and proxy run, and the agent is in the runlevel but refuses to start before `rakitra join`.

The `deploy`, `acme`, and `panel` scenarios do not run on OpenRC yet, because all three start the daemons through `systemd-run`. Running them on Alpine needs the daemon startup to be rewritten around the OpenRC scripts that this scenario installs. This is tracked in roadmap step 8.5.

## The `isolation` scenario

Runs after `smoke` (and after `alpine` on OpenRC) on **every** image, systemd and OpenRC, when `--run <rakitra-run>` is given (`just system` always passes it). `rakitra-run` is the same under both init systems, so the test suite is the same too. The scenario creates the `rk-probe` account, runs `rakitra-run --job` with the `probe` mode of `rakitra-vm-app`, then checks what the process sees inside the sandbox:

- the app uid, `no_new_privs=1`, empty capabilities, and seccomp mode 2;
- the `rakitra/build-probe` cgroup;
- a read only root and `/etc`, a writable `/tmp` and data directory, and no access to files outside what is allowed.

Finally its cgroup is killed with `cgroup.kill` and removed, as the helper does after a build. On Alpine this scenario needs cgroup v2 at `/sys/fs/cgroup` (`rc_cgroup_mode="unified"`, step 8.4). Without it `rakitra-run` refuses to start (fail closed), and the error message names step 8.4.

## The `deploy` scenario

Runs after `smoke` in the same VM, on systemd images only. On Alpine (OpenRC) it is skipped with a note, because the native runtime for OpenRC arrived in M8. It checks that an app deployed through the CLI can be reached by visitors through `rakitra-proxy` ([ADR 0017](../../docs/adr/0017-proxy-config.md)):

1. Install by hand, imitating the installer (M6):
   - the `rakitrad` and `rakitra-proxy` users, and the `rakitra` CLI group;
   - the socket directories `/run/rakitra/rakitrad` (`rakitrad:rakitra`, `2750`) and `/run/rakitra/proxy` (`rakitra-proxy:rakitrad`, `2750`);
   - the data directory, `/srv/rakitra/apps`, `/srv/rakitra/toolchains`, and `/etc/rakitra/env`;
   - a random 32 byte master key in `/etc/rakitra-test/keys`.
2. Start `rakitra-helper`, `rakitra-proxy` (`--listen 127.0.0.1:8080`), then `rakitrad` (`--key-dir`, `--proxy-uid`) as transient `systemd-run` units, waiting for each socket to appear.
3. Through the `rakitra` CLI:
   - create the first owner (the root emergency path), then sign in;
   - create the `demo` project, the `prod` environment, and the `web` app;
   - add the `web.test` domain.
4. Before the deploy, through the proxy, `other.test` must answer `404` (the proxy has received a table from `rakitrad`) and `web.test` must answer `503` (the route exists, but there is no live instance yet). `rakitrad` sends the table in the background, so each check is repeated with the same limit as step 6.
5. Deploy `/root/web` with `rakitra deploy --dir`. It holds the `rakitra-vm-app` test app and a `rakitra.toml` with `build = "binary"`.
6. A `GET /` request with `Host: web.test` to `127.0.0.1:8080` is repeated until it answers `200` with the app's content, at most 60 times with a 2 second pause (600 times with `--tcg`). The same limit applies when waiting for the socket of each daemon.
7. Zero downtime deployment ([ADR 0021](../../docs/adr/0021-zero-downtime-deploy.md)): `rakitra.toml` is changed so that the app calls itself `v2` (`serve v2`), then `rakitra deploy web` and `rakitra rollback web` are each run through `rakitra-vm-app watch`. `watch` sends requests to `web.test` without pause from the moment the command starts until 15 seconds after the new version first answers, so draining and stopping the old instance are tested too. A single answer that is neither the old nor the new version, or an old version answer after a new one, fails the scenario.
8. Static sites ([ADR 0020](../../docs/adr/0020-static-sites.md)): create the `docs` app with the `docs.test` domain, fill `/root/docs` (`index.html`, `app.css`, `app.css.gz` holding a marker, `404.html`), then run `rakitra deploy docs --dir /root/docs`. Through the proxy, repeated as in step 6:
   - `/` answers `200` with `index.html`, and `/app.css` answers `200` with the plain file;
   - `/app.css` with `Accept-Encoding: gzip` answers with the contents of `app.css.gz`;
   - `/missing` answers `404` with the contents of the site's `404.html`;
   - `/../../../etc/passwd` and `/%2e%2e/%2e%2e/%2e%2e/etc/passwd` are refused (`400` or `404`) without the contents of `/etc/passwd`.

The `rakitra-vm-app` test app ([`src/app.rs`](src/app.rs)) uses only the standard library:

- `serve [VERSION]` listens on `127.0.0.1:$PORT` and answers every request with `200`, plus a `VERSION` line if one is given;
- `get ADDR HOST [PATH [ENCODING]]` is the client used by steps 4, 6, and 8, so the image does not need `curl`. The default `PATH` is `/`, and `ENCODING` sets `Accept-Encoding`;
- `watch ADDR HOST FROM TO -- COMMAND...` is used by step 7. `-` means a version without a name. It gives up after 3 minutes.

If a daemon does not create its socket, or the app never answers, the unit journal and `rakitra deployment list` are written to `session.log`.

## The `containers` scenario

Runs after `panel` in the same VM, on systemd images only. It covers container apps ([ADR 0045](../../docs/adr/0045-container-runtime.md)).

1. Install `podman`, `uidmap`, `slirp4netns` and `catatonit`. The VM has no network, so the host downloads the distribution's signed indexes into `<work>/apt/`, `apt` in the VM works out which packages it needs, and the host fetches exactly those (`src/apt.rs`). `apt` in the VM checks the signatures and hashes.
2. Build the images `v1` and `v2` from `rakitra-vm-app` with `podman import`, save them as OCI layouts, and serve them with `rakitra-vm-app registry` on `127.0.0.1:5000`. A file in `/etc/containers/registries.conf.d/` allows plain HTTP for that registry.
3. Create the app `box` with `--image` and `--port 8000`, add `box.test`, deploy, redeploy with `v2` and roll back, with requests going on without pause.
4. Read its log; check that its port listens on `127.0.0.1` only, and that the container can reach itself (`/reach/127.0.0.1:8000`) but not the host's loopback (`/reach/10.0.2.2:8080`); restart its instance.
5. Deploy `box2` and `box3`, report the memory of every instance, keeper unit and daemon, then delete `box2` and check that its units and data are gone.

On failure, the journals of the daemons and of the container units, and `df`, are written to `session.log`.

## The `connections` scenario

Runs after `containers` in the same VM. It covers connections between apps and strict mode ([ADR 0049](../../docs/adr/0049-app-connections.md)) for a native, a Podman and a Docker app.

1. Install `nftables` and Docker from the mirror, and `rakitra-connections.service` from `packaging/`. Start a service on `0.0.0.0:9000` that stands for a service of the server.
2. Create the Docker app `dock`. Before any rule, `web` reaches the service and the port of `box3`, and `dock` reaches the service on its bridge's gateway.
3. Give `web`, `box` and `dock` one connection each, make them strict and deploy them again. Each must reach its connection (`/reach/RAKITRA_CONNECT_PEER`) and neither the service nor, where it could before, `box3`.
4. Another local user cannot reach the port of the strict `web`; the proxy can.
5. Delete the table `inet rakitra_apps`: the instance of `web` must not start. Load the table again: it starts.

On failure, the ruleset and the journals of the apps, the forwarders and Docker are written to `session.log`.

## The `acme` scenario

Runs after `deploy` in the same VM (the `web` app and `web.test` domain already exist), on systemd images only. It checks that `rakitrad` orders a certificate from an ACME CA and that the proxy uses it ([ADR 0019](../../docs/adr/0019-acme.md)). The CA is Pebble, not Let's Encrypt. The VM has no network, so before it boots, the host downloads Pebble v2.10.3 with a pinned SHA-512 (`src/acme.rs`, [ADR 0006 amendment](../../docs/adr/0006-system-test-vm.md#amendment-2026-12-20)) into `<work>/pebble/`, then sends it over SSH:

1. Install Pebble in `/opt/pebble` with two configurations: the `HTTP` instance (port `14000`, HTTP-01 validation against proxy port `8080`) and the `ALPN` instance (port `14001`, HTTP-01 port `8081`, which nothing listens on). Both validate TLS-ALPN-01 against the proxy's TLS port `8443`. `web.test` and `alpn.test` point to `127.0.0.1` in `/etc/hosts`.
2. Start the `HTTP` instance, then restart `rakitrad` with `--acme-terms-agreed --acme-directory https://localhost:14000/dir --acme-ca-file /opt/pebble/pebble.minica.pem`. The database is kept, so the scheduler orders for `web.test` right away.
3. `rakitra domain list web` is repeated until `web.test` shows `valid until` (HTTP-01). Then `web.test` through the proxy must answer `308` (HTTP redirects to HTTPS because a certificate exists), and `rakitra domain renew` must be refused because the new certificate is valid for more than 30 days.
4. Start the `ALPN` instance, add the `alpn.test` domain, and restart `rakitrad` with the directory `https://localhost:14001/dir` (an ACME account is bound to its directory, so a new account is created). HTTP-01 is refused there, so `alpn.test` can only get a certificate through TLS-ALPN-01, answered by the proxy during the handshake.

The waiting limit is the same as in `deploy`. On failure, the journals of `rakitrad` and both Pebble instances are written to `session.log`. Not tested here: a TLS connection from a client to the proxy (`rakitra-vm-app` has no TLS client). That is tested at crate level.

## The `panel` scenario

Runs after `acme` in the same VM ([ADR 0022](../../docs/adr/0022-panel-mode.md), [ADR 0023](../../docs/adr/0023-panel-domain-row.md)). `panel.test` points to `127.0.0.1` in `/etc/hosts` (written by `acme` before Pebble starts, because Pebble caches that file for a few seconds), and its certificate is ordered from the `ALPN` Pebble instance:

1. The owner signs in again (the sudo window from `deploy` has passed), then `rakitra panel domain panel.test` is repeated until the domain shows `valid until`. `rakitra panel status` must show `mode: private`.
2. `rakitra panel mode public` run by the owner must be refused (`second factor`): no owner has TOTP.
3. Root without a session (the emergency path, with an empty `XDG_CONFIG_HOME`) moves the panel to `public` without confirmation.
4. Python fetches the Pebble root from `https://127.0.0.1:15001/roots/0` (without verification, once) into `/opt/pebble/panel-root.pem`. `rakitra login https://panel.test:8443` with `SSL_CERT_FILE` set to that root must reach the panel and be refused, because an owner without TOTP may not sign in through `panel.sock`. Without `SSL_CERT_FILE`, the login is refused because the certificate is not trusted.
5. The owner moves the panel to `private`. `rakitra panel status` shows `waiting: goes back to public`, and `rakitra panel confirm` completes the switch.

Not testable here: there is no CLI command to enroll TOTP, so an owner signing in over HTTPS, confirming over the new path, and the automatic rollback after 5 minutes are tested at crate level only.

## Isolation of the test host

- QEMU runs as an ordinary user with its seccomp sandbox (`-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`).
- User mode networking with `restrict=on`: the VM cannot reach the host or the internet. The only way in is SSH forwarded to `127.0.0.1` on a random port.
- The base image is never written. Every run uses a fresh overlay disk.
- The SSH client **and** host keys are generated for every run. The host key is installed through cloud-init and pinned in that run's `known_hosts` (`StrictHostKeyChecking=yes`), so SSH never accepts an unknown host key. The user's SSH configuration is ignored (`-F /dev/null`).
- The cloud-init seed (`NoCloud`) is given as a read only FAT disk labelled `CIDATA` through QEMU's `vvfat` driver, so no ISO building tool is needed.
- Every host program runs without a shell and with an empty environment. Commands in the VM go through the VM's login shell, so each argument is quoted as a single word (`guest::quote`).

## Updating an image

Images are pinned in [`src/image.rs`](src/image.rs) by a dated URL and a SHA-512. Updating an image means a PR that changes both, after the verification below. Use a temporary keyring (`GNUPGHOME=$(mktemp -d)`) so your personal keyring is not touched.

| Distribution | Source | Verification | Key (fingerprint) |
|---|---|---|---|
| Debian | `cloud.debian.org/images/cloud/<codename>/<date>/` | Fetch `SHA512SUMS` over HTTPS. **Debian does not sign cloud image checksums**, so the origin is guaranteed only by the TLS of `cloud.debian.org` | none |
| Ubuntu | `cloud-images.ubuntu.com/releases/<codename>/release-<date>/` | `gpg --verify SHA256SUMS.gpg SHA256SUMS`, match the image SHA-256, then record the `sha512sum` of the verified image | UEC Image Automatic Signing Key, `D2EB 4462 6FDD C30B 513D 5BB7 1A5D 6C4C 7DB8 7C81` |
| Alpine | `dl-cdn.alpinelinux.org/alpine/v<version>/releases/cloud/`, the `cloudinit` variant (BIOS, x86_64) | `gpg --verify <image>.asc <image>`, then match it against `<image>.sha512` | the key from [alpinelinux.org/cloud](https://alpinelinux.org/cloud/) (`/keys/tomalok.asc`), `F26A DFAD BAE7 02EF 7AF6 3745 9DA7 EF23 BFFC DF22` |

The key fingerprint must match both this table and the distribution's website. If it differs, do not update the image, and report it to the owner.

Currently pinned images (2026-12-10): Debian 12 and 13 `20261209-2687`, Ubuntu 22.04 `release-20261109`, Ubuntu 24.04 `release-20261017`, Alpine `3.25.0`.
