# 0006 · System test environment: QEMU VMs from official cloud images

- **Status**: Accepted
- **Date**: 2026-12-10
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-10. The choice of our own QEMU VMs had already been approved by the owner as decision K1 in the [Phase 1 plan](../roadmap/fase-1.md#owner-decisions); this ADR sets the details.
- **Amendment**: approved by the owner, 2026-12-10, after the harness was built (PR #25). See [Amendment 2026-12-10](#amendment-2026-12-10).
- **Amendment 2026-12-20**: approved by the owner, 2026-12-21. See [Amendment 2026-12-20](#amendment-2026-12-20).

## Context

From Phase 1 on, much of Rakitra's code can only be tested on a real system: systemd units and OpenRC scripts, creating `rk-<app>` users, nftables, cgroup v2, Landlock, seccomp, the installer and processes running as root. `cargo test` on a developer machine may not do any of that, because it changes the host and needs root.

Constraints:
- Tier 1 distributions (Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.20+) must be tested with their own init system and kernel ([09-platform-support](../09-platform-support.md)).
- GitHub CI only runs for pull requests into `main`. Pull requests into `develop` are merged with local gates, so this environment must run the same way locally and in CI.
- Acceptance testing uses 1 vCPU / 512 MB (decision K2).
- A downloaded image is untrusted input until verified.
- No new Rust dependency if common system tools are enough.

## Options considered

1. **QEMU/KVM VMs from official cloud images.** Kernel, init system and packages exactly as on a user's VPS. CPU and RAM can be limited. Cons: slower to start (a few seconds with KVM), and needs access to `/dev/kvm`.
2. **Containers (Podman, Docker, LXD) with systemd inside.** Fast, but they share the host kernel. Tests of nftables, cgroup, Landlock and sysctl would change the host or need privileges that weaken isolation. OpenRC in a container is also not the same as in a VM.
3. **VMs managed by another tool (Vagrant, Incus).** Adds a large tool to install on developer machines and in CI, with licences and behaviour to check again.

## Decision

**Option 1**, with the following rules.

**Images**
- The image list is in `tools/vm/images.toml`: per distribution and architecture, a dated image URL (not `latest`) and a SHA-512 checksum pinned in the repository. Replacing an image means a pull request changing the URL and checksum. When an image is replaced, the checksum is taken from the official `SHA*SUMS` file whose GPG signature is checked against the distribution key.
- Downloaded images are cached (`target/vm/images/`) and their checksum is checked every time they are used. A checksum mismatch deletes the file and stops the run.
- The base image is never changed. Every run uses a new qcow2 overlay on top of it, deleted after the run.

**Isolation**
- QEMU runs as an ordinary user, never with `sudo`.
- Networking uses user mode networking with `restrict=on`: the VM cannot reach the host or the internet. The only path is a forwarded SSH port on `127.0.0.1` at a random port.
- Packages the tests need (for example Pebble for ACME, a DNS server for RFC 2136) are installed once into a **ready to use image** in a preparation step that has network access. The ready image is cached too and identified by a hash of the base image and the preparation script.
- Access to the VM uses an ed25519 SSH key generated for every run and sent through cloud-init NoCloud (taken from SMBIOS, without an ISO, so no ISO tool is needed).

**Harness**
- Crate `tools/vm` (`rakitra-vm`), without new dependencies. It calls `qemu-system-*`, `qemu-img`, `ssh`, `ssh-keygen` and `sha512sum` as ordinary processes: no shell, fixed arguments, and every step has a timeout.
- Default VM: 1 vCPU, 512 MB RAM, the same as the minimum target. A scenario may ask for more when needed (for example a build), and the reason is recorded in the scenario.
- Scenarios are written in Rust, use the released musl build binaries (`just build`), and are not part of `cargo test`, so `cargo test` still does not touch the host.
- The harness logic (manifest, checksum verification, QEMU argument construction, cloud-init content, timeouts) is tested with `cargo test` and takes part in the 95% coverage gate. The path that runs processes is tested with fake programs from `rakitra-testkit`, not with a real QEMU.
- When `/dev/kvm` cannot be used, the harness stops with a message explaining how to fix it. Emulation without KVM is only used when explicitly asked (`--tcg`), because it is too slow for a routine gate.

**Gates**
- `just system <distro>`: all scenarios on one distribution. Required before merging a pull request that touches `rakitra-helper`, the runtime, proxy, installer or `rakitra-run`, on the relevant distributions.
- `just system-all`: all tier 1 distributions. Required before a release, together with `just long` and `just mutants-all`.
- CI for pull requests into `main` and for releases runs `just system-all` for x86_64 on a GitHub Linux runner (which provides KVM). aarch64 is tested at release; if the arm64 runner does not provide KVM, the release uses `--tcg` and the duration is recorded.

## Consequences

- A developer machine needs QEMU, `qemu-img`, the OpenSSH client and access to `/dev/kvm` (usually through the `kvm` group). These requirements are recorded in [testing](../dev/testing.md).
- System tests are slower than unit tests, so scenarios are made for things that really need a real system. Other logic is still tested with unit and property tests.
- Ready to use images become part of the chain of trust of the tests. Their preparation scripts are in the repository and reviewed like code.
- Steps [0.3 and 0.4](../roadmap/fase-1.md#m0--phase-1-preparation) build the harness and these gates. Documents updated in those steps: [testing](../dev/testing.md), [code-review](../dev/code-review.md#1-automated-gates-ci), [gitflow](../dev/gitflow.md#release).

## Amendment 2026-12-10

Building the harness ([`tools/vm`](../../tools/vm/README.md), PR #25) showed a few things that did not match the details above. The owner approved these changes. This section overrides the text above where they differ.

1. **Debian checksums are not signed.** Debian does not publish a GPG signature for cloud image checksums (`SHA512SUMS.sign` does not exist). Debian images are therefore pinned from the `SHA512SUMS` downloaded over HTTPS from `cloud.debian.org`, matched against the hash of the downloaded file, then reviewed in the pull request that replaces the image. Ubuntu and Alpine are still verified with GPG against the distribution key. The steps per distribution are in the [harness README](../../tools/vm/README.md#updating-an-image).
2. **The image manifest is written in Rust code** ([`tools/vm/src/image.rs`](../../tools/vm/src/image.rs)), not in `tools/vm/images.toml`, so the harness does not need the `toml` dependency. The content is the same: name, dated URL, SHA-512 and init system. Replacing an image still means a pull request changing the URL and checksum.
3. **The process fake is inside the harness crate** (`tools/vm/src/fake.rs`, only for `cfg(test)`), not in `rakitra-testkit`, because only the harness uses it. It moves to `rakitra-testkit` if another crate needs it.
4. **Cgroup check.** OpenRC on Alpine mounts a *hybrid* cgroup hierarchy by default. So the `smoke` scenario requires the kernel to *support* cgroup v2 (`/proc/filesystems`), and records whether cgroup v2 is already mounted on `/sys/fs/cgroup` as a fact. Rakitra's setup on Alpine must set `rc_cgroup_mode="unified"` ([step 8.4](../roadmap/fase-1.md#m8--alpineopenrc--rakitra-run)).
5. **Initial scope.** Only x86_64 is pinned. aarch64 follows in [step 10.1](../roadmap/fase-1.md#m10--final-testing-documentation-and-release-v020). For Alpine, only the latest release (3.25) is pinned. The ready to use image is built with the first scenario that needs it, in [step 5.4](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01).
6. **QEMU** uses `-vga std` next to `-nodefaults`: Debian 13's GRUB reboots forever without a VGA device. `-no-reboot` was added so an unexpected reboot fails the run at once instead of waiting for the boot timeout.

## Amendment 2026-12-20

The first scenario that needs an extra program is `acme` ([step 5.4e](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01)): it needs Pebble. This amendment replaces the *ready to use image* with a narrower path.

1. **No ready to use image.** The host downloads the extra program the same way as images: versioned URL, HTTPS, `--max-filesize` and a SHA-512 pinned in code ([`tools/vm/src/acme.rs`](../../tools/vm/src/acme.rs)), then sends it to the VM over SSH. The VM stays `restrict=on` in every scenario: no preparation step with a network, no second image cache, and no preparation script to hash.
2. **Pebble v2.10.3** (`linux-amd64`) and the test certificate for its listener are downloaded from the official `letsencrypt/pebble` release and tag. The release SHA-256 is matched against the digest GitHub publishes, then the pinned SHA-512 is taken from the same file. The listener key is public test material (it is in the Pebble repository) and only answers inside the VM.
3. **Applies to later packages.** A DNS server for RFC 2136 and the like are pinned the same way when they are a single binary. If a distribution package (with its own dependencies) is ever needed, the ready to use image from the original decision remains an option, and this amendment is replaced then.

## Addendum 2026-12-25: distribution packages for the Alpine installer

The `alpine` scenario runs the real `install-files.sh`, which installs packages with `apk add`. The VM network is not opened. The host downloads the `APKINDEX.tar.gz` of the Alpine release over HTTPS, `apk` in the VM computes the needed packages, then the host downloads exactly those packages and sends them to the VM as its only repository ([`tools/vm/src/mirror.rs`](../../tools/vm/src/mirror.rs)). Unlike Pebble, packages are not pinned with SHA-512 in code because Alpine mirrors delete old versions; their integrity comes from the index signature, which `apk` checks with the keys in the pinned image.

## Addendum 2026-12-25: the `units` scenario

The other scenarios start the daemons with `systemd-run`, without the sandbox of the shipped units. One directive in the proxy unit (`RestrictSUIDSGID=yes`, which removes `openat2`) therefore passed every scenario even though the proxy could not start on a real server. The [`units`](../../tools/vm/src/units.rs) scenario runs `install-files.sh` on a systemd image and requires all three services to serve without restarting. It runs last because it replaces the test daemons.
