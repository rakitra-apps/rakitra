# 0004 · API lokal `rakitrad` lewat Unix socket

- **Status**: Diterima. Bagian "Akses" digantikan oleh [ADR 0009](0009-api-authentication.md) (2026-12-11).
- **Tanggal**: 2026-12-10
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-10

## Konteks

Fase 0 di [roadmap](../10-roadmap.md#fase-0-fondasi) meminta "API dasar". [01-architecture](../01-architecture.md#komunikasi-antar-binary) sudah menetapkan arahnya:
- API publik berupa REST/JSON dengan axum.
- Skema OpenAPI digenerate dari kode Rust (utoipa).
- CLI lokal memakai `/run/rakitra/rakitrad/api.sock`.
- Tidak ada port TCP internal.

Beberapa hal belum ditetapkan dan menjadi bentuk API publik sejak rilis pertama:
- siapa yang boleh memakai socket;
- cara memberi versi;
- format error;
- batas sumber daya per koneksi.

Autentikasi (password, TOTP, sesi) baru datang di fase 1. Sampai saat itu, satu-satunya pengaman adalah identitas proses di ujung socket.

## Pilihan yang dipertimbangkan

**Siapa yang boleh memakai socket**
1. **Hanya user `rakitrad` dan root, dicek lewat `SO_PEERCRED`.**
   - Kelebihan: tanpa autentikasi pun tidak ada user lain yang bisa masuk. Root memang sudah bisa melakukan apa saja di server.
   - Kekurangan: CLI lokal harus dijalankan dengan `sudo`.
2. **Grup `rakitra-admin` boleh masuk.**
   - Kelebihan: lebih nyaman untuk admin.
   - Kekurangan: anggota grup mendapat akses penuh tanpa login, padahal fase 0 belum punya autentikasi atau audit per user.
3. **TCP di `127.0.0.1`.**
   - Kekurangan: setiap proses lokal, termasuk app pengguna, bisa menjangkaunya. Ini juga bertentangan dengan arsitektur.

**Transport**
1. **HTTP/1.1 dengan axum + hyper, memakai loop `accept` sendiri.** Peer dicek sebelum koneksi mendapat slot. Batas koneksi dan semua tenggat waktu diatur sendiri.
2. **`axum::serve`.** Lebih singkat, tetapi tidak bisa mengecek peer sebelum membaca request, dan tidak punya batas koneksi.
3. **Protokol frame IPC ([ADR 0002](0002-ipc-wire-format.md)).** Tidak cocok dengan REST/OpenAPI yang juga akan dipakai Web UI.

**Dokumen OpenAPI**
1. **`utoipa` 6.** `utoipa-gen` 6 memakai `syn` 3, sedangkan `serde_derive` masih `syn` 2, dan `deny.toml` menolak versi ganda. Tanpa fitur `macros`, `utoipa` 6 tidak bisa di-compile (diuji pada 6.0.0).
2. **`utoipa` 5.5 dengan macro.** `utoipa-gen` 5.5 memakai `syn` 2. Ini alasan yang sama dengan `thiserror` yang ditahan di 2.0.18.
3. **Ditulis tangan dengan `serde_json`.** Tanpa dependensi, tetapi skema bisa menyimpang dari tipe Rust.

## Keputusan

**Akses**: pilihan 1.
- Peer harus berjalan sebagai uid `rakitrad` sendiri atau root (`0`). Ini dicek sebelum koneksi mendapat slot dan sebelum satu byte pun dibaca.
- `rakitrad` menolak berjalan sebagai root.
- Akses untuk user lain dibuka di fase 1, bersamaan dengan autentikasi, lewat ADR baru.

**Socket**:
- `/run/rakitra/rakitrad/` dibuat installer, milik `rakitrad`, mode `0700`.
- `rakitrad` hanya memeriksa direktori itu dan tidak pernah melonggarkan atau memperbaikinya. Direktori yang bukan miliknya, terbuka untuk user lain, atau berupa symlink membuatnya menolak start.
- Setiap direktori di atasnya harus milik root atau `rakitrad` dan tidak bisa ditulis user lain (kecuali ber-sticky bit).
- `api.sock` dan `api.lock` bermode `0600`. `api.lock` mencegah `rakitrad` kedua mengambil alih socket yang masih hidup. Saat berhenti, socket hanya dihapus kalau masih file yang sama.

**Transport**: pilihan 1, dengan batas berikut:

| Batas | Nilai |
|---|---|
| Koneksi sekaligus (lebihnya langsung ditutup) | 64 |
| Request per koneksi (tanpa keep-alive) | 1 |
| Buffer kepala request (minimum hyper 8 KiB) | 16 KiB |
| Waktu mengirim header | 5 detik |
| Waktu menjawab satu request | 10 detik (lalu `503 unavailable`) |
| Umur satu koneksi | 30 detik |
| Waktu menunggu koneksi terbuka saat berhenti | 10 detik |

- Request yang menyatakan body (`Transfer-Encoding` atau `Content-Length` bukan `0`) ditolak dengan `413 payload_too_large` sebelum routing. Body-nya tidak pernah dibaca.
- Request yang rusak atau kepalanya terlalu besar tidak pernah sampai ke route. hyper sendiri yang menjawab `400` atau `431`, atau langsung menutup koneksi. Jawaban itu tidak membawa body JSON maupun header pengaman di bawah. Client harus siap menerima status tersebut tanpa body `ErrorBody`.

**Bentuk API**:
- Semua path diawali versi mayor (`/v1/...`). Perubahan yang merusak = versi baru.
- Fase 0 hanya punya `GET /v1/health` dan `GET /v1/version`.
  - `/v1/health` membaca versi skema lewat koneksi read-only. Jawabannya `200 {"status":"ok"}`, atau `503` bila database tidak bisa dibaca.
  - axum juga menjawab `HEAD` untuk route `GET`, kecuali nilai env var ([amandemen 2.5e](#amandemen-25e)).
- Setiap jawaban berupa JSON dan membawa `Cache-Control: no-store` serta `X-Content-Type-Options: nosniff`.
- Kegagalan selalu berbentuk `{"error":{"code","message"}}`:
  - `code` bersifat stabil dan menentukan status HTTP: `not_found` 404, `method_not_allowed` 405, `payload_too_large` 413, `internal` 500, `unavailable` 503.
  - `message` tetap per kode dan tidak pernah membawa detail internal. Detailnya hanya masuk log.
- Tipe jawaban menerima field yang tidak dikenal, sehingga client tetap jalan saat server `v1` yang lebih baru menambah field. Tipe request (belum ada) akan memakai `deny_unknown_fields`.
- Enum di jawaban (`status`, `code`) boleh mendapat nilai baru di dalam `v1`. Client membaca nilai yang tidak dikenalnya sebagai `Unknown` dan berpegang pada status HTTP. Server tidak pernah mengirim `Unknown`, dan dokumen OpenAPI tidak mencantumkannya.

**OpenAPI**: pilihan 2, `utoipa` 5.5.
- Skema diturunkan dari tipe di `rakitra-api`, sedangkan daftar path ditulis di sana juga.
- Dokumennya di-commit di `docs/api/openapi.json` dan dibuat ulang dengan `cargo xtask openapi`. Test gagal bila file itu berbeda dari kode, juga bila tipe dan skemanya tidak cocok.
- Pindah ke `utoipa` 6 setelah `serde_derive` memakai `syn` 3.

## Konsekuensi

- Di fase 0, CLI lokal dipakai lewat `sudo`. Unit service dan tmpfiles dari installer harus membuat `/run/rakitra/rakitrad` (`d /run/rakitra/rakitrad 0700 rakitrad rakitrad`).
- Dokumen yang diperbarui:
  - [01-architecture](../01-architecture.md): aturan socket API;
  - [02-runtime](../02-runtime.md#anggaran-resource): cara mengukur `rakitrad`;
  - [08-data](../08-data.md): `Database::check`;
  - [coding-standards](../dev/coding-standards.md): profil `rakitrad`.
- Gate anggaran `rakitra-budget` kini juga mengukur `rakitrad`. Bebannya 16 klien × 250 request lewat socket, sepersepuluhnya ke path yang tidak ada. Anggarannya: RAM ≤ 25 MB dan binary ≤ 4 MiB (ditetapkan owner, 2026-12-10; build musl x86_64 pertama 3385 KiB). Anggaran binary dinaikkan owner ke 5 MiB pada 2026-12-12 (langkah 2.5a), lihat amandemen di bawah.
- Build musl `rakitrad` butuh `musl-gcc` (paket `musl-tools`) karena SQLite di-bundle. Job CI `resource budget` memasangnya.
- Matriks otorisasi dari OpenAPI ([testing](../dev/testing.md#matriks-otorisasi)) dan Schemathesis mulai dipakai di fase 1, saat ada endpoint yang butuh sesi.

## Amandemen 2.5a

Endpoint pertama yang menerima body (login, autentikasi ulang) datang di langkah 2.5a. Aturan body, jawaban, dan kode error di atas diubah sebagai berikut:

- Hanya `POST`, `PUT`, dan `PATCH` yang boleh membawa body. Method lain yang menyatakan body tetap ditolak `413 payload_too_large` sebelum routing, tanpa dibaca.
- Body paling besar 64 KiB. `Content-Length` yang lebih besar atau tidak terbaca ditolak `413` sebelum routing. Body chunked dipotong saat dibaca, lalu dijawab `413`.
- Body harus dikirim dengan tepat satu `Content-Type: application/json` (parameter seperti `charset` diabaikan). Selain itu dijawab `415 unsupported_media_type`. Body yang tidak bisa di-parse atau memuat field yang tidak dikenal dijawab `400 bad_request`. Tipe request di `rakitra-api` memakai `deny_unknown_fields`.
- Pengecualian sejak langkah 3.5: `POST` dengan `Content-Type: application/gzip` (upload ke `/v1/apps/{id}/deployments`) boleh sampai 512 MiB, dan batas waktu request serta koneksinya diperpanjang setelah otorisasi ([ADR 0011, amandemen 3.5a](0011-deployments-and-releases.md#amandemen-35a)).
- Jawaban tanpa isi (`204`, misalnya logout) tidak membawa body. Jawaban lain tetap JSON, dan semuanya membawa header pengaman.
- Kode error baru: `bad_request` 400; `unauthorized`, `sign_in_failed`, `second_factor_required` 401; `csrf_failed`, `forbidden`, `reauth_required` 403; `unsupported_media_type` 415; `too_many_requests` 429. Jawaban `401` membawa `WWW-Authenticate: Bearer realm="rakitra"`, dan jawaban `429` membawa `Retry-After` dalam detik.
- Password, kode, dan token di tipe API memakai `Secret`, yang tidak tercetak oleh `Debug`. `rakitrad` langsung memindahkannya ke `SecretString`.
- Dokumen OpenAPI mencantumkan skema keamanan `bearer` dan `cookie`, dipakai oleh operasi yang butuh sesi.
- Anggaran binary `rakitrad` naik dari 4 MiB ke 5 MiB (keputusan owner, 2026-12-12). Login membuat Argon2id, TOTP, normalisasi Unicode, dan parsing JSON request terjangkau dari `main`, sehingga tidak lagi dibuang linker: build musl x86_64 naik dari 3785 KiB ke 4258 KiB. `opt-level = "s"` akan memangkasnya ke 2881 KiB, tetapi di bawah `lto = "fat"` override per package tidak berlaku, sehingga Argon2id ikut sekitar 20 % lebih lambat. Owner memilih tetap `opt-level = 3`.

## Amandemen 2.5b

Endpoint akun sendiri (langkah 2.5b) menambah kode error berikut, dengan aturan yang sama seperti di atas:

- `conflict` 409: permintaan tidak cocok dengan state saat ini, misalnya konfirmasi TOTP tanpa pendaftaran yang menunggu, atau menghapus TOTP yang belum aktif. Client membaca state-nya lagi sebelum mencoba ulang.
- `password_too_short`, `password_too_long`, `password_character` 422: password baru melanggar aturan password.
- `code_rejected` 422: kode TOTP untuk konfirmasi pendaftaran salah.
- Path dengan id (misalnya `/v1/account/sessions/{id}`) menjawab id yang tidak terbaca dengan `404 not_found`, sama seperti id yang tidak ada.

## Amandemen 2.5c

Endpoint user (langkah 2.5c) menambah aturan berikut:

- Kode error baru: `username_taken` dan `last_owner` 409, `username_invalid` 422. Pesan `not_found` menjadi "there is no such path, or nothing at it", karena kini juga dipakai untuk id yang tidak ada.
- `POST /v1/users` menjawab `201` dengan user baru di body.
- Operasi jalur darurat (ADR 0009) mencantumkan persyaratan keamanan kosong di samping `bearer` dan `cookie` di dokumen OpenAPI: root di socket boleh memanggilnya tanpa sesi.

## Amandemen 2.5d

Endpoint project, environment, app, dan server (langkah 2.5d) menambah aturan berikut:

- Kode error baru: `name_taken` dan `in_use` 409, serta `name_invalid`, `memory_invalid`, dan `cpu_invalid` 422.
- Path koleksi di bawah induknya (`/v1/projects/{id}/environments`, `/v1/environments/{id}/apps`) dijawab `404 not_found` bila induknya tidak ada. Id di body yang tidak ada (`server_id`) juga dijawab `404`.
- `POST` yang membuat sesuatu menjawab `201` dengan yang dibuat di body. `DELETE` menjawab `204`.
- Setiap operasi yang menerima body kini mencantumkan `400 bad_request` di dokumen OpenAPI, bukan hanya login dan autentikasi ulang. Perilakunya tidak berubah; jawaban itu sebelumnya hanya tercakup `default`.

## Amandemen 2.5e

Endpoint domain dan env var (langkah 2.5e) menambah aturan berikut:

- Kode error baru: `domain_taken` dan `too_many_env_vars` 409, serta `domain_invalid`, `env_name_invalid`, dan `env_value_invalid` 422.
- Path env var memakai dua parameter, `{id}` app dan `{name}` env var. Nama yang tidak sesuai aturan tidak menunjuk apa pun (`404`), kecuali saat di-set (`422 env_name_invalid`).
- Nilai env var hanya keluar dari `GET /v1/apps/{id}/env/{name}`, yang butuh mode sudo dan dicatat di log audit. Daftar env var tidak pernah memuat nilai.
- `HEAD` ke path itu dijawab `405 method_not_allowed` dengan `Allow: GET, PUT, DELETE`, bukan seperti `GET` tanpa body, supaya tidak ada nilai yang dibuka dan dicatat tanpa pernah ditampilkan. Sesi tetap diperiksa lebih dulu, jadi tanpa sesi jawabannya `401` seperti method lain.

## Amandemen 2.5f

- `GET /v1/audit` membaca log audit per halaman, dari yang terlama, dengan parameter query `after` (seq, default 0) dan `limit` (1–1000, default 100). Query yang memuat apa pun selain keduanya, masing-masing paling banyak sekali, dipisah satu `&`, dan berupa angka desimal polos dalam rentang, dijawab `400 bad_request`. Query kosong (`?` saja) berarti nilai default.
- Matriks otorisasi berjalan sejak 2.5f ([tabel](../api/authorization.md)). Schemathesis ditunda oleh owner (2026-12-12), karena memasangnya menambah alat Python ke toolchain dan gate CI.
