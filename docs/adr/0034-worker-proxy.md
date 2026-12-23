# 0034 · Satu proxy per server: route dan sertifikat dikirim lewat kanal

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut dengan pemecahan c-1 sampai c-4")

## Konteks

Setelah c-2 ([ADR 0032](0032-deploy-target.md)) sebuah app bisa berjalan di worker, tetapi tabel route di main masih menunjuk port live app ke `Loopback(port)`. Port itu milik worker: di main ia salah arah, atau kebetulan mengenai app lain. Pengunjung web juga datang ke IP worker bila DNS domain app menunjuk ke sana, jadi worker butuh proxy sendiri dengan tabel dan sertifikatnya.

## Keputusan

1. **Satu `rakitra-proxy` per server.** Tabel route dan sertifikat sebuah app hanya ada di proxy server tempat app berjalan. `ServedDomain` memuat `worker` (server app bila role-nya worker, selain itu kosong); `Scope::Home` memegang domain tanpa worker dan domain panel, `Scope::Worker(id)` memegang domain app di worker itu dan tidak ada yang lain. Ini juga menutup celah c-2: tabel main tidak lagi memuat port milik worker.
2. **Relay di kanal** (versi pesan 6): `proxy` dan `proxied`, pasangan permintaan dan jawaban seperti `call` dan `work`. Main mengirim `ProxyRequest` yang sama dengan yang dikirim ke proxy lokal; agent meneruskannya ke `rakitra-proxy` di mesinnya lewat soket yang sama (`--proxy-uid`, `--proxy-socket`, uid pemilik diperiksa) dan menjawab `answered`, `unavailable` (tanpa proxy atau tidak menjawab dalam 30 detik), atau `busy` (batas kerja serentak agent). Agent tidak menafsirkan isinya.
3. **Satu pengirim per worker yang tersambung.** Sebuah tugas di main memeriksa tiap 5 detik worker mana yang tersambung, menjalankan `Sender` ber-`Scope::Worker` untuk tiap yang baru, dan menghentikan yang putus atau sudah diganti. Pengirim ini memakai kode yang sama dengan pengirim lokal: tabel dikirim saat ada perubahan dan tiap periode, sertifikat yang belum dimiliki proxy dikirim sesudahnya. Worker yang tersambung lagi mendapat pengirim baru yang mengirim ulang semuanya; revisi tabel mulai dari 1 dan proxy menerima revisi apa pun.
4. **Sertifikat dan kuncinya.** Main membuka kunci privat sertifikat dari penyimpanan lalu mengirimnya sebagai PEM biasa lewat kanal mTLS ke proxy worker, seperti ke proxy lokal. Kunci tidak disegel ulang ke kunci kotak worker karena jalurnya sudah mTLS dan proxy menyimpannya polos di disknya sendiri ([ADR 0018](0018-proxy-tls.md)). Jaminan yang jujur: worker memegang kunci privat hanya untuk domain app yang berjalan di worker itu, bukan semua domain.
5. **Tantangan ACME ke semua worker yang tersambung.** Token HTTP-01 bersifat publik (CA memintanya lewat HTTP polos), jadi tiap daftar tantangan dikirim ke proxy lokal dan ke proxy setiap worker yang tersambung, bukan hanya ke worker pemilik domain. Worker yang tidak terjangkau dicatat sebagai peringatan; pemesanan jalan terus.
6. **Batas.** Tabel satu worker dan tiap sertifikat harus muat satu frame 64 KiB; yang lebih besar gagal dikirim dan dicatat sebagai galat. Deploy ke worker tidak menunggu worker menerima tabel (penantian `RoutesChanged::accepted` hanya untuk proxy lokal); pengirim worker dibangunkan seketika oleh perubahan yang sama, jadi jedanya biasanya sebatas satu putaran kanal.

## Konsekuensi

- Domain app di worker hanya terlayani bila worker tersambung dan proxy-nya hidup; selama itu proxy worker memakai tabel terakhir yang ia simpan.
- Worker yang tidak punya `rakitra-proxy` menjawab `unavailable`, dan pengirimnya mencoba lagi dengan backoff.
- Situs statis di worker tetap belum didukung (7.5d).
