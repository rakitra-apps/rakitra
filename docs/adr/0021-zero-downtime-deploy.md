# 0021 · Zero-downtime deploy: health check, perpindahan upstream, dan drain

- **Status**: Diterima
- **Tanggal**: 2026-12-21
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-21 (rencana langkah 5.6; health check TCP dengan HTTP opsional)
- **Memperbarui**: [ADR 0011](0011-deployments-and-releases.md) (isi state `starting` dan `switching`), [ADR 0013](0013-rakitra-toml.md) (key `[healthcheck]`), [ADR 0017](0017-proxy-config.md) (pemindahan upstream), [02-runtime](../02-runtime.md#zero-downtime-deploy)

## Konteks

Sejak 3.3, instance baru sudah dijalankan di port baru sebelum yang lama dihentikan. Dua hal masih membuat request gagal saat deploy:

- instance dinyatakan siap begitu unit-nya `active` dan bertahan 3 detik, padahal aplikasinya mungkin belum mendengarkan di port;
- instance lama dihentikan tepat setelah transaksi switch, sebelum proxy memakai table baru dan sebelum request yang sedang berjalan selesai.

ADR 0011 sudah menyediakan state `switching` untuk langkah ini. Batasan yang berlaku: satu mesin deploy untuk semua app, server 512 MB, dan proxy yang boleh mati tanpa menggagalkan deploy ([ADR 0017](0017-proxy-config.md)).

## Pilihan yang dipertimbangkan

### A. Kapan instance baru dinyatakan sehat

1. **Port bisa disambung (TCP), dengan HTTP opsional.** App yang sudah ada tetap jalan, dan app yang punya endpoint kesehatan bisa memintanya.
2. **Selalu `GET /health`.** Lebih ketat, tetapi setiap app tanpa endpoint itu gagal deploy.

### B. Kapan instance lama dihentikan

1. **Setelah proxy mengonfirmasi table baru, ditambah waktu drain tetap.** Sederhana; request yang lebih panjang dari waktu drain terputus.
2. **Setelah proxy melaporkan tidak ada lagi request ke port lama.** Butuh pelacakan per upstream dan pesan IPC baru, dan tetap butuh batas waktu untuk WebSocket.

## Keputusan

**A1 dan B1.**

### Health check

- `rakitrad` memeriksa instance lewat `127.0.0.1:<port>`.
- Tanpa konfigurasi, sehat berarti koneksi TCP berhasil.
- Dengan `[healthcheck] path` di `rakitra.toml`, sehat berarti `GET <path>` dijawab `2xx` atau `3xx`. Redirect tidak diikuti, isi jawaban tidak dibaca, header `Host`-nya `127.0.0.1:<port>`, dan satu percobaan paling lama 5 detik.
- Instance baru diterima bila, dalam 30 detik, ia `active` tanpa restart selama 3 detik **dan** pemeriksaan terakhirnya berhasil. Selain itu deploy `failed` (`start_failed`), instance lama tidak disentuh, dan proxy tidak pernah melihat instance baru.
- Path disimpan per rilis, sehingga rollback memakai aturan milik rilis itu. Rilis yang dibuat sebelum langkah ini memakai TCP.
- Pemeriksaan hanya dilakukan saat deploy. Health check berkala dan health check di proxy tidak dibuat: satu app punya satu instance, jadi proxy tidak punya pilihan lain.

### Urutan switch

1. Transaksi switch: `next` menjadi `live`, baris `live` lama keluar dari tabel, dan deployment masuk `switching`. Sejak titik ini hasil deploy sudah diputuskan.
2. `current` diarahkan ke rilis baru, dan `rakitrad` meminta route table dikirim.
3. `rakitrad` menunggu proxy menerima table yang memuat switch itu, paling lama 30 detik.
4. **Drain 10 detik.**
5. Instance lama dihentikan dan dihapus, rilis yang dipangkas retensi dihapus, dan deployment menjadi `live`.

- Kalau proxy tidak menjawab dalam 30 detik, langkah 4 dan 5 tetap jalan dan hal itu dicatat di log. Proxy yang mati tidak melayani siapa pun, dan menahan instance lama tanpa batas akan menghabiskan RAM serta menahan antrean semua app.
- Server tanpa proxy (`--proxy-uid` tidak diberikan) melewati langkah 3 dan 4.
- Perpindahan antara program dan static memakai urutan yang sama: proxy berpindah dulu, baru instance atau file lama dibersihkan. Saat app menjadi static, symlink `current` dihapus.
- Deploy pertama sebuah app tidak punya instance lama, jadi tidak menunggu drain.

### Pemulihan

Deployment yang tertinggal di `switching` diselesaikan saat start: route table dikirim, proxy ditunggu, drain dijalankan, baru unit yang tidak punya baris `instances` dihapus, lalu deployment menjadi `live`. Urutan ini dijalankan sebelum langkah pemulihan lain yang menghapus unit.

## Konsekuensi

- **Lebih mudah**:
  - Deploy dan rollback tidak memutus request yang selesai dalam 10 detik.
  - App yang tidak bisa melayani tidak pernah menggantikan yang sedang jalan.
- **Lebih sulit**:
  - Dua instance app hidup bersamaan selama deploy, jadi server harus punya sisa RAM sebesar satu instance.
  - Setiap deploy yang mengganti instance memakan waktu 10 detik lebih lama, dan mesin deploy yang dipakai bersama menunggu selama itu.
  - Request yang lebih panjang dari 10 detik dan WebSocket ke instance lama terputus. Aplikasi harus menyambung ulang.
  - **Perubahan perilaku**: app yang tidak mendengarkan di `PORT` sekarang gagal deploy.
- **Dokumen**: 02-runtime, 06-interfaces (`[healthcheck]`), 08-data (tabel health check per rilis), CHANGELOG.
- **Test**: health check gagal, lambat, dan berhasil; instance lama tidak dihentikan sebelum proxy mengonfirmasi; pemulihan di `switching`; skenario `just system` yang mengirim request terus-menerus selama deploy tanpa satu pun gagal.
