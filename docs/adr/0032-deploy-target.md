# 0032 · Mesin deploy memilih target: worker membuat rencana build

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut dengan pemecahan c-1 sampai c-4")

## Konteks

Mesin deploy tetap di main ([ADR 0030](0030-remote-execution.md)), tetapi sumber, toolchain, dan build ada di worker. Mesin memutuskan apa yang dikerjakan dari hasil `rakitra_build::detect` atas sumber; hasil itu tidak bisa dilihat main bila sumbernya di worker.

## Keputusan

1. **Rencana dibuat di tempat sumber berada.** Satu fungsi, `plan_source`, mendeteksi proyek, memasang toolchain, dan menyusun permintaan build. Mesin di rumah dan agent di worker memakai fungsi yang sama, jadi worker merencanakan persis seperti main.
2. **`plan` dan `probe` di kanal** (versi pesan 4). `plan { app, deployment }` dijawab `planned { plan }`: situs statis, program jadi (`binary`), atau program yang dibangun, dengan perintah mulai dan path health sebagai teks. `probe { port, path }` menjalankan satu health check ke `127.0.0.1:<port>` di worker, karena instance worker tidak terjangkau dari main.
3. **Main mengurai ulang rencana.** Path, argumen, dan path health dari worker diurai dengan tipe tervalidasi yang sama; yang tidak lolos menggagalkan deploy. Permintaan build memakai tipe IPC helper, yang divalidasi lagi oleh helper worker.
4. **Pemecahan 7.5c.** c-1 (ini): rencana dan probe. c-2: mesin memilih target per server app, helper lewat `Fleet::ask` dan disk lewat `Fleet::work`; app lokal tidak berubah. c-3: unggahan dialirkan per potongan. c-4: route dan sertifikat proxy di worker.

## Konsekuensi

- Situs statis di worker ditunda: `remove_site` dan `prune_sites` tidak membawa app, jadi server yang memilikinya belum diketahui.
- Main memercayai worker atas isi rencana, tetapi setiap bagiannya divalidasi, dan semua pekerjaan lanjutan tetap lewat helper worker yang membatasi dirinya sendiri.

## Pelaksanaan c-2

- Mesin memegang satu `Seat` per pekerjaan: `Home` memakai driver dan `Layout` mesin seperti sebelumnya, `Worker` mengirim operasi yang sama lewat `Fleet::ask` (helper) dan `Fleet::work` (disk). Tempat app dibaca dari database setiap kali (`app.server_id`, lalu peran server); app yang tidak dikenal jatuh ke `Home`.
- Secret dikirim tersegel ke kunci `box` worker dengan konteks nama server, nama app, dan nama variabel, sama dengan pembukanya di worker.
- Status dan log worker (`status`, `logs`) baru ada di 7.5d, jadi deploy ke worker belum bisa selesai sebelum itu; situs statis di worker menjawab galat jelas. Pemulihan saat start, pembersihan situs, dan sisa app yang sudah dihapus masih hanya untuk server main.
