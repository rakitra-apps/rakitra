# 0039 · `rakitra-run`: launcher sandbox untuk OpenRC

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana 8.1: crate `landlock` dan `seccompiler`, fail-closed bila Landlock tidak ada, `bins/rakitra-run`)

## Konteks

Di systemd, sandbox app ditulis helper sebagai direktif unit ([ADR 0010](0010-native-runtime-systemd.md)). OpenRC tidak punya direktif seperti itu. [02-runtime](../02-runtime.md#native-systemd-atau-openrc) menetapkan launcher `rakitra-run` yang membungkus app sebelum `exec`, dengan isolasi yang kurang lebih setara. Dokumen ini menetapkan bentuknya. Integrasi dengan `supervise-daemon` dan helper adalah 8.2.

## Keputusan

1. **Satu argumen: berkas spec.** `rakitra-run [--allow-degraded] <spec.json>`. Isi berkas adalah `UnitSpec` yang sama dengan unit systemd ([rakitra-ipc](../../crates/rakitra-ipc/src/helper.rs)), jadi tipe, batas, dan `deny_unknown_fields`-nya tidak diduplikasi. Helper menulisnya di `/etc/rakitra/run/<app>--<port>.json` (8.2). Launcher menolak berkas yang bukan milik root, bisa ditulis group/other, lebih dari 64 KiB, atau bukan berkas biasa; nama berkasnya harus sama dengan `<app>--<port>` isi spec. Tidak ada shell, tidak ada argumen lain.
2. **Urutan penguncian**, semuanya dalam satu proses tanpa `fork`, lalu `exec`:
   1. baca spec dan env file (`/etc/rakitra/env/<app>.env`, root `0600`, format [ADR 0015](0015-env-file-and-app-logs.md)) selagi masih root;
   2. cgroup v2: `/sys/fs/cgroup/rakitra/<app>--<port>` dengan `memory.max`, `cpu.max`, `pids.max` (512, sama dengan `TasksMax`), lalu masukkan proses sendiri;
   3. mount namespace privat (`unshare`): `/` dibuat `rprivate` lalu di-bind read-only; `/tmp` tmpfs privat (`nosuid,nodev`); `/dev` tmpfs berisi `null`, `zero`, `full`, `random`, `urandom`; `/proc/sys` dan `/sys` read-only; hanya direktori data app (`/var/lib/rakitra-apps/<app>`, dibuat helper, milik `rk-<app>`) yang writable;
   4. `no_new_privs`, `setgroups([])`, `setgid`, `setuid` ke `rk-<app>` (dibaca dari `/etc/passwd`, UID dan GID bukan 0), buang bounding set, capability, dan ambient set;
   5. Landlock: ruleset dibuat dan path-nya dibuka selagi masih root (langkah 3), lalu diberlakukan di sini, setelah identitas berganti;
   6. seccomp, terakhir;
   7. `chdir` ke rilis, lingkungan baru (`PORT`, `PATH`, isi env file), `execve` program.
   Gagal di langkah mana pun menghentikan peluncuran dengan kode keluar bukan nol dan pesan di stderr: app tidak pernah berjalan dengan sandbox setengah.
3. **Landlock** (crate `landlock`, ABI terbaik yang tersedia): baca + eksekusi untuk `/usr`, `/lib`, `/bin`, `/sbin`, direktori toolchain; baca untuk `/etc` terpilih (`resolv.conf`, `hosts`, `ssl`, `nsswitch.conf`, `passwd`, `group`, `localtime`), `/proc/self`, `/dev` minimal; baca + eksekusi untuk rilis app; baca-tulis untuk data app dan `/tmp`. Port: bind TCP hanya ke port instance (setara `SocketBindAllow`/`SocketBindDeny`), connect bebas.
4. **seccomp** (crate `seccompiler`): daftar putih setara `@system-service` untuk x86_64 dan aarch64, aksi untuk syscall di luar daftar `KILL_PROCESS`, sama dengan systemd. Hanya arsitektur native yang diizinkan. Daftar ditulis di kode sebagai tabel per arsitektur dan diuji oleh suite isolasi 8.3.
   Mount namespace memakai `rustix::thread::unshare` (hanya `CLONE_NEWNS`); rustix menandainya usang karena varian lain berisiko, jadi pemanggilnya memakai `#[allow(deprecated)]` dengan alasan tertulis. Setiap mount di `/proc/self/mountinfo` dibuat read-only dengan flag aslinya dipertahankan, kecuali data app dan `/tmp`.
5. **Fail-closed dan `--allow-degraded`.** Yang tidak pernah opsional: cgroup, user, `no_new_privs`, capability, seccomp, mount namespace. Landlock dan bagiannya (berkas ABI 1, jaringan ABI 4) wajib; bila kernel tidak mendukungnya, `rakitra-run` menolak jalan kecuali `--allow-degraded`, yang mencatat satu baris `degraded: <fitur>` per fitur yang hilang di stderr. Helper hanya memberi opsi itu bila owner menyalakannya di konfigurasi (8.2). UI menampilkan fitur yang hilang (8.3).
6. **Dependensi**: `landlock` dan `seccompiler` (owner, 2026-12-23), `rustix` dengan fitur `thread` dan `mount`, `serde_json`, `clap` (builder). Tanpa tokio. `unsafe_code = "forbid"` tetap berlaku; `unsafe` hanya ada di dependensi.
7. **Anggaran**: ≤ 3 MB RSS (hanya hidup sebentar sebelum `exec`, yang menggantikan prosesnya), binary ikut anggaran statis musl.
8. **Pemecahan**: 8.1a spec, rencana murni, dan kerangka binary; 8.1b cgroup dan identitas; 8.1c mount dan Landlock; 8.1d seccomp dan target fuzz. Sampai 8.1d selesai, `rakitra-run` menolak menjalankan app (hanya `--check`).

## Konsekuensi

- Rencana penguncian (path, nilai cgroup, aturan Landlock) dihitung oleh fungsi murni dari spec, sehingga bisa dites tanpa root.
- Cgroup yang tertinggal setelah app berhenti dipakai ulang oleh instance berikutnya dengan nama yang sama; helper menghapusnya saat unit dihapus (8.2).
- Setara tidak berarti sama: tidak ada `ProtectClock`/`ProtectHostname` mandiri; seccomp dan `CAP` kosong menutupnya. Perbedaan dicatat di 8.3.
