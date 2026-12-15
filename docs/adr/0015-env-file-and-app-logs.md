# 0015 · Env file saat deploy dan log app

- **Status**: Diterima
- **Tanggal**: 2026-12-15
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-13 (langkah 3.7: total env var paling besar 1 MiB per app dan diterapkan pada deploy berikutnya, termasuk rollback; log dibaca lewat request helper `read_logs { app, cursor, max }` yang hanya memanggil `journalctl` untuk unit app itu dengan batas; follow lewat SSE dengan `rakitrad` menanyai helper sekitar 1 detik sekali memakai cursor; `rakitrad` tidak pernah masuk grup `systemd-journal`). Rincian lain dipilih Claude Code dengan default paling aman.
- **Memperbarui**: [ADR 0010](0010-native-runtime-systemd.md) (isi env file, request helper baru), [ADR 0002](0002-ipc-wire-format.md) (protokol IPC versi 4), [08-data](../08-data.md#env-var-migrasi-0004-dan-0013)

## Konteks

Sampai langkah 3.6, env var sebuah app sudah tersimpan tersegel ([ADR 0008](0008-secret-encryption.md)) dan unit app sudah memuat `EnvironmentFile=/etc/rakitra/env/<app>.env` ([ADR 0010](0010-native-runtime-systemd.md)). Tetapi `rakitrad` baru memasang env file kosong, dan log app belum bisa dibaca dari API.

Batasan:

- `rakitrad` berjalan tanpa root dan tidak boleh membaca journal sistem: journal memuat log semua layanan dan semua app.
- Frame IPC helper paling besar 64 KiB ([ADR 0010](0010-native-runtime-systemd.md)).
- systemd membaca env file sebagai root dan mem-parse-nya dengan aturan kutip sendiri. Nilai env var boleh berisi baris baru, kutip, dan `$` ([ADR 0008](0008-secret-encryption.md)), jadi penulisannya harus tepat, atau sebagian nilai hilang tanpa pesan.
- Helper menolak env file lebih dari 2 MiB (`MAX_ENV_FILE_LEN`).
- Tanpa dependensi baru.

## Pilihan yang dipertimbangkan

### A. Kapan env var berlaku

1. **Pada deploy berikutnya**, termasuk rollback. Mengubah env var tidak menyentuh instance yang berjalan.
2. **Seketika**, dengan restart instance. Restart tanpa blue-green berarti downtime, dan perubahan beberapa var sekaligus memicu beberapa restart.

### B. Batas total env var

1. **Dihitung seperti environment proses**: setiap var dihitung `panjang nama + panjang nilai + 2` (`=` dan NUL penutup), totalnya paling besar 1 MiB per app. Env file yang ditulis dari var itu tidak pernah lebih dari 2 kali total, jadi selalu muat dalam 2 MiB.
2. **Hanya jumlah nilai.** Nama dan escape bisa membuat env file melewati 2 MiB, lalu deploy gagal di helper.

### C. Siapa membaca journal

1. **Helper**, dengan request `read_logs` yang hanya bisa menyebut app. Helper sudah root, dan pilihan unitnya diturunkan dari nama app, bukan dari input.
2. **`rakitrad` di grup `systemd-journal`.** `rakitrad` yang dibobol bisa membaca log semua layanan.

### D. Follow

1. **SSE, `rakitrad` menanyai helper sekitar 1 detik sekali** dengan cursor terakhir. Satu request helper per detik per stream, dan jumlah stream dibatasi.
2. **Helper menahan `journalctl --follow`** dan mengalirkan baris. Satu koneksi IPC terbuka selama stream, dan protokol IPC harus berubah dari satu request satu jawaban.

## Keputusan

Dipilih A1, B1, C1, D1.

### Env file

- Batas total B1 dipegang dua kali: di transaksi yang menulis env var (`409 env_too_large`, dihitung dari panjang nilai tersegel dikurangi 45 byte header, nonce, dan tag, tanpa membuka nilai) dan oleh trigger migrasi `0013` pada `INSERT` dan `UPDATE` `env_vars`. Var yang sudah tersimpan sebelum migrasi tidak diubah.
- Saat deploy atau rollback sampai tahap start, `rakitrad` membuka semua env var app itu dan menulis env file. Setiap var menjadi satu baris `NAMA="nilai"`, berurut nama. Di dalam kutip ganda, `\`, `"`, `` ` ``, dan `$` diberi backslash; karakter lain, termasuk baris baru, ditulis apa adanya. Aturan ini sama dengan parser env file systemd sejak versi 238, jadi nilai sampai ke app tanpa berubah. App tanpa env var tetap mendapat env file kosong.
- Isi env file disusun di buffer yang dihapus (zeroize) setelah dipakai. File staging ditulis ke file sementara `0600` lalu di-rename, jadi helper tidak pernah membaca file setengah jadi. Setelah helper memasangnya, file staging dihapus: salinan nilai yang terbuka hanya ada di `/etc/rakitra/env/<app>.env` milik root. File staging yang tertinggal (setelah crash, atau karena penghapusannya gagal dan dicatat di log) dihapus saat `rakitrad` start.
- Env var yang tidak bisa dibuka (key hilang, nilai rusak), atau app yang env var-nya masih melewati 1 MiB dari sebelum migrasi `0013`, menggagalkan deploy dengan `start_failed`, sebelum unit baru ditulis. Total itu dicek sebelum satu nilai pun dibuka, supaya `rakitrad` tidak membuka sampai 16 MiB nilai. Instance yang berjalan tidak tersentuh.

### Request helper `read_logs`

`read_logs { app, after, max }`, protokol IPC versi 4:

- `after` adalah cursor journal dari jawaban sebelumnya, atau kosong untuk baris terakhir. Cursor bertipe `LogCursor`: 1 sampai 256 karakter `A-Z`, `a-z`, `0-9`, `;`, dan `=`. `max` 1 sampai 200.
- Helper menjalankan `/usr/bin/journalctl --no-pager --quiet --output=json --output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT --unit=rakitra-<app>--*.service --lines=<max>`, ditambah `--after-cursor=<after>` bila ada, dengan `env_clear`, stdin kosong, batas waktu 10 detik, dan stdout paling besar 4 MiB. Helper membaca stdout baris demi baris dan tidak pernah memegang lebih dari satu baris, paling besar 64 KiB (cukup untuk baris terpanjang yang diterima journald dari output program, 48 KiB, sebagai teks biasa). Dengan 8 koneksi helper sekaligus, puncaknya sekitar 1,5 MB, di bawah anggaran RAM 3 MB. Pembacaan berhenti di batas 4 MiB, dan baris yang sudah terbaca tetap dijawab. Nama app tidak memuat `--`, jadi pola itu hanya cocok dengan unit instance app itu, termasuk instance yang sudah dihapus.
- Setiap baris JSON diperiksa lagi: hanya entri yang `_SYSTEMD_UNIT`-nya persis `rakitra-<app>--<port>.service` yang dikembalikan. Kalau versi `journalctl` tertentu memperlakukan pola tanpa kecocokan sebagai "semua unit", log app lain dan layanan lain tetap tidak keluar.
- Entri tanpa `MESSAGE`, dari unit lain, atau dengan waktu yang tidak terbaca tidak dikembalikan, tetapi cursor tetap bergerak melewatinya. Baris yang bukan JSON atau tanpa cursor yang sah dilewati.
- Baris yang lebih dari 64 KiB, termasuk yang terpotong batas 4 MiB, juga tidak dikembalikan. Cursor-nya dibaca dari 512 byte pertama, karena `journalctl` menulis `__CURSOR` paling depan, dan cursor bergerak melewatinya. Tanpa itu, satu entri raksasa (misalnya lewat socket journal native) membuat setiap putaran mulai di depan entri yang sama dan log app itu berhenti selamanya.
- Jawaban: `logs { entries, cursor }`. Setiap entri berisi waktu (mikrodetik Unix), port instance, prioritas syslog bila ada (0 sampai 7; nilai lain dibuang tanpa membuang entrinya), dan pesan. Pesan yang bukan UTF-8 (journal mengirimnya sebagai larik byte) diubah dengan pengganti U+FFFD, lalu dipotong di 4 KiB. Entri berhenti ditambahkan sebelum jawaban melewati 48 KiB, supaya muat di frame 64 KiB. `cursor` adalah cursor entri terakhir yang dibaca, termasuk entri yang disaring, atau `after` bila tidak ada entri baru. Bila batas 48 KiB tercapai, cursor berhenti di entri terakhir yang masuk jawaban, jadi putaran berikutnya mulai dari entri pertama yang tertinggal.

### API log

- `GET /v1/apps/{id}/logs?lines=<n>&after=<cursor>`: JSON `{ entries, cursor }`. `lines` 1 sampai 200, default 100.
- `GET /v1/apps/{id}/logs/stream?after=<cursor>`: `text/event-stream`. Setiap entri satu event `log` dengan `id:` berisi cursor, sehingga `Last-Event-ID` melanjutkan stream setelah koneksi putus. `rakitrad` menanyai helper 1 detik sekali, mengirim komentar keep-alive setiap 15 detik, dan menutup stream setelah 1 jam atau saat sesi berakhir (dicek setiap putaran). Paling banyak 4 stream bersamaan di satu `rakitrad`; stream kelima dijawab `429 too_many_log_streams`.
- Izinnya sama dengan `GET /v1/apps/{id}/deployments`: tanpa mode sudo. Log bisa memuat data sensitif yang ditulis app sendiri, tetapi Rakitra tidak pernah menulis nilai env var ke log.

## Konsekuensi

- Positif:
  - Nilai env var sampai ke app persis seperti disimpan, dan salinan terbukanya hanya ada di file milik root.
  - `rakitrad` tetap tidak bisa membaca journal sistem. Paling jauh, `rakitrad` yang dibobol membaca log app, sesuatu yang memang sudah bisa ia lakukan lewat API.
  - Tanpa dependensi baru: SSE ditulis di atas `hyper::body::Body`.
- Negatif:
  - Mengubah env var butuh deploy ulang (atau rollback) supaya berlaku. UI dan CLI harus mengatakannya.
  - Env file milik app, bukan milik instance. Instance lama yang di-restart systemd setelah deploy yang gagal di tengah jalan membaca env file baru.
  - Log diperbarui paling cepat 1 detik sekali, dan satu putaran membawa paling banyak 200 entri. App yang menulis lebih dari itu per detik tertinggal, tetapi tidak kehilangan baris, karena putaran berikutnya melanjutkan dari cursor.
  - Pesan `Started`/`Stopped` dari systemd tidak ikut, karena `_SYSTEMD_UNIT`-nya `init.scope`.
  - Nama app yang dipakai ulang setelah app lama dihapus mewarisi log app lama yang masih ada di journal.
- Yang harus dikerjakan:
  - 3.7a: batas total env var (migrasi `0013`, kode error `env_too_large`), env file berisi nilai saat deploy.
  - 3.7b: request helper `read_logs`, protokol versi 4, tipe `LogCursor`, fuzz target `helper_logs`.
  - 3.7c: endpoint log dan stream SSE, baris di [matriks otorisasi](../api/authorization.md).
  - Test sistem di VM (M6): nilai dengan baris baru, kutip, dan `$` sampai ke app tanpa berubah; `journalctl` di Debian 12 dan Ubuntu 22.04/24.04 menjawab pola tanpa kecocokan dengan kosong, dan `--lines=<n>` bersama `--after-cursor` memberi n entri *pertama* setelah cursor, bukan n entri terakhir; `__CURSOR` selalu field pertama di setiap baris JSON.
