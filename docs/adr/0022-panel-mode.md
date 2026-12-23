# 0022 · Mode panel: public dan private

- **Status**: Diterima
- **Tanggal**: 2026-12-21
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-21: rencana 5.7a–f, login `owner`/`admin` tanpa TOTP ditolak lewat domain panel (IP allowlist ditunda), pindah ke private hanya dari socket lokal atau SSH dengan konfirmasi 5 menit, dan dependensi `rustls-native-certs` untuk HTTPS di CLI. Rincian lain di ADR ini mengikuti [04-security](../04-security.md#mode-panel-public--private) dan dilaporkan ke owner bersama ADR ini.

## Konteks

[04-security](../04-security.md#mode-panel-public--private) menetapkan dua mode panel. Sampai langkah 5.6, API `rakitrad` hanya ada di socket lokal ([ADR 0009](0009-api-authentication.md)), dan CLI dari laptop memakai SSH tunnel ([ADR 0016](0016-cli.md)). Langkah 5.7 membuka API itu ke internet untuk pertama kalinya. Yang belum diputuskan: jalur dari proxy ke `rakitrad`, siapa yang menegakkan mode, aturan login lewat domain publik, cara berpindah mode tanpa terkunci di luar, dan transport HTTPS di CLI.

## Pilihan yang dipertimbangkan

### A. Jalur dari proxy ke `rakitrad`

1. **Socket Unix kedua khusus proxy** (`panel.sock`). Asal request jelas dari socket mana ia datang, dan `api.sock` tetap tidak bisa dijangkau proxy.
2. **Proxy menyambung ke `api.sock`.** Proxy harus masuk grup `rakitra`, dan `rakitrad` harus membedakan proxy dari CLI lewat uid saja. Salah cek berarti request internet dianggap lokal.
3. **`rakitrad` listen di port loopback.** Semua proses di server, termasuk app pengguna, bisa menyambung dan memalsukan IP client.

### B. Siapa yang menegakkan mode private

1. **Hanya proxy** (route panel tidak dikirim). Kalau proxy gagal menerima table baru, panel tetap terbuka.
2. **Proxy dan `rakitrad`.** Route tidak dikirim, dan `rakitrad` menolak semua request di `panel.sock` selama mode private.

## Keputusan

Pilihan A1 dan B2.

### `panel.sock`

- Path `/run/rakitra/panel/panel.sock`. Direktori `2750 rakitrad:rakitra-proxy`, socket `0660`. `rakitrad` memeriksa `SO_PEERCRED`: hanya uid `--proxy-uid` yang diterima.
- Tidak ada jalur darurat root di socket ini, dan pembuatan owner pertama tidak tersedia.
- IP client diambil dari `X-Real-IP` yang ditulis proxy ([ADR 0017](0017-proxy-config.md)), dan menjadi `source` audit serta kunci rate limit. Header yang tidak ada atau bukan alamat IP dijawab `400`. Di `api.sock` header itu tetap diabaikan.
- Batas koneksinya terpisah dari `api.sock`, sehingga trafik internet tidak bisa menghabiskan slot jalur lokal dan darurat.
- Tetap satu request per koneksi, seperti `api.sock`. Proxy tidak memakai ulang koneksi ke upstream ini.

### Route dan domain panel

- `rakitra panel domain <host>` menetapkan domain panel: satu host persis, bukan wildcard. Domain yang sudah dipakai app ditolak, dan app tidak bisa menambah domain panel. Domain panel hanya bisa diubah selama mode private.
- Sertifikatnya diterbitkan `rakitrad` lewat ACME seperti domain app ([ADR 0019](0019-acme.md)), juga selama mode private, sehingga pindah ke public tidak menunggu penerbitan.
- Di IPC proxy, upstream baru `panel` (tanpa path: path socket adalah flag proxy, tidak lewat wire). `PROTOCOL_VERSION` naik.
- Route dan sertifikat panel hanya dikirim ke proxy selama mode public. Di mode private, domain panel diperlakukan seperti host yang tidak dikenal: handshake TLS dihentikan ([ADR 0018](0018-proxy-tls.md)).
- Request HTTP biasa tidak pernah diteruskan ke panel. Proxy menjawab redirect ke HTTPS.

### Login lewat domain panel

- Di `panel.sock`, akun `owner` dan `admin` tanpa TOTP tidak bisa masuk. Login dengan password benar dijawab sama persis dengan password salah (`401`), dan dihitung oleh rate limit, sehingga domain publik tidak bisa dipakai untuk menguji password.
- Sesi milik akun seperti itu juga ditolak di `panel.sock`, walaupun dibuat lewat SSH. TOTP didaftarkan lewat socket lokal.
- Aturan lain [ADR 0009](0009-api-authentication.md) berlaku sama: sesi wajib, cookie butuh CSRF, mode sudo untuk aksi sensitif.
- Pengiriman webhook dengan signature salah dibatasi per IP client.

### Berpindah mode

- Mode awal private. `rakitra panel mode public|private` butuh mode sudo dan dicatat di audit.
- Ke **public** hanya diterima bila domain panel sudah punya sertifikat yang berlaku dan setidaknya satu `owner` sudah memakai TOTP.
- Ke **private** hanya diterima dari `api.sock` (konsol atau SSH), yang membuktikan jalur privat ada.
- Setelah berpindah, `rakitra panel confirm` harus datang lewat jalur baru dalam 5 menit: lewat domain panel untuk public, lewat `api.sock` untuk private. Tanpa itu mode kembali seperti semula. Tenggatnya disimpan di database, sehingga restart `rakitrad` tidak membatalkan pengembalian.
- **Jalur darurat**: root tanpa sesi di `api.sock` boleh mengubah mode, tanpa mode sudo, tanpa prasyarat sertifikat atau TOTP, dan tanpa konfirmasi. Tanpa domain panel, pindah ke public tetap ditolak.

Catatan: proxy mengalihkan HTTP ke HTTPS dengan 308. Bila di depan proxy ada front yang mengakhiri TLS dan meneruskan HTTP polos ke proxy, pengalihan itu berputar tanpa akhir; panel public mengharuskan proxy menerima TLS langsung.

### CLI lewat HTTPS

- `rakitra login https://<domain-panel>`. Sertifikat diperiksa dengan akar kepercayaan OS (`rustls-native-certs`). Tidak ada opsi untuk melewati pemeriksaan, dan `http://` ditolak.
- Login, token bearer, file config, dan batas waktu sama dengan transport lain ([ADR 0016](0016-cli.md)).

## Konsekuensi

- **Di mode private, webhook dari GitHub, GitLab, atau Gitea tidak sampai**, karena seluruh domain panel tidak menjawab. Server yang butuh auto-deploy lewat webhook memakai mode public. Membuka hanya `/v1/hooks/` di mode private butuh keputusan tersendiri.
- Domain panel tercatat di log Certificate Transparency begitu sertifikatnya terbit, jadi namanya tidak rahasia walaupun mode private.
- Installer (M6) membuat direktori `/run/rakitra/panel/`.
- Web UI (Fase 2) memakai jalur yang sama dengan API.
- Test: matriks otorisasi mendapat baris `panel.sock` (tanpa sesi, root, akun tanpa TOTP, mode private, `X-Real-IP` hilang atau palsu); target fuzz route table dan IPC diperbarui; `just budget` memeriksa binary CLI; skenario `just system` untuk kedua mode, konfirmasi, dan pengembalian otomatis.
- Dokumen yang diperbarui: [04-security](../04-security.md), [05-remote-access](../05-remote-access.md), [06-interfaces](../06-interfaces.md), roadmap.
