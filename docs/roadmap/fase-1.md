# Fase 1: MVP · rencana kerja dan checklist

Rincian langkah untuk [Fase 1 di roadmap](../10-roadmap.md#fase-1-mvp-deploy-native-end-to-end-multi-server). Dokumen ini diperbarui setiap kali sebuah langkah selesai di-merge ke `develop`, jadi statusnya selalu bisa dibaca di sini.

**Perubahan urutan (2026-12-23)**: Web UI dasar (dulu M7) pindah ke [Fase 2](../10-roadmap.md#fase-2-container-database-auth-lengkap-web-ui-dasar), jadi Fase 1 fokus pada CLI dan API. Milestone sesudahnya dinomori ulang (Multi-server M8→M7, Alpine M9→M8, DNS-01 M10→M9); Installer tetap M6 dan Uji akhir M11→M10. Semua rujukan di `docs/` ikut diperbarui.

**Fase 1 ditutup (keputusan owner, 2026-12-26)**: owner menganggap Fase 1 selesai. Butir berikut **tidak dikerjakan atau belum dibuktikan** dan dicatat sebagai utang, jadi kotaknya tetap kosong: 10.1 (matriks distro di CI), 10.2b (BIND/Knot dan OpenRC), 10.7e (soak 12 jam; baru 90 menit), dan 10.5 (rilis `v0.2.0`, tetap butuh persetujuan owner). CI `develop` juga belum terbukti hijau sejak perbaikan #181.

**Target akhir** (kriteria roadmap): app Node dan static site bisa di-deploy ke main dan worker di Debian, Ubuntu, dan Alpine, di VPS 1 vCPU / 512 MB, dengan anggaran RAM terpenuhi. Rilis `v0.2.0`.

## Cara membaca

- Satu langkah kira-kira satu PR ke `develop`. Langkah yang besar boleh dipecah lagi menjadi beberapa PR; nomornya tetap.
- Urutan milestone mengikuti roadmap: single-server Debian/Ubuntu → proxy + ACME → multi-server → Alpine/OpenRC → DNS provider tambahan. Setelah setiap milestone, hasilnya sudah bisa dipakai sendiri.
- Penanda:
  - 🔒 kode sensitif: wajib review independen di konteks bersih ([code-review](../dev/code-review.md)).
  - 📝 butuh ADR yang disetujui owner sebelum kode ditulis.
  - 📦 menambah dependensi: butuh persetujuan owner.
- Status: ✅ selesai (dengan nomor PR) · 🔄 sedang dikerjakan · ⬜ belum dimulai · ⏸️ menunggu keputusan owner.

## Ringkasan progres

| Milestone | Isi | Langkah | Status |
|---|---|---|---|
| M0 | Persiapan fase 1 | 4 | ✅ 4/4 |
| M1 | Domain, data, dan crypto | 4 | ✅ 4/4 |
| M2 | Autentikasi & API | 5 | ✅ 5/5 |
| M3 | Runtime native systemd (single-server) | 7 | ✅ 7/7 |
| M4 | CLI | 3 | ✅ 3/3 |
| M5 | `rakitra-proxy` + ACME HTTP-01 | 7 | ✅ 7/7 |
| M6 | Installer & `rakitra setup` (Debian/Ubuntu) | 4 | ✅ 4/4 |
| M7 | Multi-server | 5 | ✅ 5/5 |
| M8 | Alpine/OpenRC + `rakitra-run` | 5 | ✅ 5/5 |
| M9 | DNS-01 | 4 | ✅ |
| M10 | Uji akhir, keamanan, ketahanan, benchmark, dokumentasi, rilis `v0.2.0` | 34 | Ditutup dengan utang (lihat catatan di atas) |

## M0 · Persiapan fase 1

Hal yang harus ada sebelum kode fitur ditulis, supaya langkah berikutnya bisa dites di lingkungan nyata.

- [x] **0.1** ✅ Rencana ini disetujui owner, beserta [keputusannya](#keputusan-owner) (2026-12-10).
- [x] **0.2** ✅ 📝 [ADR 0006](../adr/0006-system-test-vm.md) (diterima, #24): lingkungan test sistem: VM QEMU dari cloud image resmi Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.20+, dijalankan lewat `just vm <distro> <test>`. Dipakai untuk semua test yang butuh systemd/OpenRC, nftables, cgroup v2, user Linux, dan root. Image diverifikasi checksum-nya.
- [x] **0.3** ✅ Harness test sistem [`tools/vm`](../../tools/vm/README.md) (`rakitra-vm`, #25): menyalakan VM, memasang binary build musl, menjalankan skenario `smoke`, mengumpulkan log, mematikan VM. Default 1 vCPU / 512 MB. Lima image tier 1 dipin dan lulus.
- [x] **0.4** ✅ Gate `just system <image>` (PR yang menyentuh helper/runtime/proxy/installer/`rakitra-run`) dan `just system-all` (semua distro, sebelum rilis), dicatat di [code-review](../dev/code-review.md#1-gate-otomatis-ci) dan [testing](../dev/testing.md#test-sistem) (#25).

## M1 · Domain, data, dan crypto

- [x] **1.1** ✅ Model domain di `rakitra-core`: newtype tervalidasi untuk nama project/app, hostname (IDNA, tanpa wildcard kecuali DNS-01), port (20000–29999), path rilis, nama env var, ukuran memori/CPU. Parse sekali di batas sistem, property test + fuzz target.
  - **1.1a** (#26): nama project/environment/app, hostname, dan wildcard ([aturan](../06-interfaces.md#aturan-nama-dan-nilai)). Hanya ASCII: input Unicode ditolak dengan petunjuk punycode, tanpa dependensi IDNA (keputusan owner 2026-12-10).
  - **1.1b** (#27): port, path di dalam rilis, nama env var, memori, dan CPU, plus fuzz target `core_domain` untuk semua tipe di atas. Path juga menolak semua karakter kontrol, bukan hanya NUL.
- [x] **1.2** ✅ Migrasi `0002`: `servers`, `projects`, `environments`, `apps`, `domains`. Semua `STRICT` dengan `CHECK` yang cocok dengan validasi Rust. Repository + test migrasi dari `0001`. Tabel lain dibuat bersama kodenya, masing-masing dengan migrasinya sendiri (keputusan owner 2026-12-10): `env_vars` di 1.4, `users`/`credentials`/`sessions` di 2.1–2.2, `deployments`/`releases` di 3.3, `certificates` di 5.3.
  - **1.2a** (#28): ID baru (`ServerId`, `ProjectId`, `EnvironmentId`, `AppId`, `DomainId`), `ServerName`, migrasi `0002` ([skema](../08-data.md#migrasi-0002-workload)), penghapusan `RESTRICT`, dan test bahwa `CHECK` SQL dan tipe Rust memberi jawaban yang sama.
  - **1.2b** (#29): repository buat, baca, daftar, dan hapus, masing-masing satu transaksi dengan entri audit-nya ([repository](../08-data.md#repository-workload)). `DomainHost` (hostname atau wildcard) dan konversi batas memori/CPU dari angka yang disimpan ditambahkan di `rakitra-core`.
- [x] **1.3** ✅ 📝 Retensi `audit_log` dan backup pra-migrasi (ditunda dari fase 0, [08-data](../08-data.md#migrasi)): penghapusan hanya untuk entri di atas batas umur dan tercatat di log itu sendiri.
  - ADR [0007](../adr/0007-audit-retention.md) diterima (2026-12-10): lantai 90 hari di trigger, riwayat hanya dipotong dari awal, `--audit-retention-days` (default 365), 3 backup pra-migrasi terakhir disimpan.
  - **1.3a** (#31): migrasi `0003` (trigger: lantai 90 hari, potong dari awal, tanpa `REPLACE`), `Database::purge_audit` per batch 5.000 dengan entri `audit.purge`, dan rotasi 3 backup pra-migrasi ([retensi](../08-data.md#retensi-audit_log-migrasi-0003)).
  - **1.3b** (#32): `rakitrad --audit-retention-days` (90–3650, default 365), retensi saat start lalu setiap 24 jam, dan peringatan di log untuk backup yang tidak bisa dihapus serta entri audit bertanggal di masa depan.
- [x] **1.4** ✅ 🔒 📝 📦 Crate `rakitra-crypto`: enkripsi secret XChaCha20-Poly1305 dengan AAD terikat ke app + nama variabel, `SecretString` di semua API, zeroize. ADR: lokasi dan pemuatan master key, rotasi key. Termasuk migrasi tabel `env_vars`, yang bentuk ciphertext-nya ditentukan ADR ini.
  - ADR [0008](../adr/0008-secret-encryption.md) diterima (2026-12-11): XChaCha20-Poly1305 dengan AAD terikat ke app + nama, HKDF-SHA256 per tujuan, key dari systemd credential (`LoadCredentialEncrypted`), rotasi dengan key id di header, dan 6 dependensi langsung RustCrypto/iqlusion.
  - **1.4a** (#34): crate `rakitra-crypto` (`MasterKey`, `Keyring` dengan key aktif dan key lama, `seal_env`/`open_env` format v1, error tanpa isi secret), failpoint untuk sumber acak, HKDF, dan enkripsi, serta fuzz target `crypto_env`.
  - **1.4b** (#36): migrasi `0004` (`env_vars`: `CHECK` bentuk nilai tersegel dan key id, paling banyak 256 per app, baris tidak bisa pindah app/nama, `RESTRICT`), repository set/baca/daftar/hapus dengan audit tanpa nilai, jumlah baris per key, dan rotasi `rekey_env` per batch ([env var](../08-data.md#env-var-migrasi-0004-dan-0013)).
  - [Amandemen kedua ADR 0008](../adr/0008-secret-encryption.md#amandemen-14c) (aturan jalur dan mode file key, penolakan start untuk key aktif yang salah, rotasi yang melewati baris rusak) diterapkan di 1.4c dan disetujui owner (2026-12-11).
  - **1.4c** (#37): `rakitrad --key-dir` (default `$CREDENTIALS_DIRECTORY`), pemeriksaan direktori dan file key, start ditolak tanpa key atau saat key yang dipakai tabel hilang, dan rotasi saat start ([memuat master key](../04-security.md#memuat-master-key)).

## M2 · Autentikasi & API

- [x] **2.1** ✅ 🔒 📦 Crate `rakitra-auth`: password Argon2id (parameter disesuaikan dengan RAM 512 MB), TOTP + recovery codes, pembanding waktu-konstan, respons login gagal identik untuk user ada/tidak ada. Termasuk migrasi tabel `users` dan `credentials`.
  - Keputusan owner (2026-12-11):
    - Argon2id m = 12 MiB, t = 3, p = 1, hash satu per satu;
    - TOTP ditulis sendiri di atas `hmac` + `sha1` (RustCrypto), bukan `totp-rs`;
    - secret TOTP disegel `rakitra-crypto` dengan key HKDF tersendiri dan AAD user id (amandemen ADR 0008 di 2.1b);
    - dependensi `argon2` (beserta `blake2` dan `base64ct` yang ditariknya; `blake2` dicantumkan langsung hanya untuk fitur `zeroize`), `sha1`, `hmac`, `ctutils`, dengan fitur `zeroize` di `argon2`, `blake2`, `hmac`, dan `sha1`.
  - **2.1a** (#39): crate `rakitra-auth` (password minimal 12 karakter dan maksimal 1024 byte, hash Argon2id berversi 49 byte, hash dummy; TOTP RFC 6238 dengan jendela ±1 langkah dan tanpa pemakaian ulang; 10 recovery code 80 bit, hash SHA-256), failpoint untuk sumber acak, Argon2id, dan HMAC, serta fuzz target `auth_input`.
  - Keputusan owner tambahan (2026-12-11): password dinormalisasi ke NFKC (dependensi `unicode-normalization`, yang menarik `tinyvec`).
  - **2.1b** (#40): `UserId`, segel secret TOTP di `rakitra-crypto` (key HKDF `rakitra totp v1`, AAD user id, 65 byte; [amandemen ADR 0008](../adr/0008-secret-encryption.md#amandemen-21b)), dan normalisasi NFKC untuk password.
  - **2.1c** (#41): `Username`, migrasi `0005` (`users`, `credentials`: hash password, secret TOTP tersegel, hash recovery code, dengan `CHECK` bentuknya), repository dengan audit, sekali pakai lewat *compare-and-set* di SQL, serta pemeriksaan key dan rotasi saat start yang mencakup secret TOTP ([akun](../08-data.md#akun-migrasi-0005)).
  - Keputusan owner (2026-12-11): masalah secret TOTP saat start hanya memberi peringatan, dan user yang terkunci dipulihkan lewat jalur darurat root di 2.4.
  - **2.1d** (#43): `rakitrad::login::sign_in`: respons dan biaya identik untuk user yang ada dan tidak ada (hash dummy), faktor kedua TOTP atau recovery code yang masing-masing hanya sekali pakai, dan audit `user.sign_in`.
- [x] **2.2** ✅ 🔒 Sesi server-side: cookie `__Host-` + `Secure` + `HttpOnly` + `SameSite=Strict`, token CSRF, idle & absolute timeout, daftar sesi + revoke, re-auth (sudo mode) untuk aksi sensitif. Termasuk migrasi tabel `sessions`.
  - **2.2a** (#44): `SessionToken` di `rakitra-auth` (256 bit acak, `rks1_` + hex, hash SHA-256 berlabel, token CSRF turunan yang dibandingkan dalam waktu konstan), `SessionId` di `rakitra-core`, failpoint sumber acak, dan fuzz target `auth_input` yang mencakup token sesi.
  - **2.2b** (#45): migrasi `0006` (`sessions`: hash token, batas absolut, pemakaian terakhir, jendela sudo, paling banyak 16 per user), repository dengan audit, login yang membuka sesi dalam transaksinya, dan pencabutan sesi saat password diganti ([sesi](../08-data.md#sesi-migrasi-0006)).
  - **2.2c** (#46): `rakitrad::session`: sesi dari bearer token atau cookie `__Host-rakitra-session` (tidak boleh keduanya), token CSRF untuk request cookie yang mengubah state, `Set-Cookie` sesi, autentikasi ulang untuk mode sudo, dan penghapusan sesi yang berakhir setiap 24 jam.
- [x] **2.3** ✅ 🔒 Brute-force protection: rate limit + lockout bertahap per akun dan per IP, dengan state yang dibatasi ukurannya. Wajib terpasang sebelum endpoint login dibuka di 2.5, karena antrean Argon2id di `rakitra-auth` dibatasi secara global (8 pemanggilan) dan bisa dipenuhi banjir login. Selain batas per akun dan per IP, perlu batas global untuk login, supaya banjir dari banyak alamat tidak menghabiskan antrean dan penggantian password oleh admin tetap bisa berjalan. Autentikasi ulang (`reauth`) memeriksa password juga, jadi ikut dibatasi dengan aturan yang sama.
  - `rakitrad::throttle`: penundaan per username sejak percobaan salah ke-5 (1 detik, berlipat dua, paling lama 15 menit), per asal sejak percobaan ke-10 yang tidak berhasil login (IPv4, IPv6 /64, atau uid socket; paling lama 1 jam), dan token bucket global (10 percobaan, bertambah satu setiap 500 ms). Percobaan dihitung saat masuk dan diselesaikan dengan tiket, jadi request paralel tidak melewati penundaan. Tabelnya dibatasi 1.024 username dan 4.096 asal. Dipasang di `sign_in` dan `reauth` sebelum Argon2id ([04-security](../04-security.md#autentikasi-web-ui--api)).
- [x] **2.4** ✅ 🔒 📝 Otorisasi di lapisan service (role `owner` untuk MVP, RBAC penuh di fase 2) dan audit log untuk setiap aksi yang mengubah state. ADR yang memperbarui [ADR 0004](../adr/0004-local-api.md): socket lokal juga wajib login, kecuali jalur darurat root. Jalur darurat itu wajib bisa mereset TOTP dan recovery code seorang user, karena `rakitrad` tetap start walaupun secret TOTP tidak bisa dibuka (2.1c).
  - [ADR 0009](../adr/0009-api-authentication.md). Socket untuk grup `rakitra` (direktori `2750` dengan setgid, socket `0660`), uid pemanggil sebagai asal request, `rakitrad::access` (pemanggil, operasi, mode sudo, jalur darurat root), serta `create_first_owner` dan `reset_second_factor` di database. Endpoint yang memakainya datang di 2.5.
- [x] **2.5** ✅ Endpoint API: auth, users (admin pertama), projects, apps, domains, env, audit (endpoint deployment pindah ke 3.3). OpenAPI digenerate, error konsisten, batas ukuran body.
  - **2.5a**: state router (`Database`, `Keyring`, `Throttle`, jam), body JSON paling besar 64 KiB dengan `deny_unknown_fields` ([amandemen ADR 0004](../adr/0004-local-api.md#amandemen-25a)), kode error baru beserta `Retry-After` dan `WWW-Authenticate`, serta endpoint sesi: login (`POST /v1/session`, transport `bearer` atau `cookie`), baca sesi, logout, dan autentikasi ulang (`POST /v1/session/reauth`). (#49)
  - **2.5b**: akun sendiri: daftar dan cabut sesi sendiri, ganti password, daftarkan TOTP (secret dibuat server dan menunggu di memori sampai dikonfirmasi dengan kode), hapus TOTP, dan recovery code baru. Mengganti kredensial butuh mode sudo dan mencabut sesi lain. Kode error baru `conflict` dan `422` ([amandemen ADR 0004](../adr/0004-local-api.md#amandemen-25b)). (#50)
  - **2.5c**: user: daftar, buat, hapus (owner terakhir tetap ada), reset password, reset faktor kedua, dan cabut semua sesi seorang user, termasuk jalur darurat root tanpa sesi dan pembuatan owner pertama. Operasi sudo diperiksa lagi saat ditulis lewat sesi pemanggil ([amandemen ADR 0004](../adr/0004-local-api.md#amandemen-25c)). (#51)
  - **2.5d**: project, environment, app, dan server: daftar, baca, buat, dan hapus (daftar saja untuk server). Menghapus project butuh mode sudo. `rakitrad` mendaftarkan server `main` saat start pertama, dan app berjalan di sana kecuali menyebut server lain ([amandemen ADR 0004](../adr/0004-local-api.md#amandemen-25d)). (#52)
  - **2.5e**: domain dan env var sebuah app: daftar, tambah, baca, dan hapus domain; daftar nama env var, set, hapus, dan lihat nilainya. Melihat nilai butuh mode sudo dan dicatat di log audit sebagai `env.reveal` dalam transaksi yang membaca nilai itu ([amandemen ADR 0004](../adr/0004-local-api.md#amandemen-25e)). (#53)
  - **2.5f**: log audit per halaman (`GET /v1/audit`) dan [matriks otorisasi](../api/authorization.md) yang diuji untuk setiap operasi di OpenAPI, sehingga endpoint tanpa baris membuat CI gagal ([amandemen ADR 0004](../adr/0004-local-api.md#amandemen-25f)). (#54)
  - Keputusan owner (2026-12-12): endpoint deployment dikerjakan di langkah 3.3, karena tabel `deployments` baru dibuat di sana. Schemathesis ditunda, karena memasangnya menambah alat Python ke toolchain dan gate CI.

## M3 · Runtime native systemd (single-server)

- [x] **3.1** ✅ 🔒 📝 Allowlist helper bertambah: buat/hapus user `rk-<app>`, tulis/hapus unit systemd dari spec bertipe, start/stop/restart service, pasang env file `0600`, dan hapus data app. Status service dibaca `rakitrad` sendiri, karena tidak butuh root. Tanpa shell, setiap argumen tervalidasi, fuzz target untuk tiap request baru ([ADR 0010](../adr/0010-native-runtime-systemd.md)). (#57)
- [x] **3.2** ✅ Crate `rakitra-runtime`: trait `RuntimeDriver` dan implementasi native yang memanggil helper untuk operasi root dan `systemctl show` untuk status. Kontrol systemd lewat `systemctl` tanpa shell, dan unit disusun helper dengan semua direktif hardening ([ADR 0010](../adr/0010-native-runtime-systemd.md)). Klien helper membaca jawaban dengan batas waktu 150 detik. (#58)
- [x] **3.3** ✅ Layout rilis `/srv/rakitra/apps/<app>/releases/<id>`, symlink `current` yang diganti atomik, alokasi port, dan pemulihan deploy setengah jadi saat `rakitrad` start. Termasuk migrasi tabel `deployments` dan `releases` (state machine deploy dan port per instance), serta endpoint API deployment beserta barisnya di [matriks otorisasi](../api/authorization.md) (dipindah dari 2.5). ([ADR 0011](../adr/0011-deployments-and-releases.md)) (#60, #61, #62)
- [x] **3.4** ✅ 📦 Crate `rakitra-build`: deteksi tipe proyek (static, Node, Go, binary), toolchain per versi di `/srv/rakitra/toolchains/` diunduh dengan verifikasi checksum, antrean 1 build, limit memori build. ([ADR 0012](../adr/0012-builds-and-toolchains.md)) (#65, #67, #68, #69, #70)
  - **3.4a**: crate `rakitra-build`: deteksi Go, Node, dan static; daftar toolchain yang di-pin dengan SHA-256; unduhan lewat `curl` sistem; ekstraksi `.tar.gz` yang aman (dependensi `tar` dan `flate2`); penyalinan hasil build ke direktori rilis; fuzz target `build_archive` ([amandemen 3.4a](../adr/0012-builds-and-toolchains.md#amandemen-34a)). (#65)
  - **3.4b**: request helper `run_build`: setiap langkah build berjalan sebagai `rk-<app>` di unit `systemd-run` dengan sandbox app, batas memori 1 GB, dan batas waktu 30 menit; protokol IPC versi 3; `PATH` toolchain untuk instance; fuzz target `helper_build` ([amandemen 3.4b](../adr/0012-builds-and-toolchains.md#amandemen-34b)). (#67)
  - **3.4c**: tahap build di mesin deploy: sumber di `sources/<deployment-id>`, deteksi, unduhan toolchain, `run_build`, salinan hasil build ke rilis baru, dan pembersihan sumber saat pemulihan ([amandemen 3.4c](../adr/0012-builds-and-toolchains.md#amandemen-34c)). (#68)
  - **Isolasi direktori app**: `/srv/rakitra/apps/<app>` milik `rakitrad:rk-<app>` dan direktori build milik `rk-<app>:rakitrad`, keduanya `0750` dan dibuat helper ([amandemen isolasi](../adr/0012-builds-and-toolchains.md#amandemen-isolasi-direktori-build)). (#69)
  - **3.4d**: `rakitra.toml` (dependensi `toml`, hanya parser) dan tipe binary: sumber disalin ke rilis tanpa build; fuzz target `build_config` ([ADR 0013](../adr/0013-rakitra-toml.md)). (#70)
- [x] **3.5** ✅ 🔒 Sumber deploy: upload artefak (tar, dengan proteksi path traversal, symlink, dan zip bomb) dan Git (clone shallow dengan timeout dan batas ukuran). (#71, #72, #73, #74, #75, #76)
  - **3.5a**: upload `.tar.gz` lewat `POST /v1/apps/{id}/deployments` (`application/gzip`, paling besar 512 MiB, isi 2 GiB / 200 000 entri, 2 upload bersamaan, 15 menit); diantrekan sebelum dibaca (tabel `receiving_uploads`, migrasi `0009`); kode error `archive_invalid` ([amandemen 3.5a](../adr/0011-deployments-and-releases.md#amandemen-35a)). (#71)
  - **3.5b**: request helper `fetch_git`: `git clone --depth=1` sebagai `rk-<app>` lewat `systemd-run` (https saja, tanpa hook, submodule, atau LFS; 512 MB, 10 menit, 1 GiB / 200 000 entri); tipe `GitUrl` dan `GitBranch` ([amandemen 3.5b](../adr/0011-deployments-and-releases.md#amandemen-35b)). (#72)
  - **3.5c**: sumber Git per app di database dan API, deploy `git` yang mengambil repo lalu membangunnya. (#73)
  - **3.5d**: token HTTPS repo privat, tersegel dengan key HKDF sendiri ([amandemen ADR 0008](../adr/0008-secret-encryption.md#amandemen-35d)), sampai ke git lewat `EnvironmentFile=` root `0600` di tmpfs, bukan property unit; `PUT`/`DELETE /v1/apps/{id}/git/token`, token dihapus bila host URL berubah ([amandemen 3.5d](../adr/0011-deployments-and-releases.md#amandemen-35d)). (#74, #75, #76)
- [x] **3.6** ✅ 🔒 Webhook GitHub/GitLab: verifikasi signature HMAC waktu-konstan, filter branch, idempoten terhadap pengiriman ulang. (#78, #79, #80)
  - **3.6a**: secret webhook 256 bit tersegel dengan key `rakitra webhook v1` ([amandemen 3.6a](../adr/0008-secret-encryption.md#amandemen-36a)), verifikasi GitHub/GitLab waktu-konstan di `rakitra-auth`, tabel `git_webhooks` dan `webhook_deliveries` (migrasi `0012`) dengan pencatatan push yang idempoten dan menggabungkan antrean ([ADR 0014](../adr/0014-webhooks.md)). (#78)
  - **3.6b**: `POST`/`DELETE /v1/apps/{id}/git/webhook` membuat (menampilkan secret sekali) dan menghapus webhook, `has_webhook` di detail sumber Git; secret webhook ikut diperiksa dan dirotasi saat start; id pengiriman yang lebih tua dari 7 hari dihapus di putaran retensi. (#79)
  - **3.6c**: endpoint penerima `POST /v1/hooks/{id}/{github|gitlab}` tanpa sesi: body ≤ 1 MiB dibaca sebelum apa pun, `401` yang sama untuk semua pengiriman tanpa signature yang sah, hanya JSON, fuzz target `webhook_delivery` ([ADR 0014](../adr/0014-webhooks.md#endpoint-penerima)). (#80)
- [x] **3.7** ✅ Env vars terenkripsi disuntikkan lewat env file `root:root 0600` yang dibaca systemd ([ADR 0010](../adr/0010-native-runtime-systemd.md)); log app dari journald, bisa di-stream (SSE). ([ADR 0015](../adr/0015-env-file-and-app-logs.md)) (#81, #82, #83)
  - **3.7a**: batas total env var 1 MiB per app (migrasi `0013`, kode error `env_too_large`); env file berisi nilai env var ditulis setiap start, rollback juga, lewat staging yang dihapus setelah dipasang helper. (#81)
  - **3.7b**: request helper `read_logs` (protokol IPC versi 4) membaca log unit instance app dari `journalctl` baris demi baris, dengan cursor `LogCursor`, pesan paling besar 4 KiB, dan jawaban paling besar 48 KiB; cocok dengan `_UID` dan `RAKITRA_APP` (`LogExtraFields` di unit instance), paling banyak 2 pembacaan bersamaan; fuzz target `helper_logs`. (#82)
  - **3.7c**: `GET /v1/apps/{id}/logs` dan stream SSE `GET /v1/apps/{id}/logs/stream` (event `log`, `id` = cursor, `Last-Event-ID`, poll 1 detik, keep-alive 15 detik, umur 1 jam, paling banyak 4 stream, kode error `too_many_log_streams`); sesi dibaca ulang setiap putaran tanpa mencatat pemakaian; fuzz target `api_log_request` ([ADR 0015](../adr/0015-env-file-and-app-logs.md#api-log)). (#83)

## M4 · CLI

- [x] **4.1** Binary `rakitra`: struktur `rakitra <resource> <aksi>`, output tabel + `--json`, exit code sesuai [06-interfaces](../06-interfaces.md#cli), secret dari stdin/`--from-file`, prompt hanya di TTY ([ADR 0016](../adr/0016-cli.md)).
  - **4.1a**: 📝 ADR 0016: transport, bridge, file config, output, exit code, dan `GET /v1/apps`. (#84)
  - **4.1b**: crate `rakitra-client` (klien API bertipe: satu koneksi HTTP/1.1, batas waktu 30 detik per request, jawaban paling besar 4 MiB) dan binary `rakitra` dengan perintah `version`: `--json` apa adanya, error sebagai `ErrorBody`, exit code, teks dari server dibersihkan dari karakter kontrol dan bidi. Prompt tanpa echo pindah ke 4.2a (dipakai pertama oleh `login`), formatter tabel ke 4.3a (dipakai pertama oleh daftar resource). (#85)
- [x] **4.2** Transport: socket lokal dan SSH tunnel (`ssh <host> rakitra bridge`, tanpa port forwarding TCP). Konfigurasi remote tersimpan dengan mode `0600`. Transport HTTPS ke panel public pindah ke 5.7 (keputusan owner 2026-12-16).
  - **4.2a**: remote `local`, `login`/`logout` dengan prompt tanpa echo, `--no-input`, file config `0600`, endpoint `GET /v1/apps`. (#86, #87)
  - **4.2b**: `rakitra bridge` dan remote `ssh://`.
    - **4.2b-1**: `rakitra bridge` (thread `std`, tanpa runtime async) dan pengukuran ukuran binary `rakitra` serta RSS bridge di `just budget`. (#88)
    - **4.2b-2**: remote `ssh://`, daftar remote di file config, `remote list|use|remove`, `login <alamat> [--as <nama>]`, fuzz target `cli_remote`. (#89)
- [x] **4.3** Perintah MVP: `login`, `app`, `deploy`, `logs`, `rollback`, `env`, `domain`, `server`, `dns`, `panel`. Dilengkapi bertahap sesuai milestone yang menyediakan fiturnya: `panel` di 5.7, `server` di 7.1, `dns` di 9.4.
  - **4.3a**: formatter tabel, `project`, `environment`, `app`, `env`, `git`.
    - **4.3a-1**: formatter tabel, `project`, `environment`, `app` (list, show, create, delete), konfirmasi hapus, dan reauth (mode sudo) di CLI. (#90)
    - **4.3a-2**: `env`, `git`, dan `app create --git/--branch`. (#91)
  - **4.3b**: `deploy` (Git, `--archive`, `--dir`), `deployment`, `release`, `rollback`, `logs -f`, `domain`.
    - **4.3b-1**: `deploy` (Git dan `--archive`, upload streaming di `rakitra-client`), `deployment`, `release`, `rollback`. (#92)
    - **4.3b-2**: `deploy --dir` (dikemas sambil dikirim) dan `domain` (list, add, delete). (#93)
    - **4.3b-3**: `logs` dan `logs -f` (stream SSE dibaca bertahap di `rakitra-client`, dibuka lagi dari cursor terakhir). (#94, #95)
  - **4.3c**: jalur darurat root, `user`, `session`, `audit`.
    - **4.3c-1**: `user` (list, create, delete, reset-password, reset-second-factor, revoke-sessions) dan jalur darurat root lewat CLI. (#96)
    - **4.3c-2**: `session` (show, list, revoke) dan `audit list`. (#97)

## M5 · `rakitra-proxy` + ACME HTTP-01

- [x] **5.1** ✅ 🔒 📦 Binary `rakitra-proxy`: hyper HTTP/1.1 + WebSocket, routing host + path prefix, config dari `rakitrad` lewat `/run/rakitra/proxy/proxy.sock`, *last known good config* di disk, reload atomik. Gate anggaran ≤ 15 MB RAM. HTTP/2 pindah ke 5.3 bersama TLS ALPN (keputusan owner 2026-12-17, [ADR 0017](../adr/0017-proxy-config.md)).
  - **5.1a**: 📝 ADR 0017: route table, pesan `proxy.sock`, config terakhir di disk, pencocokan route, penerusan, dan batas dasar. (#100)
  - **5.1b**: pesan `rakitra_ipc::proxy` dan `RouteTable` tervalidasi, kerangka binary `rakitra-proxy` (socket, cek UID, config di disk, status), target fuzz `proxy_routes`, dan RSS proxy di `just budget`. (#100)
  - **5.1c**: penerusan HTTP/1.1: pencocokan route, header hop-by-hop dan `X-Forwarded-*`, WebSocket, batas waktu, dan halaman error sederhana. (#101, #102)
    - **5.1c-1**: pencocokan route, penerusan HTTP/1.1 dengan pool koneksi, header, batas waktu dan batas koneksi, halaman error, `--listen`. (#101)
    - **5.1c-2**: WebSocket, dan beban penerusan di `just budget`. (#102)
  - **5.1d**: sisi `rakitrad`: table dibangun dari `domains` dan instance live lalu dikirim saat berubah, saat start, dan berkala; ditambah `just system`. (#103, #105)
    - **5.1d-1**: pengirim route table di `rakitrad`, `--proxy-uid` dan `--proxy-socket`, pemicu dari domain dan go live. (#103)
    - **5.1d-2**: skenario `just system`: deploy app, tambah domain, lalu request lewat proxy sampai ke app. Skenario ini menemukan bug pembacaan status di systemd 252 (Debian 12), diperbaiki di #104. (#105)
- [x] **5.2** ✅ 🔒 Proteksi protokol: request smuggling, header ganda yang ambigu, batas ukuran header/body, timeout header/body (slowloris), hasher tahan DoS. Fuzz target parser. Test h2spec pindah ke 5.3 karena hanya menguji HTTP/2 (keputusan owner 2026-12-19).
  - **5.2a**: head tepat 32 KiB di dua arah, penolakan request yang ambigu, dan header bergaris bawah dibuang ([amandemen](../adr/0017-proxy-config.md#amandemen-52a)). (#106)
  - **5.2b**: batas ukuran body, laju minimum upload, dan batas koneksi per IP ([amandemen](../adr/0017-proxy-config.md#amandemen-52b)). (#107)
  - **5.2c**: kumpulan test smuggling dengan byte mentah, dan target fuzz `proxy_request`, yang menemukan jawaban bercampur di hyper ([amandemen](../adr/0017-proxy-config.md#amandemen-52c)). (#108)
  - **5.2d**: laju minimum mengambil jawaban ([amandemen](../adr/0017-proxy-config.md#amandemen-52d)). (#110)
- [x] **5.3** ✅ 🔒 📦 HTTP/2 lewat ALPN, TLS rustls dengan SNI dan penyimpanan sertifikat; redirect HTTP→HTTPS dan www↔non-www; security headers default; test h2spec. Termasuk migrasi tabel `certificates`. Rancangannya di [ADR 0018](../adr/0018-proxy-tls.md).
  - **5.3a**: 📝 ADR 0018: backend TLS, sertifikat di proxy, pesan IPC, batas HTTP/2, redirect, dan header default. (#113)
  - **5.3b**: 📦 TLS di proxy: `--listen-tls`, pemilihan sertifikat dari SNI, penyimpanan sertifikat, pesan IPC-nya dengan target fuzz, dan anggaran binary 6 MiB. (#114)
  - **5.3c**: 📦 HTTP/2 lewat ALPN, batas per stream, dan `just h2spec`. (#117)
  - **5.3d**: sisi `rakitrad`: migrasi `0014` (`certificates`), private key yang di-*seal*, dan pengirimnya. (#115)
  - **5.3e**: redirect HTTP→HTTPS dan www↔non-www, security headers default, beserta API dan CLI-nya. (#116, #118)
    - **5.3e-1**: `redirect_to` di API, CLI, database, dan route table. (#116)
    - **5.3e-2**: redirect dan header default di proxy. (#118)
- [x] **5.4** ✅ 🔒 📦 ACME (`instant-acme`): HTTP-01 + TLS-ALPN-01, perpanjangan 30 hari sebelum kedaluwarsa, backoff saat rate limit. Dites terhadap Pebble di VM, bukan Let's Encrypt asli. Pebble diunduh oleh host dengan hash terpasak dan diunggah lewat SSH, jadi VM tetap tanpa jaringan dan *image siap pakai* dari ADR 0006 tidak jadi dibuat (amandemen ADR 0006).
  - **5.4a** ✅: 📝 [ADR 0019](../adr/0019-acme.md): klien di `rakitrad`, pesan tantangan, jadwal, backoff, dan akun. (#120)
  - **5.4b** ✅: 📦 proxy: pesan `Challenges` dengan target fuzz, jawaban HTTP-01 dan TLS-ALPN-01, pengecualian redirect. (#121)
  - **5.4c** ✅: 📦 `rakitrad`: klien `instant-acme`, akun (migrasi `0016`), order, dan batas binary baru.
    - **5.4c-1** ✅ (#122): penyimpanan: akun ACME yang di-*seal*, migrasi `0016`, dan catatan kegagalan order.
    - **5.4c-2** ✅ (#123): klien `instant-acme` dan alur order (HTTP-01, lalu TLS-ALPN-01), diuji dengan CA palsu di dalam proses test `rakitrad` (klien HTTP palsu, tanpa jaringan dan tanpa tanda tangan JWS; yang diperiksa: jawaban sudah dipublikasikan sebelum CA melihat, urutan dan jumlah validasi). Tanda tangan dan *digest* TLS-ALPN-01 yang sebenarnya baru diuji terhadap Pebble di 5.4e.
    - **5.4c-3** ✅ (#124): flag ACME dan pengiriman tantangan ke proxy (`ChallengeRelay`, kirim ulang tiap 30 detik). Batas binary baru dinaikkan di 5.4d, saat penjadwal ikut terhubung dan ukurannya terukur.
  - **5.4d** ✅: penjadwal perpanjangan, backoff, status di API dan CLI.
  - **5.4d-1** ✅: log order di database (migrasi `0017`) untuk batas 200 order per 3 jam.
  - **5.4d-2** ✅ (#125): penjadwal di `rakitrad` (kandidat, batas order, backoff, simpan sertifikat, kabari proxy); batas binary `rakitrad` naik ke 12 MiB.
  - **5.4d-3** ✅ (#126, #127): objek `certificate` di API, tampilan `rakitra domain`, dan `rakitra domain renew`.
  - **5.4e** ✅: skenario `acme` di `just system`: Pebble diunduh di host dengan hash terpin dan dikirim ke VM (tanpa image siap pakai, lihat [amandemen ADR 0006](../adr/0006-system-test-vm.md#amandemen-2026-12-20)). HTTP-01 dan, lewat CA kedua yang port HTTP-01-nya tertutup, TLS-ALPN-01 diuji terhadap Pebble sungguhan. (#128)
- [x] **5.5** 🔒 📦 Static file langsung dari proxy (precompressed gzip/brotli, tanpa path traversal), halaman error. Rancangannya di [ADR 0020](../adr/0020-static-sites.md). Deploy static belum jalan sebelum langkah ini, jadi sisi `rakitrad` dan helper ikut.
  - **5.5a** ✅ (#129): 📝 ADR 0020: salinan di `/srv/rakitra/sites`, request helper, tabel `sites`, upstream `site`, dan aturan penyajian.
  - **5.5b** ✅ (#130): 📦 upstream `site` di IPC dan route table, serta inti penyajian di proxy (`openat2`, path, index, MIME) dengan target fuzz path.
  - **5.5c** ✅ (#131): 📦 file `.br`/`.gz`, ETag/304, Cache-Control, dan `404.html` milik site.
  - **5.5d**: 📦 dipecah tiga:
    - **5.5d-1** ✅ (#132): request helper `publish_site` dan `remove_site` (salinan tahan symlink), kode kegagalan baru, dan seed fuzz.
    - **5.5d-2a** ✅ (#133): `[static] dir` di `rakitra-build`, migrasi `0018` (`site_releases`, `sites`), dan `site_built`, `go_live_site` dan `served_domains` di `rakitra-db`.
    - ✅ **5.5d-2b** (#134): deploy static di `rakitrad` (`publish_site`, go live), dan route table dari `sites`.
    - ✅ **5.5d-3**: rollback dan retensi sudah termasuk 5.5d-2b; request helper `prune_sites` (protokol IPC 11) dan pemulihan saat start yang menghapus file site tanpa pemilik, termasuk milik app yang dihapus (baru pada start berikutnya).
  - **5.5e** ✅: skenario `just system`: deploy site, ambil lewat proxy, uji traversal, kompresi, dan 404.
- [x] **5.6** ✅ Zero-downtime deploy: instance baru di port baru → health check → upstream diganti atomik → drain → stop lama. Rollback instan ke rilis sebelumnya. Rancangannya di [ADR 0021](../adr/0021-zero-downtime-deploy.md).
  - **5.6a** ✅: 📝 ADR 0021 dan amandemen ADR 0013 (`[healthcheck]`). (#137)
  - **5.6b** ✅: `[healthcheck]` di `rakitra-build` dan penyimpanannya per rilis. (#138)
  - **5.6c** ✅: `rakitrad`: health check, state `switching`, menunggu proxy, drain, pemulihan, dan `current` saat app menjadi static. (#139)
  - **5.6d** ✅: skenario `just system`: request terus-menerus selama deploy tanpa satu pun gagal.
- [x] **5.7** ✅ 🔒 Mode panel: public (domain panel → `rakitrad`, MFA wajib untuk owner/admin) dan private (ditolak di proxy, akses lewat SSH tunnel). `rakitra panel mode` dengan re-auth, cek jalur privat, auto-revert 5 menit, dan jalur darurat lewat socket lokal. Termasuk transport HTTPS CLI ke panel public (dipindah dari 4.2, [ADR 0016](../adr/0016-cli.md#transport)). Rancangannya di [ADR 0022](../adr/0022-panel-mode.md).
  - **5.7a** ✅: 📝 ADR 0022.
  - **5.7b** ✅: `panel.sock` di `rakitrad`, IP client dari proxy, dan aturan login lewat domain publik.
  - **5.7c** ✅: upstream `panel` di IPC dan proxy, `rakitra panel domain`.
  - **5.7d** ✅: `rakitra panel mode|status|confirm`, pengembalian otomatis, dan jalur darurat.
  - **5.7e** ✅: CLI lewat HTTPS.
  - **5.7f** ✅: skenario `just system`.

## M6 · Installer & `rakitra setup` (Debian/Ubuntu)

- [x] **6.1** ✅ Packaging: unit systemd untuk `rakitrad`, `rakitra-helper` (`TimeoutStopSec=` lebih dari 150 detik, [ADR 0010](../adr/0010-native-runtime-systemd.md#amandemen-31)), `rakitra-proxy` (dengan hardening), `tmpfiles.d` untuk `/run/rakitra`, pembuatan user sistem. Workflow rilis ikut membangun `rakitra-proxy` dan `rakitra`.
  - Hasilnya di [`packaging/`](../../packaging/): `systemd/*.service` (hardening per daemon; `rakitra-proxy` hanya `CAP_NET_BIND_SERVICE`), `sysusers.d` dan `tmpfiles.d` (user, grup, dan direktori dengan mode yang diperiksa daemon), serta `install-files.sh` yang meletakkan binary, membuat master key sekali, mengisi UID di unit, lalu mengaktifkan ketiga service. `install.sh` (6.2) memanggilnya setelah verifikasi. Arsip rilis kini berisi `rakitrad`, `rakitra-helper`, `rakitra-proxy`, `rakitra`, dan `packaging/`.
  - Host dengan systemd < 250 (Ubuntu 22.04) tidak punya `systemd-creds`: key disimpan root-only dan dimuat dengan `LoadCredential=` ([amandemen ADR 0008](../adr/0008-secret-encryption.md#amandemen-61-host-tanpa-systemd-creds)).
  - UID `rakitrad` dan `rakitra-proxy` ditulis ke unit saat dipasang (daemon menerima UID, bukan nama). Pemeriksaan: `just packaging` (di CI job `policy`). Pemasangan sungguhan di VM diuji di 10.2.
- [x] **6.2** ✅ 🔒 `install.sh` (POSIX sh, lolos shellcheck): deteksi distro & arsitektur, unduh rilis, verifikasi cosign + SHA-256 sebelum memasang, gagal tertutup bila verifikasi tidak bisa dilakukan.
  - [`installer/install.sh`](../../installer/install.sh): `--version`, `--no-start`; hanya Debian 12/13 dan Ubuntu 22.04/24.04 di x86_64 dan aarch64 (distro lain ditolak dengan pesan). Urutannya: cek host, unduh arsip + `SHA256SUMS` + bundle, verifikasi tanda tangan (cosign v3.1.6 diunduh dengan SHA-256 terpaku), cocokkan hash arsip, periksa path di dalam arsip, baru jalankan `packaging/install-files.sh`. Penyajian lewat `get.rakitra.app` menyusul di Fase 5; sampai itu skrip diambil dari repo.
  - Pemeriksaan tanpa jaringan di [`installer/check.sh`](../../installer/check.sh) (`just packaging`): rilis baik terpasang; tanda tangan salah, hash tidak cocok, arsip dengan path keluar, distro atau versi tidak didukung, dan cosign yang tidak ada semuanya ditolak sebelum satu file pun diletakkan. `join` ditolak sampai M7.
- [x] **6.3** ✅ 🔒 📝 Allowlist helper untuk hardening: tabel nftables `inet rakitra` (default-deny, 80/443, dan port app 20000–29999 hanya dari loopback di semua profil, [ADR 0010](../adr/0010-native-runtime-systemd.md#amandemen-31)), hardening SSH, sysctl, swap file, update keamanan otomatis. ADR: cara mengubah firewall tanpa memutus sesi SSH yang sedang dipakai (konfirmasi + auto-revert), [ADR 0024](../adr/0024-host-hardening.md). Request `apply_firewall`, `confirm_firewall`, `harden`; protokol IPC 13; unit `rakitra-firewall.service`.
- [x] **6.4** ✅ 🔒 📝 `rakitra setup`: wizard profil strict/standard/custom, admin pertama + TOTP, domain panel, mode panel. Bisa diulang tanpa merusak (idempoten) dan bisa non-interaktif.
  - [ADR 0025](../adr/0025-setup-wizard.md): wizard lewat route root-only `rakitrad` (`/v1/host/*`), `PUT /v1/panel/domain` ikut jalur darurat root, TOTP lewat sign-in pribadi yang langsung ditutup. Standard mencetak langkah `panel mode public`, tidak beralih sendiri. Tanpa terminal: `--confirm-firewall` wajib, TOTP dilewati. Diuji di VM pada 10.2.

## M7 · Multi-server

- [x] **7.1** ✅ 🔒 📝 📦 CA internal Rakitra, token join sekali pakai berumur pendek, `rakitra server add/remove`, keypair dibuat di worker (CSR), pencabutan sertifikat yang langsung berlaku.
  - [ADR 0026](../adr/0026-internal-ca-and-join.md): CA 10 tahun dengan kunci disegel master key, token `rjt1_` 15 menit sekali pakai (hanya hash disimpan), sertifikat `clientAuth` 1 tahun, pencabutan dengan menghapus baris. Crate `rakitra-pki`, migrasi 0021, `POST /v1/servers`, `DELETE /v1/servers/{id}`, `POST /v1/agent/join`, `rakitra server add/list/remove`. Belum ada pembaruan sertifikat; kunci CA belum disegel ulang saat rotasi master key.
- [x] **7.2** ✅ 🔒 📝 Koneksi agent: dari worker ke main lewat mTLS 443, kanal persisten berversi, terpisah dari route panel (tetap jalan walau panel private), reconnect dengan backoff.
  - [ADR 0027](../adr/0027-agent-channel.md): worker membawa ALPN `rakitra-agent/1` ke 443, proxy meneruskan byte mentahnya ke `agent.sock` dan mTLS berakhir di rakitrad (sertifikat dicocokkan dengan baris database, dicek ulang tiap 5 detik). Crate `rakitra-link` (pesan, `Backoff`, `connect`); sisi worker dijalankan oleh 7.3.
- [x] **7.3** ✅ 📝 `rakitrad --role agent`: tanpa SQLite dan Web UI, desired state disimpan sebagai file berversi, app & proxy tetap jalan saat main mati. Gate anggaran RAM untuk role agent.
  - [ADR 0028](../adr/0028-agent-role.md): direktori state `/var/lib/rakitra-agent`, kanal disambung ulang dengan backoff, desired state `<versi>.json` ditulis atomik dan jatuh ke versi sebelumnya bila rusak. `rakitra-budget agent` (≤ 15 MiB) memakai main palsu. Pesan desired state, unit systemd, dan `join` menyusul di 7.5.
- [x] **7.4** ✅ 🔒 📝 Secret dienkripsi ulang ke public key worker tujuan; worker hanya menerima secret app miliknya.
  - [ADR 0029](../adr/0029-worker-secrets.md): worker membuat kunci X25519 terpisah dan mengirim bagian publiknya saat `join`; main menyegel tiap env var (ECDH efemeral + HKDF + XChaCha20-Poly1305, terikat ke worker, app, dan nama) hanya untuk app yang ada di worker itu. Migrasi 0022; `aws-lc-rs` dependensi langsung. Pesan di kanal dan klien `join` menyusul di 7.5.
- [x] **7.5** Deploy ke worker end-to-end (`--server`), status/log/metrik dikirim balik ke main, installer `join`.
  - [ADR 0030](../adr/0030-remote-execution.md): mesin deploy tetap di main; pekerjaannya (build, unit, file) dikerjakan helper worker atas perintah main.
  - [x] **7.5a** 🔒 📝 `Call`/`Reply` di kanal: main memerintah helper worker; firewall dan hardening tidak ikut.
  - [x] **7.5b** 🔒 📝 Pekerjaan disk di worker lewat kanal (`work`/`worked`, [ADR 0031](../adr/0031-worker-disk-work.md)): salin fetch, build, dan sumber ke rilis, titik `current`, hapus, daftar, dan env file dari secret tersegel. Unggahan per potongan menyusul di 7.5c.
  - [x] **7.5c** Mesin deploy memilih target (`--server`), dipecah ([ADR 0032](../adr/0032-deploy-target.md)); health check dan route proxy di worker:
    - [x] **7.5c-1** 🔒 📝 Rencana dibuat di tempat sumber berada: `plan_source` dipakai mesin di rumah dan agent di worker; `plan` dan `probe` di kanal (protokol 4).
    - [x] **7.5c-2** 🔒 📝 Mesin deploy memilih target per server app: helper lewat `Fleet::ask`, disk lewat `Fleet::work`, tanpa mengubah app lokal.
    - [x] **7.5c-3** 🔒 📝 Unggahan sumber dialirkan per potongan ke worker.
    - [x] **7.5c-4** 🔒 📝 Route dan sertifikat proxy di worker, satu proxy per server ([ADR 0034](../adr/0034-worker-proxy.md)): tabel dan sertifikat dibatasi per server, relay `proxy`/`proxied` di kanal (protokol 6), pengirim per worker, tantangan ACME ke semua worker.
  - [x] **7.5d** 🔒 📝 Status dan log app di worker dibaca lewat kanal ([ADR 0035](../adr/0035-worker-status-logs.md), protokol 7). Metrik menunggu fitur metrik di main.
  - [x] **7.5e** Installer `join`, unit agent, klien join di worker (membuat kunci), pembaruan sertifikat, dipecah:
    - [x] **7.5e-1** 🔒 📝 Klien join di worker: `rakitra join` ([ADR 0036](../adr/0036-worker-join-client.md)).
    - [x] **7.5e-2** 📦 Unit systemd agent, direktori status, `install.sh join` ([ADR 0037](../adr/0037-agent-unit-installer.md)).
    - [x] **7.5e-3** 🔒 📝 Pembaruan sertifikat worker lewat kanal ([ADR 0038](../adr/0038-worker-certificate-renewal.md)).

## M8 · Alpine/OpenRC + `rakitra-run`

- [x] **8.1** ✅ 🔒 📝 📦 `rakitra-run`: pindah user, `no_new_privs`, buang capability, cgroup v2, mount namespace (root read-only, `/tmp` privat), Landlock, seccomp. ADR: crate untuk Landlock/seccomp/namespace (`unsafe` tetap hanya di dependensi).
  ([ADR 0039](../adr/0039-rakitra-run.md)), dipecah:
  - [x] **8.1a** 📝 Kerangka `rakitra-run`: berkas spec (`UnitSpec`) dibaca aman, rencana penguncian murni, `--check`. 
  - [x] **8.1b** 🔒 Cgroup v2 (batas ditulis ke direktori uji), akun `rk-<app>` dari `/etc/passwd`, env file, `no_new_privs`, buang bounding set dan capability, lalu diperiksa ulang.
  - [x] **8.1c** 🔒 Mount namespace (root read-only, `/tmp` dan `/dev` privat) dan Landlock (aturan file + bind TCP, ABI 4, fail-closed).
  - [x] **8.1d** 🔒 Seccomp (allowlist, `clone` tanpa flag namespace, `clone3` → `ENOSYS`), `exec` dengan lingkungan bersih, target fuzz `run_inputs`. Anggaran RAM: launcher hanya hidup sampai `exec`, jadi pengukuran RSS ikut suite sistem 8.3.
- [x] **8.2** ✅ Implementasi `ServiceManager` OpenRC (`supervise-daemon`) + allowlist helper untuk script OpenRC. ([ADR 0040](../adr/0040-openrc-service-manager.md)), dipecah:
  - [x] **8.2a** 🔒 Refactor `unit.rs` ke trait `ServiceManager` (systemd tidak berubah), deteksi init saat helper mulai.
  - [x] **8.2b** 🔒 Script `openrc-run` + spec, allowlist `rc-service`/`rc-update`, hapus cgroup, `--allow-degraded` lewat berkas.
  - [x] **8.2c** 🔒 Status tanpa root dan log ke file (cursor, rotasi) di OpenRC.
  - [x] **8.2d** 🔒 Build di OpenRC: mode job `rakitra-run --job`, `cgroup.kill` setelah tiap langkah.
- [x] **8.3** 🔒 Test suite isolasi yang sama dijalankan di systemd dan OpenRC (skenario `isolation` di `tools/vm`, ditulis; dijalankan di akhir fase); fitur yang tidak setara dicatat di [09-platform-support](../09-platform-support.md#fitur-yang-tidak-setara-di-openrc). Web UI pindah ke Fase 2, jadi tampilan di UI mengikuti di sana; CLI dan API sudah mengirim `restarts` 0 dan `priority` kosong.
- [x] **8.4** ✅ 📝 [ADR 0041](../adr/0041-alpine-installer.md) Installer, setup, dan update keamanan otomatis untuk Alpine (`apk`): skrip OpenRC di `packaging/openrc/`, cabang Alpine di `install.sh` dan `install-files.sh`, master key berupa file milik `rakitrad`, dan `hardening.rs` untuk OpenRC (jalan kembali firewall lewat `start-stop-daemon`, `rc-service sshd reload`, `apk upgrade` harian lewat `crond`). Setup menyetel `rc_cgroup_mode="unified"`: OpenRC memasang cgroup hybrid secara default, sedangkan `rakitra-run` butuh cgroup v2 di `/sys/fs/cgroup` (temuan test sistem M0).
- [x] **8.5** ✅ Uji sistem di Alpine: main dan worker. Skenario `alpine` di `tools/vm` (ditulis; dijalankan di akhir fase) menjalankan `install-files.sh` yang asli di image OpenRC: layanan main naik dan bertahan setelah reboot cgroup v2, direktori, kunci, dan capability benar, lalu peran worker. **Belum tercakup**: `deploy`, `acme`, dan `panel` di OpenRC (ketiganya menyalakan daemon lewat `systemd-run`); porting ke skrip OpenRC dicatat sebagai pekerjaan lanjutan di 10.4.

## M9 · DNS-01

- [x] **9.1** 📦 Crate `rakitra-dns`: trait `DnsProvider`, alur ACME DNS-01 (termasuk wildcard), cek propagasi, kredensial terenkripsi.
- [x] **9.2** 🔒 Fallback universal: RFC 2136 (TSIG) dan acme-dns. Dites dengan server UPDATE di proses test; skenario VM dengan BIND/Knot sungguhan belum ada (utang untuk 10.4, lihat [ADR 0042](../adr/0042-dns-01.md)).
- [x] **9.3** Provider: Cloudflare, AWS Route 53, DigitalOcean, Hetzner, Google Cloud DNS, Vultr, Linode/Akamai, deSEC. Test kontrak dengan rekaman HTTP tulisan tangan dari dokumentasi API; akun sandbox tidak tersedia (utang 10.4, lihat [ADR 0042](../adr/0042-dns-01.md)).
- [x] **9.4** `rakitra dns add/list/remove`; kredensial divalidasi lewat `zones()` sebelum disimpan (scope token yang terlalu sempit baru terlihat di order pertama, lihat [ADR 0042](../adr/0042-dns-01.md)).

## M10 · Uji akhir, dokumentasi, rilis `v0.2.0`

**Keputusan owner (2026-12-24)**: M10 dimulai dengan pengujian menyeluruh sebelum dokumentasi dan rilis. Fokusnya review kode dan keamanan tanpa toleransi (temuan keamanan, termasuk 🟢, diperbaiki), uji ketahanan server, dan benchmark pembanding dengan pesaing. Semua dijalankan di komputer owner (14 core, 30 GB RAM, KVM, Docker) dengan simulasi sedekat mungkin dengan kondisi nyata: VM KVM 1 vCPU / 512 MB, jaringan virtual, dan multi-server. Hasil disimpan di repo sebagai pembanding: `docs/benchmark/` dan `docs/security/`.

Urutan: A → B → C → D → E → F → G. Perbaikan dari B dan C selesai sebelum E dan F, supaya angka pembanding diambil dari kode final.

### A · Persiapan
- [x] **10.0a** Merge M9 ke `develop` (sudah lewat #179).
- [x] **10.0b** ✅ Lab: VM KVM per distro, jaringan virtual terisolasi, alat beban di luar VM target, core disematkan dengan `taskset`. Skrip dan versi alat dicatat supaya bisa direproduksi.
- [x] **10.0c** ✅ Pengaman OOM untuk gate: `systemd-inhibit` dan `MemoryMax`, keluaran ke scratchpad.

### B · Gate kode (10.4)
- [x] **10.4a** (2026-12-25; putaran 1: 64 test gagal dari 2.555, sudah diperbaiki) `cargo test` seluruh workspace dan gate lokal hijau: fmt, clippy, coverage (stable dan shipped, pengecualian di `coverage-exclusions.toml`), doc, build, packaging, anggaran, build fuzz, `cargo deny`, `cargo audit`, tautan, design token. `just check` tidak dijalankan utuh karena memuat mutation (dilewati atas perintah owner). Gate `commits` dan `changelog` baru bisa hijau saat squash-merge (butuh `Signed-off-by` dan nomor PR). Lint web tidak berlaku (belum ada `package.json`).
- [x] **10.4b** `just long` (29 target fuzz × 1 jam tanpa temuan, proptest 100 k hijau), `just fuzz-all`, `just h2spec` (147/147). `just mutants-all` dilewati atas perintah owner (2026-12-25): mutation hanya dijalankan bila owner memintanya.
- [x] **10.4c** (2026-12-25, dikerjakan subagent review atas semua modul; temuan di `docs/security/m10-temuan.md`) Review mandiri atas seluruh diff Fase 1 (skill `code-review-guide`).
- [x] **10.4d** (2026-12-25) `/code-review high` atas seluruh diff (2 temuan penting diperbaiki di `c828800`); putaran kedua atas diff perbaikan dikerjakan subagent review, bukan perintah `/code-review medium`.
- [x] **10.4e** (selesai 2026-12-25, tanpa temuan; seccomp/Landlock dan sebagian proxy belum dibaca per baris, masuk 10.6) `/security-review` untuk kode sensitif: auth, kripto, IPC, `rakitra-helper`, `rakitra-proxy`, ACME/DNS-01, mTLS multi-server.
- [x] **10.4f** (2026-12-25) Perbaiki temuan 🔴 dan 🟡, serta 🟢 yang menyangkut keamanan.

### C · Keamanan aktif (10.6)
- [x] **10.6a** (2026-12-25) Audit dependensi dan supply chain: `cargo deny check` dan `cargo audit` bersih. Audit pnpm tidak berlaku: repo belum punya `package.json` maupun dependensi npm (panel web belum dibuat). Lihat [temuan](../security/m10-temuan.md).
- [x] **10.6b** Verifikasi isolasi di VM: batas privilege, capability, seccomp/Landlock, setgid per app, permission file kunci. (2026-12-25, VM Debian 12, `tools/pentest/vm_isolation.sh`; lihat [temuan](../security/m10-temuan.md))
- [x] **10.6c** Pentest proxy dan API: `testssl.sh` ([ADR 0018](../adr/0018-proxy-tls.md#konsekuensi)), Autobahn (WebSocket), request smuggling, slowloris, header/body berlebih, fuzz parser. Hasil di [m10-temuan](../security/m10-temuan.md), dijalankan terhadap build debug lokal.
- [x] **10.6d** (2026-12-25) Pentest API panel: brute force login, bypass TOTP, session fixation, CSRF, IDOR (matriks otorisasi), injeksi, path traversal; tanpa temuan. UI web belum ada. Hasil di [m10-temuan](../security/m10-temuan.md).
- [x] **10.6e** Serangan multi-server: join token palsu/kedaluwarsa, sertifikat mTLS dicabut/palsu, worker jahat, replay, partisi jaringan. (2026-12-25, `tools/lab/multi.sh`, lihat [temuan](../security/m10-temuan.md#multi-server-di-vm-106e-101c))
- [x] **10.6f** Kebocoran secret di log, crash dump, `/proc`, dan backup. (2026-12-25, core dump, `/proc`, journal, database; lihat [temuan](../security/m10-temuan.md))
- [x] **10.6g** Memory safety: `unsafe` nol, Miri/sanitizer bila memungkinkan; hasilnya menjadi dasar klaim keamanan yang jujur. AddressSanitizer (Rust dan C) tanpa error memori; Miri tidak dijalankan ([m10-temuan](../security/m10-temuan.md#addresssanitizer-106g)).
- [x] **10.6h** Laporan keamanan di `docs/security/`: temuan, perbaikan, risiko tersisa. (2026-12-25, [laporan Fase 1](../security/laporan-fase-1.md))

### D · Uji sistem dan penerimaan (10.1, 10.2)
- [ ] **10.1** Matriks test sistem per distro tier 1 (Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.20+) di CI untuk PR ke `main` dan rilis, x86_64 + aarch64 ([gitflow](../dev/gitflow.md#rilis)). Termasuk memin image aarch64 di `rakitra-vm`. Di komputer ini aarch64 hanya lewat emulasi QEMU TCG dan dicatat sebagai emulasi, bukan perangkat keras asli.
- [x] **10.1b** (2026-12-25, lolos di debian-12, debian-13, ubuntu-22.04, ubuntu-24.04, alpine-3.25; `deploy`, `acme`, `panel` dilewati di OpenRC, lihat 10.2b) `just system-all` di lab lokal. Skenario `alpine` menemukan dan memperbaiki tiga cacat installer.
- [x] **10.1c** Skenario multi-server: 1 main + 2 worker di VM terpisah, dengan gangguan jaringan (latensi, packet loss, putus). (2026-12-25, `tools/lab/multi.sh`, lihat [temuan](../security/m10-temuan.md#multi-server-di-vm-106e-101c))
- [x] **10.2** (2026-12-26, [hasil](../benchmark/rakitra-vm.md#uji-penerimaan-102)) Uji penerimaan di VM 1 vCPU / 512 MB: app Node di main dan worker serta static site di main pada Debian dan Ubuntu, static site di main pada Alpine; anggaran RAM semua komponen terpenuhi. Cakupan dipersempit atas keputusan owner (2026-12-26): Node di Alpine dan static site di worker menjadi utang Fase 2.
- [ ] **10.2b** Utang: skenario BIND/Knot sungguhan untuk RFC 2136 ([ADR 0042](../adr/0042-dns-01.md)); porting `deploy`/`acme`/`panel` ke OpenRC (8.5).

### E · Ketahanan dan sumber daya (10.7)
Setiap profil diukur di VM 1 vCPU / 512 MB, tiga kali. Dicatat: CPU, RSS per proses, swap, fd, latensi p50/p95/p99, error rate, waktu pulih.
- [x] **10.7a** (2026-12-26) Idle (berjam-jam): baseline RAM/CPU, kebocoran, wakeup per detik. Jendela yang diukur 1 jam di VM ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [x] **10.7b** (2026-12-26) Request minimal: sekitar 100 rps, 10 koneksi. ([rakitra-vm](../benchmark/rakitra-vm.md))
- [x] **10.7c** (2026-12-26) Request menengah: ribuan rps, ratusan koneksi, campuran static dan proxy ke app. Campuran serentak diukur di soak ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [x] **10.7d** (2026-12-26) Request ekstrem: saturasi sampai titik patah, 10k+ koneksi, body 1 GiB, slowloris. Tanpa OOM-kill dan crash. Profil 1 alamat hanya satu putaran ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [ ] **10.7e** Soak 12 jam pada beban menengah: kebocoran dan fragmentasi. Sebagian: 90 menit, tanpa tanda kebocoran ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [x] **10.7f** (2026-12-26) Chaos: `kill -9` tiap komponen, disk penuh, RAM habis, restart saat deploy, reboot. ([rakitra-vm](../benchmark/rakitra-vm.md))
- [x] **10.7g** (2026-12-26) Beban deploy: build berulang, rollback saat beban berjalan, zero-downtime diukur dengan 0 request gagal. Build Go kecil; Node belum ([rakitra-vm](../benchmark/rakitra-vm.md)).

### F · Benchmark pembanding (10.8)
- [x] **10.8a** (2026-12-26, Dokploy dan Coolify; Coolify tidak bisa dipakai di 512 MiB, jadi ketiganya juga diukur di VM 2 vCPU / 2 GiB; [perbandingan](../benchmark/perbandingan.md)) Pasang pesaing (Dokploy dan Coolify; daftar final ditentukan owner) di VM berspesifikasi sama, ulangi 10.7a–d persis sama.
- [x] **10.8b** (2026-12-26, [cara mengulang](../benchmark/perbandingan.md#cara-mengulang)) Metodologi yang bisa direproduksi: skrip, versi, kernel, perintah. Batasan lab (satu mesin berbagi CPU antara VM dan alat beban) dicatat apa adanya.
- [x] **10.8c** (2026-12-26, [perbandingan](../benchmark/perbandingan.md)) Hasil mentah dan ringkasan di `docs/benchmark/`, dengan tabel perbandingan.

### G · Dokumentasi dan rilis
- [x] **10.3** Dokumentasi pengguna di `docs/panduan/`: [instalasi](../panduan/instalasi.md), [deploy pertama](../panduan/deploy-pertama.md), [troubleshooting](../panduan/troubleshooting.md). Perintah dicocokkan dengan bantuan CLI; alur penuh di server baru dibuktikan di 10.2.
- [ ] **10.5** Rilis `v0.2.0` sesuai [gitflow](../dev/gitflow.md#rilis) (butuh persetujuan owner untuk `release/*` dan tag).

## Keputusan owner

Semua rekomendasi di bawah disetujui owner pada 2026-12-10. Keputusan yang mengubah arsitektur tetap dicatat sebagai ADR di langkah yang memakainya.

| # | Topik | Keputusan |
|---|---|---|
| K1 | Lingkungan test sistem (systemd, OpenRC, nftables, root) | VM QEMU dari cloud image resmi. Container tidak cukup karena berbagi kernel dan init dengan host |
| K2 | Uji penerimaan 512 MB | VM QEMU 1 vCPU / 512 MB untuk gate rutin, ditambah satu VPS sungguhan milik owner sebelum rilis |
| K3 | Hosting `get.rakitra.app` sebelum situs Fase 5 ada | `install.sh` + signature diterbitkan di GitHub Releases; `get.rakitra.app` cukup redirect ke sana |
| K4 | Akun sandbox provider DNS untuk test kontrak | Test utama pakai rekaman HTTP + RFC 2136/acme-dns lokal. Akun sandbox (token disimpan sebagai secret GitHub, tidak di repo) hanya untuk provider yang owner punya |
| K5 | Dependensi baru fase 1 | Diajukan per langkah 📦 lewat ADR/PR, bukan sekaligus. Perkiraan: `rustls`, `tokio-rustls`, `instant-acme`, `rcgen`, `argon2`, `totp-rs`, `chacha20poly1305`, `secrecy`, `zeroize`, `rust-embed`, `landlock`, `seccompiler`, dan `zbus` atau tidak sama sekali |
| K6 | Git di server | Binary `git` milik OS dijalankan tanpa shell, dengan argumen tetap dan timeout. Bukan `gix`, yang menambah banyak dependensi dan ukuran binary |
| K7 | Rilis antara | `v0.2.0-alpha.N` setelah M6 (installer: single-server Debian/Ubuntu sudah bisa dipasang dan dipakai), supaya bisa dicoba di VPS lebih awal |
