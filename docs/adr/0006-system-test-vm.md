# 0006 · Lingkungan test sistem: VM QEMU dari cloud image resmi

- **Status**: Diterima
- **Tanggal**: 2026-12-10
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-10. Pilihan VM QEMU sendiri sudah disetujui owner sebagai keputusan K1 di [rencana Fase 1](../roadmap/fase-1.md#keputusan-owner); ADR ini mengatur rinciannya.
- **Amandemen**: disetujui owner, 2026-12-10, setelah harness dibangun (PR #25). Lihat [Amandemen 2026-12-10](#amandemen-2026-12-10).
- **Amandemen 2026-12-20**: disetujui owner, 2026-12-21. Lihat [Amandemen 2026-12-20](#amandemen-2026-12-20).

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

## Amandemen 2026-12-10

Membangun harness ([`tools/vm`](../../tools/vm/README.md), PR #25) memperlihatkan beberapa hal yang tidak sesuai dengan rincian di atas. Owner menyetujui perubahan ini. Bagian ini mengalahkan teks di atasnya bila keduanya berbeda.

1. **Checksum Debian tidak bertanda tangan.** Debian tidak menerbitkan tanda tangan GPG untuk checksum cloud image (`SHA512SUMS.sign` tidak ada). Image Debian karena itu dipin dari `SHA512SUMS` yang diunduh lewat HTTPS dari `cloud.debian.org`, dicocokkan dengan hash file yang diunduh, lalu di-review di PR yang mengganti image. Ubuntu dan Alpine tetap diverifikasi dengan GPG terhadap kunci distro. Langkahnya per distro ada di [README harness](../../tools/vm/README.md#mengganti-image).
2. **Manifest image ditulis di kode Rust** ([`tools/vm/src/image.rs`](../../tools/vm/src/image.rs)), bukan di `tools/vm/images.toml`, supaya harness tidak butuh dependensi `toml`. Isinya tetap sama: nama, URL bertanggal, SHA-512, dan init system. Mengganti image tetap berarti PR yang mengubah URL dan checksum.
3. **Fake proses ada di dalam crate harness** (`tools/vm/src/fake.rs`, hanya untuk `cfg(test)`), bukan di `rakitra-testkit`, karena hanya harness yang memakainya. Fake dipindah ke `rakitra-testkit` bila crate lain membutuhkannya.
4. **Cek cgroup.** OpenRC di Alpine memasang hierarki cgroup *hybrid* secara default. Karena itu skenario `smoke` mewajibkan kernel *mendukung* cgroup v2 (`/proc/filesystems`), dan mencatat apakah cgroup v2 sudah ter-mount di `/sys/fs/cgroup` sebagai fakta. Setup Rakitra di Alpine wajib menyetel `rc_cgroup_mode="unified"` ([langkah 8.4](../roadmap/fase-1.md#m8--alpineopenrc--rakitra-run)).
5. **Cakupan awal.** Hanya x86_64 yang dipin. aarch64 menyusul di [langkah 10.1](../roadmap/fase-1.md#m10--uji-akhir-dokumentasi-rilis-v020). Untuk Alpine, hanya rilis terbaru (3.25) yang dipin. Image siap pakai dibangun bersama skenario pertama yang membutuhkannya, di [langkah 5.4](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01).
6. **QEMU** memakai `-vga std` di samping `-nodefaults`: GRUB Debian 13 me-reboot terus tanpa perangkat VGA. `-no-reboot` ditambahkan agar reboot yang tak terduga langsung menggagalkan run, bukan menunggu timeout boot.

## Amandemen 2026-12-20

Skenario pertama yang butuh program tambahan adalah `acme` ([langkah 5.4e](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01)): ia butuh Pebble. Amandemen ini mengganti *image siap pakai* dengan jalur yang lebih sempit.

1. **Tanpa image siap pakai.** Host mengunduh program tambahan dengan jalur yang sama seperti image: URL berversi, HTTPS, `--max-filesize`, dan SHA-512 yang dipin di kode ([`tools/vm/src/acme.rs`](../../tools/vm/src/acme.rs)), lalu mengirimnya ke VM lewat SSH. VM tetap `restrict=on` di setiap skenario: tidak ada langkah persiapan dengan jaringan, tidak ada cache image kedua, dan tidak ada skrip persiapan yang perlu di-hash.
2. **Pebble v2.10.3** (`linux-amd64`) beserta sertifikat uji untuk listener-nya diunduh dari rilis dan tag resmi `letsencrypt/pebble`. SHA-256 rilis dicocokkan dengan digest yang diterbitkan GitHub, lalu SHA-512 yang dipin diambil dari file yang sama. Kunci listener itu materi uji publik (ada di repositori Pebble) dan hanya menjawab di dalam VM.
3. **Berlaku untuk paket berikutnya.** Server DNS untuk RFC 2136 dan sejenisnya dipin dengan cara yang sama bila berupa satu binary. Kalau suatu saat butuh paket distro (dengan dependensi sendiri), image siap pakai dari keputusan awal tetap pilihan, dan amandemen ini diganti saat itu.

## Tambahan 2026-12-25: paket distro untuk installer Alpine

Skenario `alpine` menjalankan `install-files.sh` yang asli, yang memasang paket lewat `apk add`. Jaringan VM tidak dibuka. Host mengunduh indeks `APKINDEX.tar.gz` rilis Alpine lewat HTTPS, `apk` di VM menghitung paket yang dibutuhkan, lalu host mengunduh tepat paket itu dan mengirimnya ke VM sebagai satu-satunya repositori ([`tools/vm/src/mirror.rs`](../../tools/vm/src/mirror.rs)). Berbeda dari Pebble, paket tidak di-pin dengan SHA-512 di kode karena mirror Alpine menghapus versi lama; integritasnya dijamin tanda tangan indeks yang diperiksa `apk` dengan kunci di image yang di-pin.

## Tambahan 2026-12-25: skenario `units`

Skenario lain menyalakan daemon dengan `systemd-run`, tanpa sandbox milik unit yang dikirim. Satu direktif di unit proxy (`RestrictSUIDSGID=yes`, yang menghilangkan `openat2`) karena itu lolos dari semua skenario padahal proxy tidak bisa start di server sungguhan. Skenario [`units`](../../tools/vm/src/units.rs) menjalankan `install-files.sh` di image systemd dan mensyaratkan ketiga service melayani tanpa restart. Ia berjalan paling akhir karena menggantikan daemon uji.
