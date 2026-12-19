# 04 · Keamanan

Keamanan adalah prioritas nomor satu. Kalau ada konflik antara keamanan dan kenyamanan, default-nya aman, lalu kenyamanan disediakan sebagai opsi yang diaktifkan secara sadar.

## Model ancaman

| Penyerang | Contoh | Pertahanan utama |
|---|---|---|
| Internet anonim | Bot scan, brute force login, exploit proxy | Firewall default-deny, panel private, rate limit, scanner guard, proxy Rust + rustls |
| App pengguna yang dibobol | RCE di app Node pengguna | User per app, sandbox systemd/`rakitra-run`, tidak bisa baca secret app lain |
| Akun panel yang dicuri | Password bocor | MFA/passkey, sesi bisa di-revoke, audit log, re-auth untuk aksi sensitif |
| `rakitrad` dibobol | Bug di API | `rakitrad` unprivileged; helper hanya menerima operasi dari allowlist |
| Worker dibobol | Server worker diambil alih | Worker hanya punya secret miliknya; sertifikatnya bisa dicabut |
| Supply chain | Dependensi berbahaya, installer dipalsukan | Rilis bertanda tangan, `cargo deny`, cooldown dependensi |

## Profil hardening server

Dipilih saat `rakitra setup`.

| Profil | Isi |
|---|---|
| **strict** (rekomendasi) | Firewall: Rakitra mengelola tabel nftables sendiri (`inet rakitra`). Jika ada ufw/firewalld, wizard menawarkan untuk menonaktifkannya agar aturan tidak bentrok. Default-deny inbound; buka hanya TCP 80, 443 (+ UDP 443 untuk WireGuard bila diaktifkan). SSH ditutup dari publik dan hanya bisa diakses via WireGuard. Panel mode **private**. Update keamanan otomatis. |
| **standard** | Seperti strict, tetapi SSH tetap terbuka (key-only, password login dimatikan, root login dimatikan). Panel mode **public** dengan MFA wajib untuk admin. |
| **custom** | Pengguna memilih sendiri setiap item. |

Item hardening lain: sysctl jaringan (syncookies, rp_filter, dll.), swap file otomatis di server ≤1 GB, sinkronisasi waktu, update keamanan otomatis (`unattended-upgrades`, `dnf-automatic`, atau cron `apk upgrade` sesuai distro).

> **Catatan port:** WireGuard butuh UDP. Agar tetap "hanya 80 & 443", WireGuard dijalankan di **UDP 443**. Konsekuensinya HTTP/3 (QUIC, juga UDP 443) tidak bisa aktif bersamaan. Untuk MVP ini wajar karena HTTP/3 bukan prioritas.

## Autentikasi Web UI / API

- **Username + password**: Argon2id, cek panjang minimal, dan opsional cek terhadap daftar password bocor (k-anonymity, bisa dimatikan agar offline).
  - Password dinormalisasi ke NFKC sebelum diperiksa dan di-hash. Password baru minimal 12 karakter, dihitung dalam bentuk NFC dan sekali lagi dalam NFKC. Dengan begitu karakter kompatibilitas yang memekar (U+FDFA menjadi 18 karakter dalam NFKC) maupun yang menyatu (katakana *halfwidth* ｶﾞ menjadi satu ガ) tidak bisa menipu hitungan. Setelah dinormalisasi ke NFKC, password maksimal 1024 byte. Tidak ada aturan komposisi (NIST SP 800-63B). Input mentah lebih dari 4096 byte ditolak sebelum dinormalisasi. Seperti PRECIS (RFC 8265), password tidak boleh memuat karakter kontrol (`Cc`, termasuk baris baru yang ikut tertempel) atau karakter yang belum ter-assign atau *private use*. Karakter format yang tak terlihat (misalnya U+200B) belum ditolak, karena `rakitra-auth` tidak punya tabelnya. Karakter jenis terakhir ditolak karena versi Unicode berikutnya bisa mengubah hasil normalisasinya dan membuat hash yang tersimpan tidak cocok lagi. Lebih dari 30 tanda kombinasi berturut-turut (dihitung dalam bentuk terurai, seperti UAX #15) juga ditolak.
  - Karena disimpan dan diperiksa dalam bentuk NFKC, password beraksen yang diketik di sistem yang menyusun aksen secara berbeda tetap cocok.
  - Pustaka normalisasi menyimpan beberapa karakter di buffer internalnya yang tidak dihapus, jadi penghapusan password dari memori di sini bersifat *best effort*, seperti key di [ADR 0008](adr/0008-secret-encryption.md#amandemen-2026-12-11).
  - Argon2id dengan m = 12 MiB, t = 3, p = 1, supaya muat di anggaran RAM `rakitrad`. `rakitra-auth` sendiri menjamin hanya satu hash berjalan pada satu waktu, dan paling banyak 8 pemanggilan sekaligus (yang berjalan dan yang menunggu). Selebihnya langsung ditolak sebagai sibuk, jadi antreannya tidak pernah tak terbatas. Banjir login bisa memenuhi batas ini, jadi batas login (`rakitrad::throttle`, di bawah) dipasang di depannya. Memori kerja 12 MiB-nya dihapus setelah setiap hash, dan pemanggil menjalankannya di luar runtime async.
  - Hash disimpan 49 byte: versi, salt acak 16 byte, dan tag 32 byte. Versi menentukan parameternya, jadi hash yang diubah di luar Rakitra tidak bisa memaksa verifikasi memakai memori atau waktu lebih.
  - Tag dibandingkan dalam waktu konstan. `rakitra-auth` menyediakan hash dummy untuk akun yang tidak ada; alur login di 2.1b memverifikasi terhadapnya supaya waktunya sama.
- **Login** (`rakitrad::login::sign_in`, langkah 2.1d):
  - Setiap kegagalan dijawab sama (`Failed`): user tidak ada, username tidak valid, password salah, kode salah, atau kode yang dipakai ulang. Biayanya juga hampir sama: setiap login membaca user beserta hash password-nya dalam satu query, apa pun username-nya, lalu menjalankan satu Argon2id penuh, terhadap hash dummy kalau username itu bukan akun, barisnya rusak, atau hash-nya tidak terbaca. Selisih yang tersisa hanya satu pencarian index di database, jauh lebih kecil dari Argon2id. Username yang diketik dikecilkan hurufnya dulu, karena username selalu huruf kecil. `source` (misalnya alamat IP) divalidasi paling awal, jadi nilai yang tidak valid gagal sama untuk password benar maupun salah.
  - Hanya password yang benar yang mendapat jawaban lain: akun ber-TOTP butuh faktor kedua (`SecondFactorNeeded`), berupa kode TOTP atau recovery code.
  - Kalau secret TOTP tidak bisa dibuka atau barisnya rusak, hanya recovery code yang bisa dipakai.
  - Login dengan password saja diperiksa ulang di transaksi pencatatannya. Kalau TOTP dinyalakan selagi login itu menunggu Argon2id, login tersebut gagal.
  - Password juga diperiksa ulang di transaksi itu: hash yang tersimpan harus masih sama dengan hash yang dicocokkan. Kalau password diganti selagi login atau autentikasi ulang menunggu Argon2id, login itu gagal, juga dengan kode TOTP atau recovery code yang benar, dan kodenya tidak terpakai.
  - Paling banyak 4 login boleh berjalan atau menunggu Argon2id sekaligus. Selebihnya langsung dijawab sibuk (`Busy`) sebelum memakai thread blocking yang juga dibutuhkan database. Slot baru lepas setelah Argon2id-nya selesai, jadi klien yang memutus koneksi di tengah login tidak bisa menambah antrean. Batas ini berlaku untuk semua klien sekaligus. Batas login di bawah menjaga agar satu klien tidak bisa terus memenuhinya.
  - Langkah TOTP atau recovery code dipakai dalam transaksi yang sama dengan pencatatan login, jadi kode tidak pernah habis untuk login yang akhirnya gagal.
  - Login yang berhasil dicatat di audit (`user.sign_in`). Login yang gagal hanya dicatat di log, tanpa username, karena field itu bisa berisi password yang salah ketik.
  - Login yang berhasil membuka sesi dalam transaksi yang sama dengan pencatatannya. Sesi baru langsung dalam mode sudo selama 10 menit, karena login itu sendiri adalah autentikasi ulang.
- **MFA**: TOTP + recovery codes. Bisa diwajibkan per role.
  - TOTP mengikuti RFC 6238: HMAC-SHA1, 6 digit, langkah 30 detik, secret acak 160 bit. Secret-nya disimpan tersegel oleh `rakitra-crypto` dengan key tersendiri dan terikat ke user ([ADR 0008, amandemen 2.1b](adr/0008-secret-encryption.md#amandemen-21b)). Kode dan recovery code boleh diketik dengan spasi atau whitespace lain (`123 456`, baris baru di akhir tempelan). Kode diterima untuk satu langkah sebelum dan sesudah sekarang, dan langkah yang sudah dipakai tidak diterima lagi, sehingga kode yang terlihat orang lain tidak bisa diputar ulang.
  - Sekali pakai berarti langkah TOTP terakhir disimpan dengan *compare-and-set*, dan hash recovery code dihapus dengan `DELETE` yang harus mengenai tepat satu baris, pada langkah yang sama dengan penerimaannya. Request yang kalah dalam perlombaan itu dianggap gagal login, jadi dua request dengan kode yang sama tidak bisa sama-sama masuk (diterapkan di 2.1b).
  - 10 recovery code berentropi 80 bit, ditampilkan sekali sebagai `XXXX-XXXX-XXXX-XXXX` (base32 Crockford) dan disimpan sebagai hash SHA-256. Setiap code hanya bisa dipakai sekali.
  - Password, kode, dan secret dibandingkan dalam waktu konstan. Tipe yang memuatnya tidak punya `==` dan dihapus dari memori setelah dipakai.
- **Passkey/WebAuthn** (`webauthn-rs`): bisa jadi faktor utama (passwordless) atau faktor kedua.
- **SSO**: OIDC generik (Google, Microsoft, Keycloak, Authentik, Zitadel…) + GitHub OAuth. Mapping grup ke role.
- **Sesi**: disimpan server-side di SQLite; cookie `__Host-` + `Secure` + `HttpOnly` + `SameSite=Strict`; token CSRF; idle & absolute timeout; daftar sesi aktif yang bisa di-revoke.
  - Token sesi berisi 256 bit acak, diberikan ke client sekali dalam bentuk `rks1_` diikuti 64 digit hex: lewat cookie untuk browser, atau sebagai bearer token untuk CLI. Server hanya menyimpan SHA-256 token itu dengan label tersendiri, jadi isi database tidak bisa dipakai sebagai sesi.
  - Sesi berakhir setelah 30 menit tidak dipakai atau 12 jam setelah login, mana yang lebih dulu. Satu user paling banyak punya 16 sesi; login berikutnya menghapus sesi yang paling lama tidak dipakai. Mengganti password, TOTP, atau recovery code mencabut semua sesi lain milik user itu.
  - Request membawa sesi dengan salah satu cara saja (`rakitrad::session`, [ADR 0009](adr/0009-api-authentication.md)):
    - `Authorization: Bearer rks1_…` untuk CLI. Browser tidak pernah mengirimnya sendiri, jadi tidak butuh token CSRF.
    - Cookie `__Host-rakitra-session` (`Path=/; Secure; HttpOnly; SameSite=Strict`, `Max-Age` sampai batas absolut sesi) untuk browser. Request selain `GET`, `HEAD`, dan `OPTIONS` dengan cookie wajib membawa header `X-CSRF-Token` yang cocok, tepat satu kali.
    - Request yang membawa keduanya, cookie sesi dua kali, atau dua header `Authorization: Bearer` ditolak. Tidak ada aturan prioritas yang bisa disalahgunakan. Header `Authorization` dengan skema lain (misalnya `Basic` dari proxy) diabaikan dan tidak pernah dibaca sebagai sesi.
    - Token CSRF diperiksa sebelum sesi dicari, sehingga request yang ditolak tidak memperpanjang umur idle sesi.
    - Stream log (`GET /v1/apps/{id}/logs/stream`) membaca ulang sesinya sebelum setiap putaran tanpa mencatat pemakaian. Stream yang terbuka tidak memperpanjang umur idle sesi, dan berakhir begitu sesinya idle, dicabut, atau sign-out ([ADR 0015](adr/0015-env-file-and-app-logs.md#api-log)).
  - Autentikasi ulang (`rakitrad::login::reauth`) memeriksa password dan faktor kedua persis seperti login, lalu membuka jendela sudo 10 menit (`user.reauth`). Token sesi ikut diganti, sehingga token yang mungkin sudah bocor sebelumnya tidak ikut mendapat hak sudo. Client langsung memakai token dan token CSRF baru. Request lain yang masih berjalan dengan token lama dijawab `401`.
  - Sesi yang berakhir lebih dari 24 jam lalu dihapus saat `rakitrad` start dan setiap 24 jam, bersama retensi audit. Tenggang 24 jam itu menjaga agar purge saat start tidak menghapus sesi yang masih berlaku kalau jam server sempat maju. Selama jam itu belum benar, sesi tersebut tetap terlihat berakhir bagi request dan login. Sebelum dihapus pun, sesi yang sudah berakhir tidak pernah diterima.
  - Token CSRF (`rkc1_` + 64 digit hex) diturunkan dari token sesi dengan label lain. Web UI bisa memintanya lagi dengan cookie-nya. Token CSRF tidak membuka token sesi, dan tidak bisa dibuat tanpa token sesi. Token ini dibandingkan dalam waktu konstan.
  - Endpoint sesi (langkah 2.5a, [OpenAPI](api/openapi.json)):
    - `POST /v1/session` (login) memilih transport. Dengan `bearer`, token ada di body jawaban, untuk CLI. Dengan `cookie`, token hanya dikirim lewat `Set-Cookie`, yang tidak bisa dibaca script halaman, dan body hanya membawa token CSRF.
    - Login tidak butuh sesi, jadi CSRF tidak bisa menjaganya. Penjaganya adalah body yang wajib `application/json`: browser hanya mengirimnya lintas situs setelah preflight CORS, dan `rakitrad` tidak pernah mengizinkan preflight itu. Dengan begitu halaman lain tidak bisa me-login-kan browser korban ke akun penyerang.
    - `GET /v1/session` menampilkan sesi request itu, beserta token CSRF bila sesinya dari cookie, supaya halaman yang dimuat ulang bisa memintanya lagi. Hanya halaman dari origin yang sama yang bisa membaca jawabannya.
    - `DELETE /v1/session` (logout) mengakhiri sesi itu, dan untuk cookie juga mengirim `Set-Cookie` yang menghapusnya. Cookie sesi yang tidak lagi memuat sesi yang berlaku (sesinya berakhir, atau isinya bukan token) juga dihapus, dengan jawaban tetap `401`, supaya browser berhenti mengirimnya. Cookie berisi token yang sesinya masih berlaku hanya dihapus bersama token CSRF yang benar. Request tanpa cookie sesi tidak pernah mendapat `Set-Cookie`.
    - `POST /v1/session/reauth` memeriksa sesi dan token CSRF sebelum membaca body. Transport-nya mengikuti sesi: cookie baru, atau token baru di body.
    - Setiap user yang login boleh membaca, mengautentikasi ulang, dan mengakhiri sesinya sendiri, apa pun role-nya. Root tanpa sesi mendapat `401`, karena tidak punya sesi.
    - Body request berisi password dibaca ke buffer hyper dan axum yang tidak dihapus dari memori, begitu juga body jawaban yang membawa token. Di dalam `rakitrad`, password langsung dipindah ke `SecretString` dan jawaban ditulis langsung dari `SecretString` token tanpa salinan lain. Penghapusan dari memori tetap bersifat *best effort*, sama seperti di normalisasi password di atas.
  - Endpoint akun sendiri (langkah 2.5b, [OpenAPI](api/openapi.json)). Semuanya bekerja pada user sesi request itu, sehingga root tanpa sesi mendapat `401`. Jalur darurat root untuk user lain datang di 2.5c.
    - `GET /v1/account/sessions` menampilkan sesi user yang masih berlaku beserta id sesi yang sedang dipakai. `DELETE /v1/account/sessions/{id}` mencabut satu sesi user itu sendiri (`session.revoke`). Id dibaca dari path setelah pemanggil dikenali. Id yang tidak terbaca (termasuk yang ditulis dengan *percent escape*), sesi user lain, dan sesi yang sudah berakhir (idle atau melewati batas absolut, meski belum dihapus) sama-sama dijawab `404`, sehingga keberadaan sesi orang lain tidak bisa diketahui lewat jawabannya. Mencabut sesi cookie yang sedang dipakai sekaligus menghapus cookie-nya. Dua endpoint ini cukup dengan sesi, tanpa mode sudo.
    - Mengganti kredensial butuh mode sudo (login atau autentikasi ulang dalam 10 menit terakhir), dan sesi serta mode sudo diperiksa sebelum body dibaca. Tidak ada field password lama: autentikasi ulang sudah memeriksanya, beserta faktor kedua. Setiap perubahan kredensial mencabut semua sesi lain user itu dalam transaksi yang sama, sedangkan sesi yang dipakai tetap berlaku. Transaksi itu juga memeriksa ulang, dengan jam yang dibaca di dalam transaksi, bahwa sesi yang dipakai masih ada dan masih dalam mode sudo. Request yang menunggu body, antrean Argon2id, atau antrean penulisan database sampai mode sudo habis, atau yang sesinya dicabut perubahan lain selama itu, dijawab `403 reauth_required` tanpa mengubah apa pun. Dengan begitu sesi curian yang sudah dicabut tidak bisa menimpa password baru pemiliknya.
    - `PUT /v1/account/password` memasang password baru dengan aturan password baru di atas. Password yang melanggarnya dijawab `422` dengan kode yang menyebut aturannya. Hash Argon2id memakai antrean yang sama dengan login, jadi antrean penuh dijawab `429` dengan `Retry-After: 1`.
    - TOTP didaftarkan dalam dua langkah, dan secret-nya selalu dibuat server. `POST /v1/account/totp` membuat secret baru dan menampilkan URI `otpauth://` satu kali. Secret itu hanya disimpan di memori `rakitrad` untuk sesi tersebut, dan hilang saat `rakitrad` restart. Masa tunggunya 10 menit, atau sampai mode sudo sesi itu habis bila lebih cepat, karena konfirmasi juga butuh mode sudo dan autentikasi ulang memberi sesi id baru. Setiap user hanya punya satu secret yang menunggu: memulai lagi dari sesi mana pun menggantikan yang lama. Paling banyak 64 user menunggu sekaligus. Kalau penuh, pendaftaran baru dijawab `429` sampai ada yang berakhir, dan pendaftaran user lain tidak pernah digusur. `PUT /v1/account/totp` dengan kode dari aplikasi authenticator menyimpan secret itu terenkripsi (`user.totp.set`). Langkah kode itu dicatat sebagai sudah terpakai, sehingga kode yang sama tidak bisa dipakai untuk login. Kode yang salah dijawab `422 code_rejected`, dan secret-nya tetap menunggu sampai berakhir. Tanpa pendaftaran yang menunggu, jawabannya `409 conflict`. Secret yang dikirim client tidak pernah diterima, sehingga secret TOTP selalu berasal dari CSPRNG server.
    - Saat TOTP dikonfirmasi, 10 recovery code baru dibuat dan ditampilkan satu kali. Secret dan kode itu disimpan dalam satu transaksi, jadi keduanya tersimpan atau tidak sama sekali. Kode lama berhenti berlaku. `POST /v1/account/recovery-codes` membuat 10 kode baru dengan cara yang sama, hanya untuk user yang TOTP-nya aktif, diperiksa di transaksi yang sama. Tanpa TOTP, login tidak pernah meminta recovery code, jadi jawabannya `409`. `DELETE /v1/account/totp` mematikan TOTP (`user.totp.remove`), dan dijawab `409` bila TOTP memang belum aktif.
  - Endpoint user (langkah 2.5c, [OpenAPI](api/openapi.json)). Pemanggil dan izinnya diperiksa sebelum id di path atau body dibaca, sehingga pemanggil yang tidak boleh tidak mendapat petunjuk apa pun dari jawabannya.
    - `GET /v1/users` menampilkan semua user. `POST /v1/users` membuat user baru, yang selalu owner sampai RBAC datang. Username mengikuti aturan nama (1–32 huruf kecil, angka, dan tanda hubung tunggal, diawali huruf), dan `root` serta `rakitrad` tidak boleh dipakai karena ditulis Rakitra sebagai actor audit. Username yang sudah dipakai dijawab `409 username_taken`.
    - Root tanpa sesi memakai endpoint yang sama untuk jalur darurat di bawah. `POST /v1/users` dari root hanya membuat owner pertama, dan dijawab `409 conflict` setelah ada user.
    - `DELETE /v1/users/{id}` menghapus user beserta kredensial dan sesinya. Owner terakhir tidak bisa dihapus (`409 last_owner`), karena tanpa owner tidak ada yang bisa login lagi.
    - `PUT /v1/users/{id}/password` dan `DELETE /v1/users/{id}/second-factor` (reset TOTP dan recovery code) mencabut semua sesi user itu dalam transaksi yang sama. `DELETE /v1/users/{id}/sessions` mencabut semua sesinya. Kalau perubahan itu mengakhiri sesi cookie pemanggil sendiri, cookie-nya ikut dihapus.
    - Selain daftar user, semua operasi ini butuh mode sudo bagi user yang login. Root tanpa sesi tidak memakai mode sudo.
  - Endpoint project, environment, app, dan server (langkah 2.5d, [OpenAPI](api/openapi.json)) hanya untuk user yang login. Root tanpa sesi dijawab `401`, karena operasi ini bukan jalur darurat. Seperti endpoint user, izin diperiksa sebelum id atau body dibaca.
    - `GET` dan `POST /v1/projects`, `GET` dan `DELETE /v1/projects/{id}`, `GET` dan `POST /v1/projects/{id}/environments`, `GET` dan `DELETE /v1/environments/{id}`, `GET` dan `POST /v1/environments/{id}/apps`, `GET /v1/apps` (semua app beserta project dan environment-nya, `?name=` untuk satu app), `GET` dan `DELETE /v1/apps/{id}`, serta `GET /v1/servers`.
    - Nama dan batas di-parse sekali menjadi tipe `rakitra-core` ([aturan nama dan nilai](06-interfaces.md#aturan-nama-dan-nilai)). Nama yang melanggar aturan dijawab `422 name_invalid`, batas memori `memory_invalid`, dan batas CPU `cpu_invalid`. Nama yang sudah dipakai dijawab `409 name_taken`.
    - Menghapus sesuatu yang masih punya isi (project dengan environment, environment dengan app, app dengan domain atau env var) dijawab `409 in_use`. Tidak ada yang terhapus berantai.
    - Menghapus project butuh mode sudo, dan mode sudo itu diperiksa lagi saat penghapusan ditulis. Membuat dan menghapus environment atau app cukup dengan sesi biasa (operasi `Change`).
    - App berjalan di server main kecuali `server_id` menyebut server lain. Server yang tidak ada, termasuk id yang tidak terbaca, dijawab `404 not_found`.
  - `GET /v1/audit` (langkah 2.5f) menampilkan log audit, dari yang terlama, per halaman. Parameter `after` berisi `seq` event terakhir yang sudah dibaca (0 untuk awal), dan `limit` berisi 1–1000 (default 100). Siapa pun yang login boleh membacanya (`Read`). Query yang memuat parameter lain, `&` ganda atau di ujung, angka di luar rentang, tanda, spasi, atau escape dijawab `400 bad_request`.
  - Deployment (langkah 3.3, [ADR 0011](adr/0011-deployments-and-releases.md)): `GET /v1/apps/{id}/deployments` (terbaru dulu, per halaman dengan `before` dan `limit` 1–100, default 20), `GET /v1/deployments/{id}`, dan `GET /v1/apps/{id}/releases` boleh dibaca siapa pun yang login (`Read`). `POST /v1/apps/{id}/deployments` dengan `{"kind": "rollback", "release_id": …}` adalah perubahan biasa (`Change`, butuh token CSRF untuk cookie, tanpa mode sudo), menjawab `202`, dan dikerjakan di latar belakang. Rilis yang tidak disimpan app itu dijawab `404 release_not_found`, rilis yang belum pernah live `409 conflict`, dan antrean yang sudah berisi 10 `409 deploy_queue_full`. Sejak langkah 3.5, endpoint yang sama menerima arsip `.tar.gz` sebagai body `application/gzip` ([amandemen 3.5a](adr/0011-deployments-and-releases.md#amandemen-35a)). Body baru dibaca setelah otorisasi dan slot upload (paling banyak 2 bersamaan) didapat, paling besar 512 MiB, dan diekstrak tanpa path absolut, `..`, hard link, atau symlink yang keluar dari sumber, paling besar 2 GiB dan 200 000 entri. Arsip yang tidak aman dijawab `400 archive_invalid`, yang terlalu besar `413`.
  - Siapa yang boleh memanggil setiap operasi tercatat di [matriks otorisasi](api/authorization.md), dan diuji per endpoint di setiap PR.
  - Endpoint domain dan env var (langkah 2.5e, [OpenAPI](api/openapi.json)) juga hanya untuk user yang login.
    - `GET` dan `POST /v1/apps/{id}/domains`, serta `GET` dan `DELETE /v1/domains/{id}`. Domain berupa hostname atau wildcard (`*.example.com`), dan huruf besar dibaca sebagai huruf kecil. Domain yang sudah dipakai sebuah app, termasuk app itu sendiri, dijawab `409 domain_taken`, dan yang bukan hostname dijawab `422 domain_invalid`. Satu server menampung paling banyak 2.000 domain, supaya route table selalu muat dalam satu frame `proxy.sock` ([ADR 0017](adr/0017-proxy-config.md#amandemen-51d-1)); domain berikutnya dijawab `409 domain_limit_reached`.
    - `GET /v1/apps/{id}/env` menampilkan nama env var saja, tanpa nilai. `PUT /v1/apps/{id}/env/{name}` membuat atau mengganti nilainya, dan `DELETE` menghapusnya. Nama yang melanggar aturan dijawab `422 env_name_invalid` saat di-set, dan `404` saat dibaca atau dihapus. Nilai dengan NUL atau lebih dari 65536 byte dijawab `422 env_value_invalid`. Body request dibatasi 64 KiB, jadi lewat API nilai yang bisa dikirim sedikit lebih kecil dari itu, dikurangi JSON pembungkus dan escape-nya. Body yang lebih besar dijawab `413`. App yang sudah punya 256 env var dijawab `409 too_many_env_vars` untuk nama baru. Semua env var sebuah app, dihitung `panjang nama + panjang nilai + 2` byte per var seperti environment proses, paling besar 1 MiB; perubahan yang membuat totalnya melewati itu dijawab `409 env_too_large`.
    - `GET /v1/apps/{id}/env/{name}` menampilkan nilainya. Operasi ini butuh mode sudo (`ViewSecret`) dan dicatat di log audit sebagai `env.reveal`. Satu transaksi memeriksa lagi mode sudo pemanggil, lalu membaca nilai, membukanya, dan menulis audit. Jadi nilai tidak dibuka untuk pemanggil yang mode sudonya sudah habis, nilai yang gagal dibuka tidak tercatat sebagai terlihat, audit selalu menyebut nilai yang benar-benar ditampilkan, dan tidak ada nilai yang keluar tanpa jejak. `HEAD` ke path itu dijawab `405` dengan `Allow: GET, PUT, DELETE` (setelah pemeriksaan sesi), supaya pengecekan link tidak tercatat sebagai melihat secret. Di dalam `rakitrad` nilai tetap berupa `SecretString` sampai diserialisasi, tetapi buffer jawaban hyper tidak dihapus dari memori. Seperti token sesi, penghapusan itu bersifat *best effort*.
- **Brute-force protection** (`rakitrad::throttle`): login dan autentikasi ulang melewati tiga batas sebelum password di-hash. Request yang tertahan dijawab `Throttled` dengan waktu tunggu, tidak dihitung, dan tidak memakai jatah global. Di API, jawabannya `429 too_many_requests` dengan `Retry-After` dalam detik (dibulatkan ke atas). Antrean Argon2id yang sibuk juga dijawab `429`, dengan `Retry-After: 1`.
  - Per username (yang diketik, huruf kecil; nama yang bukan akun pun dicatat, jadi jawabannya tidak membedakan): sejak percobaan salah ke-5, setiap percobaan menunggu 1 detik, berlipat dua sampai paling lama 15 menit. Login yang berhasil menghapus hitungan ini.
  - Per asal (alamat IPv4, blok /64 IPv6, atau `socket:uid=<uid>`; alamat dengan port dihitung sebagai alamatnya): sejak percobaan ke-10 yang tidak berhasil login, berlipat dua sampai paling lama 1 jam. Faktor kedua yang masih diminta dan antrean sibuk ikut dihitung di sini, supaya satu asal tidak bisa terus memakai jatah global dengan cara itu. Login yang berhasil tidak dihitung, tetapi juga tidak menghapus hitungan, supaya satu password yang diketahui tidak membuka tebakan ke akun lain.
  - Global: token bucket berisi 10 percobaan, bertambah satu setiap 500 ms, supaya banjir dari banyak alamat tidak menghabiskan antrean Argon2id.
  - Percobaan dihitung ke username dan asalnya saat diizinkan masuk, di bawah satu lock, sehingga percobaan yang dikirim bersamaan saling melihat dan penundaan tidak bisa dilewati dengan request paralel. Setiap percobaan mendapat tiket yang menyelesaikannya. Untuk username, tiket itu menghitungnya sebagai salah, menghapus hitungan (login berhasil; percobaan lain yang masih berjalan tetap dihitung), atau tidak menghitungnya. Yang terakhir berlaku untuk faktor kedua yang masih diminta, antrean sibuk, kerusakan internal, password benar yang ditolak karena state berubah (sesi berakhir, kode dipakai request kembar), dan klien yang memutus koneksi di tengah jalan. Tiket hanya menyelesaikan entri tempat ia dihitung, jadi entri yang sudah dihapus, dilupakan, atau tergusur tidak tersentuh.
  - Hitungan dilupakan 15 menit setelah percobaan salah terakhir, setelah penundaannya habis dan tidak ada percobaan yang masih berjalan. Tabelnya dibatasi 1.024 username dan 4.096 asal. Kalau penuh, entri yang sudah boleh dilupakan dibuang lebih dulu, lalu entri dengan percobaan paling sedikit. Jam yang mundur tidak pernah menahan lebih lama dari penundaan yang sudah didapat, dan jam yang sempat maju lalu kembali tidak membuat hitungan lama awet.
  - Konsekuensinya, orang yang menebak password sebuah akun juga menunda pemilik akun itu, paling lama 15 menit setiap kali. Jalur darurat root di server tidak memakai login, jadi tidak terkena batas ini. Sebaliknya, asal yang login-nya selalu berhasil tidak pernah ditunda, sehingga klien yang tahu sebuah password masih bisa memakai jatah global. Setiap login-nya tercatat di audit dan membuka sesi.
  - Respons login gagal sama persis (isi & waktu) untuk user yang ada maupun tidak.
- **API token**: scoped (per project, read/write), ada masa berlaku, disimpan sebagai hash.
- **Re-auth** (sudo mode) untuk aksi sensitif: ubah mode panel, lihat secret, hapus project, kelola user, kelola server.

## Otorisasi

RBAC: `owner`, `admin`, `developer`, `viewer`, dengan scope per project/environment. MVP baru punya `owner`, yang boleh semua operasi; RBAC penuh datang di fase 2 lewat titik pemeriksaan yang sama.

Pengecekan otorisasi terjadi di lapisan service (`rakitrad::access`), bukan hanya di handler HTTP, sehingga CLI lokal via socket pun melewati aturan yang sama ([ADR 0009](adr/0009-api-authentication.md)). Modulnya ada sejak 2.4, dan endpoint yang memakainya datang bertahap sejak 2.5a.
- Setiap operasi service menerima izin (`Authorized<O>`) untuk operasi itu sendiri, yang hanya diberikan `Caller::authorize`. Izin diberi tipe per operasi, jadi izin membaca tidak bisa dipakai untuk menghapus, dan `Actor` audit-nya diambil dari izin itu.
- Batasnya: `Actor::new` tetap publik di `rakitra-db` (dipakai login dan actor sistem), jadi kode yang membuat `Actor` sendiri tidak tertahan oleh tipe. Service wajib mengambil actor dari izin. Review memeriksanya, dan matriks otorisasi di 2.5 mengujinya per endpoint.
- Pemanggil adalah user dari sesi yang dibawa request, atau root di socket tanpa sesi. Root yang membawa sesi bertindak sebagai user sesi itu. Uid lain tanpa sesi yang berlaku ditolak.
- Root tanpa sesi hanya boleh memakai jalur darurat: membuat owner pertama (hanya selama belum ada user, dicek dalam transaksi yang sama), melihat daftar user, reset password, reset TOTP dan recovery code, mencabut semua sesi seorang user, dan mengubah mode panel. Setiap operasi lain dijawab "login dulu". Reset password dan reset faktor kedua juga mencabut semua sesi user itu dalam transaksi yang sama. Semuanya tercatat di audit dengan actor `root` dan source `socket:uid=0`. Jalur ini tidak pernah terbuka lewat proxy, karena uid hanya ada di socket.
- Operasi sensitif butuh mode sudo (login atau autentikasi ulang dalam 10 menit terakhir): hapus project, lihat secret, kelola server, kelola user, ganti kredensial sendiri, reset password atau faktor kedua user lain, cabut sesi user, dan ubah mode panel. Tanpa mode sudo, jawabannya "autentikasi ulang dulu". Izin untuk operasi ini bertindak lewat sesi pemanggil (`Actor::in_sudo`): setiap perubahan yang ditulisnya diperiksa lagi di dalam transaksi, dengan jam yang dibaca di sana. Request yang menunggu sampai mode sudo habis, atau yang sesinya dicabut selama itu, dijawab `403 reauth_required` tanpa mengubah apa pun.
- Role yang tidak dikenal build ini tidak boleh melakukan apa pun. Semua aksi yang mengubah state dicatat di **audit log** (siapa, apa, kapan, dari mana: IP/VPN/SSH/socket lokal). Database menolak perubahan dan penimpaan entri audit. Database juga menolak penghapusan entri yang berumur kurang dari 90 hari atau yang bukan entri tertua, sehingga riwayat hanya bisa dipotong dari awal. Penghapusan dilakukan oleh retensi `rakitrad`, yang mencatat setiap penghapusannya sebagai entri `audit.purge` ([ADR 0007](adr/0007-audit-retention.md), [08-data](08-data.md#retensi-audit_log-migrasi-0003)).

## Secrets

- Environment variable & kredensial dienkripsi at-rest dengan XChaCha20-Poly1305 di crate `rakitra-crypto` ([ADR 0008](adr/0008-secret-encryption.md)). Setiap nilai terikat ke app dan nama variabelnya lewat AAD, jadi nilai yang dipindah ke app atau nama lain tidak bisa dibuka.
- Master key (32 byte acak) diberikan ke `rakitrad` sebagai systemd credential (`LoadCredentialEncrypted`): at-rest terenkripsi ke TPM2 kalau ada, atau ke host key milik root, dan user `rakitrad` tidak bisa membaca sumbernya di disk. Key per tujuan diturunkan dengan HKDF-SHA256. Setiap ciphertext menyimpan id key-nya, sehingga key bisa dirotasi tanpa membuat nilai lama tak terbaca. Cara memuat key di OpenRC diputuskan di M9.
- Batas perlindungannya: file database dan salinannya yang bocor tanpa key tetap aman, tetapi eksekusi kode di dalam `rakitrad` dan root di server bisa membaca secret, karena `rakitrad` memegang key di memori. Kehilangan key berarti secret hilang, jadi salinan key disimpan terpisah dari backup database.
- Secrets tidak pernah ditampilkan ulang secara utuh di UI tanpa re-auth.
- Secret disuntikkan ke aplikasi native lewat env file `/etc/rakitra/env/<app>.env` milik root dengan mode `0600`, yang dibaca systemd sebelum proses app berjalan, bukan lewat argumen command line. App sendiri tidak bisa membaca atau mengubah file itu. Helper yang memasangnya, karena systemd membaca file itu sebagai root dan path milik `rakitrad` bisa diganti symlink ke file root ([ADR 0010](adr/0010-native-runtime-systemd.md)).
  - Isinya ditulis ulang dari env var yang tersimpan setiap kali deploy atau rollback sampai tahap start. Nilai disusun di buffer yang di-zeroize, ditulis ke file staging `0600` di direktori `0700` milik `rakitrad`, lalu file staging itu dihapus begitu helper memasangnya. Penghapusan yang gagal dicatat di log; sisa staging, juga setelah crash, dihapus saat `rakitrad` start. Env var yang tidak bisa dibuka menggagalkan deploy sebelum unit baru ditulis ([ADR 0015](adr/0015-env-file-and-app-logs.md#env-file)).
- Token sesi CLI disimpan tanpa enkripsi di `~/.config/rakitra/config.json`, seperti kunci SSH tanpa passphrase ([ADR 0016](adr/0016-cli.md#sesi-dan-file-config)). Pelindungnya izin file (direktori `0700`, file `0600`, ditulis lewat file baru lalu `rename`), dan sesi di server tetap punya umur dan bisa dicabut. File yang berupa symlink, bukan milik user, atau terbuka untuk grup atau user lain ditolak, tidak diperbaiki diam-diam. Token tidak pernah dicetak, juga oleh `rakitra login --json`, dan `RAKITRA_TOKEN` tidak didukung. Password dan faktor kedua dibaca dari prompt tanpa echo (`ECHO`, `ICANON`, dan `ISIG` dimatikan, lalu dipulihkan juga saat `Ctrl-C`) atau dari stdin, tidak pernah dari argumen.
- Remote `ssh://` dijalankan dengan `ssh` sistem tanpa shell dan dengan argumen tetap (`-T -x -a -o ClearAllForwardings=yes`, host setelah `--`). Alamat di-parse ketat (hostname, IPv4, IPv6 dalam `[...]`, username Linux, port angka), sehingga tidak ada bagian alamat yang terbaca sebagai opsi `ssh`, dan perintah di server selalu `rakitra bridge`. CLI tidak pernah melonggarkan pemeriksaan host key. Token dikirim di header request di dalam koneksi ssh, bukan lewat argumen atau env var ([ADR 0016](adr/0016-cli.md#transport)).
- Di dalam kode, secret selalu dibungkus `secrecy::SecretString` agar tidak bisa ter-log atau ter-`Debug` secara tidak sengaja.

### Memuat master key

`rakitrad` tidak mau start tanpa master key. Key dibaca dari direktori `--key-dir <DIR>` (path absolut tanpa `..`). Kalau argumen itu tidak ada, `rakitrad` memakai `$CREDENTIALS_DIRECTORY` yang di-set systemd. Kalau keduanya tidak ada, `rakitrad` berhenti dengan status 2.

Di systemd (yang nanti dipasang installer di M6):

```sh
# Sekali, sebagai root: buat key acak 32 byte, lalu enkripsi ke TPM2 atau host key.
umask 077
head -c 32 /dev/urandom > /root/master-1.key
systemd-creds encrypt --name=master-1.key /root/master-1.key /etc/rakitra/keys/master-1.cred
# Pindahkan /root/master-1.key ke tempat aman di luar server (lihat di bawah), lalu hapus dari server.
```

```ini
# Di unit rakitrad.service
[Service]
LoadCredentialEncrypted=master-1.key:/etc/rakitra/keys/master-1.cred
MemorySwapMax=0
```

Aturan yang diperiksa setiap start:

- Direktori key harus direktori sungguhan (bukan symlink), milik root atau user `rakitrad`, dan tidak bisa ditulis grup atau user lain. Setiap direktori di atasnya juga harus milik root atau `rakitrad` dan tidak bisa ditulis orang lain, kecuali ber-sticky bit seperti `/tmp`. Dengan begitu tidak ada user lain yang bisa menukar direktori atau file key di tengah pembacaan.
- Setiap file bernama `master-<id>.key` adalah key. Id-nya 1–4294967295 tanpa nol di depan. Nama seperti `master-01.key` ditolak, dan file dengan nama lain diabaikan.
- File key harus file biasa (bukan symlink), milik root atau `rakitrad`, berisi tepat 32 byte, dan bermode 0400 atau 0600. Bit lain, termasuk exec, setuid, setgid, dan sticky, membuat file ditolak. File juga diperiksa ulang setelah dibuka, sehingga file yang diganti di tengah pembacaan ditolak.
- Pengecualiannya hanya untuk direktori credential systemd, yaitu `$CREDENTIALS_DIRECTORY` yang berada tepat di bawah `/run/credentials/`. Di sana file milik root dengan grup root boleh bermode 0440. Di tmpfs, systemd memberi `rakitrad` akses baca lewat ACL, dan bit grup menunjukkan *mask* ACL itu. Di direktori `--key-dir`, mode 0440 tetap ditolak, karena tanpa ACL mode itu membuka key ke seluruh grup root. Karena itu, di systemd jangan isi `--key-dir`; biarkan `rakitrad` memakai `$CREDENTIALS_DIRECTORY`.
- Key dengan id terbesar menjadi key aktif.
- Kalau env var memakai key yang tidak dimuat, `rakitrad` menolak start dan menyebut id key serta jumlah barisnya per jenis. Kembalikan file key yang hilang. Kalau key yang hilang hanya menyegel secret TOTP dan lebih lama dari key aktif, `rakitrad` tetap start dengan peringatan, karena menolak start akan mengunci semua orang. User yang terdampak login dengan recovery code lalu mendaftarkan TOTP lagi. User yang tidak punya recovery code lagi dihitung di peringatan (`stranded`), dan TOTP-nya direset root lewat jalur darurat (langkah 2.4). Token repo Git privat diperlakukan sama dengan secret TOTP: key lama yang hilang hanya menghasilkan peringatan berisi jumlah token yang perlu di-set ulang (`Git tokens are sealed with a key that is not loaded`). Sampai token itu di-set ulang, deploy dari Git untuk app tersebut gagal dengan `build_failed`. Secret webhook juga sama (`webhook secrets are sealed with a key that is not loaded`): webhook-nya tidak bisa dipakai sampai dibuat ulang. Key hilang yang lebih baru dari key aktif selalu menolak start, karena itu tanda direktori key dikembalikan ke keadaan lama dan key lama (yang mungkin bocor) akan aktif lagi.
- Untuk setiap key yang dipakai, sampai 3 env var, sampai 3 secret TOTP, sampai 3 token Git, dan sampai 3 secret webhook dibuka saat start. Satu nilai rusak saja tidak membuat key dianggap salah. Kalau tidak satu pun terbuka, penyebabnya biasanya `master-<id>.key` berisi key lain dengan id yang sama, misalnya karena salah salinan dikembalikan. Bisa juga semua nilai yang dicoba diubah di luar Rakitra.
  - Kalau itu key aktif dan yang tidak terbuka adalah env var, atau secret TOTP, token Git, atau secret webhook sementara tidak ada env var pada key itu yang membuktikan key-nya benar, `rakitrad` menolak start dan menyebut file key-nya, karena nilai baru akan disegel dengan key yang salah. Kalau file key-nya ternyata benar, artinya nilainya yang rusak. Tambahkan key yang lebih baru supaya key ini menjadi key lama, lalu start lagi dan set ulang env var, secret TOTP, token Git, atau secret webhook itu.
  - Kalau itu key lama, atau yang tidak terbuka adalah secret TOTP, token Git, atau secret webhook pada key aktif yang dibuktikan benar oleh env var-nya, `rakitrad` tetap start dengan peringatan. Peringatan untuk secret TOTP juga menghitung user yang tidak punya recovery code lagi (`stranded`). User yang secret TOTP-nya tidak terbuka masih bisa login dengan recovery code lalu mendaftarkan TOTP lagi. Token Git yang tidak terbuka di-set ulang lewat `PUT /v1/apps/{id}/git/token`. Secret webhook yang tidak terbuka dibuat ulang lewat `POST /v1/apps/{id}/git/webhook`; sampai itu, webhook-nya menolak setiap pengiriman. Setelah rotasi, key lama bisa saja hanya menyegel nilai yang rusak, dan nilai itu hanya bisa di-set ulang selama `rakitrad` berjalan. Membuang key lama hanya aman setelah tidak ada env var, secret TOTP, token Git, maupun secret webhook yang memakainya, yaitu setelah baris log `secrets sealed with this key` saat start tidak lagi menyebut key itu.

Rotasi: tambahkan `master-<id terbesar + 1>.key` di samping key lama, lalu restart `rakitrad`. Setelah listening, `rakitrad` menyegel ulang di latar belakang setiap env var, lalu setiap secret TOTP, lalu setiap token Git, lalu setiap secret webhook yang masih memakai key lama, dan mencatat `re-sealed secrets with the active key` (dengan `what="env vars"`, `what="TOTP secrets"`, `what="Git tokens"`, atau `what="webhook secrets"`) di log, lalu `rotation at start is done` kalau keempatnya selesai tanpa error dan tanpa baris yang dilewati. Kalau rotasi berhenti di batasnya, gagal, atau terpotong karena `rakitrad` dihentikan, log berisi peringatan, dan rotasi dilanjutkan saat start berikutnya. Jadi key lama harus tetap ada sampai saat itu. Nilai yang tidak bisa dibuka dilewati, dicatat dengan peringatan `secrets that do not open with their key stay on it`, dan tetap memakai key lama. Nilai itu perlu di-set ulang sebelum key lama dibuang.

Simpan salinan setiap key (bukan file `.cred`, yang hanya bisa dibuka di server itu) di tempat terpisah dari backup database. Kalau salinan mentahnya sudah terhapus, `systemd-creds decrypt` di server yang sama masih bisa mengeluarkannya. Tanpa key, env var, secret TOTP, token Git, dan secret webhook tidak bisa dipulihkan. Selama ada env var yang disegel dengan key yang hilang, `rakitrad` menolak start (untuk secret TOTP, token Git, dan secret webhook, lihat pengecualian di atas). Cara membuang env var itu tanpa key belum ada.

## Supply chain

- Rilis ditandatangani + checksum SHA-256. Workflow `release.yml` membangun binary static musl dari tag di `main`, menulis `SHA256SUMS`, lalu menandatanganinya dengan cosign tanpa kunci (*keyless*): sertifikatnya menyebut workflow dan tag yang membuatnya, jadi tidak ada kunci privat yang perlu dijaga. Cara memeriksa rilis `vX.Y.Z` (cosign ≥ 2.4):

  ```sh
  cosign verify-blob --bundle SHA256SUMS.sigstore.json \
    --certificate-identity https://github.com/rakitra-apps/rakitra/.github/workflows/release.yml@refs/tags/vX.Y.Z \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com \
    SHA256SUMS
  sha256sum --check --ignore-missing SHA256SUMS
  ```

  Installer (Fase 1) melakukan pemeriksaan yang sama sebelum memasang.
- Build reproducible di CI, SBOM disertakan, `cargo audit` + `cargo deny` di CI.
- `unsafe` dilarang di semua crate milik sendiri (`unsafe_code = "forbid"`); pengecualian butuh ADR.
- Sesuai AGPL-3.0 pasal 13, Web UI menampilkan tautan "Source" ke kode sumber versi yang sedang berjalan.

## Mode panel: public & private

Panel (Web UI + API) punya dua mode. Keduanya didukung penuh, dipilih saat `rakitra setup`, dan **bisa diubah kapan saja**. Mode ini hanya berlaku untuk panel; aplikasi pengguna tetap publik di 80/443.

| Mode | Perilaku | Default di profil |
|---|---|---|
| **public** | Panel bisa diakses di `https://<domain-panel>` dari internet. MFA/passkey wajib untuk role `owner` & `admin`. Opsional: IP allowlist | standard |
| **private** | Domain panel tidak menjawab dari internet (proxy menolak di level TLS/route). Panel hanya bisa diakses lewat SSH tunnel atau WireGuard | strict |

**Cara mengubah**

```bash
rakitra panel mode private      # atau: public
rakitra panel status            # mode aktif + jalur akses yang tersedia
```

Juga tersedia di TUI dan Web UI (Settings → Akses Panel).

**Pengaman agar tidak terkunci di luar**
- Mengubah mode butuh **re-auth** (password + MFA/passkey) dan dicatat di audit log.
- Saat pindah ke **private**, Rakitra mengecek dulu bahwa minimal satu jalur privat sudah berfungsi (SSH tunnel terdaftar atau device VPN aktif). Kalau belum ada, perubahan ditolak dengan instruksi cara menyiapkannya.
- **Konfirmasi dengan auto-revert**: setelah pindah mode, pengguna harus membuka panel lewat jalur baru dalam 5 menit. Kalau tidak ada konfirmasi, mode otomatis kembali ke sebelumnya (mirip konfirmasi ganti resolusi layar).
- **Jalur darurat**: `sudo rakitra panel mode public` di server (lewat konsol VPS) selalu bisa dijalankan, karena memakai socket lokal tanpa melewati jaringan.

**Ketersediaan per fase**: di MVP, mode private memakai SSH tunnel. Akses lewat WireGuard (`rakitra-vpn`) ditambahkan di Fase 3.

## Pelaporan kerentanan

[`SECURITY.md`](../SECURITY.md) menjelaskan cara melapor secara privat (GitHub Security Advisories + email `security@rakitra.app`), target waktu respons, dan kebijakan disclosure. Perbaikan keamanan dirilis lewat branch `hotfix/*` ([dev/gitflow](dev/gitflow.md#hotfix)).
