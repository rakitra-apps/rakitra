# Lab for resilience tests and benchmarks

Every measurement of roadmap milestone M10 (10.6 to 10.8) was made in this lab. The script is [tools/lab/lab.sh](../../tools/lab/lab.sh). Results and method are kept in this folder so they can be compared and reproduced.

## Host

```text
date: 2026-12-23T20:03:04Z
kernel: 7.0.0-48-generic
cpu: Intel(R) Core(TM) Ultra 5 245K
cores: 14 (cpu0-5 P-core 3.7 GHz, cpu6-13 E-core 3.3 GHz)
governor: powersave
memory: 30Gi
qemu: QEMU emulator version 10.2.1 (Debian 1:10.2.1+ds-1ubuntu3.4)
oha: oha 1.17.0 / wrk: wrk debian/4.1.0-4build3 [epoll] Copyright (C) 2012 Will Glozer / h2load: h2load nghttp2/1.68.0
```

One machine runs both the target VMs and the load tools. This limit is accepted and recorded in every report: there is no separate hardware, so absolute numbers are not comparable to a real VPS. What can be trusted is the relative comparison between Rakitra and other platforms in the same lab.

## Layout

| Role | Where | Host cores |
|---|---|---|
| Target VMs (main, worker, other platforms) | KVM, 1 vCPU, 512 MiB, one P core per VM | cpu 0 to 3 |
| Load tools (`oha`, `wrk`, `h2load`, `slowhttptest`) | host | cpu 8 to 13 (E cores) |
| Host and supporting services | host | cpu 4 to 7 |

- Network: bridge `rklab0` (10.77.0.0/24) without forwarding and without NAT. A VM cannot reach the internet unless `lab.sh nat on` is run. NAT is needed to pull images of other platforms and build toolchains; turn it on only while needed, then run `nat off`.
- VM address: `10.77.0.<number>`, MAC `52:54:00:77:00:<number>`.
- CPU governor: `lab.sh governor performance` during measurements, `governor restore` afterwards.
- Images: the official images pinned by `rakitra-vm` (Debian 12 and 13, Ubuntu 22.04 and 24.04, Alpine 3.25), with verified checksums.

## Usage

```sh
tools/lab/lab.sh net-up
tools/lab/lab.sh start main debian-12 11 0      # name, image, number, host core
tools/lab/lab.sh start w1 ubuntu-24.04 12 1
tools/lab/lab.sh wait main
tools/lab/lab.sh ssh main uname -r
tools/lab/lab.sh net-down                        # stop all VMs, delete the bridge
```

Working files are in `target/lab/` (not tracked by git).

## Lab verification (2026-12-24)

Four images (Debian 12 and 13, Ubuntu 24.04, Alpine 3.25) boot in the lab with 1 vCPU / 512 MiB (about 460 MiB visible to the guest). Key based SSH works, the VMs reach each other over the bridge, and the internet is not reachable from a guest. QEMU affinity was checked with `taskset -cp`. Ubuntu 22.04 had not been tried in the lab at that point; it was tried in step 10.1b.

## Long running gates

[tools/lab/gate.sh](../../tools/lab/gate.sh) runs the long gates (`cargo test`, `just check`, mutation testing, fuzzing) detached from the terminal, in a `systemd-run --user` scope with `MemoryMax` and no swap, under `systemd-inhibit` so the machine does not sleep. The reason: on 2026-12-17 a single mutant made a test grow to about 29 GB and the OOM killer took down the machine. With this limit only the scope dies. Output is written to `target/gates/<name>.log` and the final status to `target/gates/<name>.done`.

```sh
tools/lab/gate.sh b1-test 20G cargo test --workspace --all-features --locked
tools/lab/gate.sh b2-mutants 12G just mutants-all
```
