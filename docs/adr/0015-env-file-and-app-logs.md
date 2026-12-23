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

- `after` adalah cursor journal dari jawaban sebelumnya, atau kosong untuk baris terakhir. Cursor bertipe `LogCursor`: 1 sampai 256 karakter `A-Z`, `a-z`, `0-9`, `;`, dan `=`. Susunan di dalamnya (`s=…;i=…;b=…`) milik journald dan tidak diperiksa: cursor yang rusak ditolak `journalctl` dan dijawab `command_failed`. Cursor dari klien di 3.7c diperlakukan dengan aturan yang sama. `max` 1 sampai 200.
- Helper mencari user `rk-<app>` di `/etc/passwd`, baris demi baris, dan berhenti di baris user itu. Bila user belum ada, app belum pernah punya instance, dan jawabannya kosong dengan cursor `after`. User bernama sama yang tidak dibuat Rakitra ditolak `not_rakitra`. Lalu helper menjalankan `/usr/bin/journalctl --no-pager --quiet --all --output=json --output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT --lines=<max> [--after-cursor=<after>] -- _UID=<uid> RAKITRA_APP=<app>`, dengan `env_clear`, stdin kosong, dan batas waktu 10 detik. Unit instance membawa `LogExtraFields=RAKITRA_APP=<app>` ([ADR 0010](0010-native-runtime-systemd.md#amandemen-37b)), jadi kedua field itu bersama-sama hanya cocok dengan entri instance app: entri build dan fetch milik user yang sama tidak ikut dihitung `--lines`. Yang dicocokkan `_UID`, bukan `--unit=rakitra-<app>--*.service`: pola `--unit` yang belum cocok dengan unit mana pun di journal membuat `journalctl` gagal (systemd 259: "Failed to add filter for units"), dan pola itu juga mengambil pesan systemd sendiri tentang unit tersebut, yang ikut dihitung `--lines` lalu dibuang. `--all` perlu karena tanpa itu `journalctl` menulis field lebih dari 4096 byte sebagai `null`, sehingga pesan panjang hilang, bukan terpotong.
- Helper membaca stdout baris demi baris dan hanya memegang satu baris, paling besar 64 KiB (cukup untuk baris terpanjang yang diterima journald dari output program, 48 KiB, sebagai teks biasa). Baris yang lebih panjang tidak pernah dipegang utuh: potongannya diteruskan satu per satu hanya untuk mencari cursor. Satu pembacaan memakai sekitar 250 KiB (baris, buffer baca, pesan yang sedang di-parse, entri jawaban, dan frame jawaban). Paling banyak 2 pembacaan berjalan bersamaan; yang ketiga ditolak `in_use` dan `rakitrad` mencoba lagi di putaran berikutnya. Jadi pembacaan log memakai paling banyak sekitar 0,5 MB dari anggaran 3 MB dan tidak pernah menghabiskan 8 slot koneksi helper yang juga dipakai deploy.
- Setiap baris JSON diperiksa lagi: hanya entri yang `_SYSTEMD_UNIT`-nya persis `rakitra-<app>--<port>.service` yang dikembalikan. `_UID` dan `_SYSTEMD_UNIT` diisi journald dan tidak bisa ditulis app. `RAKITRA_APP` bisa ditulis app sendiri lewat socket journal native, tetapi entri itu tetap harus lolos `_UID` dan `_SYSTEMD_UNIT`. Pemeriksaan ini juga menyaring entri user lama yang pernah memakai uid yang sama.
- Entri tanpa `MESSAGE`, dari unit lain, atau dengan waktu yang tidak terbaca tidak dikembalikan, tetapi cursor tetap bergerak melewatinya. Baris yang bukan JSON atau tanpa cursor yang sah dilewati.
- Baris yang lebih dari 64 KiB tidak dikembalikan, tetapi cursor bergerak melewatinya. Urutan field di JSON `journalctl` tidak tetap (systemd 259 bisa menulis `MESSAGE` sebelum `__CURSOR`), jadi cursor dicari di seluruh baris selagi potongannya lewat: teks `"__CURSOR":"` hanya muncul di awal field itu, karena di dalam string JSON setiap `"` di-escape, sehingga isi pesan tidak bisa memalsukannya. Tanpa itu, satu entri raksasa (misalnya lewat socket journal native) membuat setiap putaran mulai di depan entri yang sama dan log app itu berhenti selamanya. Batas total output tetap 4 MiB per pembacaan. Output yang terpotong di batas itu dijawab sukses dengan entri yang sudah terbaca, dan entri yang terpotong dilewati bila cursornya sudah lewat. Bila cursornya ada di belakang potongan, putaran berikutnya mulai di depan entri itu lagi, dan log app itu tertahan. Hanya app itu sendiri yang bisa menulis entri lebih dari 4 MiB, dan yang tertahan hanya log-nya sendiri. Batas yang lebih besar tidak menolong: setiap putaran membaca ulang entri itu, dan bila waktu 10 detik habis lebih dulu, entri yang sudah terbaca ikut hilang.
- JSON dari `journalctl` harus ringkas, tanpa spasi di sekitar `:`, seperti yang ditulis systemd 259 (diperiksa lokal). systemd lama yang menulis `"__CURSOR" : "…"` membuat setiap baris dilewati karena cursornya tidak ditemukan, jadi log kosong, bukan bocor. Versi di semua target diperiksa di M9.
- Jawaban: `logs { entries, cursor }`. Setiap entri berisi waktu (mikrodetik Unix), port instance, prioritas syslog bila ada (0 sampai 7; nilai lain dibuang tanpa membuang entrinya), dan pesan. Pesan yang bukan UTF-8 (journal mengirimnya sebagai larik byte) diubah dengan pengganti U+FFFD, lalu dipotong di 4 KiB. Entri berhenti ditambahkan sebelum jawaban melewati 48 KiB, supaya muat di frame 64 KiB. `cursor` adalah cursor entri terakhir yang dibaca, termasuk entri yang disaring, atau `after` bila tidak ada entri baru. Bila batas 48 KiB tercapai, cursor berhenti di entri terakhir yang masuk jawaban, jadi putaran berikutnya mulai dari entri pertama yang tertinggal.

### API log

- `GET /v1/apps/{id}/logs?lines=<n>&after=<cursor>`: JSON `{ entries, cursor }`. `lines` 1 sampai 200, default 100.
- `GET /v1/apps/{id}/logs/stream?after=<cursor>`: `text/event-stream`. Setiap entri satu event `log` dengan `id:` berisi cursor, sehingga `Last-Event-ID` melanjutkan stream setelah koneksi putus. `rakitrad` menanyai helper 1 detik sekali, mengirim komentar keep-alive setiap 15 detik, dan menutup stream setelah 1 jam atau saat sesi berakhir (dicek setiap putaran). Paling banyak 4 stream bersamaan di satu `rakitrad`; stream kelima dijawab `429 too_many_log_streams`.
- Izinnya sama dengan `GET /v1/apps/{id}/deployments`: tanpa mode sudo. Log bisa memuat data sensitif yang ditulis app sendiri, tetapi Rakitra tidak pernah menulis nilai env var ke log.

Rincian yang ditetapkan saat implementasi (3.7c):

- `after` di query boleh ditulis dengan percent-encoding (`%3D` untuk `=`, `%3B` untuk `;`), seperti yang dilakukan klien HTTP pada umumnya. Hasilnya tetap harus cursor yang sah. Kunci yang tidak dikenal, kunci ganda, nilai kosong, dan `lines` di luar 1 sampai 200 (termasuk `+5`) dijawab `400`. Stream tidak menerima `lines`.
- Di stream, `Last-Event-ID` lebih diutamakan daripada `after`, karena itulah yang dikirim browser saat menyambung ulang. Header yang tidak sah atau lebih dari satu dijawab `400`.
- Hanya event terakhir dari setiap putaran yang membawa `id:`, karena cursor dari helper hanya menunjuk entri terakhir. Klien yang terputus di tengah putaran bisa menerima ulang beberapa entri dari putaran itu, tetapi tidak kehilangan entri. Isi event adalah satu baris JSON, jadi baris baru di pesan app tidak bisa membuat field atau event palsu.
- Pembacaan pertama stream mengambil 100 entri terakhir (atau 100 entri setelah cursor). Putaran berikutnya mengambil paling banyak 200.
- Sesi dibaca ulang sebelum setiap putaran tanpa mencatat pemakaian. Stream yang terbuka tidak membuat sesi tetap hidup; stream berakhir setelah sesi idle 30 menit, dicabut, atau sign-out. Database yang gagal dibaca juga mengakhiri stream.
- Setiap putaran memperpanjang batas waktu koneksi 30 detik, sehingga stream tidak diputus oleh batas koneksi biasa. Stream berakhir dengan rapi (chunk terakhir terkirim) saat umurnya habis.
- Setiap putaran juga mencari app-nya lagi. Stream berakhir begitu app dihapus, sehingga tidak pernah berlanjut ke log app baru yang kelak memakai nama yang sama.
- Klien yang pergi diketahui saat stream berikutnya menulis ke koneksinya, yaitu paling lambat pada keep-alive berikutnya (15 detik). Sampai saat itu, slot stream-nya masih terpakai, sehingga browser yang memuat ulang halaman dengan 4 stream terbuka bisa mendapat `429` untuk sementara. Klien yang tidak lagi membaca (buffer stream penuh selama satu keep-alive) juga diakhiri.
- `journalctl` yang gagal saat melanjutkan dari cursor dicatat di log `rakitrad` pada level debug saja, karena setiap pemanggil bisa mengirim cursor yang tidak dikenal journal.
- Karena satu putaran paling besar 48 KiB (ditambah escaping JSON) dan setiap pengiriman diberi waktu satu keep-alive, klien butuh kecepatan baca sekitar 4 KB/s saat app menulis log sangat banyak. Klien yang lebih lambat diakhiri dan bisa menyambung ulang dengan `Last-Event-ID`.
- Pemetaan error: helper sedang membaca dua log (`in_use`) dijawab `503`; di tengah stream, putaran itu dilewati. `journalctl` yang gagal saat melanjutkan dari cursor berarti cursor-nya tidak dikenal, dijawab `400`. Kegagalan lain dicatat di log `rakitrad` dan dijawab `503`; di tengah stream, stream diakhiri. Tanpa runtime, jawabannya `503`. App yang tidak ada dijawab `404` sebelum slot stream diambil.
- Saat `rakitrad` berhenti, stream yang masih terbuka diputus setelah batas drain (5 detik), seperti koneksi lain.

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
  - Instance yang unitnya ditulis sebelum `LogExtraFields` ada tidak punya log di API sampai deploy berikutnya.
  - Nama app yang dipakai ulang setelah app lama dihapus mewarisi log app lama yang masih ada di journal.
- Yang harus dikerjakan:
  - 3.7a: batas total env var (migrasi `0013`, kode error `env_too_large`), env file berisi nilai saat deploy.
  - 3.7b: request helper `read_logs`, protokol versi 4, tipe `LogCursor`, fuzz target `helper_logs`.
  - 3.7c: endpoint log dan stream SSE, baris di [matriks otorisasi](../api/authorization.md).
  - Test sistem di VM (M9): nilai dengan baris baru, kutip, dan `$` sampai ke app tanpa berubah; `journalctl` di Debian 12 dan Ubuntu 22.04/24.04 menjawab `_UID=<uid> RAKITRA_APP=<app>` tanpa entri dengan kosong dan status 0, menerima `--all` bersama `--output-fields`, dan `--lines=<n>` bersama `--after-cursor` memberi n entri *pertama* setelah cursor, bukan n entri terakhir; cursor dari entri yang lebih dari 64 KiB ditemukan di mana pun letaknya; unit instance memberi `RAKITRA_APP` ke setiap entrinya; JSON-nya ringkas.
