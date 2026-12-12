# Changelog

Perubahan penting di Rakitra, per versi rilis. Format mengikuti [Keep a Changelog 1.1.0](https://keepachangelog.com/id-ID/1.1.0/) dan versi mengikuti [Semantic Versioning](https://semver.org/lang/id/). Aturan penulisan: [docs/dev/changelog.md](docs/dev/changelog.md).

## [Unreleased]

### Added
- User lewat API lokal: `GET /v1/users` menampilkan semua user, `POST /v1/users` membuat user (owner), `DELETE /v1/users/{id}` menghapusnya (owner terakhir tidak bisa dihapus), `PUT /v1/users/{id}/password` mereset password, `DELETE /v1/users/{id}/second-factor` mereset TOTP dan recovery code, dan `DELETE /v1/users/{id}/sessions` mencabut semua sesinya. Selain daftar user, semuanya butuh mode sudo. Root di server tanpa login (`sudo`) memakai endpoint yang sama untuk jalur darurat: membuat owner pertama selama belum ada user, melihat daftar user, reset password, reset faktor kedua, dan mencabut sesi. Kode error baru: `username_taken` dan `last_owner` (409), serta `username_invalid` (422). ([detail](docs/04-security.md#autentikasi-web-ui--api)) (#51)
- Akun sendiri lewat API lokal: `GET /v1/account/sessions` menampilkan sesi yang masih berlaku dan `DELETE /v1/account/sessions/{id}` mencabut salah satunya. Dengan mode sudo, `PUT /v1/account/password` mengganti password, `POST /v1/account/totp` lalu `PUT /v1/account/totp` dengan kode dari authenticator mendaftarkan TOTP (URI `otpauth://` berlaku 10 menit, paling lama sampai mode sudo habis, dan hilang bila `rakitrad` restart), `DELETE /v1/account/totp` mematikannya, dan `POST /v1/account/recovery-codes` membuat 10 recovery code baru untuk akun ber-TOTP. Mendaftarkan TOTP juga membuat 10 recovery code baru. Setiap perubahan itu mencabut semua sesi lain user tersebut, dan ditolak `403 reauth_required` bila mode sudo sudah habis saat perubahan ditulis. Kode error baru: `conflict` (409), serta `password_too_short`, `password_too_long`, `password_character`, dan `code_rejected` (422). ([detail](docs/04-security.md#autentikasi-web-ui--api)) (#50)
- Login lewat API lokal: `POST /v1/session` dengan username, password, dan (untuk akun ber-TOTP) kode TOTP atau recovery code. CLI memilih transport `bearer` dan menerima token, sedangkan browser memilih `cookie` dan menerima cookie `__Host-rakitra-session` beserta token CSRF. `GET /v1/session` menampilkan sesi yang sedang dipakai, `DELETE /v1/session` adalah logout, dan `POST /v1/session/reauth` membuka mode sudo 10 menit dengan password lagi. Setelah 5 password salah untuk satu username, atau 10 percobaan gagal dari satu asal, login berikutnya ditunda dan dijawab `429` dengan `Retry-After`. Penundaan per username paling lama 15 menit, dan per asal paling lama 1 jam. ([detail](docs/04-security.md#autentikasi-web-ui--api)) (#49)
- Env var disimpan terenkripsi dengan master key yang dimuat `rakitrad` dari `--key-dir <DIR>`, atau dari systemd credential (`LoadCredentialEncrypted=`) lewat `$CREDENTIALS_DIRECTORY`. Setelah key baru ditambahkan, `rakitrad` menyegel ulang env var lama dengan key itu saat start, dan mencatat `re-sealed secrets with the active key` di log. Cara menyiapkan key ada di [docs/04-security.md](docs/04-security.md#memuat-master-key). (#37, #41)
- `rakitrad --audit-retention-days <hari>` (90–3650, default 365): saat start dan setiap 24 jam, `rakitrad` memangkas entri log audit yang lebih tua dari masa simpan itu. Setiap pemangkasan dicatat di log audit sebagai `audit.purge`. `rakitrad` juga mencatat peringatan untuk backup pra-migrasi yang tidak bisa dihapus dan untuk entri audit bertanggal di masa depan. (#32)

### Changed
- Anggaran ukuran binary `rakitrad` naik dari 4 MB ke 5 MB, karena login membuat kode Argon2id, TOTP, dan normalisasi Unicode ikut masuk ke binary. RAM tetap ≤ 25 MB. ([detail](docs/adr/0004-local-api.md#amandemen-25a)) (#49)
- API lokal kini menerima body JSON (paling besar 64 KiB, `Content-Type: application/json`) pada `POST`, `PUT`, dan `PATCH`. Body pada method lain tetap ditolak `413`. Kode error baru: `bad_request`, `unauthorized`, `sign_in_failed`, `second_factor_required`, `csrf_failed`, `forbidden`, `reauth_required`, `unsupported_media_type`, dan `too_many_requests` ([ADR 0004](docs/adr/0004-local-api.md#amandemen-25a)). (#49)
- Socket API lokal kini boleh dipakai anggota grup sistem `rakitra`, tanpa `sudo`. Direktori `/run/rakitra/rakitrad` harus milik `rakitrad:rakitra` dengan mode `2750` (atau `0700` bila hanya `rakitrad`). `rakitrad` menolak start kalau direktori itu bisa ditulis grupnya, terbuka untuk user lain, atau memberi izin ke grup tanpa setgid atau ke grup selain `rakitra`. Socket kini bermode `0660`. ([ADR 0009](docs/adr/0009-api-authentication.md)) (#48)
- **BREAKING** `rakitrad` menolak start tanpa master key, saat env var memakai key yang tidak dimuat, atau saat key aktif tidak bisa membuka env var yang disegel dengannya, misalnya karena salah salinan dikembalikan. Pesannya menyebut key yang bermasalah. Untuk key lama yang salah, dan untuk secret TOTP yang key-nya hilang atau tidak terbuka, `rakitrad` umumnya hanya memberi peringatan ([detail](docs/04-security.md#memuat-master-key)). (#37, #41)
- Setelah migrasi database berhasil, hanya 3 backup pra-migrasi (`rakitra-v<versi>-<waktu>.db`) yang disimpan di direktori data: yang baru dibuat dan 2 terbaru lainnya. Yang lebih lama dihapus. (#31)
- Log audit sekarang boleh dipangkas, tetapi hanya dari entri tertua dan hanya untuk entri yang berumur minimal 90 hari. Entri tetap tidak bisa diubah, ditimpa, atau dihapus dari tengah. (#31)
- Domain proyek pindah ke `rakitra.app`. Kerentanan kini dilaporkan ke `security@rakitra.app` atau lewat GitHub Security Advisories. (#23)

## [0.1.0] - 2026-12-10

### Added
- `rakitrad` dengan API lokal di `/run/rakitra/rakitrad/api.sock`: `GET /v1/health` dan `GET /v1/version`. Hanya user `rakitrad` dan root yang bisa memakainya, jadi CLI lokal dijalankan dengan `sudo`. (#8)
- Dokumen OpenAPI untuk API lokal di `docs/api/openapi.json`. (#8)
- `rakitra-helper`, proses root kecil yang hanya menjalankan perintah dari allowlist (`ping`, `version`) lewat `/run/rakitra/helper/helper.sock`. (#5)
- Penyimpanan SQLite di direktori data privat, dengan log audit yang tidak bisa diubah atau dihapus dan backup otomatis sebelum migrasi. (#7)
- Pemakaian resource dijaga di CI: `rakitrad` ≤ 25 MB RAM dan binary ≤ 4 MB, `rakitra-helper` ≤ 3 MB RAM dan binary ≤ 2 MB. (#6, #8)
- Cara melaporkan kerentanan secara privat di `SECURITY.md`. (deea72f)
- Setiap rilis menyertakan binary static `rakitrad` dan `rakitra-helper` untuk x86_64 dan aarch64, dengan `SHA256SUMS` yang ditandatangani cosign. Cara memeriksanya ada di [docs/04-security.md](docs/04-security.md#supply-chain). (#17)

[Unreleased]: https://github.com/rakitra-apps/rakitra/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/rakitra-apps/rakitra/releases/tag/v0.1.0
