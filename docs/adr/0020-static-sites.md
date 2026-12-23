# 0020 · Static site: dilayani proxy dari salinan read-only

- **Status**: Diterima
- **Tanggal**: 2026-12-21
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-21, untuk rencana 5.5 dan tiga pilihan di dalamnya: file disalin helper ke `/srv/rakitra/sites`, folder publik berupa akar sumber dengan `[static] dir` opsional, dan cakupan "inti + ETag/304 + `404.html`" ([Keputusan owner](#keputusan-owner)). Angka batas, aturan nama file, dan bentuk tabel adalah usulan Claude di dalam rencana itu; owner dapat mengoreksinya lewat amandemen.
- **Memperbarui**: [ADR 0010](0010-native-runtime-systemd.md) (request helper baru), [ADR 0011](0011-deployments-and-releases.md) (deploy tanpa instance), [ADR 0013](0013-rakitra-toml.md) (`[static]`), [ADR 0017](0017-proxy-config.md) (jenis upstream), [02-runtime](../02-runtime.md)

## Konteks

[02-runtime](../02-runtime.md) menjanjikan bahwa static site tidak butuh proses: file dilayani `rakitra-proxy`, jadi biayanya 0 MB RAM. Janji itu belum terpenuhi. Deteksi mengenali `index.html` sebagai tipe `static`, tetapi mesin deploy menolaknya ("comes in M5"), dan alur go-live mewajibkan instance dengan port. Langkah 5.5 menutup celah itu. Yang harus diputuskan:

- di mana file site berada, dan siapa yang boleh membacanya;
- bagaimana deploy static menjadi live tanpa instance, dan bagaimana rollback serta retensi bekerja;
- bagaimana route menunjuk ke file, bukan ke port;
- aturan penyajian: path, kompresi, cache, dan halaman error.

Batasan yang berlaku:

- Proxy adalah proses yang paling terbuka ke internet dan berjalan sebagai user `rakitra-proxy`. Ia tidak boleh membaca sumber, env, atau data app ([04-security](../04-security.md)).
- `/srv/rakitra/apps/<app>` milik `rakitrad` dengan grup `rk-<app>` dan mode `0750` ([ADR 0010](0010-native-runtime-systemd.md#amandemen-isolasi-direktori-app)). Proxy bukan anggota grup mana pun dari app.
- Anggaran RAM proxy ≤ 15 MB dan binary ≤ 6 MiB tetap berlaku ([ADR 0018](0018-proxy-tls.md)).
- Tidak ada `unsafe` ([CLAUDE.md](../../CLAUDE.md)). Path dari luar hanya dipakai setelah di-parse menjadi tipe tervalidasi.

## Pilihan yang dipertimbangkan

### A. Dari mana proxy membaca file

1. **Langsung dari `releases/<id>`.** Proxy masuk ke grup `rk-<app>` setiap app. Tanpa request helper baru, tetapi proxy bisa membaca seluruh rilis (termasuk file non-publik), dan grup tambahan baru berlaku setelah proxy restart.
2. **Salinan di `/srv/rakitra/sites/<app>/<release-id>`**, dibuat helper, milik root dengan grup `rakitra-proxy`, hanya bisa dibaca. Proxy hanya melihat folder publik. Butuh satu request helper baru dan ruang disk untuk salinan.

### B. Folder yang dilayani

1. **Akar sumber**, dengan `[static] dir` opsional di `rakitra.toml`.
2. **Akar sumber saja.** File sumber di luar site ikut publik.

### C. Cakupan penyajian

1. **Inti, ETag/304, dan `404.html` milik site.**
2. **Ditambah SPA fallback dan Range.** Lebih banyak kode dan permukaan serangan.
3. **Inti saja.**

## Keputusan

Pilihan **A2, B1, dan C1**. Rinciannya sebagai berikut.

### Tata letak

```
/srv/rakitra/sites/                     # root:rakitra-proxy, 0750, dibuat installer (9.1) dan helper bila belum ada
  <release-id>/                         # root:rakitra-proxy, direktori 0750, file 0640, tidak berubah lagi
  .<release-id>.part/                   # salinan yang sedang dibuat
```

- Hanya `root` dan grup `rakitra-proxy` yang bisa masuk. User `rk-<app>` dan `rakitrad` tidak bisa membaca atau mengubahnya. `rakitrad` hanya bisa mengubahnya lewat helper.
- Isi `<release-id>` adalah isi folder publik (`dir`, atau akar sumber), tanpa folder lain dari sumber.

### Request helper

Allowlist helper bertambah dua request ([ADR 0010](0010-native-runtime-systemd.md)):

| Request | Yang dilakukan helper |
|---|---|
| `publish_site { app, deployment, release, dir }` | Menyalin `/srv/rakitra/apps/<app>/sources/<deployment>/<dir>` ke `sites/.<release>.part`, mengatur pemilik dan mode, lalu `rename` ke `sites/<release>`. Idempoten: `.part` sisa dihapus dulu, dan rilis yang sudah ada dianggap berhasil. |
| `remove_site { release }` | Menghapus `sites/<release>`. Saat app dihapus, `rakitrad` memanggilnya untuk setiap rilis static app itu yang tercatat di database. |

- `app` adalah `AppName`, `deployment` dan `release` adalah id bertipe, dan `dir` adalah `ReleasePath` ([06-interfaces](../06-interfaces.md)). Helper membentuk path sendiri dari nilai bertipe itu.
- **Penyalinan tahan symlink.** Sumber dibuka dari direktori app dengan `openat` dan `O_NOFOLLOW` di setiap komponen. Hanya file biasa dan direktori yang disalin. Symlink, hard link berlebih, device, FIFO, atau socket di sumber menggagalkan publish dengan `site_invalid`, tidak dilewati diam-diam. Sumber dibaca sebagai root, tetapi dimiliki `rakitrad`, jadi bentuk ini yang mencegah `rakitrad` yang dibobol menaruh symlink ke `/etc/shadow` di sana.
- **Batas**: 2 GiB dan 200.000 entri seperti salinan rilis ([ADR 0012](0012-builds-and-toolchains.md)), nama file paling panjang 255 byte, kedalaman paling banyak 32, dan nama tanpa karakter kontrol. Pelanggaran menggagalkan publish dengan `site_too_large` atau `site_invalid`.
- Waktu modifikasi file ikut disalin (dipakai ETag dan `Last-Modified`). `dir` yang tidak ada atau bukan direktori menggagalkan publish.
- `dir` adalah `null` bila folder publiknya akar sumber. Hasilnya `Done`, atau `Failed` dengan `site_invalid`, `site_too_large`, `not_rakitra` (folder `sites` bukan milik helper), atau `io`. Grup `rakitra-proxy` dibaca dari `/etc/group` pada setiap publish; tanpa grup itu publish gagal dengan `io`.
- Nama file harus UTF-8, paling panjang 255 byte, tanpa karakter kontrol. File dengan hard link lain ditolak (`site_invalid`), begitu juga socket dan FIFO. FIFO dibuka dengan `O_NONBLOCK` supaya tidak ditunggu.
- `PROTOCOL_VERSION` naik ke 10; `publish_site` memakai batas jawaban 600 detik dan satu slot (`in_use` bila sedang dipakai): 5.5b sudah menaikkannya dan belum ada rilis di antaranya. Setiap request punya fuzz target untuk parsing pesannya ([ADR 0010](0010-native-runtime-systemd.md)).

### Data (migrasi `0018`)

| Tabel | Kolom | Aturan |
|---|---|---|
| `site_releases` | `release_id`, `dir` | Penanda bahwa rilis itu static. Kunci utama, merujuk `releases` dengan `ON DELETE CASCADE`. `releases.program` berisi `index.html` (file penanda deteksi), tanpa `args`. Tabel `releases` tidak diubah, karena `CHECK` pada `program_kind` hanya bisa diubah dengan membangun ulang tabel yang dirujuk tabel lain. |
| `sites` | `app_id`, `release_id`, `switched_at` | Pengganti `instances` untuk app static: rilis yang sedang live. `app_id` adalah kunci utama. Folder publik ada di `site_releases.dir` ([amandemen 5.5d-2](#amandemen-55d-2)). |

- Satu app tidak punya `sites` dan instance `live` sekaligus. Transaksi switch ([ADR 0011](0011-deployments-and-releases.md)) menggantinya: deploy static yang live menghapus baris instance `live` (instance-nya dihentikan sesudah switch, seperti instance lama biasa), dan deploy berproses menghapus baris `sites`. Jadi satu app boleh berganti tipe antar deploy.
- Rollback ke rilis static yang pernah live memperbarui `sites` dalam satu transaksi, tanpa menyalin apa pun, karena direktorinya masih ada. Rollback lintas tipe memakai jalur tipe tujuan.

### Deploy static

State machine tetap ([ADR 0011](0011-deployments-and-releases.md)), tetapi `starting` dilewati: `queued → building → switching → live`.

1. `building`: deteksi, baca `rakitra.toml`, periksa bahwa `<dir>/index.html` ada dan berupa file biasa, buat baris `releases` (dan `site_releases`), lalu minta helper `publish_site`. Gagal di sini berarti `build_failed` (isi site tidak sah) atau `helper_failed`. Salinan `.part` dibersihkan.
2. `switching`: satu transaksi mengganti `sites` dan menandai deployment `live` ([ADR 0011](0011-deployments-and-releases.md#state-machine)).
3. Sesudahnya: sinyal "table berubah" ke pengirim route table, dan retensi menghapus rilis lama.

- **Retensi** sama dengan aplikasi biasa (5 rilis terakhir yang pernah live ditambah yang live). Untuk rilis static, helper `remove_site` menghapus direktori di `sites/`.
- **Pemulihan saat start**: direktori di `sites/` yang tidak punya baris `releases`, dan semua `.part`, dihapus lewat helper. Baris `sites` yang direktorinya hilang dicatat sebagai error dan route-nya dikirim tanpa upstream (503), bukan 404 yang menyesatkan.
- **`rakitra.toml`**: tabel baru `[static]` dengan satu key, `dir` (`ReleasePath`, default akar sumber). `[static]` hanya sah untuk tipe `static`, seperti `[node]` dan `[go]` untuk tipenya. `dir` bukan direktori, atau tanpa `index.html`, ditolak saat deteksi dengan pesan yang menyebut path-nya. Dengan `build = "auto"`, adanya `[static]` memilih tipe `static` bila `<dir>/index.html` ada.
- Tidak ada build: sumber static adalah hasil jadi. Static site yang perlu build (bundler) memakai tipe `node` dan folder hasil build-nya, dan pemakaian `dir` untuk itu adalah usulan tersendiri di luar 5.5.

### Route: upstream `files`

Jenis upstream baru di route table ([ADR 0017](0017-proxy-config.md#route-table)):

```json
"upstreams": [{"site": "0193a0b8-7c00-7000-8000-0000000000aa"}]
```

- `site` berisi id rilis (`ReleaseId`, tipe `Copy` seperti `Upstream` lainnya). Proxy membentuk path `<sites-dir>/<release>` sendiri, jadi tidak ada path dari kawat. `--sites-dir` (default `/srv/rakitra/sites`) dipakai proxy.
- Route dengan upstream `site` berisi tepat satu upstream itu, tidak dicampur dengan `loopback`. `strip_prefix` wajib `true` (path file dihitung dari prefix). Table yang melanggar ditolak utuh seperti aturan lain.
- Route static tanpa rilis live tetap dikirim tanpa upstream, sehingga pengunjung mendapat 503 ([ADR 0017](0017-proxy-config.md#route-table)).
- `PROTOCOL_VERSION` naik.
- Sisi `rakitrad`: table dibangun dari `domains`, `instances` (`live`), dan `sites`. Deploy static yang live dan rollback ke rilis static memicu sinyal "table berubah".

### Aturan penyajian di proxy

**Metode dan path**

- Hanya `GET` dan `HEAD`. Metode lain dijawab `405` dengan `Allow: GET, HEAD`. `HEAD` sama dengan `GET` tanpa body.
- Path di-percent-decode satu kali. Hasil dengan byte NUL, `\`, UTF-8 tidak sah, atau lebih dari 1.024 byte dijawab `404`. Segmen kosong, `.`, dan `..` setelah decode dijawab `404`: path tidak pernah dinormalisasi, hanya ditolak.
- Segmen yang diawali `.` dijawab `404` (dotfile), kecuali `.well-known`.
- Query dan fragment diabaikan untuk pencarian file.
- Path yang berakhir `/` melayani `index.html` di direktori itu. Path yang menunjuk direktori tanpa `/` dijawab `308` ke path dengan `/`. Tidak ada daftar isi direktori.
- Tidak ada ekstensi implisit (`/about` tidak membuka `/about.html`).

**Membuka file**

- File dibuka lewat `openat2` dari file descriptor direktori rilis dengan `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS`, lalu diperiksa `fstat`: harus file biasa. Tidak ada jalur cadangan. Bila kernel menolak `openat2` (`ENOSYS`), proxy menolak start dengan pesan yang jelas, bukan jatuh ke pembukaan tanpa pengaman. Kernel 5.6 ke atas, yang dipenuhi semua distro tier 1.
- Pemeriksaan ini berlapis di atas salinan yang memang tanpa symlink. Direktori `sites/` sendiri milik root, tetapi proxy tetap tidak mempercayainya.
- Pembacaan file dibatasi semafor (8 pembacaan bersamaan, buffer 64 KiB) di atas pool blocking milik runtime, supaya pembatas tidak merebut thread pool dari pemakai lain dan RAM proxy tidak bergantung pada jumlah koneksi. Angkanya dikunci di `just budget` pada 5.5b.

**Header jawaban**

- `Content-Type` dari tabel ekstensi tetap (sekitar 40 ekstensi umum: html, css, js, mjs, json, svg, png, jpg, webp, avif, gif, ico, woff2, woff, ttf, txt, xml, wasm, pdf, mp4, webm, mp3, dan sejenisnya). Tipe teks memakai `; charset=utf-8`. Ekstensi lain: `application/octet-stream`. Proxy tidak menebak isi file, dan `X-Content-Type-Options: nosniff` sudah default ([ADR 0018](0018-proxy-tls.md)).
- `Content-Length` selalu ada. `Accept-Ranges: none`, dan header `Range` diabaikan (jawaban penuh `200`).
- `ETag` kuat dari ukuran dan waktu modifikasi (`"<ukuran-hex>-<mtime-hex>"`, dengan akhiran `-br` atau `-gz` untuk varian terkompresi) dan `Last-Modified`. `If-None-Match` didahulukan dari `If-Modified-Since`. Cocok berarti `304` tanpa body, dengan `ETag`, `Cache-Control`, dan `Vary`.
- `Cache-Control`: `public, max-age=31536000, immutable` bila nama file memuat segmen heksadesimal 8 karakter atau lebih yang dipisah `.` atau `-` sebelum ekstensi (`app.3f9a1c2e.js`, `main-3f9a1c2e.css`). Selain itu `no-cache`, yang berarti selalu divalidasi dengan ETag. Heuristik ini sengaja sempit: salah menganggap file bernama berhash sebagai tidak berubah lebih mahal daripada sebaliknya.

**Kompresi**

- Proxy tidak mengompresi saat jalan (RAM dan CPU). Ia hanya memilih file yang sudah dikompresi site: untuk `x`, bila ada `x.br` dan `Accept-Encoding` mengizinkan `br`, dipakai `x.br`. Bila tidak, `x.gz` untuk `gzip`. Selain itu `x` apa adanya.
- File `.br` atau `.gz` harus file biasa di direktori yang sama. Jawabannya memakai `Content-Type` dari `x`, `Content-Encoding`, dan `Vary: Accept-Encoding`. `Vary` ikut dikirim bila ada varian terkompresi untuk `x`, termasuk saat klien tidak meminta.
- `q=0` ditolak, dan `identity` atau tanpa header berarti tanpa kompresi. Permintaan langsung ke `x.br` atau `x.gz` dilayani apa adanya sebagai file biasa.

**Halaman error**

- `404.html` di akar folder publik, bila ada, dilayani dengan status `404` untuk path yang tidak ditemukan, dengan aturan header dan kompresi yang sama. Bila tidak ada, halaman error bawaan proxy ([ADR 0017](0017-proxy-config.md)).
- `405`, `400`, `414`, dan `500` memakai halaman bawaan proxy. `404.html` dibatasi 256 KiB, dan yang lebih besar diabaikan (halaman bawaan).
- Kegagalan membaca file di tengah jawaban (file hilang, I/O) memutus koneksi dan tercatat di log, bukan jawaban terpotong yang tampak sah.

**Batas dan header umum**

- Batas, timeout, laju minimum tulis, dan header default ([ADR 0017](0017-proxy-config.md), [ADR 0018](0018-proxy-tls.md)) berlaku seperti pada jawaban dari app.
- Log akses memakai pencatatan yang sama dengan route biasa dan tidak memuat query.

### Hal yang sengaja belum ada

- Range request, SPA fallback, dan ekstensi implisit (keputusan owner; ditambahkan lewat amandemen bila diminta).
- Kompresi saat jalan, daftar isi direktori, header khusus per site (`_headers`), dan redirect khusus per site.
- Static site dengan langkah build.

## Konsekuensi

- Static site tidak memakai proses, port, atau RAM app. Biayanya: satu salinan per rilis di disk (paling banyak 6 rilis × ukuran folder publik).
- Batas privilege: helper mendapat dua request baru yang membaca pohon milik `rakitrad` sebagai root. Penyalinan tanpa symlink dan batas ukuran adalah syarat, dan keduanya punya test negatif (symlink, hard link, device, nama aneh, pohon terlalu besar) serta fuzz target.
- Proxy tidak bisa membaca apa pun di luar `sites/`, dan tidak bisa menulis ke sana.
- Deploy static tidak menyentuh `releases/<id>`, `current`, atau unit systemd, jadi pemulihan 3.3 tidak berubah untuk app biasa.
- Installer (9.1) harus membuat `/srv/rakitra/sites` dan grup `rakitra-proxy`. Sampai itu ada, helper membuat direktori `sites` bila belum ada dan gagal dengan pesan jelas bila grupnya tidak ada.
- Dokumen yang diperbarui bersama kodenya (5.5b sampai 5.5e), bukan bersama ADR ini: [02-runtime](../02-runtime.md) (tata letak, alur deploy), [06-interfaces](../06-interfaces.md) (`[static]`, nama dan path), [08-data](../08-data.md) (tabel baru), [04-security](../04-security.md) (permukaan helper dan proxy).

## Amandemen 5.5b

Saat menulis kodenya ditemukan bahwa `AppName` tidak `Copy` (membungkus `Box<str>`), sedangkan `Upstream` harus `Copy` agar router memilihnya tanpa alokasi. Karena id rilis sudah unik di seluruh instalasi, nama app tidak perlu ada di path. Perubahannya:

- Tata letak menjadi datar: `sites/<release-id>`. Request `remove_site` hanya memuat `release`.
- Upstream menjadi `{"site": "<release-id>"}`. Tidak ada path dari kawat, sama seperti sebelumnya.
- Proxy menolak mulai bila kernel tidak punya `openat2` (Linux 5.6+), karena itulah satu-satunya cara membuka file tanpa mengikuti symlink dan tanpa keluar dari rilis.
- Proxy memakai `rustix` (fitur `fs`) untuk `openat2`. Crate itu sudah ada di graf dependensi dan `unsafe` tetap dilarang, jadi ini cara membuat panggilan itu tanpa `unsafe`. Menambahkannya sebagai dependensi proxy dan menyalakan fitur `fs` telah disetujui owner (2026-12-21), bersama entri fuzz `proxy_site_path` di CI dan dua pengecualian mutation di `.cargo/mutants.toml`.
- Permintaan ke prefix route tanpa `/` di akhir (`/docs` untuk site di `/docs`) dan ke direktori tanpa `/` dijawab 308 ke alamat yang sama dengan `/`.

## Amandemen 5.5d-2

Saat menulis lapisan datanya ditemukan dua hal yang membuat sketsa di atas diubah:

- `dir` tinggal di `site_releases`, bukan di `sites`. Rollback ke rilis lama harus tahu folder tiap rilis, sedangkan `sites` hanya menunjuk rilis yang sedang live. `sites` berisi `app_id`, `release_id`, `switched_at`. `dir` bernilai NULL bila folder publiknya akar sumber, dan memakai `CHECK` path yang sama dengan `releases.program`. Foreign key `sites.release_id` merujuk `site_releases` dengan `RESTRICT`, jadi rilis program tidak bisa dilayani sebagai site.
- State `switching` tidak ditambahkan. Menambah nilai ke `CHECK` pada `deployments.state` berarti membangun ulang tabel yang dirujuk tabel lain. Deploy static memakai `starting` untuk jeda antara rilisnya tersimpan (`site_built`) dan switch (`go_live_site`): `queued → building → starting → live`. Perilakunya sama, hanya namanya yang lebih sedikit.
- Retensi tidak pernah menghapus rilis yang sedang dilayani `sites`, sama seperti rilis yang dijalankan instance. `go_live_site` melaporkan rilis yang dipangkas supaya `rakitrad` memintanya dihapus lewat helper.

## Amandemen 5.5d-3

- Baris `site_releases` ikut hilang saat app dihapus (`ON DELETE CASCADE`), jadi `rakitrad` tidak lagi tahu rilis mana yang filenya harus dihapus. Request ketiga menutup celah itu: `prune_sites { keep }` menghapus semua isi `sites` yang tidak ada di `keep` (paling banyak 1024 id, selebihnya ditolak saat parsing), termasuk sisa `.<rilis>.part` dan entri yang bukan direktori rilis. Symlink dihapus tanpa diikuti. Helper memakai slot yang sama dengan `publish_site` dan `remove_site` (`in_use` bila sedang dipakai); folder `sites` yang belum ada dianggap selesai. `PROTOCOL_VERSION` naik ke 11.
- `rakitrad` memanggilnya sekali di akhir pemulihan saat start, dengan semua id di `site_releases` sebagai daftar simpan. Itu mengembalikan file yang tertinggal karena crash antara penyalinan dan pencatatan, dan file app yang dihapus sejak start terakhir. Saat berjalan, `prune_sites` tidak dipanggil: sebuah publish yang sudah selesai tetapi belum tercatat akan ikut terhapus. Akibatnya file site app yang dihapus baru dibebaskan pada start berikutnya.
- Tidak ada yang dihapus bila daftar simpan tidak terbaca, melebihi 1024, atau kosong: database yang baru atau milik instalasi lain tidak tahu site apa pun, dan menghapus berdasarkan dugaan akan mengambil site yang hidup. File site terakhir baru dibebaskan setelah ada site lain.
- Kalimat "route dikirim tanpa upstream bila folder hilang" di atas tidak bisa dipenuhi `rakitrad`, karena folder `sites` tidak terbaca olehnya. Route tetap dikirim dan `rakitra-proxy` yang menjawab 503 untuk folder rilis yang hilang.

## Keputusan owner

- 2026-12-21: file disalin helper ke `/srv/rakitra/sites` (bukan dibaca dari `releases/`), folder publik adalah akar sumber dengan `[static] dir` opsional, dan cakupan 5.5 adalah inti, ETag/304, dan `404.html` milik site. Range dan SPA fallback ditunda.
