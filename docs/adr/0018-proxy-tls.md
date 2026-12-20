# 0018 · `rakitra-proxy`: TLS, sertifikat, HTTP/2, redirect, dan security headers

- **Status**: Diterima
- **Tanggal**: 2026-12-19
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-19, untuk sepuluh keputusan di [Keputusan owner](#keputusan-owner). Backend di keputusan 1 diganti owner di hari yang sama, dari `ring` ke `aws-lc-rs`. Bagian lain berisi rincian implementasinya.
- **Memperbarui**: [ADR 0017](0017-proxy-config.md) (pesan `proxy.sock`, isi `--state-dir`, argumen listen, `X-Forwarded-Proto`, batas request), [02-runtime](../02-runtime.md#anggaran-resource) (ukuran binary proxy)

## Konteks

Langkah 5.3 menambahkan HTTPS dan HTTP/2 ke `rakitra-proxy`, di atas penerusan HTTP/1.1 dari [ADR 0017](0017-proxy-config.md). Sertifikat dari ACME baru datang di 5.4, jadi langkah ini menyiapkan jalurnya: tempat sertifikat disimpan, cara sampai ke proxy, dan cara dipakai. Yang harus diputuskan:

- backend kriptografi untuk rustls, dan anggaran binary yang menampungnya;
- tempat private key disimpan, dan apa yang terjadi pada HTTPS saat `rakitrad` mati;
- cara mengirim sampai 2.000 sertifikat lewat link yang frame-nya paling besar 1 MiB;
- batas untuk HTTP/2, karena semua batas di ADR 0017 menganggap satu koneksi melayani satu request pada satu waktu;
- aturan redirect dan header default.

Batasan yang berlaku:

- Anggaran RAM proxy ≤ 15 MB. Ukuran binary sebelum langkah ini 1.621 KiB dari batas 3 MiB.
- `rakitrad` hanya punya sisa ruang binary yang kecil ([ADR 0012](0012-builds-and-toolchains.md)), jadi crate TLS tidak masuk ke sana di langkah ini.
- Proxy adalah proses yang paling terbuka ke internet. Proxy tidak punya master key dan tidak bisa membaca database.

## Pilihan yang dipertimbangkan

### A. Backend kriptografi rustls

Diukur dengan kode TLS dan HTTP/2 minimal, target `x86_64-unknown-linux-musl`, profil rilis:

| Pilihan | Ukuran binary | `cargo deny` |
|---|---|---|
| Sebelum TLS | 1.621 KiB | hijau |
| `ring`, TLS 1.2 + 1.3 | 3.276 KiB | `getrandom` ganda (0.2 dan 0.4) |
| `ring`, hanya TLS 1.3 | 3.228 KiB | sama |
| `ring`, `opt-level = "s"` | 2.576 KiB | sama |
| `aws-lc-rs`, TLS 1.2 + 1.3 | 5.360 KiB | hijau |

Membuang TLS 1.2 hanya menghemat 48 KiB. `opt-level = "s"` muat di batas lama, tetapi menukar kecepatan di jalur setiap request dengan ukuran file.

### B. Private key di sisi proxy

1. **Hanya di memori proxy, dikirim `rakitrad` setiap start.** Tidak ada key di disk proxy. Tetapi kalau proxy restart saat `rakitrad` mati, semua situs HTTPS ikut mati. Ini bertentangan dengan tujuan *last known good config*.
2. **Di disk proxy, terenkripsi.** Kuncinya harus bisa dibaca proxy juga, jadi siapa pun yang bisa membaca file sertifikat bisa membaca kuncinya. Perlindungannya hanya tampak ada.
3. **Di disk proxy, tanpa enkripsi, mode `0600` di direktori `0700`.** Sama dengan praktik Caddy, Traefik, dan certbot. Salinan disk yang bocor membocorkan key.

### C. Cara mengirim sertifikat

1. **Di dalam route table.** Atomik, tetapi 2.000 sertifikat (4–8 KiB per sertifikat) tidak muat dalam 1 MiB.
2. **Satu pesan per sertifikat, ditambah daftar semua sertifikat yang berlaku.** Daftar 2.000 entri dengan host terpanjang sekitar 650 KiB, jadi muat. Proxy menjawab sertifikat mana yang belum dimilikinya, dan hanya itu yang dikirim.

## Keputusan owner

1. **`aws-lc-rs`, TLS 1.2 dan 1.3**, dengan pertukaran kunci hibrida pasca-kuantum X25519MLKEM768 sebagai pilihan pertama. Batas binary `rakitra-proxy` naik dari 3 MiB ke **6 MiB** (terukur 4.943 KiB setelah TLS, sebelum HTTP/2). Semula `ring` dengan batas 4 MiB; alasan penggantiannya ada di [Alternatif yang ditolak](#alternatif-yang-ditolak).
2. **Dependensi baru**: `rustls`, `tokio-rustls`, dan fitur `http2` di hyper (menarik `h2`). `rcgen` hanya untuk test, supaya tidak ada private key di repo. `deny.toml` tidak butuh pengecualian.
3. **Private key di disk proxy tanpa enkripsi** (B3), satu file per sertifikat, mode `0600`. HTTPS tetap hidup saat `rakitrad` mati. Risiko salinan disk yang bocor diterima.
4. **Satu pesan IPC per sertifikat** (C2). Proxy memuat sertifikat dari disk saat dibutuhkan, dengan cache terbatas.
5. **Tanpa upload sertifikat manual.** Pengguna mendapat HTTPS setelah ACME ada di 5.4. Langkah 5.3 dites dengan sertifikat buatan test.
6. **SNI yang tidak dikenal ditolak**, tanpa sertifikat default. Request untuk host di luar sertifikat koneksinya dijawab 421.
7. **HTTP/2**: 100 stream per koneksi, 1.024 request bersamaan untuk seluruh proxy, dan perlindungan *rapid reset*. WebSocket tetap lewat HTTP/1.1.
8. **Redirect HTTP→HTTPS (308) otomatis**, hanya bila domain punya sertifikat yang berlaku. www↔non-www dipilih eksplisit per domain, misalnya `--redirect-to example.com`.
9. **Header default**: `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin`, dan HSTS 1 tahun (hanya lewat HTTPS, tanpa `includeSubDomains`, tanpa `preload`). Nilai dari app selalu menang. Tanpa `X-Frame-Options`, karena app yang sah bisa memang ditampilkan di dalam frame situs lain.
10. **h2spec** dengan versi dan SHA-256 yang dikunci, dijalankan lewat `just h2spec` dan di CI untuk PR ke `main`.

## Rincian

### Sertifikat dan identitasnya

- Satu domain (baris `domains`) punya paling banyak satu sertifikat. Sertifikat dikenali dari host domainnya (`DomainHost`, persis atau wildcard). Perpanjangan mengganti isinya di tempat, jadi tidak ada saat di mana host itu tanpa sertifikat.
- Setiap penerbitan punya `CertificateId` (UUIDv7). Sertifikat yang sama berarti host dan id yang sama. Tidak ada digest yang harus dihitung di dua sisi.
- Isinya rantai sertifikat PEM (leaf lebih dulu, paling banyak 10 sertifikat dan 64 KiB) dan private key PEM (paling besar 16 KiB).

### Pesan `proxy.sock`

- `{"certificates": [{"host": …, "id": …}, …]}` → `{"certificates": {"missing": ["example.com", …]}}`. Daftar lengkap sertifikat yang berlaku, paling banyak 10.000 dengan host unik dan muat dalam satu frame. Proxy menghapus sertifikat untuk host yang tidak ada di daftar, lalu menjawab host yang belum ada atau yang id-nya berbeda. Sertifikat lama dengan id berbeda tetap dipakai sampai penggantinya datang.
- `{"put_certificate": {"host": …, "id": …, "chain": …, "key": …}}` → `"stored"`, `"refused"` bila sertifikatnya tidak bisa dipakai, atau `"failed"` bila gagal ditulis. Alasannya hanya ada di log proxy, dan tidak pernah memuat isi key.
- Proxy memeriksa sebelum menyimpan: PEM terbaca, key cocok dengan leaf, dan leaf berlaku untuk host itu. Untuk domain wildcard, leaf harus memuat nama wildcard yang sama. Rantainya tidak diverifikasi ke CA publik, karena yang menilai itu adalah browser dan proxy tidak membawa daftar CA.
- `rakitrad` mengirim route table lebih dulu, lalu daftar sertifikat, lalu sertifikat yang kurang satu per satu, pada pemicu yang sama dengan route table. Satu sertifikat yang ditolak tidak menahan route table atau sertifikat lain.
- Private key di pesan tidak muncul di `Debug`, dan buffer-nya dihapus setelah dipakai sejauh kode Rakitra yang memegangnya. Salinan di dalam serde, rustls, dan `aws-lc-rs` di luar jangkauan itu.
- `PROTOCOL_VERSION` naik.

### Penyimpanan di proxy

- `certificates/` di `--state-dir`, mode `0700`, satu file `0600` per sertifikat dengan nama host-nya. `DomainHost` hanya berisi huruf, angka, `-`, `.`, dan `*.` di depan, jadi nama file tidak bisa keluar dari direktori. Penulisan mengikuti urutan `routes.json`: file sementara, `fsync`, `rename`, `fsync` direktori. Sertifikat baru dipakai setelah ada di disk.
- Saat start, proxy membaca semua file dengan pemeriksaan yang sama dengan `put_certificate` dan menyimpan indeks kecil (host, id, masa berlaku). File yang rusak dicatat sebagai error, tidak dipakai, dan masuk jawaban `missing`, sehingga `rakitrad` mengirimnya lagi. Satu file yang rusak tidak menghentikan proxy.
- Sertifikat yang siap dipakai disimpan di cache paling banyak 128 entri; yang paling lama tidak dipakai dibuang. Membaca dari disk terjadi di luar runtime async.

### TLS

- Argumen `--listen-tls <alamat>` (boleh diulang, default `0.0.0.0:443`). Port 443 memakai `CAP_NET_BIND_SERVICE` yang sama dengan port 80.
- Pilihan cipher dan grup mengikuti default rustls untuk `aws-lc-rs`: X25519MLKEM768 lebih dulu, lalu X25519 dan kurva NIST untuk client yang belum mengenalnya. Tanpa 0-RTT, karena datanya bisa dikirim ulang oleh penyerang. Resumption memakai cache sesi bawaan rustls di memori (256 entri), tanpa tiket *stateless*.
- Sertifikat dipilih dari SNI: host persis lebih dulu, lalu wildcard satu label di atasnya. Tanpa SNI, SNI yang bukan hostname, atau tanpa sertifikat: handshake dihentikan dengan alert TLS. Tidak ada sertifikat default, supaya orang yang memindai IP tidak mengetahui domain di server itu.
- Handshake harus selesai dalam 10 detik. Koneksinya memakai slot yang sama dengan koneksi lain (1.024 total, 256 per IP) sejak diterima.
- Sertifikat yang kedaluwarsa tetap disajikan, karena browser memberi pesan yang lebih jelas daripada handshake yang gagal. Redirect ke HTTPS berhenti untuk domain itu.
- Host request harus tercakup host sertifikat koneksinya. Bila tidak, jawabannya 421, dan browser mengulang di koneksi baru. Ini mencegah koneksi HTTP/2 untuk satu domain dipakai untuk domain lain.
- `X-Forwarded-Proto` berisi `https` untuk request lewat TLS.

### HTTP/2

- Hanya lewat ALPN `h2` di TLS. Port 80 tetap HTTP/1.1, tanpa `h2c`. Ke app tetap HTTP/1.1.
- Batas per stream sama dengan batas request HTTP/1.1 di ADR 0017: head 32 KiB, body 1 GiB, laju upload dan laju mengambil jawaban, dan waktu menunggu app. Stream yang melanggar laju diputus sendiri dengan `RST_STREAM`. Video yang dijeda di satu tab karena itu tidak memutus request lain di koneksi yang sama. Stream yang tertahan karena stream lain mendapat waktunya lagi, dengan batas yang dijelaskan di [docs/03](../03-proxy.md#http2-53c).
- 1.024 request bersamaan dihitung untuk seluruh proxy, HTTP/1.1 dan HTTP/2 bersama. Satu IP paling banyak 256, sama dengan jatah koneksinya. Tanpa batas per IP itu, sebelas koneksi HTTP/2 dari satu IP cukup untuk menghabiskan semua tempat. Kelebihannya dijawab 503.
- Jendela terima 64 KiB per stream dan 256 KiB per koneksi, buffer kirim 64 KiB per stream. Default hyper (1 MiB, 1 MiB, dan 400 KiB) terlalu besar untuk anggaran 15 MB. Jendela koneksi tidak dibuat sebesar 100 stream penuh (6,4 MiB), karena `h2` ikut menaikkan memori yang boleh dipakai frame-frame kecil sebanding dengan jendela itu. Angka ini ditinjau lagi dengan pengukuran di `just budget`.
- Ditambahkan 2026-12-20: buffer kirim 64 KiB per stream masih berarti 64 MiB untuk 1.024 request yang jawabannya tidak dibaca. Jumlah jawaban yang menunggu di seluruh proxy karena itu dibatasi 2 MiB. Di atasnya setiap stream hanya memegang satu potongan, sehingga tidak ada stream yang menunggu stream lain dan pengunjung yang diam tidak bisa menghentikan pengunjung lain. Dalam serangan terburuk RAM tetap melewati 15 MB ([pengukuran](../02-runtime.md#anggaran-resource)).
- *Rapid reset*: koneksi ditutup setelah terlalu banyak stream yang dibatalkan client sebelum diterima atau yang dibatalkan karena kesalahan client, memakai penghitung bawaan `h2`.
- Ditambahkan 2026-12-20: penghitung `h2` tidak melihat request yang dibatalkan setelah diterima, padahal setiap request seperti itu sudah membebani proxy dan app. Proxy menghitungnya sendiri per koneksi, dan melupakan satu per detik: `GOAWAY` pada 200, putus pada 400. Dua tahap dipilih supaya browser yang meninggalkan dua halaman penuh berturut-turut tidak kehilangan request yang masih berjalan.
- `:authority` diteruskan sebagai `Host`. Request dengan keduanya dan nilai berbeda dijawab 400. Beberapa header `Cookie` digabung dengan `; ` sebelum ke app ([RFC 9113](https://www.rfc-editor.org/rfc/rfc9113#section-8.2.3)).
- Extended CONNECT (WebSocket di atas HTTP/2) tidak ditawarkan, sehingga browser membuka WebSocket di koneksi HTTP/1.1 sendiri. Trailer tidak diteruskan, jadi gRPC belum didukung.

### `rakitrad`

- Migrasi `0014` menambah tabel `certificates`: satu baris per domain, berisi `CertificateId`, rantai PEM, private key yang di-*seal* dengan master key ([ADR 0008](0008-secret-encryption.md), tujuan kunci baru, id domain di AAD), dan masa berlaku. Baris ikut terhapus bersama domainnya.
- Yang menulis tabel ini baru ada di 5.4. Di 5.3 hanya repository dan pengirimnya, yang dites dengan sertifikat buatan test.

### Redirect

- Urutannya: pemeriksaan request (5.2), pencocokan route, lalu redirect. Host tanpa route tetap 404.
- HTTP→HTTPS: 308 ke `https://<host><path dan query>` bila host tercakup sertifikat yang sedang berlaku. Port tidak ditulis, karena port publiknya 443. Jalur `/.well-known/acme-challenge/` dikecualikan di 5.4.
- Domain dengan `redirect_to` dijawab 308 ke domain tujuan, langsung dengan skema akhirnya, jadi `http://www.example.com` hanya sekali pindah. Tujuan HTTP memakai port yang dipakai pengunjung, kecuali 443. Tujuan harus domain persis milik app yang sama yang tidak punya `redirect_to` sendiri, sehingga rantai dan lingkaran tidak bisa dibuat. Domain yang masih menjadi tujuan tidak bisa dihapus.
- Request HTTPS tidak pernah diarahkan ke HTTP. Selama domain tujuan belum punya sertifikat yang berlaku, request HTTPS dilayani app seperti biasa.
- `redirect_to` masuk route table, jadi API, CLI, dan `PROTOCOL_VERSION` ikut berubah di 5.3e. Di table, isinya nomor route tujuan dan bukan namanya, supaya 2.000 domain dengan nama terpanjang tetap muat dalam satu frame 1 MiB. Table yang nomornya tidak menunjuk hostname persis milik app yang sama tanpa `redirect_to` ditolak utuh.

### Header default

- Ditambahkan ke setiap jawaban app dan halaman proxy yang belum punya header itu, kecuali jawaban `101` dan `304`. Browser memperbarui header halaman tersimpan dari jawaban `304`, jadi default di sana akan menimpa nilai dari app. App yang mengirim `Strict-Transport-Security: max-age=0` karena itu tetap bisa mematikan HSTS.
- HSTS hanya dikirim lewat HTTPS dengan sertifikat yang berlaku, dan hanya pada jawaban app dan redirect. Halaman error proxy tidak membawanya, karena itu akan menyalakan lagi HSTS yang sudah dimatikan app.

## Konsekuensi

- **Lebih mudah**:
  - ACME di 5.4 cukup menulis baris `certificates`; pengiriman, penyimpanan, dan pemakaiannya sudah ada.
  - Situs HTTPS tetap hidup saat `rakitrad` mati, dan proxy yang kehilangan disk-nya menerima semua sertifikat lagi paling lambat 30 detik kemudian.
- **Lebih sulit**:
  - Siapa pun yang membaca disk server sebagai root atau `rakitra-proxy`, atau mendapat salinannya, mendapat private key TLS. Setelah kejadian seperti itu semua sertifikat harus dicabut dan diterbitkan ulang. `--state-dir` proxy tidak boleh ikut backup yang tidak terenkripsi.
  - Proxy yang dibobol bisa membaca semua private key. Itu juga berlaku untuk pilihan B1, karena key harus ada di memorinya.
  - HSTS bertahan 1 tahun di browser pengunjung. Domain yang pindah dari Rakitra ke server tanpa HTTPS tidak bisa dibuka pengunjung lama. App bisa mematikannya lebih dulu dengan `max-age=0`.
  - 308 boleh disimpan browser tanpa batas waktu. Karena itu redirect dikirim dengan `Cache-Control: no-cache`, sehingga browser bertanya lagi setiap kali dan arah redirect bisa diubah tanpa membuat pengunjung lama berputar.
  - Client tanpa SNI dan pemeriksa yang membuka `https://<IP>` selalu gagal.
  - `aws-lc-rs` membawa kode C dan assembly (AWS-LC), jadi build proxy kini butuh compiler C, dan build musl butuh `musl-gcc` seperti `rakitrad`. Jaminan memory safety Rust tidak mencakup kode itu. `ring` juga berisi C dan assembly, jadi ini tidak berbeda di antara keduanya.
- **Dokumen**: [03-proxy](../03-proxy.md), [02-runtime](../02-runtime.md#anggaran-resource), [08-data](../08-data.md), [coding-standards](../dev/coding-standards.md), dan [roadmap 5.3](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01) diperbarui bersama langkah yang mengubahnya.
- **Test dan CI**:
  - Sertifikat: PEM rusak, key yang tidak cocok, host yang tidak tercakup, rantai terlalu panjang, kedaluwarsa, symlink, file rusak saat start, dan penulisan yang gagal. Target fuzz untuk pesan sertifikat.
  - TLS dengan client rustls sungguhan: SNI persis, wildcard, tidak dikenal, dan kosong; handshake yang diam; 421; penggantian sertifikat tanpa memutus koneksi.
  - HTTP/2: semua batas per stream, rapid reset, dan h2spec. `testssl.sh` dijalankan sekali secara lokal dan hasilnya dicatat, bukan gate.
  - `just budget` mengukur RSS dengan beban TLS dan HTTP/2, dan ukuran binary ≤ 6 MiB.

## Alternatif yang ditolak

- **`ring`**: binary-nya sekitar 2 MiB lebih kecil, dan semula dipilih karena itu. rustls menandai provider-nya *deprecated* sejak 0.23.48, dan `ring` tidak punya pertukaran kunci pasca-kuantum, sehingga lalu lintas yang direkam hari ini bisa dibuka kalau komputer kuantum yang cukup besar kelak ada. `ring` juga menarik `getrandom` 0.2 di samping 0.4.
- **Sertifikat *self-signed* default** untuk SNI yang tidak dikenal: handshake berhasil, tetapi browser tetap menolaknya dan pemindai mendapat jawaban.
- **Redirect HTTPS untuk semua domain sejak awal**: domain yang sertifikatnya belum terbit menjadi tidak bisa dibuka.
