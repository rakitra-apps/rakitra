# 06 · Antarmuka

CLI, TUI, dan Web UI memakai API yang sama. Fitur baru belum dianggap selesai sebelum tersedia di ketiganya, kecuali dicatat di roadmap bahwa salah satunya menyusul.

## CLI

Di server, CLI memakai socket lokal `rakitrad`. Anggota grup `rakitra` memakainya tanpa `sudo`, setelah `rakitra login` seperti dari laptop. Root tanpa login hanya punya jalur darurat: membuat owner pertama, daftar user, reset password atau faktor kedua, cabut sesi, dan mode panel ([ADR 0009](adr/0009-api-authentication.md)).

```bash
# Instalasi (1 baris)
curl -fsSL https://get.rakitra.app | sh

# Setup (wizard): profil hardening, admin pertama + TOTP, domain panel; bisa diulang
sudo rakitra setup [--profile strict|standard|custom] [--steps ...] [--ssh-port N]
                   [--admin NAMA] [--panel-domain HOST] [--confirm-firewall]

# Dari laptop
rakitra login https://panel.example.com        # device flow, SSO/passkey
rakitra app create web --git https://github.com/me/web --branch main
rakitra domain add web app.example.com
rakitra env set web DATABASE_URL=postgres://…  # terenkripsi
rakitra deploy web                              # atau: git push → webhook
rakitra logs web -f
rakitra rollback web
rakitra db create pg-main --type postgres --runtime native
rakitra server add worker-a                     # token join untuk server baru
rakitra app create api --server worker-a …      # deploy ke worker tertentu
rakitra dns add cf --kind cloudflare            # provider DNS-01 (kredensial dari prompt)
rakitra dns list                                # tanpa kredensial
rakitra dns remove cf
rakitra panel mode private                      # atau: public
rakitra tui                                     # dashboard interaktif
```

**Prinsip CLI**
- Perintah pendek dan konsisten: `rakitra <resource> <aksi>`.
- Output tabel untuk manusia, `--json` untuk script. Format JSON dianggap API publik: perubahan yang merusak = breaking change.
- Prompt interaktif kalau argumen kurang, kecuali `--no-input` atau stdin bukan TTY.
- `--json` mencetak body jawaban API apa adanya, satu dokumen JSON per perintah di stdout, termasuk field yang belum dikenal versi CLI itu. Error dengan `--json` dicetak ke stderr dengan bentuk `ErrorBody` API (`{"error":{"code":…,"message":…}}`). Error dari CLI sendiri memakai kode `invalid_argument`, `transport_failed`, `config_invalid`, `config_busy`, `interrupted`, atau `cancelled`, dan kode API yang belum dikenal versi CLI itu ditulis `unknown`.
- Teks dari server dibersihkan sebelum dicetak untuk manusia: karakter kontrol dan karakter bidi (U+061C, U+200E, U+200F, U+202A–U+202E, U+2066–U+2069) diganti `�`, sehingga nama atau pesan tidak bisa menyisipkan escape terminal.
- `rakitra --version` menampilkan versi CLI, sedangkan `rakitra version` menanyakan versi `rakitrad`, API, IPC, dan skema database ke server. Keduanya juga mencetak tautan "Source" ke kode sumber versi yang berjalan (AGPL-3.0 pasal 13).
- Exit code konsisten ([ADR 0016](adr/0016-cli.md#output-dan-exit-code)):

  | Kode | Arti | Dari |
  |---|---|---|
  | 0 | sukses | `2xx`, `--help`, `--version` |
  | 1 | error lain | `409`, `429`, `5xx`, transport, config, stdout yang tidak bisa ditulis |
  | 2 | argumen salah | parse argumen di CLI, `400`, `413`, `422` |
  | 3 | tidak terautentikasi | `401` |
  | 4 | tidak berwenang | `403` |
  | 5 | tidak ditemukan | `404` |
  | 130 | dihentikan dengan `Ctrl-C` di prompt (kode CLI `interrupted`) | prompt |
- Secret tidak pernah diterima lewat argumen di riwayat shell bila bisa dihindari: dukung `--from-file` dan stdin.

**Sesi CLI** ([ADR 0016](adr/0016-cli.md#sesi-dan-file-config))
- `rakitra login [--username <nama>]` masuk dengan `transport: "bearer"`. Username diminta di prompt bila tidak diberikan. Password, lalu kode TOTP atau recovery code bila server menjawab `second_factor_required`, diminta tanpa echo. Enam digit dikirim sebagai kode TOTP, termasuk bila diselingi spasi seperti tampilan aplikasi authenticator (`123 456`); yang dikirim hanya digitnya. Selain itu dikirim apa adanya sebagai recovery code. Bila sudah ada token, sesi lama diakhiri (`DELETE /v1/session`) setelah token baru tersimpan. Bila gagal (selain `401`), login tetap berhasil (kode keluar 0) dan CLI menulis peringatan ke stderr bahwa sesi lama mungkin masih hidup. Dengan `--json`, peringatan itu berbentuk body error biasa.
- Tanpa terminal, atau dengan `--no-input`, `--username` wajib dan secret dibaca dari stdin satu baris per secret: password, lalu faktor kedua bila diminta. Contoh: `printf '%s\n' "$PASS" | rakitra login --username ana --no-input`.
- Prompt hanya muncul bila stdin dan stderr keduanya terminal. Saat prompt tanpa echo, tombol panah, Home, End, dan tombol kontrol lain tidak menjadi bagian jawaban. `Ctrl-C` atau `Ctrl-\` menghentikan perintah dengan kode 130 (keduanya dianggap pembatalan) setelah mode terminal dipulihkan.
- Token sesi disimpan di `$XDG_CONFIG_HOME/rakitra/config.json` (default `~/.config/rakitra/config.json`): direktori `0700`, file `0600`, ditulis lewat file baru lalu `rename`. File yang berupa symlink, bukan milik user, terbuka untuk grup atau user lain, lebih dari 64 KiB, atau berisi field yang tidak dikenal ditolak dengan kode `config_invalid` beserta cara memperbaikinya, sebelum password diminta.
- `login`, `logout`, `remote use`, `remote remove`, dan reauth (mode sudo) mengunci direktori config dari sebelum config dibaca sampai sesudah disimpan, supaya dua perintah yang berjalan bersamaan tidak saling menimpa. Perintah kedua menunggu paling lama 1 detik, lalu gagal dengan kode `config_busy` (exit 1), karena perintah pertama mungkin sedang menunggu password. `logout` dan `remote remove` tidak membuat direktori config bila belum ada.
- `rakitra login --json` mencetak jawaban sign-in tanpa field `token`. Token hanya ada di file config.
- `rakitra logout` memanggil `DELETE /v1/session`, lalu menghapus token dari config walaupun server tidak terjangkau atau menolak. Bila sesi di server tidak berhasil diakhiri (selain `401`, yang berarti sesi sudah berakhir), CLI keluar dengan kode error dan memberi tahu bahwa sesi mungkin masih hidup. Tanpa token, `logout` mencetak `Not signed in to local.` dan keluar 0. Dengan `--json`, `logout` yang berhasil tidak mencetak apa pun ke stdout.
- `login`, `logout`, dan perintah lain memakai remote default (dipilih dengan `rakitra remote use`, awalnya `local`), atau remote yang disebut `--remote <nama>`. Nama yang tidak ada di daftar adalah argumen salah (kode 2). `rakitra bridge` mengabaikan `--remote`, karena selalu memakai socket di server tempat ia berjalan.

**Remote** ([ADR 0016](adr/0016-cli.md#transport))
- `local` (socket di server ini) selalu ada dan tidak bisa dihapus. Remote lain beralamat `ssh://[user@]host[:port]`: host berupa hostname (huruf kecil, termasuk alias satu label dari `~/.ssh/config`), IPv4, atau IPv6 dalam `[...]`; user mengikuti aturan username Linux; port 1–65535. Path, query, fragment, dan password ditolak. `https://host[:port]` adalah domain panel yang dijangkau lewat TLS (lihat di bawah); `http://` ditolak, karena password dan token tidak pernah lewat koneksi tanpa enkripsi. Alamat `https://` tidak boleh memuat user, password, path, query, atau fragment. Pesan error tidak mengulang alamat yang ditolak.
- Remote `https://`: CLI menyambung langsung ke port domain panel (443 bila tidak disebut) dan memverifikasi sertifikat dengan root CA sistem operasi (`rustls-native-certs`); tidak ada opsi untuk melewati verifikasi, dan sertifikat yang tidak dipercaya membuat perintah gagal sebelum request apa pun terkirim. Header `Host` berisi domain panel supaya proxy bisa memilihnya. Tiap request memakai koneksi sendiri. `rakitra login https://<domain>` memakai alur sign-in, token, dan config yang sama dengan remote `ssh://`; nama remote bawaannya adalah hostname (IP butuh `--as`). Sesi lewat jalur ini hanya bisa dipakai selama panel berstatus public ([ADR 0022](adr/0022-panel-mode.md)).
- CLI menjalankan `ssh` dari `PATH` tanpa shell: `ssh -T -x -a -o ClearAllForwardings=yes [-l user] [-p port] -- <host> rakitra bridge`. Dengan `--no-input`, CLI menambahkan `-o BatchMode=yes`, sehingga `ssh` gagal alih-alih bertanya. Host key, agent, dan autentikasi diurus `ssh` dan `~/.ssh/config`. Pesan dan prompt `ssh` tampil di stderr.
- Batas waktu 30 detik per request mencakup autentikasi `ssh`, jadi prompt passphrase atau konfirmasi host key harus dijawab dalam waktu itu. Setelah jawaban diterima, `ssh` diberi 5 detik untuk selesai sebelum dihentikan; mode terminal (`/dev/tty`) dipulihkan setelahnya. Request dalam satu langkah perintah (misalnya pencarian nama lalu request-nya) berbagi satu koneksi `ssh`; login ke akun dengan faktor kedua membuka dua koneksi `ssh`. Bila `ssh` gagal (exit status 255), pesan CLI menyebutnya; status lain berarti `rakitra bridge` di server yang gagal (127: `rakitra` tidak terpasang di server). Pesan aslinya ada di atas pesan CLI.
- `rakitra login <alamat> [--as <nama>]` masuk ke server di alamat itu, lalu menyimpan remote beserta token-nya. Tanpa `--as`, namanya hostname alamat itu. Alamat IP wajib diberi nama dengan `--as`. Login ulang ke nama dan alamat yang sama mengganti token; nama yang sudah dipakai alamat lain ditolak. `rakitra login local` sama dengan `rakitra login --remote local`. Alamat dan `--remote` tidak bisa dipakai bersamaan. Login tidak mengganti remote default; CLI memberi tahu cara memakainya.
- `rakitra remote list` mendaftar `local` dulu, lalu remote lain urut nama, dengan tanda `*` di remote default dan apakah sudah login. Dengan `--json`: `{"current":"<nama>","remotes":[{"name":…,"address":…,"signed_in":true|false}]}`.
- `rakitra remote use <nama>` menjadikan remote itu default untuk perintah tanpa `--remote`.
- `rakitra remote remove <nama>` mengakhiri sesinya di server (bila ada token), lalu menghapus remote dari config walaupun server tidak terjangkau. Bila sesi tidak berhasil diakhiri (selain `401`), CLI keluar dengan kode error dan memberi tahu bahwa sesi mungkin masih hidup. Bila remote itu default, default kembali ke `local`. Dengan `--json`, `remote use` dan `remote remove` yang berhasil tidak mencetak apa pun ke stdout.
- Isi file config: `{"current":"prod","remotes":{"prod":{"address":"ssh://ana@prod.example","token":"rks1_…"},"local":{"token":"rks1_…"}}}`. `current` dan `token` opsional, `local` tidak punya `address`, dan remote lain wajib punya alamat `ssh://`.

**Project, environment, dan app** ([ADR 0016](adr/0016-cli.md#struktur-perintah))
- `rakitra project list|create <nama>|delete <nama>`, `rakitra environment list <project>|create <project> <nama>|delete <project> <nama>`, dan `rakitra app list|show <app>|create <nama>|delete <app>`.
- `rakitra app create <nama> --project <p> --environment <e> [--memory 512M] [--cpu 50%]` membuat app di environment itu. Tanpa `--memory` atau `--cpu`, app tidak punya batas sendiri. `--project` dan `--environment` ditanyakan di prompt bila tidak diberikan; tanpa terminal atau dengan `--no-input`, keduanya wajib (`-p` dan `-e` untuk singkatnya).
- Perintah menyebut nama, sedangkan API memakai id. CLI mencari id dari nama sebelum request-nya, dengan request terpisah (`GET /v1/projects`, `GET /v1/projects/{id}/environments`, `GET /v1/apps?name=`). Nama yang tidak ada keluar dengan kode 5 (`not_found`) dan menyebut perintah untuk melihat daftarnya. Nama diperiksa dengan [aturan nama](#aturan-nama-dan-nilai) sebelum apa pun dikirim (kode 2), dan id dari server diperiksa sebagai UUIDv7 sebelum masuk ke path request.
- Tabel untuk manusia: `NAME  CREATED (UTC)` untuk project dan environment, `NAME  PROJECT  ENVIRONMENT` untuk app, dan `app show` menampilkan nama, project, environment, memori, CPU (`none` bila tanpa batas sendiri), waktu dibuat, dan id. Waktu ditulis dalam UTC sampai menit (`2026-12-17 10:46`). Dengan `--json`, `list`, `show`, dan `create` mencetak jawaban API apa adanya, dan `delete` yang berhasil tidak mencetak apa pun.
- `delete` meminta konfirmasi `[y/N]` di terminal; hanya `y` atau `yes` (huruf besar atau kecil) yang menghapus. Jawaban lain, juga input yang berakhir (`Ctrl-D`) atau gagal dibaca, keluar dengan kode 1 dan kode CLI `cancelled` tanpa mengirim request; `Ctrl-C` tetap keluar dengan kode 130. Tanpa terminal atau dengan `--no-input`, `--yes` (`-y`) wajib (kode 2 bila tidak ada).
- Request yang butuh mode sudo (misalnya `project delete`) dan dijawab `403 reauth_required` membuat CLI meminta password lagi tanpa echo, lalu kode TOTP atau recovery code bila diminta, memanggil `POST /v1/session/reauth`, dan mengulang request itu sekali. Reauth mengganti token sesi, jadi token baru disimpan ke file config di bawah kunci yang sama seperti `login`; file config dikunci sebelum password diminta, sehingga perintah gagal dengan `config_busy` tanpa mengirim password bila perintah lain sedang mengubahnya, dan sebaliknya perintah lain yang mengubah config gagal dengan `config_busy` selama prompt password ini terbuka. Token tidak disimpan bila remote itu dihapus atau diarahkan ke alamat lain sejak perintah dimulai. Tanpa terminal atau dengan `--no-input`, CLI tidak bertanya dan keluar dengan kode 4 (`reauth_required`).
- Jawaban `401` ditambah petunjuk `sign in with: rakitra login --remote <nama>`.

**Env var dan sumber Git** ([ADR 0016](adr/0016-cli.md#struktur-perintah))
- `rakitra env list <app>` mendaftar nama env var app (`NAME  UPDATED (UTC)`), tanpa nilainya. `rakitra env get <app> <NAMA>` menampilkan nilainya; ini butuh mode sudo, jadi CLI meminta password lagi seperti di atas, dan setiap kali tercatat di log audit sebagai `env.reveal`. Ke pipe atau file, nilai ditulis persis seperti disimpan, tanpa newline di belakangnya, sehingga `rakitra env get web CERT > cert.pem` menghasilkan file yang sama. Di terminal, karakter kontrol dan karakter arah teks diganti `U+FFFD`, lalu diakhiri newline.
- `rakitra env set <app> NAMA=NILAI` mengambil nilai dari argumen, dipisah di `=` pertama, jadi nilai boleh berisi `=` dan boleh kosong. Argumen terlihat di riwayat shell dan daftar proses, jadi bentuk ini hanya untuk nilai yang bukan rahasia. `rakitra env set <app> NAMA` tanpa nilai meminta nilai tanpa echo di terminal; tanpa terminal atau dengan `--no-input`, nilainya seluruh stdin dikurangi satu newline di akhir (`\n` atau `\r\n`). `--from-file <FILE>` membaca nilai dari file persis apa adanya, cocok untuk nilai banyak baris seperti sertifikat, dan tidak bisa dipakai bersama `NAMA=NILAI`. Nilai harus UTF-8 dan tanpa NUL. `rakitrad` menyimpan nilai sampai 65 536 byte, tetapi request-nya (`{"value":…}` dalam JSON) tidak boleh melewati 64 KiB yang dibaca `rakitrad`, jadi nilai teks biasa paling panjang 65 524 byte, dan lebih pendek lagi bila banyak berisi kutip, backslash, atau karakter kontrol, yang masing-masing dikirim sebagai 2–6 byte. Nilai yang melanggarnya ditolak sebelum dikirim (kode 2). Satu perintah men-set satu variabel.
- `rakitra env delete <app> <NAMA>` menghapus satu env var. Perubahan env var berlaku pada deploy atau rollback berikutnya.
- `rakitra git show <app>` menampilkan URL, branch, apakah token sudah di-set (beserta username yang dikirim bersamanya), apakah webhook sudah dibuat, dan waktu diubah. Token dan secret webhook tidak pernah ditampilkan.
- `rakitra git set <app> <URL> [--branch <branch>]` memasang repo yang diambil setiap deploy Git; branch default `main`. URL dan branch diperiksa dengan aturan yang sama seperti di server sebelum dikirim. URL ke host atau port lain menghapus token dan webhook sumber itu. `rakitra git delete <app>` menghapus sumber Git beserta token dan webhook-nya.
- `rakitra git token set <app> [--username <nama>] [--url <URL>] [--from-file <FILE>]` menyimpan token HTTPS untuk repo privat. Token diminta tanpa echo di terminal, dengan URL sumber di labelnya; tanpa terminal atau dengan `--no-input`, token dibaca dari seluruh stdin, atau dari file `--from-file`, dikurangi satu newline di akhir. Token dikirim bersama URL sumber saat ini (yang dibaca CLI lebih dulu dan diperiksa dengan aturan URL yang sama), atau URL dari `--url`, sehingga server menolaknya dengan `git_source_changed` (kode 1) bila sumber sudah dipindah sejak itu. Username default `x-access-token`. Dengan `--json`, perintah yang berhasil tidak mencetak apa pun. `rakitra git token delete <app>` menghapus token.
- `rakitra git webhook create <app>` membuat secret webhook, atau menggantinya bila sudah ada, dan menampilkannya sekali bersama path penerima untuk GitHub (`/v1/hooks/<id>/github`, content type `application/json`) dan GitLab (`/v1/hooks/<id>/gitlab`). Alamat lengkapnya memakai alamat public panel, yang tersedia setelah proxy datang di M5. `rakitra git webhook delete <app>` menghapus webhook.
- `rakitra app create <nama> … --git <URL> [--branch <branch>]` membuat app lalu memasang sumber Git-nya dalam request kedua. URL dan branch diperiksa sebelum app dibuat. Bila jawaban pembuatan app tidak terbaca atau request kedua gagal, app tetap ada dan CLI menyebut perintah `rakitra git set` lengkap dengan URL dan branch-nya untuk mengulanginya, dengan kode keluar dari kegagalan itu. `--branch` tanpa `--git` adalah argumen salah. Dengan `--json`, yang dicetak jawaban pembuatan app.
- Semua `delete` di sini meminta konfirmasi seperti `delete` lainnya, dan nama env var diperiksa dengan [aturan nama env var](#aturan-nama-dan-nilai) sebelum dikirim.

**Deploy, rilis, dan rollback** ([ADR 0016](adr/0016-cli.md#upload-dari-direktori))
- `rakitra deploy <app>` mengantrekan deploy dari sumber Git app (`POST /v1/apps/{id}/deployments` dengan `{"kind":"git"}`). App tanpa sumber Git dijawab `no_git_source` (kode 1).
- `rakitra deploy <app> --archive <file.tar.gz>` mengunggah arsip yang sudah ada sebagai `application/gzip` dengan `Content-Length`. Sebelum apa pun dikirim, CLI memeriksa bahwa path itu file biasa dan paling besar 512 MiB, batas yang diterima `rakitrad` (kode 2 bila tidak). File dikirim per potongan 64 KiB tanpa dibaca utuh ke memori, dan CLI menunggu paling lama 16 menit sampai jawaban datang: server memberi upload 15 menit ditambah 30 detik untuk mencatat hasilnya, sehingga jawabannya selalu sampai lebih dulu. Isi arsip diperiksa oleh server, bukan CLI.
- `rakitra deploy <app> --dir <direktori>` mengemas direktori itu menjadi `.tar.gz` sambil mengirimnya (chunked, tanpa file sementara dan tanpa membaca isinya utuh ke memori), dalam bentuk yang dibongkar `rakitrad` seperti arsip `--archive`. `--dir` dan `--archive` tidak bisa dipakai bersamaan. Aturannya:
  - Hanya file biasa, direktori, dan symlink yang dikemas; symlink dikirim sebagai symlink, tidak diikuti. Yang berikut ditolak dengan kode 2 sebelum request apa pun dikirim: FIFO, socket, dan device; file yang tidak bisa dibaca; symlink yang mengarah ke luar direktori (target absolut, atau `..` yang naik melewati akar, dengan aturan yang sama seperti saat `rakitrad` membongkar upload); nama yang bukan UTF-8; path yang tidak lolos aturan path rilis (lebih dari 1024 byte, komponen lebih dari 255 byte, karakter kontrol); dan direktori yang kosong.
  - Direktori `.git` di kedalaman mana pun dilewati.
  - Urutan entri mengikuti nama, dan header-nya deterministik: pemilik 0, waktu tetap, mode `0755` untuk direktori dan file yang bisa dieksekusi, `0644` untuk file lain. Direktori yang sama menghasilkan arsip yang sama.
  - Entri yang berubah jenis, menyusut, atau hilang antara pemindaian dan pengiriman menghentikan upload (kode 1), dan pesannya menyebut path entri itu. File yang diganti file biasa lain dikirim dengan isi barunya, dan file yang membesar hanya dikirim sepanjang ukurannya saat mulai dikirim.
  - Arsip yang melewati 512 MiB setelah dikemas menghentikan upload (kode 1). Batas jumlah entri dan ukuran setelah dibongkar diperiksa server.
- `deploy` tidak menunggu deploy selesai: ia mencetak id deployment yang diantrekan dan perintah untuk melihat statusnya, `rakitra deployment show <id>`.
- `rakitra deployment list <app> [--limit <1–100>] [--before <id>]` mendaftar deployment, terbaru dulu (`ID  KIND  STATE  ACTOR  CREATED (UTC)  FINISHED (UTC)`); default 20 per halaman, dan `--before` melanjutkan dari id terakhir di halaman sebelumnya. Deployment yang gagal ditulis dengan penyebabnya, misalnya `failed (build_failed)`, dan yang belum selesai `-`. `rakitra deployment show <id>` menampilkan satu deployment, termasuk rilis yang dihasilkannya (`none` bila belum ada).
- `rakitra release list <app>` mendaftar rilis app (`ID  LIVE  PROGRAM  CREATED (UTC)  LAST LIVE (UTC)`), dengan `live` pada rilis yang sedang berjalan dan `never` untuk rilis yang belum pernah live.
- `rakitra rollback <app> [<rilis>]` mengantrekan rollback ke rilis itu. Tanpa rilis, CLI memilih rilis sebelum yang sekarang, yaitu rilis yang paling akhir live selain rilis yang sedang live. Bila tidak ada, perintah keluar dengan kode 5 dan menyebut `rakitra release list <app>`. Rollback tidak meminta konfirmasi, karena bisa dibalik dengan rollback lagi.
- Nilai dari server yang belum dikenal versi CLI ini (jenis, status, atau penyebab gagal baru) ditampilkan sebagai `unknown`. Dengan `--json`, semua perintah ini mencetak jawaban API apa adanya.
- Request yang dijawab `403 reauth_required` diulang setelah password diminta lagi seperti di atas; arsip `--archive` dikirim ulang dari awal, dan direktori `--dir` dikemas ulang.

**Domain**
- `rakitra domain list <app>` mendaftar domain app (`HOST  ID  ADDED (UTC)  CERTIFICATE  REDIRECTS TO`). Kolom `CERTIFICATE` memuat keadaan sertifikat domain: `none`, `valid until <waktu>`, `expiring <waktu>`, `expired <waktu>`, `needs DNS-01` (wildcard belum bisa dipesan otomatis), atau `disabled` (server tanpa `--acme-terms-agreed` atau tanpa `--proxy-uid`). Bila ada order yang gagal, ditambah `, N failed, next try <waktu>`. Jawaban API memuat objek `certificate` (`state`, `not_after_unix_ms`, `failures`, `next_attempt_unix_ms`, `last_error`), yaitu `not_after` dan `next_attempt` di [ADR 0019](adr/0019-acme.md); alasan kegagalan terakhir (`last_error`) hanya ada di `--json`, yang mencetaknya apa adanya.
- `rakitra domain add <app> <host> [--redirect-to <host>]` menambah hostname atau wildcard (`*.example.com`). Host diperiksa dengan [aturan hostname](#aturan-nama-dan-nilai) sebelum dikirim (kode 2 bila tidak lolos) dan disimpan dalam huruf kecil; host yang sudah dipakai dijawab server dengan konflik. `--redirect-to` membuat pengunjung domain itu diarahkan ke hostname lain yang sudah dimiliki app, misalnya `rakitra domain add web www.example.com --redirect-to example.com`. Untuk mengubah tujuannya, hapus domain lalu tambahkan lagi.
- `rakitra domain renew <app> <host>` meminta `rakitrad` memesan sertifikat domain itu sekarang, tanpa menunggu percobaan terjadwal berikutnya ([ADR 0019](adr/0019-acme.md)). Perintah ini hanya mengakhiri masa tunggu setelah percobaan yang gagal; batas 200 pesanan per 3 jam di seluruh server tetap berlaku, dan hitungan kegagalan tidak dihapus. Domain wildcard, server yang tidak memesan sertifikat, dan sertifikat yang masih berlaku lebih dari 30 hari dijawab `409` (`certificate_not_orderable`, `certificate_not_due`); permintaan kedua untuk domain yang sama dalam 10 menit dijawab `429` dengan `Retry-After`. Host yang tidak dimiliki app keluar dengan kode 5. Hasilnya dilihat dengan `rakitra domain list <app>`.
- `rakitra domain delete <app> <host> [--yes]` menghapus domain berdasarkan host-nya, setelah konfirmasi `[y/N]` seperti `delete` lain. Domain yang masih menjadi tujuan redirect ditolak server. Host yang tidak dimiliki app keluar dengan kode 5 dan menyebut `rakitra domain list <app>`.

**Panel** ([ADR 0022](adr/0022-panel-mode.md), [ADR 0023](adr/0023-panel-domain-row.md))
- `rakitra panel domain` menampilkan domain panel dan keadaan sertifikatnya (kode 3 bila belum ada). `rakitra panel domain <host>` menetapkannya: satu hostname persis, bukan wildcard, diperiksa sebelum dikirim. Perintah ini butuh mode sudo dan hanya diterima selama panel private (`panel_is_public`, kode 1); host yang dipakai app ditolak (`domain_taken`).
- `rakitra panel status` menampilkan mode (`private` atau `public`), domain panel, dan peralihan yang menunggu konfirmasi beserta batas waktunya (UTC).
- `rakitra panel mode public|private` beralih mode (`PUT /v1/panel/mode`). Butuh mode sudo. Menjadi public butuh domain panel dengan sertifikat yang masih berlaku dan minimal satu owner ber-TOTP (`panel_not_ready`, kode 1). Menjadi private hanya diterima lewat `api.sock` (`panel_wrong_path`, kode 1). Peralihan lalu harus dikonfirmasi dalam 5 menit.
- `rakitra panel confirm` mengonfirmasi peralihan (`POST /v1/panel/confirm`) dan hanya diterima lewat jalur baru: domain panel setelah menjadi public, `api.sock` setelah menjadi private. Tanpa konfirmasi mode kembali sendiri; batas waktunya tersimpan di database, jadi restart `rakitrad` tidak membatalkannya. Root tanpa sesi di `api.sock` beralih tanpa sudo dan tanpa konfirmasi (jalur darurat); menjadi public tetap butuh domain panel.

**Log** ([ADR 0015](adr/0015-env-file-and-app-logs.md#api-log))
- `rakitra logs <app> [--lines N]` menampilkan entri log terakhir app, dari yang terlama (`--lines` 1 sampai 200, default 100). Satu baris per entri: waktu UTC sampai detik, port instance yang menulisnya, lalu pesannya dengan karakter kontrol diganti. `--json` mencetak jawaban API apa adanya.
- `rakitra logs <app> -f` menampilkan 100 entri terakhir, lalu setiap entri baru begitu app menulisnya, sampai `Ctrl-C`. `-f` tidak bisa digabung dengan `--lines`. Dengan `--json`, setiap entri dicetak satu baris JSON seperti dikirim server (JSON Lines).
- Stream tidak punya batas waktu total; 45 detik tanpa satu byte pun (keep-alive datang setiap 15 detik) berarti koneksi putus, dan perintah keluar dengan kode 1. Stream yang diakhiri server (setelah 1 jam) dibuka lagi sedetik kemudian, dari cursor terakhir dan untuk id app yang sama, jadi app baru yang memakai nama app yang sudah dihapus tidak ikut terbaca. App yang dihapus di tengah jalan keluar dengan kode 5, dan sesi yang berakhir dengan kode 3.
- Bila pembaca output berhenti (`rakitra logs web -f | head`), perintah berhenti diam-diam dengan kode 1, juga saat app sedang sepi: stdout diperiksa tiap detik, sehingga slot stream di rakitrad tidak tertahan.
- Dengan `--json`, `list` dan `add` mencetak jawaban API apa adanya.

**User** ([ADR 0009](adr/0009-api-authentication.md))
- `rakitra user list` mendaftar user (`USERNAME  ROLE  ID`); role yang belum dikenal versi CLI ini ditulis `unknown`.
- `rakitra user create <username>` membuat user (owner). `rakitra user reset-password <username>` memasang password baru untuk user itu dan mengakhiri semua sesinya. Di terminal, password baru diminta dua kali tanpa echo dan harus sama, kalau tidak, tidak ada yang dikirim (kode 2); tanpa terminal atau dengan `--no-input`, password dibaca dari satu baris stdin. Aturan password diperiksa `rakitrad` (kode 2 bila ditolak).
- `rakitra user delete <username>` menghapus user beserta sesinya, dan `rakitra user reset-second-factor <username>` menghapus TOTP dan recovery code-nya serta mengakhiri semua sesinya; keduanya meminta konfirmasi seperti `delete` lain. `rakitra user revoke-sessions <username>` mengakhiri semua sesi user itu tanpa konfirmasi. Bila salah satu perintah ini mengenai akun pemanggil sendiri (dicek lewat `GET /v1/session`), `rakitrad` ikut mengakhiri sesinya, jadi CLI melupakan token yang tersimpan dan mengatakan pemanggil sudah keluar.
- Username diperiksa dengan [aturan username](#aturan-nama-dan-nilai) sebelum apa pun diminta atau dikirim (kode 2), termasuk nama `root` dan `rakitrad` yang dipakai Rakitra. CLI mencari id user dari `GET /v1/users`; username yang tidak ada keluar dengan kode 5 dan menyebut `rakitra user list`.
- Selain `list`, semua perintah ini butuh mode sudo bagi user yang login, jadi CLI meminta password pemanggil lagi seperti perintah sensitif lain. Dengan `--json`, `list` dan `create` mencetak jawaban API apa adanya, sedangkan perintah lain yang berhasil tidak mencetak apa pun.
- **Jalur darurat root**: di server, root tanpa login bisa menjalankan `rakitra user list`, `user create` (hanya owner pertama, selama belum ada user), `user reset-password`, `user reset-second-factor`, dan `user revoke-sessions` lewat socket lokal, atau lewat `ssh root@host rakitra bridge`. CLI mengirim request itu tanpa token, dan `rakitrad` mengenali root dari uid socket. Perintah lain dari root tanpa login dijawab `401` dengan petunjuk `rakitra login`. Root yang menyimpan token sesi di config-nya sendiri bertindak sebagai user sesi itu; `rakitra logout` mengembalikannya ke jalur darurat. Bila token itu sudah tidak berlaku, petunjuk `401` dari `rakitra user` juga menyebut `rakitra logout`.
- Jalankan sebagai root dengan home root sendiri (`sudo -i`, atau `sudo` bawaan Debian dan Ubuntu yang mengganti `HOME`). Bila `HOME` masih menunjuk ke home user yang menjalankan `sudo`, file config di sana milik user itu dan ditolak dengan kode `config_invalid` beserta petunjuk tersebut, sehingga root tidak pernah memakai sesi user lain. Bila config belum ada, root juga menolak membuat direktori config di bawah direktori milik user lain (mis. saat `rakitra login`), dengan petunjuk yang sama, agar tidak ada file milik root yang tertinggal di home user itu.

**Session** ([ADR 0009](adr/0009-api-authentication.md))
- `rakitra session show` menampilkan sesi yang tersimpan untuk remote: id, user, asal, user agent (`none` bila tidak ada), waktu dibuat, terakhir dipakai, kedaluwarsa, dan batas mode sudo (`never` bila belum pernah), semua dalam UTC.
- `rakitra session list` mendaftar semua sesi pemanggil yang masih berlaku, yang terakhir dipakai lebih dulu (`ID  CURRENT  SOURCE  LAST SEEN (UTC)  EXPIRES (UTC)`); `CURRENT` bernilai `yes` untuk sesi yang dipakai perintah itu.
- `rakitra session revoke <id>` mengakhiri satu sesi pemanggil tanpa konfirmasi. Id diperiksa sebagai UUID versi 7 sebelum dikirim (kode 2); sesi yang tidak ada atau milik user lain keluar dengan kode 5. Bila yang dicabut adalah sesi yang tersimpan, CLI melupakan tokennya dan mengatakan pemanggil sudah keluar.
- Sesi milik user yang login: root di jalur darurat tidak punya sesi dan mendapat `401` dengan petunjuk `rakitra login`. Dengan `--json`, `show` dan `list` mencetak jawaban API apa adanya, dan `revoke` yang berhasil tidak mencetak apa pun.

**Audit** ([ADR 0009](adr/0009-api-authentication.md))
- `rakitra audit list [--after SEQ] [--limit N]` menampilkan event audit, yang terlama lebih dulu, mulai setelah event bernomor `SEQ` (default 0, dari awal), paling banyak `N` (1 sampai 1000, default 100): `SEQ  TIME (UTC)  ACTOR  ACTION  TARGET  SOURCE`, dengan `-` untuk event tanpa target. Nilai di luar rentang keluar dengan kode 2 sebelum apa pun dikirim.
- Halaman yang penuh diakhiri petunjuk di stderr untuk halaman berikutnya (`rakitra audit list --remote <remote> --after <seq terakhir>`, ditambah `--limit` bila diberikan), sehingga stdout tetap berisi tabel saja. Dengan `--json`, jawaban API dicetak apa adanya tanpa petunjuk.

**Bridge** ([ADR 0016](adr/0016-cli.md#transport))
- `rakitra bridge` dijalankan di server, biasanya oleh `ssh <host> rakitra bridge` dari laptop. Ia menyambungkan stdin dan stdout ke socket API `/run/rakitra/rakitrad/api.sock`. Ia membaca batas setiap request di stdin (head paling besar 16 KiB, lalu `Content-Length` atau chunked), membuka koneksi baru untuk request itu, dan meneruskannya tanpa mengubah isinya; request yang rusak membuat bridge keluar dengan kode 1 ([Amandemen 4.3b](adr/0016-cli.md#amandemen-43b)). Bridge tidak punya hak selain hak user yang login lewat ssh, dan `rakitrad` melihatnya sebagai koneksi lokal biasa dari user itu: anggota grup `rakitra` tetap harus `rakitra login`, dan ssh sebagai root mendapat jalur darurat root yang sama seperti root yang bekerja langsung di server. Path socket tetap dan tidak bisa diganti lewat argumen atau env var.
- Akhir stdin tidak memotong jawaban yang sedang dikirim. Bridge selesai saat stdin berakhir, di antara dua request maupun di tengah request. Koneksi yang ditutup `rakitrad` tanpa jawaban membuat bridge keluar dengan kode 1. Setiap potongan jawaban langsung di-flush ke stdout.
- Socket yang tidak ada atau tidak bisa dibuka, dan stdout yang tertutup, membuat bridge keluar dengan kode 1 dan pesan error di stderr (dengan `--json`, kode error `transport_failed`). Stdout tidak pernah berisi apa pun selain byte dari `rakitrad`.

## Aturan nama dan nilai

Nilai dari pengguna diperiksa dengan aturan yang sama di CLI, TUI, Web UI, API, dan `rakitra.toml`, karena semuanya di-parse oleh tipe yang sama di `rakitra-core`. Pesan error menyebut aturan yang dilanggar, tetapi tidak mengulang nilai yang ditolak.

**Nama project, environment, dan app**
- Hanya huruf kecil `a-z`, angka `0-9`, dan `-`. Diawali huruf, tidak diakhiri `-`, dan tanpa `--`.
- Huruf besar ditolak, tidak diubah diam-diam: `Web` adalah error, bukan ejaan lain dari `web`. Jadi satu nama selalu punya satu ejaan.
- Panjang: nama app 1–29 karakter, karena app berjalan sebagai user Linux `rk-<app>` dan nama user Linux paling panjang 32 karakter. Nama project dan environment 1–63 karakter.

**Username** (nama untuk login)
- Aturannya sama dengan nama project, environment, dan app, dengan panjang 1–32 karakter seperti nama user Linux. Karena tidak bisa memuat `:`, username aman dipakai sebagai label akun di aplikasi authenticator.
- `rakitrad` dan `root` dicadangkan, karena Rakitra memakainya sebagai actor di log audit.

**Hostname (domain app)**
- Hanya ASCII. Nama domain internasional dimasukkan dalam bentuk punycode (`xn--…`) dan disimpan apa adanya. Rakitra tidak mengonversi Unicode, sehingga dua nama yang hanya *terlihat* mirip (homoglyph) tidak pernah dianggap sama.
- Setiap label 1–63 karakter berupa huruf, angka, dan `-`, dan tidak diawali atau diakhiri `-`. Label dengan `--` di karakter ketiga dan keempat hanya boleh berupa punycode (`xn--`).
- Total paling panjang 253 karakter, minimal dua label (`localhost` ditolak), dan label terakhir tidak boleh seluruhnya angka (alamat IP bukan hostname). Underscore, port, path, dan karakter lain ditolak.
- Huruf besar diubah menjadi huruf kecil dan titik di akhir dibuang: `Example.COM.` disimpan sebagai `example.com`.

**Wildcard**
- Hanya `*.` diikuti hostname yang valid, misalnya `*.example.com`. `*` mewakili tepat satu label dan hanya di posisi paling kiri. `*.*.example.com`, `app.*.example.com`, dan `*.com` ditolak.
- Wildcard butuh challenge DNS-01. Syarat itu dicek saat domain ditambahkan, bukan saat nama di-parse.
- Domain app ditulis sebagai hostname atau wildcard. Teks yang diawali `*.` dibaca sebagai wildcard, selain itu sebagai hostname. `example.com` dan `*.example.com` adalah dua domain yang berbeda dan boleh dipakai bersamaan.

**Port app**
- Port yang dialokasikan Rakitra untuk app di `127.0.0.1` selalu di rentang 20000–29999 ([runtime](02-runtime.md#native-systemd-atau-openrc)).
- Ditulis sebagai angka biasa: tanpa tanda `+`, spasi, nol di depan, atau notasi lain.

**Path di dalam rilis** (misalnya folder hasil build static site)
- Relatif terhadap direktori rilis dan tidak diawali `/`. Dipisah dengan `/`, tanpa komponen kosong (`//` atau `/` di akhir), dan tanpa komponen `.` atau `..`.
- Tanpa karakter kontrol (NUL, newline, tab, dan sejenisnya). Setiap komponen paling panjang 255 byte, dan seluruh path paling panjang 1024 byte.
- Teksnya dibaca apa adanya: `%2e%2e` adalah nama file, bukan `..`. Symlink di dalam rilis dicek saat file dibuka, bukan dari teks path.

**Argumen perintah start**
- Setiap argumen 1–4096 byte, tanpa karakter kontrol (NUL, newline, tab, dan sejenisnya). Paling banyak 64 argumen.
- Ditulis apa adanya, tanpa shell: `$HOME`, `~`, `*`, dan tanda kutip tidak punya arti khusus.

**Nama env var**
- Huruf ASCII, angka, dan `_`, tidak diawali angka, dan 1–128 karakter. Huruf besar dan kecil dibedakan: `API_KEY` dan `api_key` adalah dua variabel.
- `PORT` dan semua nama yang diawali `RAKITRA_` diisi oleh Rakitra, jadi tidak bisa diisi pengguna.

**Memori**
- Bilangan bulat diikuti `K`, `M`, atau `G`, dalam pangkat 1024 (sama dengan systemd), misalnya `256M`. Rentangnya 16M sampai 1024G.
- Ditolak: tanpa satuan (`512`), desimal (`0.5G`), satuan lain atau huruf kecil (`512MB`, `512m`), dan spasi (`512 M`).
- Ditampilkan dengan satuan terbesar yang pas: `1024M` ditampilkan sebagai `1G`.

**CPU**
- Persen bilangan bulat dari satu core, sama dengan `CPUQuota` systemd: `50%` berarti setengah core, `200%` dua core. Rentangnya `1%` sampai `10000%`.

## TUI (`ratatui`)

Dashboard: daftar app + status, CPU/RAM per app, log streaming, deploy/rollback, serta manajemen domain & env. Bisa dipakai langsung di server (via socket lokal) atau dari laptop (via remote mana pun).

TUI memakai token semantik yang sama dengan Web UI ([07-web-ui-design](07-web-ui-design.md#tui)): status selalu tampil sebagai label + warna, dan tetap terbaca di terminal 16 warna.

## Web UI

SvelteKit + `adapter-static`, di-embed ke binary `rakitrad`. Detail desain ada di [07-web-ui-design](07-web-ui-design.md).

Halaman: Overview server, Projects → Apps/Databases, Deployments (log build live), Domains & SSL, Env & Secrets, Backups, Servers, Users & Akses, VPN devices, Audit log, Settings.

## Config as code (opsional)

`rakitra.toml` di akar sumber aplikasi. Skema yang berlaku sejak langkah 3.4d ([ADR 0013](adr/0013-rakitra-toml.md)):

```toml
[app]
build = "auto"                        # auto (default) | node | go | binary | static
start = "node dist/server.js"         # atau array: ["bin/server", "--mode", "prod"]

[node]                                # hanya untuk tipe node
version = "22"                        # rentang seperti engines.node; harus cocok dengan versi yang di-pin, tidak boleh kosong
run_build = true                      # npm run build; default: bila ada script build

[go]                                  # hanya untuk tipe go
package = "cmd/api"                   # package main; setiap nama diawali huruf/angka, tanpa ..
```

- Semua tabel dan key opsional; file kosong sama dengan tanpa file.
- `start` tanpa shell: string dipecah di spasi (kutip dan backslash ditolak; pakai array untuk argumen berspasi), program `node`/`npm` adalah milik toolchain Node, program lain adalah path di dalam rilis (program rilis bernama `node` ditaruh di direktori, mis. `bin/node`). Paling banyak 64 argumen dan 8 KiB.
- Tipe `binary` hanya lewat file ini: sumber berisi program jadi yang disalin ke rilis tanpa build, dan `start` wajib menunjuk file eksekusi biasa di sumber.

- `[healthcheck] path = "/health"` membuat deploy memeriksa app lewat `GET` ke path itu, bukan hanya menyambung ke portnya ([ADR 0021](adr/0021-zero-downtime-deploy.md)). Path diawali `/`, paling panjang 256 byte, hanya huruf, angka, dan `/ . _ - ~`. Pemeriksaan mengirim `Host: 127.0.0.1:<port>`, jadi app yang menyaring `Host` harus menerima nilai itu untuk path tersebut. Tidak berlaku untuk tipe `static`.

File ini di-parse dengan `deny_unknown_fields`: key yang salah ketik menghasilkan error yang menunjuk baris dan kolomnya, bukan diabaikan diam-diam. Key lain dari rancangan awal (`runtime`, `port`, `[resources]`, `[[domains]]`) ditambahkan lewat amandemen ADR 0013 di milestone fiturnya; sampai saat itu key tersebut ditolak.
