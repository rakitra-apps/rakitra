# 03 · rakitra-proxy

Bukan pengganti Traefik secara umum. Cakupannya hanya yang dipakai platform sekelas Dokploy, dan bisa dikonfigurasi langsung dari `rakitrad` tanpa label Docker atau file YAML.

## Routing & trafik

- Routing berdasarkan host + path prefix (opsional strip prefix)
- Redirect HTTP→HTTPS, www↔non-www
- HTTP/1.1, HTTP/2, WebSocket
- Load balancing (round robin) ke beberapa replika + health check
- Serve static file langsung (dengan precompressed gzip/brotli)
- Security headers default (HSTS, X-Content-Type-Options, dll.), custom headers
- Basic auth, IP allow/deny list, rate limit per IP, batas ukuran body
- Halaman maintenance & error
- Access log terstruktur (JSON) yang bisa dibaca dari UI

### Yang sudah berjalan (5.1c)

Aturan lengkapnya ada di [ADR 0017](adr/0017-proxy-config.md#pencocokan-route). Beberapa detail yang dipilih saat implementasi:

- Proxy mendengarkan pengunjung di setiap `--listen` (boleh diulang, default `0.0.0.0:80`). Alamat yang gagal di-bind menghentikan start sebelum `proxy.sock` dibuat.
- Pemilihan host terjadi sebelum pemilihan prefix. Kalau host persis punya route, wildcard tidak dipakai lagi untuk host itu, juga saat tidak ada prefix yang cocok: `a.example.com` dengan route `/api` saja menjawab 404 untuk `/`, walau `*.example.com` punya route `/`.
- Pemetaan error: upstream yang menolak sambungan atau memutus pertukaran dijawab 502, upstream yang tidak tersambung dalam 5 detik atau tidak mengirim header jawaban dalam 60 detik dijawab 504. Waktu jawaban 60 detik itu baru dihitung setelah body request selesai dikirim, jadi upload yang lama tidak terhitung. Body request yang terputus dari sisi pengunjung dijawab 400, yang terlalu besar 413, dan yang dikirim terlalu lambat 408. Ketiganya menutup koneksi dan tidak dianggap kegagalan app. Halamannya teks pendek (`text/plain`, `nosniff`) yang sama untuk semua host.
- Kegagalan app dicatat sebagai peringatan paling sering sekali per 10 detik per port, sisanya masuk log debug, supaya pengunjung tidak bisa membanjiri journal.
- Koneksi ke app dipakai ulang hanya setelah body request dan body jawaban sama-sama selesai, dan tidak pernah setelah request ber-body dengan method selain `POST`, `PUT`, atau `PATCH`: app boleh menjawabnya tanpa membaca body, lalu sisanya terbaca sebagai request pengunjung berikutnya. Kalau app menutup koneksi simpanan tepat saat request akan dikirim, request yang belum terkirim dicoba sekali lagi di koneksi lain, jadi pengunjung tidak mendapat 502 karena koneksi basi.
- Head (baris pertama dan semua header) paling besar tepat 32 KiB dan 100 header, di dua arah. Request yang melewatinya dijawab 431, jawaban app yang melewatinya dijawab 502. Trailer dibatasi sama, dan tidak diteruskan.
- Request yang bisa dibaca berbeda oleh proxy dan app ditolak sebelum routing, dan header dengan garis bawah dibuang ([amandemen 5.2a](adr/0017-proxy-config.md#amandemen-52a)). Alasan penolakan masuk log debug, tanpa isi header.
- App hanya boleh memercayai `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto`, dan `X-Real-IP`, yang selalu ditulis proxy. Header IP lain, seperti `X-Client-IP`, `True-Client-IP`, atau `CF-Connecting-IP`, diteruskan apa adanya karena sah bila ada CDN di depan, jadi pengunjung yang tersambung langsung bisa memalsukannya.
- Waktu baca header (10 detik) dihitung dari awal koneksi dan dari byte pertama setelah koneksi idle. Waktu idle (60 detik) dihitung sejak body jawaban terakhir selesai diserahkan ke koneksi. Request yang sedang dilayani tidak terkena keduanya.
- Saat koneksi sudah 1.024, proxy berhenti menerima koneksi baru, sehingga koneksi berikutnya menunggu di backlog kernel. Peringatannya dicatat paling sering sekali per menit per alamat listen, supaya banjir koneksi tidak menjadi banjir log.
- Satu alamat IP (untuk IPv6: satu jaringan /64) paling banyak punya 256 dari koneksi itu, dan kelebihannya langsung ditutup tanpa jawaban ([amandemen 5.2b](adr/0017-proxy-config.md#amandemen-52b)). Pengunjung di belakang satu NAT, atau semua pengunjung bila ada load balancer di depan server, berbagi satu jatah.
- Body request paling besar 1 GiB untuk semua app, dan diteruskan sambil mengalir tanpa ditampung. `Content-Length` yang lebih besar dijawab 413 sebelum app dihubungi; body `chunked` dihitung sambil lewat dan diputus begitu melewati batas.
- Pengunjung harus mengirim setiap 8 KiB body berikutnya dalam 30 detik. Yang dihitung hanya waktu proxy menunggu pengunjung, jadi app yang membaca lambat tidak membuat pengunjung diputus oleh aturan ini. Selama jawaban app masih mengalir, body boleh diam sampai 1 jam, supaya stream dua arah tidak terputus.
- Pengunjung harus mengambil setiap 16 KiB jawaban berikutnya dalam 60 detik ([amandemen 5.2d](adr/0017-proxy-config.md#amandemen-52d)). Yang dihitung hanya waktu socket pengunjung penuh, jadi app yang menjawab lambat atau stream yang lama diam tidak membuat pengunjung diputus. Aturan ini tetap berlaku saat app sedang diam dan saat pengunjung masih mengirim body. Jawabannya terputus, karena statusnya sudah terkirim. Setelah unduhan cepat yang membuat buffer kernel besar, batas nyatanya bisa naik sampai sekitar 5,5 KiB per detik.
- Jawaban yang dimulai sebelum body request-nya selesai dibaca membawa `Connection: close`: sisa body tetap diteruskan ke app dan jawabannya tetap utuh, tetapi request berikutnya butuh koneksi baru ([amandemen 5.2c](adr/0017-proxy-config.md#amandemen-52c)).
- App yang sudah menjawab, atau yang pengunjungnya sudah pergi, tetapi tidak membaca sisa body request selama 60 detik kehilangan koneksi itu. Tanpa batas ini request tersebut memegang jatahnya selama app membiarkan koneksinya terbuka.
- Saat berhenti, proxy menutup listener, menutup koneksi yang idle, lalu menunggu request yang sedang berjalan paling lama 10 detik.
- Request yang sedang dilayani ditutup kalau tidak ada satu byte pun yang lewat (dibaca dari atau ditulis ke pengunjung) selama 60 detik, misalnya client yang berhenti mengirim body atau berhenti membaca jawaban. Batas ini tidak berlaku saat proxy menunggu app: menunggu header jawaban (diatur waktu jawaban di atas) atau menunggu potongan body jawaban berikutnya, supaya stream seperti Server-Sent Events yang lama diam tidak terputus. App yang membaca body request sangat lambat tetap bisa memicu batas ini. Pengunjung yang tidak mengambil jawaban punya batas sendiri di atas, yang tetap berjalan selama menunggu app.
- WebSocket: hanya `GET` HTTP/1.1 tanpa body dengan token `upgrade` di `Connection` dan `websocket` di `Upgrade` (huruf besar-kecil tidak berpengaruh) yang di-upgrade. Upgrade lain, termasuk `h2c`, diteruskan sebagai request biasa tanpa header upgrade. Jawaban `101` dari app hanya diterima untuk upgrade WebSocket yang diminta; selain itu pengunjung mendapat 502. App yang menolak upgrade (misalnya 403) dijawab biasa dan koneksi tetap HTTP.
- Setelah `101`, byte disalin ke dua arah tanpa diperiksa, dengan buffer 2 KiB per arah supaya WebSocket yang diam tetap murah. Koneksi WebSocket ke app tidak pernah dipakai ulang, dan tetap dihitung dalam batas 1.024 koneksi sampai tunnel selesai. Paling banyak 512 WebSocket terbuka bersamaan; upgrade berikutnya dijawab `503` tanpa menghubungi app, sehingga request biasa selalu punya sisa slot.
- Tunnel ditutup setelah 1 jam tanpa byte ke arah mana pun, atau segera setelah kedua sisi menutup. Saat proxy berhenti, tunnel ditutup segera tanpa menunggu 10 detik, karena WebSocket bisa hidup berjam-jam; client WebSocket diharapkan menyambung ulang.

### Panel (5.7c)

Route dengan upstream `"panel"` (tanpa `app_id`, tanpa redirect, tanpa strip, upstream tunggal; paling banyak satu per table) diteruskan ke `panel.sock` di `--panel-dir` (bawaan `/run/rakitra/panel`, sama dengan flag `rakitrad`) ([ADR 0022](adr/0022-panel-mode.md)). Detailnya:

- Hanya lewat HTTPS. Request HTTP biasa ke host panel dijawab 308 ke `https://` tanpa menghubungi `rakitrad`.
- Satu koneksi untuk satu request: `rakitrad` menjawab satu request lalu menutup, jadi koneksi panel tidak pernah disimpan untuk dipakai ulang.
- Header `X-Real-IP` ditulis proxy seperti untuk app (nilai dari client dibuang), dan itulah IP yang dipercaya `rakitrad` di `panel.sock`.
- Socket tidak ada atau tidak menjawab: 502. Proxy yang dijalankan tanpa route panel tidak membuka koneksi apa pun ke socket itu.
- `PROTOCOL_VERSION` naik ke 12.

### Sisi `rakitrad` (5.1d)

Aturan lengkapnya ada di [ADR 0017](adr/0017-proxy-config.md#sisi-rakitrad). Detail yang dipilih saat implementasi:

- `rakitrad` hanya mengirim route table kalau diberi `--proxy-uid <UID>`, yaitu UID user `rakitra-proxy` (nilai `0` ditolak). Tanpa opsi itu, start mencatat bahwa tidak ada table yang dikirim, sehingga belum ada app yang terjangkau lewat proxy. Installer (6.1) yang akan mengisinya. Socket proxy default-nya `/run/rakitra/proxy/proxy.sock`, dan bisa dipindah dengan `--proxy-socket <PATH>` (absolut, tanpa `.` atau `..`). Dengan `--proxy-uid`, `rakitrad` juga membuka `panel.sock` di `--panel-dir <DIR>` (bawaan `/run/rakitra/panel`; direktori `2750 rakitrad:rakitra-proxy`) yang hanya melayani uid proxy ([ADR 0022](adr/0022-panel-mode.md)). Tanpa `--proxy-uid`, socket itu tidak dibuat.
- Setiap domain menjadi satu route untuk seluruh host (prefix `/`, tanpa strip) ke port instance live app-nya. Domain dari app yang belum punya instance live tetap dikirim tanpa upstream, sehingga pengunjungnya mendapat 503, bukan 404.
- Table dikirim saat start, sesaat setelah domain ditambah atau dihapus, sesaat setelah instance go live (deploy atau rollback), dan setiap 30 detik. Menghapus app tidak perlu memicu pengiriman: app yang masih punya domain tidak bisa dihapus, jadi route table tidak berubah karenanya.
- Revisi mulai dari 1 di setiap start `rakitrad` dan hanya naik bila isi table berubah. Pengiriman berkala dengan isi yang sama membawa revisi yang sama, dan proxy menjawabnya `changed: false`.
- Gagal kirim, termasuk proxy yang menjawab `failed`, proxy ber-UID lain, atau database yang gagal dibaca, dicatat sebagai peringatan sekali per rangkaian kegagalan; kegagalan berikutnya masuk log debug, dan pulihnya dicatat sekali. Jeda percobaan ulang 1, 2, 4, 8, 16, lalu 30 detik. Perubahan domain atau deploy di tengah jeda langsung memicu percobaan baru.
- Satu server menampung paling banyak 2.000 domain ([amandemen 5.1d-1](adr/0017-proxy-config.md#amandemen-51d-1)), sehingga table dengan host terpanjang pun hanya sekitar 752 KiB, di bawah batas frame 1 MiB. Kalau table tetap tidak bisa dikirim (misalnya domain ditambahkan langsung ke database), kegagalannya dicatat seperti kegagalan lain dan proxy tetap memakai table terakhirnya.

### TLS (5.3b)

Rancangan lengkapnya ada di [ADR 0018](adr/0018-proxy-tls.md). Sertifikat disimpan dan dikirim `rakitrad` ([di bawah](#pengiriman-sertifikat-dari-rakitrad-53d)), tetapi baru ada setelah ACME (5.4). Detail yang dipilih saat implementasi:

- Proxy menerima HTTPS di setiap `--listen-tls` (boleh diulang, default `0.0.0.0:443`), dengan aturan bind yang sama dengan `--listen`. Lewat ALPN ditawarkan HTTP/2 dan HTTP/1.1.
- Sertifikat disimpan satu file per domain di `certificates/` di bawah `--state-dir`. Isinya termasuk private key tanpa enkripsi, jadi `--state-dir` proxy tidak boleh ikut backup yang tidak terenkripsi. Direktori yang bukan milik proxy, bisa dibuka user lain, atau berupa symlink menghentikan start. File yang rusak atau hilang, saat start maupun saat proxy berjalan, dicatat sekali dan dilewati, lalu diminta lagi ke `rakitrad`. File yang gagal dibaca karena gangguan sistem (mis. kehabisan file descriptor) tetap dicoba lagi untuk pengunjung berikutnya, dan juga diminta lagi ke `rakitrad`. Saat penulisan gagal, file sementaranya dihapus; bila penghapusan itu juga gagal, log menyebutkannya.
- Handshake yang gagal (SNI tidak dikenal atau kosong, versi TLS lama, bukan TLS sama sekali) hanya masuk log debug, supaya pemindai tidak membanjiri journal.
- Handshake harus selesai dalam 10 detik dan memakai slot koneksi sejak diterima. Waktu baca header baru dihitung setelahnya.
- Request untuk host di luar sertifikat koneksinya dijawab 421, sebelum route dicari. Sertifikat `*.example.com` hanya berlaku untuk satu label di bawahnya.
- Sertifikat yang diganti berlaku untuk koneksi berikutnya; koneksi yang sudah terbuka tidak diputus.

### Pengiriman sertifikat dari `rakitrad` (5.3d)

- Task yang mengirim route table juga mengirim sertifikat, pada pemicu yang sama dan hanya setelah table diterima. Setiap putaran mengirim daftar lengkap host dan id sertifikat, lalu sertifikat yang dijawab kurang, satu per satu. Proxy yang kehilangan file sertifikatnya mendapat gantinya paling lambat di putaran 30 detik berikutnya.
- Perubahan domain atau deploy di tengah pengiriman tidak menunggu sertifikat yang tersisa: table baru dikirim dulu, lalu sisanya dilanjutkan. Setiap putaran tetap mengirim paling sedikit satu sertifikat.
- Private key dibuka dari database hanya saat sertifikatnya diminta. Sertifikat yang private key-nya tidak bisa dibuka, atau yang ditolak proxy, dicatat sekali sebagai peringatan dan tidak dicoba lagi sampai domainnya mendapat sertifikat baru atau `rakitrad` di-restart. Sertifikat lain tetap dikirim.
- Kegagalan lain (proxy tidak terjangkau, gagal menulis, database gagal dibaca) dicatat dan dicoba ulang dengan aturan jeda yang sama seperti route table, dengan catatan dan hitungan jeda yang terpisah dari table. Sertifikat yang gagal ditulis proxy tidak menahan sertifikat berikutnya; setelah 8 kegagalan berturut-turut, sisanya menunggu putaran berikutnya.

### HTTP/2 (5.3c)

Rancangan dan angkanya ada di [ADR 0018](adr/0018-proxy-tls.md#http2). Detail yang dipilih saat implementasi:

- HTTP/2 hanya ada di TLS. Request-nya melewati pemeriksaan, pemilihan route, dan penerusan yang sama dengan HTTP/1.1, dan app tetap menerima HTTP/1.1.
- Setiap stream punya batas waktunya sendiri: 8 KiB body berikutnya dalam 30 detik, 16 KiB jawaban berikutnya dalam 60 detik, dan 60 detik tanpa satu byte pun. Seperti di HTTP/1.1, batas terakhir tidak berlaku selama proxy menunggu app. Stream yang melanggar diputus dengan `RST_STREAM`, dan request lain di koneksi yang sama berjalan terus.
- Stream yang tertahan oleh stream lain di koneksinya mendapat waktunya lagi:
  - Jawaban yang menunggu giliran di jaringan lambat, selama koneksinya mengambil sedikitnya 16 KiB jawaban dalam waktu itu. Waktunya diberikan lagi paling banyak lima kali berturut-turut, jadi jawaban yang dijeda di samping unduhan cepat tetap diputus setelah sekitar 6 menit.
  - Body yang tidak mendapat tempat karena empat body lain belum diambil app. Keempatnya memenuhi jendela terima koneksi (256 KiB). Penuh sebentar (kurang dari 1 detik) tidak dihitung.
- `Expect: 100-continue` tidak dijawab dengan `100` di HTTP/2, karena hyper belum menyediakannya. Client seperti curl mengirim body-nya sendiri setelah menunggu sebentar.
- Koneksi yang sama sekali tidak mengambil byte dari proxy ditutup seluruhnya, karena pesan apa pun, termasuk `RST_STREAM`, tidak bisa sampai lagi.
- Koneksi tanpa request ditutup setelah 60 detik dengan `GOAWAY`. Request yang sudah dalam perjalanan saat itu masih dilayani. `PING` tidak memperpanjang waktunya.
- Paling banyak 1.024 request dilayani bersamaan di seluruh proxy, dan 256 per alamat IP (untuk IPv6: satu jaringan /64), HTTP/1.1 dan HTTP/2 bersama. Kelebihannya dijawab 503, di HTTP/2 tanpa isi supaya jawaban yang tidak dibaca tidak menumpuk, dan dicatat sebagai peringatan paling sering sekali per menit. Pengunjung di belakang satu NAT atau load balancer berbagi satu jatah.
- Jawaban HTTP/2 yang menunggu dibaca pengunjung dijumlahkan untuk seluruh proxy. Setelah mencapai 2 MiB, setiap request hanya boleh menitipkan satu potongan jawaban pada satu waktu. Unduhan menjadi lebih lambat selama itu, tetapi tidak ada yang diputus dan tidak ada request yang menunggu request lain.
- Request yang dibatalkan pengunjung dihitung per koneksi, dan hitungannya berkurang satu setiap detik. Pada 200 pembatalan, koneksi diberi `GOAWAY`: request yang sedang berjalan tetap dijawab, dan browser memakai koneksi baru untuk request berikutnya. Pada 400, koneksi diputus. Kode pembatalannya tidak berpengaruh. Body yang dibatalkan di tengah jalan tidak pernah sampai ke app sebagai body yang lengkap, juga bila kodenya `NO_ERROR`. Request yang diputus proxy karena melewati batas waktu atau yang jawabannya diputus app tidak dihitung.
- Trailer dari app tidak diteruskan, jadi gRPC belum didukung. WebSocket tetap dibuka browser lewat koneksi HTTP/1.1.
- `just h2spec` menjalankan [h2spec](https://github.com/summerwind/h2spec) dalam mode ketat terhadap binary rilis lewat TLS.

### Redirect & security headers (5.3e)

Rancangannya ada di [ADR 0018](adr/0018-proxy-tls.md#redirect). Detail yang dipilih saat implementasi:

- Request HTTP ke domain yang punya sertifikat berlaku dijawab 308 ke alamat HTTPS yang sama, tanpa nomor port, jadi HTTPS harus terjangkau pengunjung di port 443. Path dan query dibawa apa adanya. Domain tanpa sertifikat, atau yang sertifikatnya belum berlaku atau sudah kedaluwarsa, tetap dilayani lewat HTTP. Tanpa `--listen-tls` tidak ada redirect ke HTTPS.
- Domain dengan `--redirect-to` dijawab 308 ke domain tujuannya: ke HTTPS bila sertifikat tujuan berlaku, selain itu ke HTTP, di port yang dipakai pengunjung (kecuali 443, yang tidak melayani HTTP). Pengunjung yang sudah memakai HTTPS tidak pernah dikirim ke HTTP. Selama tujuannya belum punya sertifikat yang berlaku, app menjawab langsung di domain asal.
- Redirect dikirim dengan `Cache-Control: no-cache`, jadi browser tidak terus memakai arah yang lama setelah redirect diubah atau dicabut.
- Redirect terjadi sebelum app dihubungi, jadi domain yang app-nya belum berjalan juga dialihkan. WebSocket yang dibuka lewat `ws://` ke domain yang punya sertifikat ikut dijawab 308, dan browser tidak mengikutinya. App harus memakai `wss://`.
- CDN atau load balancer yang menerima HTTPS lalu menyambung ke Rakitra lewat HTTP akan berputar tanpa henti begitu domainnya punya sertifikat di sini. Atur supaya sambungannya ke server juga HTTPS.
- `X-Content-Type-Options: nosniff` dan `Referrer-Policy: strict-origin-when-cross-origin` ditambahkan ke setiap jawaban yang belum membawanya, kecuali jawaban `101` dan `304`. `Strict-Transport-Security: max-age=31536000` hanya ditambahkan lewat HTTPS, untuk domain yang sertifikatnya berlaku, pada jawaban app dan redirect. Halaman error dari proxy tidak membawanya. Nilai dari app selalu dipakai, termasuk `max-age=0` untuk mematikan HSTS. Domain yang dialihkan tidak punya jawaban app, jadi untuk mematikan HSTS di sana cabut dulu redirect-nya.
- Request yang tidak bisa dibaca sebagai HTTP dijawab langsung oleh hyper (400 atau 431, tanpa isi) dan tidak membawa header ini.

### Static site (5.5b, 5.5c)

Route dengan upstream `{"site": "<release-id>"}` dilayani langsung oleh proxy dari `--sites-dir` (default `/srv/rakitra/sites`), satu direktori per rilis ([ADR 0020](adr/0020-static-sites.md)). Yang berjalan di 5.5b:

- Hanya GET dan HEAD; metode lain dijawab 405 dengan `Allow: GET, HEAD`.
- Path di-decode persen sekali. Nama kosong, `.`, `..`, nama berawalan titik (kecuali `.well-known`), NUL, karakter kontrol, `\`, byte bukan UTF-8, dan path lebih dari 1024 byte dijawab 404. Query diabaikan.
- Path berakhir `/` dijawab dengan `index.html` direktori itu. Direktori tanpa `/` di akhir dijawab 308 ke alamat dengan `/`. Tidak ada daftar isi direktori dan tidak ada ekstensi implisit.
- File dibuka dengan `openat2` (`RESOLVE_BENEATH`, `NO_SYMLINKS`, `NO_MAGICLINKS`) dari direktori rilis, lalu dicek bahwa ia file biasa. Proxy menolak mulai bila kernel belum punya `openat2` (Linux 5.6).
- `Content-Type` dari tabel ekstensi tetap; `Accept-Ranges: none`; `Cache-Control: no-cache`. File dibaca 64 KiB sekali baca di thread terpisah (paling banyak 8 pembacaan sekaligus, dibatasi semafor), jadi RAM tidak tumbuh dengan ukuran file. File yang menyusut saat dibaca memutus koneksi, bukan berakhir seolah lengkap.
- Tanpa `--sites-dir` yang bisa dibuka, atau rilis yang direktorinya hilang: 503.

- **Kompresi.** Proxy tidak mengompresi saat jalan. Bila di samping `x` ada `x.br` atau `x.gz` dan `Accept-Encoding` menyebut `br` (atau `gzip`) tanpa `q=0`, file itu yang dikirim dengan `Content-Encoding` dan `Content-Type` milik `x`; `br` didahulukan. `*` dan urutan kualitas tidak dibaca. File `x` harus ada: `x.br` saja tidak dilayani. `Vary: Accept-Encoding` dikirim bila ada varian terkompresi, juga saat klien tidak memintanya. File yang diminta dengan namanya sendiri (`/x.br`) dilayani apa adanya.
- **Validasi ulang.** Setiap jawaban membawa `ETag` kuat (`"<ukuran>-<mtime>"`, dengan `-br` atau `-gz` untuk varian terkompresi) dan `Last-Modified`. `If-None-Match` (cocok lemah, `*` diterima) atau, bila tidak ada, `If-Modified-Since` yang sama persis dengan tanggal kami dijawab 304 tanpa body, dengan `ETag`, `Cache-Control`, dan `Vary`.
- **Cache-Control.** `public, max-age=31536000, immutable` bila nama file punya bagian heksadesimal 8 karakter atau lebih di antara `.` atau `-` sebelum ekstensi (`app.3f9a1c2e.js`); selain itu `no-cache`.
- **404.html.** Bila rilis punya `404.html` di akarnya (paling besar 256 KiB; yang diukur file yang dikirim, jadi varian `.br`/`.gz` dihitung dengan ukurannya sendiri), ia menjadi jawaban 404 untuk semua path yang tidak ditemukan, dengan aturan kompresi yang sama, tanpa `ETag` dan dengan `no-cache`. Selain itu halaman bawaan proxy.

### Koneksi worker (7.2)

Di port HTTPS, proxy mengintip ClientHello tiap koneksi (tanpa mengonsumsinya, paling banyak 4 KiB dan 10 detik). Bila ALPN `rakitra-agent/1` ditawarkan, byte mentah koneksi disalurkan ke `agent.sock` di `--agent-dir` (default `/run/rakitra/agent`) dan proxy tidak melakukan hal lain; TLS, sertifikat, dan pesannya urusan `rakitrad` ([ADR 0027](adr/0027-agent-channel.md)). Koneksi lain berjalan seperti biasa. Tanpa socket itu koneksi worker ditutup.

## ACME & sertifikat

- HTTPS otomatis via ACME (Let's Encrypt/ZeroSSL): HTTP-01, TLS-ALPN-01, dan **DNS-01** (wildcard & domain yang belum mengarah ke server)
- Provider DNS-01 di MVP, lewat trait `DnsProvider` (crate `rakitra-dns`): Cloudflare, AWS Route 53, DigitalOcean, Hetzner, Google Cloud DNS, Vultr, Linode/Akamai, deSEC
- Fallback universal: **RFC 2136** (BIND/PowerDNS/Knot) dan **acme-dns** (CNAME delegation), jadi registrar tanpa API tetap bisa dipakai
- Kredensial provider disimpan terenkripsi dan dibatasi scope-nya (mis. token Cloudflare hanya `Zone:DNS:Edit` untuk zona tsb)
- Di 5.4 yang ada HTTP-01 dan TLS-ALPN-01 ([ADR 0019](adr/0019-acme.md)); DNS-01 ada sejak 9.1 ([ADR 0042](adr/0042-dns-01.md)): jenis ketiga untuk nama biasa, dan satu-satunya untuk wildcard. `rakitrad` memasang TXT lewat provider yang memegang zona terdalam, menunggu semua name server otoritatif menampilkannya, lalu mencabutnya apa pun hasilnya. Domain wildcard tanpa provider tetap `needs_dns01`.
- Proxy bukan klien ACME: `rakitrad` mengirim daftar tantangan aktif (`Challenges`, paling banyak 16, hanya di memori, dilupakan 10 menit setelah kiriman terakhir). HTTP-01 dijawab di port HTTP untuk `GET`/`HEAD` `/.well-known/acme-challenge/<token>` dengan Host dan token yang persis sama, sebelum pencocokan route dan pengalihan ke HTTPS, dengan `Content-Type: application/octet-stream`. TLS-ALPN-01 dijawab bila handshake menawarkan ALPN `acme-tls/1` dan nama SNI-nya punya tantangan: proxy memakai sertifikat tantangan, lalu menutup koneksi. Tanpa tantangan yang cocok, `acme-tls/1` tidak pernah dipilih.
- Flag `rakitrad`: `--acme-terms-agreed` (tanpanya tidak ada order; dan tanpa `--proxy-uid` pun tidak, karena proxy yang menjawab CA), `--acme-directory <URL>` (`https://`; bawaan Let's Encrypt produksi), `--acme-email <alamat>` (opsional, hanya dikirim ke CA), `--acme-ca-file <PEM>` (akar tambahan, untuk CA uji seperti Pebble). Tiga flag terakhir hanya sah bersama `--acme-terms-agreed`.
- Perpanjangan otomatis 30 hari sebelum kedaluwarsa, dengan backoff saat kena rate limit. Status sertifikat & kegagalan tampil di UI dan memicu notifikasi.

## Fitur keamanan tambahan (pembeda)

- **Forward auth bawaan**: aplikasi apa pun bisa dilindungi login Rakitra (SSO/MFA) dengan satu toggle, cocok untuk tool internal.
- **Scanner guard**: blok otomatis pola scan umum (`/.env`, `/wp-admin` di app non-WordPress, `/.git`) + ban sementara (mirip fail2ban, tapi di proxy).
- Panel admin bisa di-bind **hanya** ke interface WireGuard.
- Perlindungan terhadap request smuggling (`Content-Length` vs `Transfer-Encoding`), header ganda yang ambigu, header terlalu besar, dan slowloris (timeout header/body).

## Stack

`tokio` + `hyper` + `rustls` (tanpa OpenSSL). Klien ACME (`instant-acme`) ada di `rakitrad`, bukan di proxy ([ADR 0019](adr/0019-acme.md)); proxy hanya menjawab tantangan. Pingora layak dipertimbangkan nanti kalau butuh fitur lebih berat, tapi untuk target 512 MB, hyper langsung lebih ringan dan lebih terkendali.

Map yang key-nya berasal dari request (host, header, IP) **wajib** memakai hasher yang tahan DoS (default `SipHash`).
