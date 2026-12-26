# Lab uji ketahanan dan benchmark

Lab ini dipakai untuk semua pengukuran di roadmap M10 (10.6 sampai 10.8). Skripnya ada di [tools/lab/lab.sh](../../tools/lab/lab.sh); hasil dan metodologi disimpan di folder ini supaya bisa dibandingkan dan direproduksi.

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

Satu mesin menjalankan VM target dan alat beban sekaligus. Itu batasan yang diterima dan dicatat di setiap laporan: tidak ada hardware terpisah, jadi hasil absolut tidak setara VPS sungguhan. Yang bisa dipercaya adalah perbandingan relatif antara Rakitra dan pesaing di lab yang sama.

## Topologi

| Peran | Tempat | Core host |
|---|---|---|
| VM target (main, worker, pesaing) | KVM, 1 vCPU, 512 MiB, satu core P per VM | cpu 0 sampai 3 |
| Alat beban (`oha`, `wrk`, `h2load`, `slowhttptest`) | host | cpu 8 sampai 13 (core E) |
| Host dan layanan pendukung | host | cpu 4 sampai 7 |

- Jaringan: bridge `rklab0` (10.77.0.0/24) tanpa forwarding dan tanpa NAT. VM tidak bisa menjangkau internet kecuali `lab.sh nat on` dijalankan (untuk menarik image pesaing dan toolchain build; dibuka hanya selama pengukuran, lalu `nat off`).
- Address VM: `10.77.0.<nomor>`, MAC `52:54:00:77:00:<nomor>`.
- Governor CPU: `lab.sh governor performance` selama pengukuran, `governor restore` sesudahnya.
- Image: image resmi yang dipin `rakitra-vm` (Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.25), checksum diverifikasi.

## Pemakaian

```sh
tools/lab/lab.sh net-up
tools/lab/lab.sh start main debian-12 11 0      # nama, image, nomor, core host
tools/lab/lab.sh start w1 ubuntu-24.04 12 1
tools/lab/lab.sh wait main
tools/lab/lab.sh ssh main uname -r
tools/lab/lab.sh net-down                        # hentikan semua VM, hapus bridge
```

Berkas kerja ada di `target/lab/` (tidak ikut git).

## Verifikasi lab (2026-12-24)

Empat image (Debian 12 dan 13, Ubuntu 24.04, Alpine 3.25) boot di lab dengan 1 vCPU / 512 MiB (sekitar 460 MiB terlihat oleh guest), SSH berkunci berfungsi, VM saling terhubung lewat bridge, dan internet tidak terjangkau dari guest. Afinitas QEMU dicek dengan `taskset -cp`. Ubuntu 22.04 belum dicoba di lab; dicoba di langkah 10.1b.

## Gate panjang

[tools/lab/gate.sh](../../tools/lab/gate.sh) menjalankan gate panjang (`cargo test`, `just check`, mutation, fuzz) terlepas dari terminal, dalam scope `systemd-run --user` dengan `MemoryMax` dan tanpa swap, di bawah `systemd-inhibit` supaya mesin tidak tidur. Alasannya: pada 2026-12-17 satu mutant membuat test membengkak sampai sekitar 29 GB dan OOM killer mematikan mesin; dengan batas ini scope-nya yang mati. Keluaran ada di `target/gates/<nama>.log` dan status akhir di `target/gates/<nama>.done`.

```sh
tools/lab/gate.sh b1-test 20G cargo test --workspace --all-features --locked
tools/lab/gate.sh b2-mutants 12G just mutants-all
```
