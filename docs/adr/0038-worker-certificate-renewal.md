# 0038 · Pembaruan sertifikat worker

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut ke 7.5d dan 7.5e sampai selesai")

## Konteks

Sertifikat worker berlaku satu tahun ([ADR 0026](0026-internal-ca-and-join.md)). Tanpa pembaruan, setiap worker berhenti tersambung setelah setahun dan harus di-join ulang dengan token baru, padahal worker menjalankan app produksi.

## Keputusan

1. **Pembaruan lewat kanal yang sudah ada** (protokol 8): worker mengirim `renew { csr_pem }`, main menjawab `renewed { certificate_pem }` (kosong bila menolak). Tidak ada endpoint baru dan tidak ada token: pemanggilnya sudah lolos mTLS dengan sertifikat yang berlaku.
2. **Kunci worker tetap.** CSR dibuat dari `worker.key` yang ada, jadi kunci privat tidak pernah berpindah dan tidak ada langkah rotasi kunci. Konsekuensinya dicatat di bawah.
3. **Jendela.** Worker meminta saat sertifikatnya berakhir dalam 30 hari ([`RENEW_WITHIN_SECS`](../../crates/rakitra-pki/src/ca.rs)); main hanya melayani bila sisa masa berlaku paling lama 31 hari. Di luar jendela jawabannya kosong, sehingga satu worker tidak bisa menambah baris sertifikat sesuka hati.
4. **Main memeriksa** bahwa serial sertifikat yang dipakai milik worker dengan nama yang sama dengan pemanggil dan belum dicabut atau kedaluwarsa, dan bahwa CSR sah (tanda tangan CSR cocok dengan kuncinya, seperti saat join). Nama dan ekstensi dalam CSR tetap diabaikan: isi sertifikat baru berasal dari main saja.
5. **Sertifikat lama tidak dicabut.** Jawaban bisa hilang di jalan, dan worker yang tidak menerima sertifikat baru tidak boleh terkunci di luar. Sertifikat lama tetap berlaku sampai habis atau sampai worker dicabut (`server remove` menghapus semua serialnya). Satu baris `worker_certificates` baru dicatat dalam satu transaksi dengan audit `server.renew`.
6. **Worker menyimpan** sertifikat baru hanya bila dapat dipakai bersama kunci dan CA-nya (`client_config` berhasil, ≤64 KiB), menulisnya ke `worker.pem.new` lalu `rename` ke `worker.pem` (0644), sehingga `worker.pem` tidak pernah setengah tertulis. Kanal yang sedang terbuka tetap memakai sertifikat lama; setiap percobaan sambung berikutnya membaca ulang kredensial dari disk, jadi sertifikat baru dipakai pada sambungan berikutnya tanpa memulai ulang agent. Kredensial yang tidak terbaca saat dibaca ulang tidak mematikan agent: yang lama dipakai terus.
7. Satu permintaan per sambungan, dan jawaban yang tidak diminta memutus kanal.

## Konsekuensi

- Selama jendela terbuka, worker yang tersambung memperbarui sekali; bila main menolak atau jawabannya gagal, ia mencoba lagi pada sambungan berikutnya.
- Kunci worker yang sama berarti kunci yang bocor tetap bocor setelah pembaruan; satu-satunya pemulihan adalah `server remove` lalu join baru (kunci baru). Rotasi kunci saat pembaruan bisa ditambahkan nanti tanpa mengubah protokol.
- Sertifikat lama yang tidak dicabut menambah satu baris per pembaruan per tahun per worker.
- Worker yang mati lebih dari setahun tetap harus di-join ulang.
- Dua celah dari ADR sebelumnya tetap terbuka dan **tidak** ditutup di sini: worker belum memeriksa sendiri namanya pada `stage_env` ([ADR 0031](0031-worker-disk-work.md)), dan sisa unggahan yang terputus di worker baru dibersihkan oleh unggahan berikutnya ([ADR 0033](0033-upload-to-worker.md)).
- Protokol kanal naik ke 8: `rakitrad` di main dan worker harus diperbarui bersamaan.
