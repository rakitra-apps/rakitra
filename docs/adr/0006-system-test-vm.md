# 0006 · Lingkungan test sistem: VM QEMU dari cloud image resmi

- **Status**: Diusulkan
- **Tanggal**: 2026-12-10
- **Pengusul**: Claude Code
- **Disetujui oleh**: (diisi saat diterima). Pilihan VM QEMU sendiri sudah disetujui owner sebagai keputusan K1 di [rencana Fase 1](../roadmap/fase-1.md#keputusan-owner); ADR ini mengatur rinciannya.

## Konteks

Mulai Fase 1, banyak kode Rakitra hanya bisa diuji di sistem sungguhan: unit systemd dan script OpenRC, pembuatan user `rk-<app>`, nftables, cgroup v2, Landlock, seccomp, installer, dan proses yang berjalan sebagai root. `cargo test` di mesin pengembang tidak boleh melakukan semua itu, karena mengubah host dan butuh root.

Batasan:
- Distro tier 1 (Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.20+) harus diuji dengan init system dan kernel-nya sendiri ([09-platform-support](../09-platform-support.md)).
- CI GitHub hanya berjalan untuk PR ke `main`. PR ke `develop` di-merge dengan gate lokal, jadi lingkungan ini harus jalan di mesin lokal dan di CI dengan cara yang sama.
- Uji penerimaan memakai 1 vCPU / 512 MB (keputusan K2).
- Image yang diunduh adalah input yang tidak dipercaya sampai diverifikasi.
- Tidak menambah dependensi Rust kalau alat sistem yang sudah umum cukup.

## Pilihan yang dipertimbangkan

1. **VM QEMU/KVM dari cloud image resmi.** Kernel, init system, dan paket persis seperti di VPS pengguna. Bisa dibatasi CPU dan RAM-nya. Kekurangannya: lebih lambat dinyalakan (beberapa detik dengan KVM), dan butuh akses `/dev/kvm`.
2. **Container (Podman/Docker/LXD) dengan systemd di dalamnya.** Cepat, tetapi berbagi kernel dengan host. Test nftables, cgroup, Landlock, dan sysctl jadi mengubah host atau butuh privilege yang melemahkan isolasi. OpenRC di container juga tidak sama dengan di VM.
3. **VM yang dikelola alat lain (Vagrant, Incus).** Menambah alat besar yang harus dipasang di mesin pengembang dan di CI, dengan lisensi dan perilaku yang harus diperiksa lagi.

## Keputusan

**Pilihan 1**, dengan aturan berikut.

**Image**
- Daftar image ada di `tools/vm/images.toml`: per distro dan arsitektur, URL image bertanggal (bukan `latest`) dan checksum SHA-512 yang dipin di repo. Mengganti image berarti PR yang mengubah URL dan checksum. Saat image diganti, checksum diambil dari file `SHA*SUMS` resmi yang tanda tangan GPG-nya diperiksa terhadap kunci distro.
- Image yang diunduh disimpan di cache (`target/vm/images/`) dan dicek ulang checksum-nya setiap kali dipakai. Checksum yang tidak cocok menghapus file itu dan menghentikan run.
- Image dasar tidak pernah diubah. Setiap run memakai overlay qcow2 baru di atasnya, yang dihapus setelah run selesai.

**Isolasi**
- QEMU dijalankan sebagai user biasa, tidak pernah dengan `sudo`.
- Jaringan memakai user-mode networking dengan `restrict=on`: VM tidak bisa menghubungi host maupun internet. Satu-satunya jalur adalah port SSH yang diteruskan ke `127.0.0.1` pada port acak.
- Paket yang dibutuhkan test (mis. Pebble untuk ACME, server DNS untuk RFC 2136) dipasang sekali ke **image siap pakai** dalam langkah persiapan yang punya akses jaringan. Image siap pakai itu juga di-cache dan diidentifikasi dengan hash dari image dasar dan script persiapannya.
- Akses ke VM memakai kunci SSH ed25519 yang dibuat baru setiap run, dan dikirim lewat cloud-init NoCloud (diambil dari SMBIOS, tanpa ISO, jadi tidak butuh alat pembuat ISO).

**Harness**
- Crate `tools/vm` (`rakitra-vm`), tanpa dependensi baru. Ia memanggil `qemu-system-*`, `qemu-img`, `ssh`, `ssh-keygen`, dan `sha512sum` sebagai proses biasa: tanpa shell, dengan argumen tetap, dan setiap langkah punya timeout.
- Default VM: 1 vCPU, 512 MB RAM, sama dengan target minimum. Skenario boleh meminta lebih bila perlu (mis. build), dan alasannya dicatat di skenario tersebut.
- Skenario ditulis dalam Rust, memakai binary build musl yang dirilis (`just build`), dan tidak bagian dari `cargo test`, sehingga `cargo test` tetap tidak menyentuh host.
- Logika harness (manifest, verifikasi checksum, susunan argumen QEMU, isi cloud-init, timeout) diuji dengan `cargo test` dan ikut gate coverage 95 %. Jalur yang menjalankan proses diuji dengan program pengganti (fake) dari `rakitra-testkit`, bukan dengan QEMU sungguhan.
- Kalau `/dev/kvm` tidak bisa dipakai, harness berhenti dengan pesan yang menjelaskan cara memperbaikinya. Emulasi tanpa KVM hanya dipakai bila diminta secara eksplisit (`--tcg`), karena terlalu lambat untuk gate rutin.

**Gate**
- `just system <distro>`: semua skenario di satu distro. Wajib dijalankan sebelum merge PR yang menyentuh `rakitra-helper`, runtime, proxy, installer, atau `rakitra-run`, di distro yang relevan.
- `just system-all`: semua distro tier 1. Wajib sebelum rilis, bersama `just long` dan `just mutants-all`.
- CI untuk PR ke `main` dan rilis menjalankan `just system-all` untuk x86_64 di runner Linux GitHub (yang menyediakan KVM). aarch64 diuji di rilis; kalau runner arm64 tidak menyediakan KVM, rilis memakai `--tcg` dan durasinya dicatat.

## Konsekuensi

- Mesin pengembang butuh QEMU, `qemu-img`, OpenSSH client, dan akses ke `/dev/kvm` (biasanya lewat grup `kvm`). Kebutuhan ini dicatat di [testing](../dev/testing.md).
- Test sistem lebih lambat dari unit test, jadi skenario dibuat untuk hal yang memang butuh sistem sungguhan. Logika lain tetap diuji dengan unit test dan property test.
- Image siap pakai menjadi bagian dari rantai kepercayaan test. Script persiapannya ada di repo dan di-review seperti kode.
- Langkah [0.3 dan 0.4](../roadmap/fase-1.md#m0--persiapan-fase-1) membangun harness dan gate ini. Dokumen yang diperbarui di langkah itu: [testing](../dev/testing.md), [code-review](../dev/code-review.md#1-gate-otomatis-ci), [gitflow](../dev/gitflow.md#rilis).
