# Comparison with Dokploy and Coolify (10.8)

Measured on 2026-12-26 in the [lab](lab.md): each platform in its own Debian 12 VM, with the same two sites and the same load profiles ([tools/bench/vm.sh](../../tools/bench/vm.sh)). Only resource use and proxy resilience are compared, not features.

| Platform | Version | How it runs |
|---|---|---|
| Rakitra | built from branch `feature/10.0-final-test-lab` | native processes under systemd, its own proxy |
| Dokploy | 0.32.0 | Docker, Traefik |
| Coolify | 4.7.13 | Docker, Traefik |

Test sites: `site.lab` (a static page of about 5 KiB) and `app.lab` (a single threaded test application). Every platform ran with its default settings, without tuning.

## Summary

- **Idle RAM:** on a 2 GiB VM, Rakitra uses about 220 MiB (the whole system), Dokploy 570 MiB, Coolify 1,000 MiB. On a 512 MiB VM: Rakitra 76 MiB, Dokploy 320 MiB.
- **512 MiB:** Coolify could not be used. Dokploy installed and served light load, but at 200 connections its proxy was killed for running out of memory. Rakitra went through every profile without a single OOM kill.
- **200 connections on 2 GiB:** all three held up. For the static page Rakitra was fastest. For the application, Dokploy and Coolify had slightly higher rps and no errors, while Rakitra answered about 0.07 % of requests with 502 or 504, with a much lower p99.
- **10,000 connections on 2 GiB:** Traefik in Dokploy and Coolify grew to 0.8 to 1.4 GiB and was killed by the kernel (22 times each). Rakitra lost no process, but refused connections above its limit.
- **One address with 1,000 connections:** here Rakitra loses if you count the success percentage. Its proxy deliberately limits each address to 256 connections, while Traefik served them all.

## Idle memory

"RAM used" is `MemTotal` minus `MemAvailable` inside the VM, so it includes the operating system.

| Platform | 1 vCPU / 512 MiB VM | 2 vCPU / 2 GiB VM | Platform processes on the 2 GiB VM |
|---|---|---|---|
| Rakitra | 76 MiB | 218 to 223 MiB | `rakitrad` 9 MiB, `rakitra-proxy` 5 MiB, `rakitra-helper` 1 MiB |
| Dokploy | 321 to 323 MiB | 564 to 580 MiB | `dockerd` 101 MiB, `containerd` 51 MiB, dashboard 199 MiB, Postgres 49 MiB, Traefik 29 MiB |
| Coolify | could not be used | 977 to 1,000 MiB | `dockerd` 120 MiB, `containerd` 60 MiB, `coolify` 458 MiB, Postgres 50 MiB, Traefik 28 MiB, Redis 15 MiB, sentinel 9 MiB |

The `dockerd` and `containerd` numbers are RSS; container numbers come from `docker stats`. Idle windows: 3 × 20 minutes on 512 MiB, 3 × 5 minutes on 2 GiB.

## 1 vCPU / 512 MiB VM

Coolify: the installer ended with `Coolify container is not healthy after 60s`. About 20 minutes later the VM only answered ping; SSH and the panel did not respond, and the kernel had already killed 99 processes ([details](comparison/coolify-512-install.txt)). Its official minimum requirement is indeed about 2 GB.

| Profile (30 seconds) | Target | Rakitra | Dokploy |
|---|---|---|---|
| 100 rps, 10 connections | static | 100 %, p99 0.46 to 0.50 ms | 98.6 to 100 %, p99 0.75 to 1.44 ms |
| 100 rps, 10 connections | application | 100 %, p99 0.51 to 0.53 ms | 100 % of completed requests (66 to 100 rps), p99 1.1 to 5.5 ms |
| 200 connections | static | 24,000 rps, 100 %, p99 13 ms | 900 to 6,200 rps, 97 to 100 %, p99 60 to 360 ms |
| 200 connections | application | 8,500 to 11,400 rps, above 99.9 %, p99 16 to 17 ms | 60 to 77 rps, p99 7 to 15 seconds |
| 1 address, 1,000 / 10,000 connections | static | 65 % / 12 % (refused by the per address limit) | 29 % / 18 % |
| 1 address, 1,000 / 10,000 connections | application | 24 % / 26 % (same reason) | 3 % / 0 % |
| 40 addresses, 1,000 connections | static | 100 %, p99 59 to 65 ms | 0 to 9 % |
| 40 addresses, 1,000 connections | application | 98.5 to 99.1 %, p99 5 s | 0 to 2 % |
| 40 addresses, 10,000 connections | static | 93 to 94 % (see limits) | 0 to 17 % |
| 40 addresses, 10,000 connections | application | 79 to 80 %, p99 9 to 10 s | under 1 % |
| 2,000 half sent headers: still open after 60 seconds | | 0 | 2,000 |
| OOM kills during the test | | 0 | 25 (Traefik 20, dashboard 5) |

In the extreme profiles Dokploy mostly refused connections or answered 404, and SSH stopped responding a few times. After the load stopped, both sites recovered within 10 seconds. The Dokploy numbers in this table come from the second round, on a VM that had already had one OOM kill in the [first round](comparison/dokploy-512-load-first-run.txt).

## 2 vCPU / 2 GiB VM

| Profile (30 seconds) | Target | Rakitra | Dokploy | Coolify |
|---|---|---|---|---|
| 100 rps | static | 100 %, p99 1.0 to 1.1 ms | 100 %, p99 0.9 to 1.0 ms | 100 %, p99 1.0 ms |
| 100 rps | application | 100 %, p99 1.0 ms | 100 %, p99 2.3 to 2.5 ms | 100 %, p99 2.4 to 2.5 ms |
| 200 connections | static | 34,000 to 41,000 rps, p99 8 ms | 22,000 rps, p99 25 to 27 ms | 17,000 to 18,500 rps, p99 33 to 35 ms |
| 200 connections | application | 7,200 to 9,500 rps, 99.9 %, p99 8 to 9 ms | 9,600 to 9,800 rps, 100 %, p99 27 to 28 ms | 9,400 to 9,600 rps, 100 %, p99 30 to 31 ms |
| 1 address, 1,000 connections | static | 20 % (refused by the per address limit) | 100 %, p99 114 ms | 100 %, p99 164 ms |
| 1 address, 1,000 connections | application | 25 % (same reason) | 99.9 %, p99 3.0 s | 100 %, p99 3.1 s |
| 1 address, 10,000 connections | static | 14 % | 2 % | 2 % |
| 1 address, 10,000 connections | application | 26 % | 23 % | 1 % |
| 40 addresses, 1,000 connections | static | 100 %, p99 41 to 45 ms | 66 to 100 %, p99 109 to 167 ms | 25 to 100 %, p99 157 to 1,233 ms |
| 40 addresses, 1,000 connections | application | 98.5 to 99.5 %, p99 1.9 to 5.0 s | 99.8 to 99.9 %, p99 2.8 to 7.2 s | 99.7 to 100 %, p99 3.1 s |
| 40 addresses, 10,000 connections | static | 95 to 96 % (see limits) | 1 % | 1 to 2 % |
| 40 addresses, 10,000 connections | application | 85 to 88 % | 7 to 10 % | 2 to 6 % |
| 1 GiB body to the application | | 200 | 200 | failed, no response |
| 2,000 half sent headers: still open after 60 seconds | | 0 | 39 | 48 |
| OOM kills during the test | | 0 | 22 (Traefik) | 22 (Traefik) |

All three served again after the load stopped, without any intervention.

The 1 GiB body on Coolify was sent right after the extreme profiles, when its proxy had just been killed many times. It was not tested on its own, so do not read it as a size limit.

## Limits of this comparison

- One machine (Intel Core Ultra 5 245K, host kernel 7.0, QEMU 10.2) ran both the VMs and the load tool (`oha` 1.17 on cores 8 to 13). Absolute numbers are not comparable to a VPS.
- Plain HTTP only. TLS was not measured in this comparison.
- On Dokploy and Coolify the applications ran as locally built Docker images (`nginx:alpine` for the static page, a `scratch` image for the test application). Their build pipelines were not measured.
- The test application is single threaded, so part of the multi second p99 under extreme load comes from the application itself.
- Default connection limits differ: Rakitra allows 256 per address and 1,024 in total; Traefik has no limit. The extreme profiles compare default settings, not what each can do after tuning.
- At 10,000 connections from 40 addresses, only 13 to 29 (512 MiB) and 13 to 16 (2 GiB) of the 40 load sources against Rakitra ever got a response on the static page. The other sources waited until they timed out, so the percentage on that row looks better than what all visitors experienced.
- The profiles ran one after another on the same VM. Once a platform's proxy had been killed, the numbers of later profiles were affected.
- The peak RSS of `rakitra-proxy` under extreme load was about 57 to 61 MiB, above the 15 MB budget that applies to the `just budget` load.
- Idle CPU is not compared, because for the Docker based platforms only some of their processes were recorded.
- Coolify was tried only once on 512 MiB, without swap.

## How to repeat

```sh
just system-build
tools/lab/lab.sh net-up && tools/lab/lab.sh governor performance
tools/bench/vm.sh setup                                    # Rakitra, 512 MiB
tools/lab/lab.sh nat on                                    # the other installers need internet
tools/bench/rivals.sh dokploy dok2 14 2,3 2048 2
tools/bench/rivals.sh coolify cool2 15 2,3 2048 2
BENCH_VM=dok2 BENCH_IP=10.77.0.14 BENCH_OUT=target/lab/results/dokploy-2g tools/bench/vm.sh idle 300
BENCH_VM=dok2 BENCH_IP=10.77.0.14 BENCH_OUT=target/lab/results/dokploy-2g tools/bench/vm.sh load
tools/lab/lab.sh governor restore
```

Measure one VM at a time and keep the others stopped or paused. For Rakitra on 2 GiB, run `vm.sh setup`, `idle 300` and `load` with `BENCH_VM=rak2 BENCH_IP=10.77.0.16 BENCH_NUM=16 BENCH_MEM=2048 BENCH_VCPUS=2 BENCH_CPUS=2,3 BENCH_OUT=target/lab/results/rakitra-2g`.

## Raw data

| Platform | 512 MiB | 2 GiB |
|---|---|---|
| Rakitra | [idle](rakitra-vm/idle.txt), [load](rakitra-vm/load.txt) | [idle](comparison/rakitra-2g-idle.txt), [load](comparison/rakitra-2g-load.txt) |
| Dokploy | [idle](comparison/dokploy-512-idle.txt), [load](comparison/dokploy-512-load.txt) | [idle](comparison/dokploy-2g-idle.txt), [load](comparison/dokploy-2g-load.txt) |
| Coolify | [install](comparison/coolify-512-install.txt) | [idle](comparison/coolify-2g-idle.txt), [load](comparison/coolify-2g-load.txt) |
