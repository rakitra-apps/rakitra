# 0017 · `rakitra-proxy`: route table, `proxy.sock`, dan penerusan HTTP/1.1

- **Status**: Diterima
- **Tanggal**: 2026-12-17
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-17 untuk tiga keputusan awal 5.1: HTTP/2 pindah ke 5.3 (bersama TLS ALPN), reload atomik memakai `std::sync::RwLock<Arc<…>>` tanpa `arc-swap`, dan route table dibatasi frame IPC 1 MiB. Sisa ADR ini, termasuk jawaban `"failed"` dan batas binary 3 MiB di `just budget`, disetujui owner pada 2026-12-18.
- **Memperbarui**: [01-architecture](../01-architecture.md#komunikasi-antar-binary) (proxy config), [ADR 0002](0002-ipc-wire-format.md) (link `proxy.sock`)

## Konteks

Langkah 5.1 membuat binary `rakitra-proxy`: satu-satunya proses yang menerima trafik dari internet dan meneruskannya ke app yang listen di `127.0.0.1:<port>` ([02-runtime](../02-runtime.md)). [01-architecture](../01-architecture.md#komunikasi-antar-binary) sudah menetapkan arah besarnya: `rakitrad` mendorong route table lengkap yang berversi lewat `/run/rakitra/proxy/proxy.sock`, proxy menyimpan *last known good config* di disk, dan reload terjadi tanpa memutus koneksi. [ADR 0002](0002-ipc-wire-format.md) sudah menetapkan format wire dan cek UID peer di link itu. Yang belum diputuskan:

- isi route table dan aturan validasinya;
- pesan IPC di `proxy.sock`, dan bagaimana `rakitrad` tahu proxy perlu dikirimi table lagi;
- tempat dan format config terakhir di disk, dan perilaku proxy tanpa config;
- cara mencocokkan request ke route, dan header yang diubah saat meneruskan;
- batas waktu dan batas jumlah koneksi yang berlaku sejak 5.1.

Batasan:

- Anggaran RAM `rakitra-proxy` ≤ 15 MB ([02-runtime](../02-runtime.md#anggaran-resource)).
- Tanpa dependensi baru. 5.1 hanya memakai hyper (fitur `http1`, `server`, `client`), `hyper-util`, `http-body-util`, dan tokio yang sudah ada di `Cargo.lock`. HTTP/2 butuh crate `h2` dan baru berguna lewat TLS, jadi pindah ke 5.3 (keputusan owner).
- Perlindungan protokol yang lengkap (request smuggling, header ganda, batas ukuran, slowloris) adalah 5.2. 5.1 hanya memasang batas dasar supaya proxy tidak bisa ditahan tanpa batas.
- Port 80 butuh `CAP_NET_BIND_SERVICE`, yang dipasang unit systemd di 6.1. Sampai saat itu alamat listen bisa diatur lewat argumen.

## Pilihan yang dipertimbangkan

### A. Urutan route table

1. **Proxy menolak revisi yang lebih lama.** Melindungi dari table basi yang datang terlambat, tetapi `rakitrad` harus menyimpan nomor revisi secara persisten. Kalau nomor itu hilang atau mundur (restore backup, database baru), proxy menolak semua table baru dan route tidak pernah diperbarui lagi.
2. **Satu pengirim, yang terakhir datang yang berlaku.** `rakitrad` mengirim table dari satu task saja, satu koneksi pada satu waktu, sehingga urutan kirim sudah pasti. Revisi hanya untuk log dan status. Tidak ada state yang bisa macet.

### B. Kapan `rakitrad` mengirim ulang

1. **Tanya status dulu, kirim kalau berbeda.** Butuh pembanding (revisi atau digest) yang stabil antar restart kedua proses.
2. **Kirim table lengkap saat ada perubahan, saat `rakitrad` start, dan berkala setiap 30 detik.** Proxy membandingkan table yang datang dengan table aktif, dan tidak menukar atau menulis disk kalau isinya sama. Proxy yang baru restart memakai config terakhir di disk, lalu paling lambat 30 detik kemudian menerima table terbaru.

### C. Reload atomik

1. **`arc-swap`.** Baca tanpa lock, tetapi dependensi baru.
2. **`std::sync::RwLock<Arc<RouteTable>>`.** Setiap request mengambil lock baca sebentar untuk menyalin `Arc`, lalu melepasnya sebelum `.await` apa pun. Tulis hanya terjadi saat table berubah. Tanpa dependensi baru (keputusan owner).

### D. Alamat upstream

1. **Alamat bebas (`host:port`).** Fleksibel, tetapi table yang rusak atau `rakitrad` yang dibobol bisa membuat proxy menyambung ke alamat mana pun di jaringan (SSRF).
2. **Hanya `127.0.0.1` dengan port dari range app (20000–29999).** Sama dengan tempat app listen ([02-runtime](../02-runtime.md)). Upstream lain (socket Unix, worker di 8.x) ditambahkan sebagai varian baru dengan ADR-nya sendiri.

## Keputusan

Pilihan A2, B2, C2, dan D2, dengan aturan berikut.

### Route table

```json
{
  "revision": 42,
  "routes": [
    {
      "app_id": "0193…",
      "host": "example.com",
      "path_prefix": "/",
      "strip_prefix": false,
      "upstreams": [{"loopback": 20001}]
    },
    {
      "app_id": "0193…",
      "host": "*.example.com",
      "path_prefix": "/api",
      "strip_prefix": true,
      "upstreams": []
    }
  ]
}
```

- `revision` (`u64`) dipilih `rakitrad`: penghitung yang naik setiap kali table berubah, mulai dari 1 setiap `rakitrad` start. Proxy tidak memakainya untuk mengurutkan.
- `app_id` (`AppId`) hanya untuk log.
- `host` adalah `DomainHost` dengan ejaan yang sama seperti API domain: hostname kanonik (`example.com`) atau wildcard (`*.example.com`), sesuai tabel `domains` ([08-data](../08-data.md)). Wildcard mewakili tepat satu label paling kiri.
- `path_prefix` diawali `/`, paling panjang 256 byte, hanya berisi huruf, angka, `-`, `.`, `_`, `~`, dan `/`, tanpa `//`, tanpa segmen `.` atau `..`, dan tanpa `/` di akhir kecuali prefix `/` itu sendiri. Tabel `domains` belum punya kolom path, jadi `rakitrad` di 5.1 selalu mengirim `/`. Model ini menyiapkan routing path prefix di [03-proxy](../03-proxy.md).
- `strip_prefix` membuang prefix dari path sebelum diteruskan. Path yang tersisa kosong menjadi `/`.
- `upstreams` berisi 0 sampai 16 upstream `{"loopback": <AppPort>}` tanpa duplikat. Route tanpa upstream (app tanpa instance live) tetap dikirim, supaya pengunjung mendapat 503 dan bukan 404.
- `redirect_to` (opsional, ditambahkan di 5.3e) adalah nomor route tujuan di table yang sama, dihitung dari 0 ([ADR 0018](0018-proxy-tls.md#redirect)).
- Paling banyak 10.000 route, dan pasangan `(host, path_prefix)` harus unik. Table yang melanggar aturan apa pun ditolak utuh. Proxy tidak pernah memakai sebagian table.
- Table harus muat dalam satu frame 1 MiB (kira-kira 5.000 route dengan host panjang). `rakitrad` yang membangun table lebih besar mencatat error yang jelas dan tetap memakai table sebelumnya (keputusan owner).
- Semua struct memakai `deny_unknown_fields` dan aturan pesan di [ADR 0002](0002-ipc-wire-format.md#keputusan). Aturan validasi ditegakkan saat parsing (newtype `RouteTable`), sehingga table dari IPC dan dari disk lewat jalur yang sama.

### `proxy.sock`

- Proxy berjalan sebagai user `rakitra-proxy`, jadi tidak bisa membuat apa pun di `/run/rakitra` (milik root). Direktori `/run/rakitra/proxy/` dibuat installer (tmpfiles.d, 6.1), milik `rakitra-proxy:rakitrad` dengan mode `2750`, sama dengan pola direktori API `rakitrad` ([01-architecture](../01-architecture.md#komunikasi-antar-binary)). Bit setgid membuat socket (`0660`) mewarisi grup `rakitrad`, tanpa proxy menjadi anggotanya.
- Proxy menolak start kalau direktori itu bukan miliknya, dicapai lewat symlink, terbuka untuk user lain, bisa ditulis grupnya, atau memberi izin ke grup tanpa setgid atau ke grup selain `rakitrad` (dicari di `/etc/group`). Direktori yang dibuat proxy sendiri (untuk pengembangan) bermode `0700`. Argumen `--socket-dir`, file lock `proxy.lock`, dan hanya socket yang dibuatnya sendiri yang dihapus saat berhenti.
- Proxy hanya melayani UID `rakitrad` (`--allowed-uid`; nilai `0` ditolak), dan `rakitrad` hanya bicara ke server ber-UID `rakitra-proxy` (`--proxy-uid`), seperti di [ADR 0002](0002-ipc-wire-format.md#keputusan).
- Batas link: frame 1 MiB, batas waktu 5 detik per frame, dan satu koneksi IPC dilayani pada satu waktu. Koneksi berikutnya menunggu di backlog socket.
- Pesan (`rakitra_ipc::proxy`):
  - `{"apply_routes": <route table>}` → `{"applied": {"revision": …, "changed": true|false}}`. `changed: false` berarti isinya sama dengan table aktif, jadi tidak ada yang ditukar atau ditulis.
  - `"status"` → `{"status": {"revision": … | null, "routes": …}}`. Untuk `just system`, test, dan diagnosa. `null` berarti proxy belum punya table.
  - `"failed"` menjawab `apply_routes` yang table-nya valid tetapi tidak bisa ditulis ke disk. Table aktif tidak berubah, dan `rakitrad` mengulangnya seperti gagal kirim. Alasannya hanya ada di log proxy, supaya path dan error sistem file tidak keluar lewat socket.
- Table yang tidak valid ditolak dengan penolakan `invalid_message` dari ADR 0002. Table aktif tidak berubah.

### Config terakhir di disk

- File `routes.json` di `--state-dir` (default `/var/lib/rakitra-proxy/state`, milik `rakitra-proxy`, mode `0700`, di bawah induk `root:rakitra-proxy` `0750`, dibuat unit service di 6.1; proxy membuatnya sendiri bila belum ada). Proxy menolak start kalau direktori itu bukan miliknya, dicapai lewat symlink, atau terbuka untuk grup atau user lain, dengan cek jalur yang sama seperti direktori socket. Isinya route table persis seperti di IPC, dengan mode `0600`.
- Ditulis sebelum table baru dipakai: file sementara di direktori yang sama, `fsync`, `rename`, lalu `fsync` direktori. Kalau penulisan gagal, table baru tetap tidak dipakai dan `rakitrad` mendapat `"failed"`. Proxy tidak pernah memakai table yang belum ada di disk. Satu-satunya selisih terjadi bila `fsync` direktori gagal setelah `rename`: file sudah berisi table baru sementara memori masih table lama. Karena itu, setelah penulisan gagal, table berikutnya selalu ditulis walau rutenya sama dengan table aktif, dan revisinya ikut dipakai, sehingga file dan memori kembali sama.
- Saat start, proxy membaca file itu tanpa mengikuti symlink, menolak yang bukan file biasa milik proxy atau lebih besar dari 1 MiB, lalu memvalidasinya dengan parser yang sama.
- File yang tidak ada berarti proxy belum punya table. File yang rusak dicatat sebagai error dan juga diperlakukan sebagai belum punya table, tanpa dihapus (supaya bisa diperiksa). Proxy tetap start, karena menolak start justru mematikan semua situs.
- Selama belum punya table, setiap request dijawab 503.

### Pencocokan route

- Host diambil dari header `Host`. Request tanpa `Host`, dengan lebih dari satu `Host`, atau dengan URI bentuk absolut yang authority-nya berbeda dari `Host` dijawab 400.
- Port dan titik di akhir dibuang, lalu host diubah ke huruf kecil. Host yang bukan `Hostname` valid (termasuk alamat IP) tidak punya route.
- Host persis menang atas wildcard. Wildcard hanya cocok untuk tepat satu label tambahan: `*.example.com` cocok dengan `a.example.com`, tetapi tidak dengan `example.com` atau `a.b.example.com`.
- Di antara route untuk host itu, prefix terpanjang yang cocok di batas segmen menang: `/api` cocok dengan `/api` dan `/api/x`, tetapi tidak dengan `/apix`.
- Path dicocokkan apa adanya, tanpa decode percent-encoding dan tanpa normalisasi. Prefix hanya berisi karakter yang tidak pernah di-encode, jadi bentuk ter-encode tidak cocok dan jatuh ke route lain. Routing path prefix bukan batas akses: perlindungan akses ada di forward auth (fase berikutnya).
- Tidak ada route yang cocok: 404. Route tanpa upstream: 503. Upstream yang tidak bisa disambung atau tidak menjawab: 502 atau 504. Halaman error di 5.1 berupa teks pendek yang sama untuk semua host, tanpa daftar route atau detail upstream. Halaman yang lebih baik ada di 5.5.
- Upstream dipilih round robin per route. Health check aktif ada di 5.6.

### Penerusan

- Ke app memakai HTTP/1.1 lewat koneksi TCP ke `127.0.0.1:<port>`, dengan pool koneksi idle kecil per upstream.
- Header hop-by-hop (`Connection`, `Keep-Alive`, `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding`, `Upgrade`, dan header yang disebut di `Connection`) dibuang sebelum diteruskan ke dua arah.
- `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto`, `X-Real-IP`, dan `Forwarded` dari client dibuang. Proxy lalu menulis `X-Forwarded-For` dan `X-Real-IP` (IP peer TCP), `X-Forwarded-Host` (host request), dan `X-Forwarded-Proto` (`http` di 5.1, `https` setelah 5.3). Proxy adalah tepi jaringan, jadi tidak ada nilai dari client yang dipercaya.
- `Host` diteruskan apa adanya.
- WebSocket: hanya request `GET` dengan `Connection: upgrade` dan `Upgrade: websocket` yang di-upgrade. Upgrade lain (termasuk `h2c`) diteruskan sebagai request biasa tanpa header upgrade. Setelah app menjawab `101`, byte disalin ke dua arah.

### Batas dasar

| Batas | Nilai |
|---|---|
| Membaca header request | 10 detik |
| Koneksi client idle (keep-alive) | 60 detik |
| Menyambung ke upstream | 5 detik |
| Menunggu header jawaban upstream | 60 detik |
| WebSocket tanpa trafik ke dua arah | 1 jam |
| Koneksi client bersamaan | 1.024; koneksi berikutnya menunggu di backlog |
| Koneksi client bersamaan per IP (IPv6: per /64) | 256; kelebihannya ditutup ([amandemen 5.2b](#amandemen-52b)) |
| Head request dan head jawaban app | 32 KiB ([amandemen 5.2a](#amandemen-52a)) |
| Body request | 1 GiB ([amandemen 5.2b](#amandemen-52b)) |
| Laju upload minimum | 8 KiB per 30 detik ([amandemen 5.2b](#amandemen-52b)) |
| Laju minimum mengambil jawaban | 16 KiB per 60 detik ([amandemen 5.2d](#amandemen-52d)) |
| WebSocket bersamaan | 512, di dalam 1.024 di atas; upgrade berikutnya dijawab `503` ([amandemen 5.1c-2](#amandemen-51c-2)) |
| Koneksi idle per upstream | 8, dibuang setelah 30 detik |

### Proses

- Satu binary `bins/rakitra-proxy` dengan runtime tokio `current_thread`, sesuai 1 vCPU dan anggaran RAM.
- Argumen: `--listen <alamat>` (boleh diulang, default `0.0.0.0:80`), `--socket-dir`, `--state-dir`, `--allowed-uid`. IPv6 diaktifkan dengan `--listen [::]:80`; default-nya ditinjau lagi di 6.1 bersama unit service.
- Proxy menolak berjalan sebagai root. Hak bind port 80 datang dari `CAP_NET_BIND_SERVICE` di unit (6.1).
- Log memakai `tracing` dalam bahasa Inggris. Access log JSON belum ada di 5.1.
- Map yang key-nya berasal dari request memakai hasher bawaan std (SipHash), sesuai [03-proxy](../03-proxy.md#stack).

### Sisi `rakitrad`

- Satu task pengirim menerima sinyal "table berubah" lewat `tokio::sync::watch` (tidak bisa menumpuk). Pemicunya: domain ditambah atau dihapus, instance live berganti (deploy, rollback), app dihapus, dan start.
- Table dibangun dari `domains` dan `instances` dengan `role = 'live'`, diurutkan supaya isinya stabil. Instance `next` belum dikirim; pemindahan upstream tanpa downtime ada di 5.6.
- Gagal kirim (proxy mati, socket belum ada) dicatat sekali per rangkaian kegagalan, lalu diulang dengan backoff 1 sampai 30 detik. Pengiriman berkala 30 detik tetap berjalan.
- Kegagalan proxy tidak menggagalkan deploy atau perubahan domain. Deploy tetap berhasil, dan app terjangkau begitu table berikutnya sampai.

## Konsekuensi

- **Lebih mudah**:
  - Proxy tetap melayani situs saat `rakitrad` mati atau sedang di-upgrade, dan kembali benar sendiri paling lambat 30 detik setelah restart.
  - Tidak ada nomor revisi persisten yang bisa membuat route macet.
  - Table yang rusak tidak pernah dipakai sebagian. Validasinya satu jalur untuk IPC dan disk, sehingga satu target fuzz mencakup keduanya.
  - Proxy tidak bisa diarahkan ke alamat di luar loopback dan range port app.
- **Lebih sulit**:
  - Pengiriman berkala membangun dan mengirim table lengkap setiap 30 detik. Untuk 5.000 route itu sekitar 1 MiB per 30 detik lewat socket lokal, cukup murah. Kalau kelak berat, pilihan B1 bisa ditambahkan tanpa mengubah format.
  - Mengubah route table, termasuk menambah varian upstream, menaikkan `PROTOCOL_VERSION`, sehingga `rakitrad` dan proxy di-upgrade bersama.
  - Pengunjung HTTP/2 baru dilayani di 5.3. Sampai saat itu semua client memakai HTTP/1.1, yang didukung semua browser.
- **Dokumen**:
  - [01-architecture](../01-architecture.md#komunikasi-antar-binary): proxy config memakai `RwLock<Arc<…>>`, dan `proxy.sock` mengikuti pola helper.
  - [Roadmap 5.1](../roadmap/fase-1.md#m5--rakitra-proxy--acme-http-01): HTTP/2 pindah ke 5.3, dan sub-langkah 5.1a–5.1d.
  - [ADR README](README.md) mendaftarkan ADR ini.
- **Test dan CI**:
  - Validasi route table: semua aturan di atas, positif dan negatif, termasuk batas (10.000 route, 16 upstream, 256 byte, 1 MiB), duplikat, key ganda, dan field tak dikenal. Target fuzz `proxy_routes` untuk parser table.
  - Pencocokan: host persis vs wildcard, label ganda, port dan titik di akhir, huruf besar, alamat IP, prefix di batas segmen, prefix ter-encode, dan strip prefix sampai kosong. Ditambah property test bahwa hasilnya tidak bergantung pada urutan route di table.
  - Config di disk: tidak ada, rusak, symlink, bukan milik proxy, terlalu besar, dan gagal ditulis (table lama tetap aktif).
  - Penerusan, diuji dengan upstream palsu di loopback: header hop-by-hop dan `X-Forwarded-*` palsu dibuang, WebSocket, `h2c` tidak di-upgrade, upstream mati (502), lambat (504), dan route kosong (503).
  - `just budget` mengukur RSS `rakitra-proxy` setelah menerima table dan meneruskan request (≤ 15 MB).
  - `just system` di VM (5.1d): deploy app, tambah domain, lalu request lewat proxy sampai ke app.

## Amandemen 5.1c-2

Keputusan owner (2026-12-18), setelah review menemukan bahwa WebSocket yang diam bisa memakai seluruh 1.024 slot koneksi selama satu jam dan membuat request biasa menunggu di backlog:

- Paling banyak 512 WebSocket terbuka bersamaan. Slot dipegang sejak upgrade diminta sampai tunnel selesai, dan dilepas segera bila app tidak menjawab `101`.
- Request upgrade saat batas penuh dijawab `503` tanpa menghubungi app. Request biasa tetap dilayani, jadi paling sedikit 512 slot koneksi selalu tersisa untuknya.
- Proxy menulis peringatan paling banyak sekali per menit saat batas ini tercapai; penolakan lainnya masuk log debug.

## Amandemen 5.1d-1

Keputusan owner (2026-12-19), setelah review menemukan bahwa user yang boleh mengubah satu app bisa menambah domain sampai route table melewati frame 1 MiB. Setelah itu tidak ada table yang terkirim lagi, sehingga deploy app mana pun membuat proxy tetap menunjuk port lama:

- Satu server menampung paling banyak 2.000 domain (`rakitra_db::MAX_DOMAINS`). Domain berikutnya ditolak dengan kode error baru `409 domain_limit_reached`, dan route table tidak berubah.
- Dengan host terpanjang (253 byte) dan wildcard di semua domain, table 2.000 route sekitar 752 KiB, jadi selalu muat dalam satu frame. Test di `rakitrad` memeriksa batas ini.
- Batas ini dicek sekali, di transaksi yang menambah domain, satu-satunya jalur `INSERT` ke `domains`. Berbeda dengan batas env var ([ADR 0015](0015-env-file-and-app-logs.md#env-file)), tidak ada trigger migrasi: trigger tidak menolong database yang sudah diedit di luar Rakitra hingga melewati batas, dan untuk kasus itu `rakitrad` tetap mencatat kegagalan kirim sebagai peringatan sementara proxy memakai table terakhirnya. Kalau kelak ada jalur lain yang menambah domain (impor, restore per app), jalur itu wajib memakai cek yang sama atau menambahkan trigger.
- Menghapus app tidak memicu pengiriman table, karena app yang masih punya domain tidak bisa dihapus.

## Amandemen 5.2a

Keputusan owner (2026-12-19). hyper sudah menetapkan satu pembingkaian (*framing*) per request: `Transfer-Encoding` menang atas `Content-Length` dan koneksinya ditutup setelah jawaban, `Content-Length` yang berbeda-beda ditolak, dan proxy menulis ulang seluruh head ke app. Karena itu proxy tidak punya parser head sendiri. Aturan di bawah menutup yang masih lolos dari hyper:

- Head request dan head jawaban app paling besar tepat 32 KiB. Lewat dari itu: 431 untuk pengunjung, 502 untuk jawaban app.
- `TRACE` dan `CONNECT` dijawab 501. `TRACE` memantulkan header ke pengirim, dan proxy ini bukan forward proxy. Dipakai 501 karena 405 mewajibkan header `Allow`, sedangkan method yang diterima app tidak diketahui proxy.
- Dijawab 400:
  - `Transfer-Encoding` selain tepat satu `chunked`. hyper menerima `gzip, chunked`, sedangkan proxy membuang header itu, sehingga app akan menerima body terkompresi tanpa penanda.
  - `Authorization` atau `Content-Type` lebih dari satu, juga bila nilainya sama. `Host` ganda sudah ditolak sejak 5.1c.
  - `Connection` yang menyebut `Host`, `Content-Length`, atau `Transfer-Encoding`.
- Header request dengan garis bawah di namanya dibuang, seperti default nginx. CGI, WSGI, dan PHP menyamakan `X_Forwarded_For` dengan `X-Forwarded-For`, sehingga IP pengunjung bisa dipalsukan. App yang memang memakai nama header bergaris bawah harus menggantinya dengan tanda hubung.
- Jawaban penolakan di atas, termasuk untuk `Host` yang tidak ada, ganda, atau berbeda dengan target absolut, menutup koneksinya, sehingga byte sesudah request yang ambigu tidak pernah dibaca sebagai request baru.
- Pengecekan terjadi sebelum slot WebSocket diambil dan sebelum route dicari, sehingga jawabannya sama untuk semua host.

Ditambahkan saat implementasi, dari temuan review:

- Semua header `X-Forwarded-*` dari client dibuang, bukan hanya yang ditulis ulang proxy, sehingga `X-Forwarded-Port` atau `X-Forwarded-Prefix` juga tidak bisa dipalsukan.
- Header `Proxy` dibuang, karena CGI meneruskannya sebagai variabel `HTTP_PROXY` (*httpoxy*).
- Body `chunked` diteruskan untuk semua method. Sebelumnya hyper mengirim `GET` atau `HEAD` seperti itu ke app tanpa body.
- Koneksi ke app tidak dipakai ulang setelah request ber-body dengan method selain `POST`, `PUT`, atau `PATCH`. App yang menjawab tanpa membaca body itu akan membaca sisanya sebagai request berikutnya di koneksi yang sama, yang bisa milik pengunjung lain.

## Amandemen 5.2b

Keputusan owner (2026-12-19):

- **Ukuran body request: 1 GiB**, sama untuk semua app. Pengaturan per app menyusul. Body tidak pernah ditampung utuh di memori, jadi batas ini melindungi app dan disk-nya, bukan RAM proxy.
- **Laju upload minimum: 8 KiB per 30 detik**. Waktunya hanya berjalan selama proxy menunggu pengunjung. Aturan 60 detik tanpa satu byte pun (5.1) bisa diakali dengan mengirim satu byte per menit; aturan ini menutupnya.
- **256 koneksi per IP**, dihitung bersama untuk semua alamat listen, termasuk WebSocket. IPv6 dihitung per /64, karena satu pelanggan biasanya mendapat seluruh /64.

Pilihan saat implementasi:

- `Content-Length` di atas batas dijawab 413 sebelum route dicari, sehingga jawabannya sama untuk semua host dan app tidak dihubungi. Body `chunked` tidak punya panjang di awal, jadi app sudah menerima sebagian sebelum diputus. Potongan yang melewati batas tidak diteruskan, dan app melihat body yang tidak pernah selesai.
- Body yang terlalu lambat dijawab 408. Jawaban 400, 408, dan 413 menutup koneksi, karena sisa body mungkin masih dikirim.
- Keterbatasan: pengunjung yang masih mengirim body besar saat koneksi ditutup bisa melihat koneksi terputus (RST) alih-alih halaman 413. Membaca sisanya sampai habis berarti menerima trafik yang justru ditolak.
- Laju upload tidak ditegakkan selama jawaban app mengalir, dari header sampai akhir body-nya, supaya stream dua arah boleh berjeda. Selama itu pengunjung paling lama diam 1 jam, sama seperti WebSocket. Setelah jawaban selesai, sisa body kembali terkena laju minimum. Batas 1 GiB tetap berlaku; kalau terlewati setelah app menjawab, jawabannya terputus karena statusnya tidak bisa diubah lagi.
- Keterbatasan, sudah ada sejak 5.1: pengunjung yang membaca jawaban sangat lambat (satu tulisan kecil setiap kurang dari 60 detik) tetap memegang koneksinya. Head request berikutnya juga hanya terkena batas 60 detik itu, bukan 10 detik, selama app yang menjawab lebih awal belum membaca sisa body sebelumnya. Yang membatasi keduanya adalah jatah 256 koneksi per IP. (Bagian head sudah ditutup di 5.2c, dan pembaca lambat di 5.2d.)
- Koneksi di atas jatah IP ditutup tanpa jawaban, bukan dibiarkan menunggu, karena backlog dipakai bersama semua pengunjung. Peringatannya paling sering sekali per menit per alamat listen, dan tidak menyebut IP-nya.
- Keterbatasan: pengunjung di belakang satu NAT berbagi satu jatah. Load balancer di depan server juga terhitung satu IP.

Perbaikan yang menyertai, dari review 5.2a: body request yang dilepas setelah request berikutnya dimulai tidak lagi membuat koneksi dianggap idle selagi request itu dilayani.

## Amandemen 5.2c

Bukti untuk 5.2a dan 5.2b, ditulis sebagai byte mentah dan bukan lewat client HTTP:

- App palsu membaca request dengan parser sendiri yang ketat dan tidak memakai hyper. Request yang diselundupkan dikenali karena tidak membawa `X-Forwarded-*` dan `X-Real-IP` dari proxy.
- Kumpulan test berisi variasi `Transfer-Encoding` dan `Content-Length`, potongan `chunked` yang rusak, baris request yang janggal, dan request yang disembunyikan di dalam body. Setiap input dikirim utuh dan byte demi byte.
- Target fuzz `proxy_request` memakai harness yang sama. CI menjalankannya, bersama `proxy_routes`, bila PR menyentuh kode yang diuji.

Yang ditemukan fuzzing: bila app menjawab sebelum membaca seluruh body, lalu request berikutnya di koneksi itu cacat, hyper menulis jawaban 400 miliknya sebelum sisa body jawaban sebelumnya. Pengunjung menerima jawaban yang rusak. Ini hanya terjadi di koneksi pengunjung itu sendiri. Penyebabnya dua antrean tulis di hyper (head dan body terpisah). Di hyper 1.13.0 yang dipakai proxy, `100 Continue` untuk request berikutnya juga bisa mendahului sisa body itu. hyper 1.13.1 memperbaiki `100 Continue` ([hyper #4300](https://github.com/hyperium/hyper/pull/4300)), tetapi belum jawaban 400. Karena itu jawaban yang mendahului akhir body request-nya kini membawa `Connection: close`. Sisa body tetap diteruskan ke app dan jawaban tetap dikirim utuh, lalu koneksi ditutup, sehingga tidak ada request yang menyusul di belakangnya. Keterbatasan soal head request berikutnya di amandemen 5.2b ikut tertutup.

Alternatif yang ditolak: satu buffer tulis di hyper (`writev(false)`). Urutannya juga benar, tetapi buffer itu bisa tetap memegang puluhan KiB per koneksi idle setelah jawaban besar, dan itu tidak muat di anggaran RAM 15 MB.

## Amandemen 5.2d

Keputusan owner (2026-12-19): pengunjung yang mengambil jawaban terlalu lambat juga diputus, dengan laju minimum yang sama seperti upload. Ini menutup keterbatasan di amandemen 5.2b.

- **Pengunjung harus mengambil setiap 16 KiB berikutnya dalam 60 detik.** Waktunya hanya berjalan selama socket pengunjung penuh, yaitu saat kernel menolak tulisan proxy. App yang lambat dan stream yang lama diam tidak terhitung.
- Aturan 60 detik tanpa satu byte pun (5.1) punya tiga celah yang kini tertutup: mengambil sedikit setiap kurang dari 60 detik, mengirim satu byte body sambil tidak membaca, dan berhenti membaca saat app sedang diam di tengah jawaban. Yang terakhir sebelumnya tidak punya batas waktu sama sekali.
- Hitungannya per koneksi dan tidak mulai dari awal di setiap request, sehingga banyak jawaban kecil tidak memberi waktu tambahan. Tenggatnya juga berlaku untuk ujung jawaban yang masih menunggu pengunjung setelah app selesai.
- Koneksi ditutup di tengah jawaban, karena status sudah terkirim. Client melihat jawaban yang tidak lengkap.

Pilihan saat implementasi: lajunya sama dengan upload (8 KiB per 30 detik), tetapi jendelanya dua kali lebih panjang. Kernel baru melaporkan ruang kosong setelah sebagian besar buffer kirim terbaca, dan buffer itu bisa tumbuh sampai 4 MiB. Diukur di loopback: pengunjung yang stabil membaca 8 KiB per detik, sekitar 30 kali laju minimum, membuat proxy menunggu sampai 41 detik di antara dua tulisan. Jendela 30 detik akan memutusnya.

Keterbatasan:

- Karena jeda itu, pengunjung yang lebih cepat dari laju minimum pun bisa diputus bila buffer kirimnya sudah besar. Dihitung dari pengukuran di atas, batas nyatanya sekitar 5,5 KiB per detik untuk buffer 4 MiB, dan mendekati laju minimum untuk buffer kecil. Selama app mengalirkan jawaban, aturan 60 detik dari 5.1 sudah berakibat sama; yang baru adalah saat app sedang diam. Menyamakannya butuh batas ukuran buffer kirim kernel, yang menurunkan throughput unduhan di jaringan berlatensi tinggi.
- Yang diukur adalah byte yang diterima kernel, bukan yang sudah dibaca pengunjung. Jawaban yang muat di buffer kernel dianggap terkirim, dan kernel yang mengurus sisanya setelah koneksi ditutup.
- Client yang baru membaca jawaban setelah selesai mengirim body besar diputus bila app sudah menjawab lebih banyak daripada yang muat di buffer, dan client itu tidak membaca selama 60 detik.
- WebSocket tidak terkena aturan ini; batasnya tetap 1 jam tanpa trafik dan 512 tunnel.

## Tambahan 2026-12-25: induk state milik root

Unit `rakitra-proxy` tidak bisa memakai `RestrictSUIDSGID=`: systemd lalu menjawab `openat2` dengan `ENOSYS`, padahal situs statis dibuka dengan `openat2`. Tanpa direktif itu, proxy yang sudah dikuasai penyerang bisa membuat file setuid di direktori state-nya, dan user lokal lain yang menjalankannya mendapat uid `rakitra-proxy` (termasuk private key TLS). Karena itu state dipindah ke `/var/lib/rakitra-proxy/state`, dan induknya milik `root:rakitra-proxy` mode `0750`: user lain tidak bisa masuk, dan proxy tidak bisa mengubah mode induknya. System test `units` memeriksa kedua mode itu.

Yang tidak tercakup: di OpenRC tidak ada sandbox, jadi proxy yang dikuasai masih bisa menulis file setuid di `/tmp` atau `/var/tmp`, seperti service lain tanpa sandbox.
