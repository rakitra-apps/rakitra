# Temuan keamanan M10 (sementara)

Laporan ini dilengkapi di langkah 10.6h. Isinya baru bagian yang sudah dikerjakan; yang belum ditandai jelas.

## Selesai

| Langkah | Hasil |
|---|---|
| 10.6a Dependensi | `cargo audit` (249 crate) dan `cargo deny` bersih. Repo belum punya `package.json` maupun dependensi npm (panel web belum dibuat), jadi audit pnpm tidak berlaku sampai UI ditambahkan. |
| 10.4 `/security-review` | Tidak ada temuan berkeyakinan tinggi. |
| 10.4 `/code-review high` | Dua temuan penting dan enam nit, semuanya diperbaiki. |
| 10.6b Seccomp | Allowlist dibaca per syscall. **Temuan:** `clone3` tidak ada di allowlist, jadi proses yang membuat thread lewat glibc modern dibunuh (`SIGSYS`), bukan dijawab `ENOSYS`. Diperbaiki, dengan test yang gagal sebelum perbaikan (`an_app_can_still_start_a_thread_under_the_filters`). |
| 10.6b Landlock | Aturan dibaca. Tidak ada celah. Catatan desain di bawah. |

## Catatan desain (bukan cacat)

- `/tmp` dan data dir app boleh ditulis dan dieksekusi (Landlock `from_all`).
- Landlock hanya membatasi `bind` TCP; koneksi TCP keluar tidak dibatasi, jadi app bisa menjangkau port loopback app lain.
- Sertifikat worker yang diperbarui membiarkan yang lama berlaku sampai kedaluwarsa (ADR 0038).
- Batas DNS-01 yang diterima: TXT sisa setelah timeout, zona hanya halaman pertama, kredensial RFC 2136 dan acme-dns tidak diperiksa saat ditambahkan.

## Pentest proxy (10.6c), build debug di lab lokal

Skrip ada di `tools/pentest/`. Proxy dijalankan sebagai pengguna biasa dengan satu sertifikat self-signed dan dua upstream palsu.

| Alat | Hasil |
|---|---|
| `testssl.sh` | Hanya TLS 1.2 dan 1.3. Semua cipher AEAD dengan forward secrecy, X25519MLKEM768 ditawarkan. Heartbleed, CCS, ROBOT, CRIME, BREACH, POODLE, SWEET32, FREAK, DROWN, LOGJAM, BEAST, LUCKY13, RC4: tidak rentan. HSTS 1 tahun, tanpa banner `Server`. Tanpa SNI handshake ditolak (disengaja). |
| Smuggling (`smug.py`, 40 kasus lewat TLS) | Tidak ada smuggling. CL+TE, TE yang dikaburkan, CL ganda atau negatif atau `+4` atau `0x4`, obs-fold, CR liar, NUL, Host ganda atau hilang, HTTP/0.9, chunk meluap: semuanya 400. Header hop-by-hop dibuang, `X-Forwarded-For` palsu diganti, upgrade h2c dibuang, TRACE dan CONNECT 501, lebih dari 100 header 431. |
| `slowhttptest` (slowloris, slow body, slow read) | Batas 256 koneksi per IP bekerja (256 tersambung, 744 ditutup). Koneksi lambat diputus sekitar 40 detik. Klien dari IP lain tetap dilayani saat satu IP penuh. |
| Autobahn (247 kasus, 9.\*, 12.\* dan 13.\* dikecualikan) | 229 OK, 14 non-strict, 3 informational, 1 gagal (`7.1.5`, kode close dari server upstream Python; proxy hanya terowongan byte setelah `101`). |
| HTTP/2 (`h2atk.py`, `pingflood.py`) | Rapid reset: koneksi ditutup setelah sekitar 859 stream. CONTINUATION flood: ditutup di sekitar 765 KiB. Banjir PING dan SETTINGS: backpressure, RSS datar. 2000 stream terbuka dan header 60 KB: proxy tetap hidup. |

Catatan: dua deviasi informasional, bukan celah. Request dengan LF tanpa CR diterima (proxy menyerialkan ulang, upstream selalu melihat request bersih) dan metode huruf kecil diteruskan. RSS proxy **debug** naik dari 13,8 ke 20,2 MB saat diserang; angka build rilis diukur di bagian E.

## Pentest API (10.6d), socket Unix, rakitrad debug

`tools/pentest/api_ns.sh` menjalankan rakitrad di user namespace dengan root palsu (pemilik pertama hanya bisa dibuat oleh root di socket). 30 pemeriksaan lulus; 7 "gagal" di skrip adalah ekspektasi skrip yang keliru, bukan cacat (409 karena pemilik sudah ada, satu NUL dan satu spasi di URL yang ditolak klien atau server dengan 400).

- Pemilik pertama hanya lewat root di socket; user kedua tanpa sesi ditolak (409).
- Token palsu (karakter terakhir diubah, terpotong, kosong, sampah, NUL) dan Basic auth: 401 atau 400.
- Pengguna tak dikenal dan kata sandi salah menjawab sama (401) dan butuh waktu hash yang sama (208 ms lawan 206 ms): tidak ada enumerasi akun.
- Brute force: percobaan ke-5 dan seterusnya 429 dengan `Retry-After`; pemilik yang benar pun ditolak selama jendela itu (throttle per sumber, sesuai desain).
- Input: field tak dikenal 400, bukan JSON 400, array 400, body 5 MB ditolak, JSON bersarang 100000 tingkat 413, SQLi di nama pengguna tidak berefek.
- Path: `..`, `%2e%2e`, `%00`, path 10 KB, traversal ke `/etc/passwd`: 404. TRACE, CONNECT, PATCH: 405.
- Cookie sesi `__Host-rakitra-session`: `Secure; HttpOnly; SameSite=Strict`. Penulisan tanpa token CSRF 403 `csrf_failed`; dari Origin asing 403.
- Logout (204) langsung mencabut token (401).
- Session fixation: cookie yang ditanam penyerang diganti saat login, dan cookie tanaman itu dijawab 401.
- TOTP (`totp_pentest.py`, 13 dari 13 lulus): kode salah 422, password saja 401 `second_factor_required`, kode konfirmasi tidak bisa diulang, tiap kode sekali pakai, kode basi ditolak, kode pemulihan sekali pakai, reauth butuh faktor kedua, tebakan berulang 429.
- IDOR dan peran: matriks otorisasi (`bins/rakitrad/src/api/matrix.rs`) lulus di `cargo test --workspace`.
- Panel web belum dibuat; yang diuji adalah API panel. Tanda tangan webhook hanya dicakup test unit dan fuzz.

## Cacat nyata yang ditemukan di sesi ini

- Seccomp: `clone3` tidak ada di allowlist, sehingga app yang membuat thread lewat glibc modern mati dengan `SIGSYS` (commit `3b803b5`, ada test regresi).
- Test `a_worker_replaced_by_one_of_the_same_name_is_sent_its_own_table` race: gagal sekitar satu dari tiga kali bila `watch` berjalan di antara `add_server` dan `add_domain`. Diperbaiki dengan `RoutesChanged::notify`.

- `rakitra-run` gagal di server yang punya mount di bawah `/dev` (misalnya `/dev/pts`): setelah `tmpfs` privat menutup `/dev`, penyegelan masih mencoba membaca mount yang tertutup itu. Ditemukan `just system-all`; ada di `develop` sejak M8. Gagalnya tertutup (job ditolak, bukan berjalan tanpa isolasi). Diperbaiki.
- Handle record DNS dibatasi 256 byte, lebih kecil dari nama terpanjang: DNS-01 untuk host panjang selalu gagal. Diperbaiki (600 byte).

- `rakitra-proxy` tidak pernah start di bawah unit systemd dari installer (debian-12, systemd 252, kernel 6.1): `RestrictSUIDSGID=yes` membuat systemd menjawab `openat2` dengan `ENOSYS`, padahal static site dibuka dengan `openat2`. Lolos dari `just system-all` karena skenario lain menyalakan daemon lewat `systemd-run`, bukan unit yang dikirim. Ditemukan saat menyiapkan benchmark; tidak ada di `v0.1.0`. Diperbaiki dengan membuang direktif itu **hanya** dari unit proxy. Dijaga `packaging/check.sh` dan skenario system test `units`.
- Akibat perbaikan di atas: proxy yang dikuasai penyerang bisa membuat file setuid di direktori state-nya, yang bisa dijalankan user lokal lain untuk mendapat uid `rakitra-proxy` (termasuk private key TLS), tanpa root. Ditutup dengan induk state milik `root:rakitra-proxy` `0750` dan state di `/var/lib/rakitra-proxy/state` ([ADR 0017](../adr/0017-proxy-config.md)). Di bench VM, direktori persisten lain yang bisa ditulis sandbox proxy ada di mount `nosuid` atau di `PrivateTmp`, yang tidak bisa dimasuki user lain. Dinilai dari mode, pemilik, dan opsi mount; tidak diuji dengan exploit. Di OpenRC (tanpa sandbox) `/tmp` tetap terbuka, seperti untuk service lain.

## Temuan review 10.4c dan 10.4d (launcher, CLI, daemon)

Diperbaiki, masing-masing dengan test:

- `rakitra setup` tidak menampilkan kode pemulihan TOTP yang dibuatnya.
- Upgrade di worker memasang ulang peran main.
- Firewall hardening memblokir jawaban DHCPv6.
- Runtime Node dan Go mati dengan `SIGSYS` pada panggilan yang hanya mereka coba (`io_uring_setup`, `pidfd_*`), dan `/dev/fd`, `stdin`, `stdout`, `stderr` tidak ada di sandbox OpenRC.
- Di OpenRC direktori data app tidak dibuat, `rakitra-run` tidak ikut dipasang, log tidak dirotasi selama tidak dibaca, dan proses anak app selamat saat app dihentikan.
- Deployment di worker gagal bila main baru dinyalakan ulang.
- Satu klien lambat bisa memegang semua tempat baca webhook dan join.
- `worker_secrets` (belum dipakai) menyegel dengan id app, padahal worker membuka dengan nama app.

Diterima sebagai keterbatasan:

- Node tidak bisa di-build atau dijalankan di Alpine (toolchain musl ditunda ke M8).
- Sandbox OpenRC tidak menyediakan `/dev/shm`.
- Empat alamat atau lebih yang sengaja lambat masih bisa membuat webhook dan join dijawab 503 selama mereka mengirim; body dibatasi waktu dan ukurannya.

## Putaran terakhir: CLI dan crate yang belum direview

Diperbaiki, masing-masing dengan test:

- Env app di worker yang lebih dari sekitar 18 KiB tidak muat satu frame 64 KiB: deploy gagal dan seluruh kanal worker terputus (ADR 0031, protokol kanal 9).
- `rakitra server add` mencetak join token dari daemon tanpa menyaring karakter kendali terminal.
- Galat `--json` meneruskan karakter C1 dan bidi dari daemon ke terminal.
- Satu sel raksasa membuat tabel CLI memakai memori berkali-kali lipat ukuran jawaban.
- Worker yang dipasang dengan `--no-start` bisa menjadi server utama saat di-upgrade tanpa `--role`.

Tidak diubah:

- Selama deployment ditahan (paling lama 90 detik), cleanup yang gagal dicoba tiap detik dan mengisi log.
- Output `--json` yang berhasil dicetak apa adanya, sesuai ADR 0016.

## Memory safety (10.6g) dan kebocoran secret (10.6f), pemeriksaan statis

- Tidak ada satu pun blok `unsafe` di `bins/`, `crates/`, `tools/`. `unsafe_code = "forbid"` ada di workspace dan setiap crate mewarisinya (`[lints] workspace = true`), tanpa `allow` atau `expect` untuk lint itu. Jaminan ini berlaku untuk kode Rakitra; dependensi pihak ketiga (rustls, aws-lc-rs, rusqlite, hyper, dll.) memakai `unsafe` dan tidak dicakup. Hasil sanitizer ada di bagian di bawah.
- Tidak ada `println!`, `eprintln!`, atau `dbg!` di kode produksi. Pesan log yang menyebut `token`, `password`, atau `key` hanya memuat id dan jenis galat, tidak pernah nilainya. `Debug` untuk `SessionToken` dan hash-nya ditulis manual (disamarkan).
- Log rakitrad dari sesi pentest API (sign-in, token palsu, brute force) tidak memuat token sesi maupun kata sandi.
- Tidak ada nilai mirip secret yang tertanam di `.rs`, `.toml`, `.sh`, atau `.md`.
- Belum diuji secara dinamis: crash dump, `/proc/<pid>/environ` app, isi backup.

## Isolasi (10.6b) dan kebocoran secret (10.6f) di VM

`tools/pentest/vm_isolation.sh`, dijalankan di VM Debian 12 yang dipasang dengan installer (2026-12-25). Semua cek lolos.

- Kunci master dan env file app hanya terbaca root. Database hanya rakitrad, state proxy dan sites hanya proxy. App tidak bisa masuk direktori app lain, menulis release-nya sendiri, atau membuka socket Rakitra mana pun. Setiap socket hanya menerima pemakai yang dimaksud.
- rakitrad dan app berjalan tanpa capability; proxy hanya `CAP_NET_BIND_SERVICE`; ketiganya `no_new_privs` dan seccomp. Helper berjalan sebagai root (disengaja) dengan seccomp dan capability set yang dikurangi.
- Nilai env penanda sampai ke app, tidak terbaca pengguna lain lewat `/proc/<pid>/environ`, dan tidak muncul di argumen proses, journal, `/var/log`, database, state, atau release. Password dan token sesi juga tidak.
- `SIGSEGV` pada tiga daemon tidak menghasilkan core dump. **Temuan 🟢:** batas soft core sudah 0, tetapi batas hard `unlimited`, jadi proses bisa menaikkannya sendiri. Unit systemd kini `LimitCORE=0` dan skrip OpenRC `ulimit -c 0`.
- Cadangan database hanya dibuat sebelum migrasi dan merupakan salinan database yang secret-nya tersegel. Instalasi baru tidak punya cadangan, jadi tidak diperiksa terpisah.
- Di Alpine, layanan terbukti start dengan `rc_ulimit` baru, tetapi nilai batasnya tidak diukur.

## AddressSanitizer (10.6g)

Dijalankan 2026-12-25 dengan `nightly-2026-12-08`, seluruh workspace (`--lib --bins --tests`, semua fitur), x86_64.

| Run | Yang diinstrumentasi | Hasil |
|---|---|---|
| 1 | kode Rust, LeakSanitizer aktif | 4845 test lulus, tidak ada error memori; laporan kebocoran di 5 binary test |
| 2 | kode Rust dan C (SQLite dan aws-lc, `CFLAGS=-fsanitize=address`), LeakSanitizer mati | 4845 test lulus, tidak ada error memori |

- Semua blok kebocoran di run 1 ditelusuri ke alokasi dari kode test (`String::leak` dan `Box::leak` untuk membuat `&'static str`) atau dari alat dev `tools/vm`, yang tidak ikut dirilis. Tidak ada yang berasal dari jalur kode produksi.
- Fuzzing 10.4b (29 target × 1 jam, ASan bawaan cargo-fuzz) tidak menemukan apa pun.
- Miri tidak dijalankan: Miri terutama memeriksa kode `unsafe`, dan Rakitra tidak punya satu pun. `unsafe` di dalam dependensi karena itu hanya dicakup oleh ASan dan fuzzing di atas, sebatas jalur yang dilalui test.
- ThreadSanitizer dan arsitektur aarch64 tidak diuji.

## Multi-server di VM (10.6e, 10.1c)

`tools/lab/multi.sh`: satu main dan dua worker (Debian 12, 1 vCPU, 512 MB), dipasang dengan installer.

- **Cacat 🔴 (fungsi, bukan celah):** deploy ke worker selalu gagal (`helper_failed`). Agent menaruh env file di `/var/lib/rakitra-agent/env-staging`, sedangkan unit helper yang dipasang installer selalu membaca `/var/lib/rakitra/env-staging`. Diperbaiki: installer mengisi `--env-staging-dir` sesuai role (systemd dan OpenRC), diperiksa `packaging/check.sh`. Test VM sebelumnya tidak pernah men-deploy ke worker.
- **Cacat 🟡 (keamanan):** menghapus app di worker tidak pernah menghentikan unitnya. Daftar unit diambil dari worker, tetapi penghapusannya diarahkan ke main karena baris app sudah tidak ada. App tetap berjalan dengan env file (berisi secret) di worker, dan helper menolak menghapus direktorinya (`InUse`) berulang tiap menit. Diperbaiki di `forget()`; test regresi gagal sebelum perbaikan.
- **Cacat 🟡 (keamanan, ketersediaan):** kanal lama sebuah worker tetap hidup setelah kanal baru menggantikannya. Satu sertifikat worker yang bocor bisa membuka 256 kanal, menahannya dengan ping, dan menghalangi semua worker lain (butuh sertifikat sah; tidak membuka data). Diperbaiki: sesi yang digantikan berakhir; test regresi gagal sebelum perbaikan.
- **Sesuai desain, perlu diketahui:** `server remove` adalah pencabutan (ADR 0026). Bila dijalankan saat bersih-bersih masih tertunda, worker yang dilepas tetap menjalankan apa yang ada padanya. Panduan instalasi kini memperingatkan ini.
- Join hanya bisa dilakukan selagi panel public; panduan dan keluaran `rakitra server add` kini menyebutnya. Setelah panel kembali private, kanal agent tetap bekerja dan app di kedua worker menjawab 200.

Hasil akhir (2026-12-25), semua lolos:

| Serangan atau gangguan | Hasil |
|---|---|
| Join saat panel private | tidak dijawab |
| Token join palsu, rusak, dipakai dua kali, lewat 15 menit | 401; tebakan beruntun 429 |
| Kanal agent tanpa sertifikat, self-signed, CA lain, sertifikat server yang dilepas | ditolak |
| TLS 1.2, early data (replay) | ditolak; early data tidak ditawarkan |
| Worker jahat bersertifikat sah: frame 4 GiB, byte sampah, jawaban tanpa permintaan, pesan milik main, kanal kedua | kanal ditutup; main tetap menjawab |
| Melepas worker yang punya app | ditolak |
| Melepas worker yang tersambung | kanal ditutup, tidak tersambung lagi dalam 20 detik |
| Deploy lewat jalur 200 ms ± 50 ms, 10 % loss | live |
| Deploy lewat jalur 500 ms ± 100 ms, 30 % loss | live (65 detik; tanpa gangguan 14 detik) |
| Partisi main dan w1 | app tetap melayani, deploy ditolak, pulih sesudah jaringan kembali |
| `rakitrad` restart, w1 reboot | app menjawab, worker tersambung lagi |

Gangguan jaringan dipasang dengan `tc netem` pada trafik w1 menuju main. Ini VM di satu komputer, bukan jaringan antar-server asli.
