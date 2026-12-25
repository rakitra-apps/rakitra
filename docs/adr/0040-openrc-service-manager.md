# 0040 · `ServiceManager` OpenRC: unit, status, log, dan build di Alpine

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: rencana 8.2 disetujui owner, 2026-12-23 (status, log, dan build ikut di 8.2; log ke file; master key ditunda ke 8.4). ADR disetujui owner, 2026-12-23.

## Konteks

[ADR 0039](0039-rakitra-run.md) memberi `rakitra-run`, tetapi tidak ada yang memanggilnya. Di kode, systemd terpasang kaku di empat tempat:

| Bagian | Sekarang (systemd) |
|---|---|
| Tulis, hapus, start, stop unit | `bins/rakitra-helper/src/unit.rs`: file unit dan `systemctl` |
| Status instance | `rakitrad` menjalankan `systemctl show` tanpa root ([ADR 0010](0010-native-runtime-systemd.md)) |
| Log app | helper menjalankan `journalctl` ([ADR 0015](0015-env-file-and-app-logs.md)) |
| Build | helper menjalankan `systemd-run --wait` dengan sandbox unit ([ADR 0012](0012-builds-and-toolchains.md)) |

Alpine tidak punya systemd, journal, maupun `systemd-run`. Agar app bisa di-deploy, dilihat statusnya, dan dibaca lognya di Alpine, keempatnya butuh padanan. Pengerasan host (`hardening.rs`: timer pemulihan firewall, reload `ssh`) juga memakai `systemctl`, tetapi itu bagian installer dan setup Alpine di 8.4, bukan di sini.

## Keputusan

1. **Trait `ServiceManager` di helper**, dua implementasi: `Systemd` (kode `unit.rs` yang ada, perilaku tidak berubah) dan `OpenRc`. Pemilihan terjadi sekali saat helper mulai: `/run/systemd/system` ada → systemd; `/run/openrc` ada → OpenRC; selain itu helper menolak mulai dengan pesan jelas (tanpa tebakan, sejalan dengan [09-platform-support](../09-platform-support.md)). `System` menyimpan pilihannya sebagai enum, jadi tanpa `dyn` dan tanpa alokasi. Kontrak IPC (`WriteUnit`, `RemoveUnit`, `Service`) tidak berubah.
2. **Unit di OpenRC** per instance, ditulis helper dari spec bertipe, tidak pernah dari teks luar:
   - `/etc/init.d/rakitra-<app>--<port>` (root, `0755`), script `openrc-run` dengan `supervisor=supervise-daemon`, `command=/usr/local/libexec/rakitra/rakitra-run`, `command_args=` berisi satu path spec, `respawn_delay=2`, `respawn_max=0`, `depend() { need net }`. Tidak ada secret, argumen app, atau env di script: semuanya ada di spec dan env file yang dibaca `rakitra-run` selagi root.
   - `/etc/rakitra/run/<app>--<port>.json` (root, `0600`, direktori `0700`): `UnitSpec` yang sama dengan yang dibaca `rakitra-run` ([ADR 0039](0039-rakitra-run.md)). Ditulis atomik sebelum script.
   - start: `rc-update add <unit> default` lalu `rc-service <unit> start`; stop: `rc-service <unit> stop` lalu `rc-update del <unit> default`; restart: `rc-service <unit> restart`. Menghapus instance: stop, `rc-update del`, hapus script dan spec, lalu hapus direktori cgroup `/sys/fs/cgroup/rakitra/<app>--<port>` (ADR 0039, konsekuensi).
   - `supervise-daemon` menjalankan ulang proses yang keluar dengan kode apa pun, sedangkan systemd `Restart=on-failure` hanya bila gagal. Selisih ini dicatat di 8.3.
3. **Allowlist helper bertambah** hanya `rc-service` dan `rc-update` (path absolut tetap di `runner.rs`, lingkungan kosong, argumen terpisah, tanpa shell, seperti `systemctl`). Nama unit di argumen selalu hasil `unit_name`.
4. **Pengaturan degradasi.** `--allow-degraded` untuk `rakitra-run` ditambahkan ke `command_args` hanya bila berkas `/etc/rakitra/run.allow-degraded` ada (root, `0600`; dibuat owner, tidak ada API untuk membuatnya). Default: fail-closed.
5. **Status di OpenRC** dibaca `rakitrad` tanpa root, tanpa memanggil `rc-service` (yang butuh root untuk sebagian operasi): helper tidak dilibatkan. `rakitrad` membaca `/run/openrc/supervise-<unit>.pid`/`/run/<unit>.pid` dan `/proc/<pid>` untuk `MainPID`, dan keberadaan script di `/etc/init.d` untuk `NotFound`. Pemetaan ke `InstanceState`: pid hidup → `Active`; script ada, pid tidak ada, dan dijadwalkan di runlevel `default` → `Failed`; ada tetapi tidak dijadwalkan → `Inactive`; script tidak ada → `NotFound`. `NRestarts` tidak tersedia di `supervise-daemon`; nilainya `0` dan UI menampilkan "tidak tersedia" (8.3). Detail dan nama berkas dipastikan di 8.2c terhadap Alpine nyata; bila tidak bisa dibaca tanpa root, status dipindah ke permintaan helper `Status` (hanya-baca), tanpa mengubah `RuntimeDriver`.
6. **Log di OpenRC** ke file, bukan syslog: syslog tidak punya cursor yang andal dan menyatukan log semua app.
   - `output_log` dan `error_log` script menunjuk satu berkas `/var/log/rakitra/<app>.log` (root `0600`, direktori `0700`; `supervise-daemon` membukanya sebagai root dengan `O_APPEND`, app hanya mewarisi fd).
   - Helper membaca berkas itu sendiri (bukan program lain): satu baris = satu entri; `priority` selalu `info` karena stdout dan stderr tidak dibedakan (dicatat di 8.3); batas baris, jumlah entri, dan jumlah pembacaan bersamaan sama dengan jalur journal ([`LOG_OUTPUT_LIMITS`](../../bins/rakitra-helper/src/logs.rs), `MAX_LOG_READS`).
   - Cursor: `<generasi>.<offset>` (byte di akhir baris terakhir yang dibaca; generasi naik tiap rotasi) agar lolos `LogCursor`. Cursor dari generasi lain dibaca sebagai awal berkas generasi itu.
   - Rotasi `copytruncate` oleh helper saat berkas melewati 8 MiB, dicek saat `ReadLogs`, `Service` (start dan restart), dan `WriteUnit`; satu salinan lama (`.1`) disimpan. Berkas ikut dihapus bersama app (`remove_app`).
7. **Build di OpenRC** tanpa `systemd-run`: helper menjalankan `rakitra-run --build <spec>` sebagai proses anak. Mode build `rakitra-run` (bagian dari 8.2d) memakai kunci yang sama kecuali: bind TCP tidak dibatasi, connect bebas, yang writable hanya cache build app dan `/tmp` privat; cgroup `rakitra/build-<app>` dengan `memory.max=1G`, `cpu.max` sebanyak core, `pids.max=512`. Bila waktu habis, helper menulis `1` ke `cgroup.kill` dan menunggu cgroup kosong, jadi tidak ada proses build yang tertinggal. Batas satu build sekaligus, batas 30 menit, dan alur salin sumber tetap milik `build.rs` dan tidak berubah.
8. **Master key** di OpenRC (docs/04) tidak termasuk di sini; ditentukan bersama installer di 8.4.
   - **Perubahan di 8.2c** (hasil implementasi): status dibaca `rakitrad` dengan `rc-service <unit> status` (tanpa root; teks `status: <kata>` dari stdout dan stderr, exit code tidak dipakai karena `stopped` dan `crashed` keluar non-nol): `started`→`Active`, `starting`→`Activating`, `stopping`→`Deactivating`, `stopped`/`inactive`→`Inactive`, `crashed`→`Failed`, lainnya→`Other`; script tidak ada→`NotFound`. `MainPID` dibaca dari `/run/<unit>.pid` dan `/proc` (belum diverifikasi di Alpine nyata: 8.3/8.5). Log: cursor berbentuk `g=<generasi>;o=<offset>` (karakter `;` dan `=` sudah lolos `LogCursor`), generasi disimpan di `/var/log/rakitra/<app>.gen`; `priority` adalah `None` (bukan `info`, karena stdout dan stderr tidak dibedakan), `time` adalah waktu tulis terakhir berkas (berkas tidak punya cap waktu per baris), dan `port` adalah port instance dengan script terbaru. Baris terakhir tanpa newline tidak dikirim sampai selesai. Berkas log ikut dihapus bersama app.
   - **Perubahan di 8.2d** (hasil implementasi): bukan mode `--build` terpisah, tetapi `rakitra-run [--allow-degraded] --job /etc/rakitra/run/build-<app>.json`. Helper menulis `JobSpec` (program, argumen, direktori kerja, jalur baca, jalur tulis, env, batas memori/CPU/pid) sebagai berkas milik root 0600; `rakitra-run` membangun `Plan` yang sama dengan instance (cgroup `rakitra/build-<app>`, mount namespace, Landlock, seccomp, ganti uid), jadi sandbox build identik dengan sandbox app, dengan port bind 0 dan tanpa variabel `PORT`. Batas waktu langkah adalah timeout runner helper (tanpa `GRACE`); setelah tiap langkah, berhasil atau gagal, helper menulis `1` ke `cgroup.kill` dan menunggu `cgroup.procs` kosong. Waktu habis di OpenRC dilaporkan sebagai `BuildFailed`/`FetchFailed` ("ran out of time"). `git clone` memakai jalur yang sama: kredensial tetap di berkas root (`env_file`) yang dibaca `rakitra-run`, seperti `EnvironmentFile=` di systemd. `umask` diwarisi dari helper (diharapkan 022; belum diverifikasi di Alpine nyata).
9. **Pemecahan**: 8.2a refactor ke trait (systemd tidak berubah); 8.2b unit OpenRC dan allowlist; 8.2c status dan log; 8.2d build. Tidak ada dependensi baru.

## Konsekuensi

- App di Alpine mendapat isolasi `rakitra-run` penuh, dan semua jalur (deploy, status, log, build) bekerja tanpa systemd. Kontrak `RuntimeDriver` dan IPC helper tidak berubah.
- Yang tidak setara dicatat dan ditampilkan di 8.3: restart pada kode keluar 0, `NRestarts` tidak ada, prioritas log tidak ada, tidak ada `ProtectClock`/`ProtectHostname` mandiri.
- Log OpenRC dibatasi 2 × 8 MiB per app; entri lama hilang lebih cepat daripada di journal.
- Permukaan helper bertambah dua program (`rc-service`, `rc-update`) dan satu jalur baca file log; keduanya dijaga allowlist, nama dari tipe, dan batas ukuran.
- Dokumen yang diperbarui: [02-runtime](../02-runtime.md), [09-platform-support](../09-platform-support.md), [ADR 0039](0039-rakitra-run.md) (bagian "Integrasi"), roadmap fase 1.
- Test: render script dan spec (golden), perintah yang dijalankan (runner palsu), pemetaan status dari direktori palsu, cursor dan rotasi log (batas, generasi lama, baris terlalu panjang), cgroup kill saat build kehabisan waktu; suite isolasi di OpenRC menyusul di 8.3.
