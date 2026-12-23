# 0033 · Unggahan sumber dialirkan per potongan ke worker

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut dengan pemecahan c-1 sampai c-4")

## Konteks

Sumber sebuah deployment harus ada di server tempat app dibangun ([ADR 0032](0032-deploy-target.md)). Unggahan masuk lewat API di main, jadi untuk app di worker arsipnya harus pindah ke worker. Kanal membatasi satu frame 64 KiB ([ADR 0027](0027-agent-channel.md)) dan pekerjaan disk berjalan sebagai pasangan permintaan dan jawaban ([ADR 0031](0031-worker-disk-work.md)).

## Keputusan

1. **Main tidak mengurai arsip app worker.** Isi `.tar.gz` diteruskan apa adanya; worker yang mengurainya dengan `extract_tar_gz`, batas `SOURCE_LIMITS` (2 GiB terurai, 200.000 entri), dan aturan arsip yang sama dengan unggahan ke main. Main tidak perlu memercayai worker untuk batas ini, dan worker tidak perlu memercayai main: batas dipasang di worker sendiri.
2. **Empat permintaan di kanal** (versi pesan 5): `upload_begin`, `upload_chunk`, `upload_finish`, `upload_abort`. Potongan berisi paling banyak 24 KiB arsip dalam hex huruf kecil (muat satu frame dengan ruang lebih); hex dipilih karena `Vec<u8>` di JSON lebih besar dan tidak ada dependensi baru. Potongan dikirim satu per satu, tiap potongan menunggu jawaban potongan sebelumnya, sehingga urutan terjaga dan tekanan balik alami.
3. **Batas di worker.** Paling banyak 2 unggahan terbuka, satu per deployment; total byte arsip tidak lebih dari batas unggahan API; potongan yang tidak lolos hex, atau yang datang tanpa `upload_begin`, ditolak; unggahan yang diam 60 detik digugurkan (beserta hasil urainya) saat unggahan berikutnya dimulai.
4. **Kegagalan arsip dibedakan dari kegagalan worker.** Alasan yang diawali `archive: ` menjadi `UploadError::Rejected` (deployment gagal `build_failed`, API menjawab arsip tidak valid); yang lain `Internal` (deployment `interrupted`). Setiap kegagalan di main memanggil `upload_abort`, yang menghapus sisa dan boleh dipanggil berulang.
5. Unggahan app di server main tidak berubah.

## Konsekuensi

- Unggahan 1 GiB ke worker butuh sekitar 43.000 putaran jawaban; di jaringan lokal wajar, di jaringan lambat bisa terasa. Jendela yang lebih lebar menunggu ukuran nyata dari VM (10.2).
- Bila main mati di tengah unggahan, sisa di worker baru dibersihkan oleh unggahan berikutnya; pemulihan worker belum ada ([ADR 0038](0038-worker-certificate-renewal.md)).
