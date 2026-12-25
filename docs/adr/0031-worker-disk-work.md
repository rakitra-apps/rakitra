# 0031 · Pekerjaan disk di worker lewat kanal

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "kerjakan 7.5 sampai selesai", pilihan "Build di worker")

## Konteks

[ADR 0030](0030-remote-execution.md) menaruh mesin deploy di main dan memindahkan pekerjaannya ke worker. Helper sudah bisa diperintah (7.5a), tetapi mesin deploy juga bekerja langsung di disk: menyalin build ke rilis, memindahkan `current`, menghapus sumber, menaruh env file. Di worker, semua itu terjadi di disk worker, oleh `rakitrad` tanpa hak istimewa, bukan oleh helper.

## Keputusan

1. **Pesan baru `work` dan `worked`** (versi pesan kanal naik ke 3). `work { id, request }` berisi satu `DiskRequest`; `worked { id, outcome }` berisi jawabannya. Daftar operasinya persis operasi `Layout` yang dipakai mesin deploy di rumah (titik `current`, hapus rilis atau sumber, salin fetch, build, atau sumber ke rilis, daftar app, rilis, dan unit, hapus env), ditambah `stage_env`. Tidak ada operasi umum "tulis file" atau "jalankan perintah".
2. **Worker mengerjakannya dengan `Layout` miliknya sendiri**, sebagai user `rakitrad` biasa. Satu permintaan tidak bisa lebih dari yang dikerjakan mesin deploy di main sendiri, dan tidak melewati helper.
3. **Nama diurai ulang di worker.** App, rilis, deployment, dan nama env var dikirim sebagai teks dan diurai dengan tipe tervalidasi yang sama; yang tidak lolos ditolak (`failed`). Path tidak pernah datang dari main.
4. **Batas salinan milik worker.** Main mengirim batas bytes dan entri, tetapi worker memakai yang lebih kecil dari itu dan batasnya sendiri (2 GiB, 200.000 entri, sama seperti build di main).
5. **Env file dari secret tersegel** ([ADR 0029](0029-worker-secrets.md)). `stage_env` membawa nama worker, app, dan env var yang sudah tersegel ke kunci publik worker. Worker membukanya dengan kunci privatnya (`box.key` di direktori state, hex 64 digit, mode 0600, milik user `rakitrad`), dengan konteks nama worker, app, dan variabel, lalu menulis env file seperti biasa (0600, diganti sekaligus lewat rename). Satu nilai yang tidak terbuka menolak seluruh file: env separuh lebih buruk daripada tidak ada. Worker tanpa `box.key` menolak semua secret. Alasan kegagalan tidak pernah memuat nilai.
6. **Batas kanal.** `work` berbagi batas 4 pekerjaan sekaligus dengan `call`; kelebihannya dijawab `busy`. Sisi main menjawab `Closed` dan memutus kanal bila worker menjawab dengan jenis yang salah (`reply` untuk `work`, atau sebaliknya).

## Konsekuensi

- Sumber upload belum lewat kanal: unggahan dialirkan per potongan di 7.5c, bersama pemilihan target oleh mesin deploy. Sumber Git tidak butuh byte lewat kanal: helper worker mengambilnya sendiri, lalu `copy_fetch` menyalinnya.
- Nama worker di `stage_env` diambil dari permintaan; konteks sealed box mengikat nilai ke nama itu, jadi nilai yang disegel untuk worker lain tidak terbuka, tetapi worker tidak memeriksa sendiri nama itu terhadap sertifikatnya. Celah ini belum ditutup ([ADR 0038](0038-worker-certificate-renewal.md)).
- Kunci `box.key` hanya dilindungi mode 0600 dan user `rakitrad`; siapa pun yang menjadi user itu di worker dapat membaca secret app yang ditempatkan di sana. Itu sama dengan master key di main.

## Tambahan 2026-12-25: env dikirim bertahap

`stage_env` memuat seluruh env satu app dalam satu pesan, sedangkan frame kanal dibatasi 64 KiB. App dengan env lebih dari sekitar 18 KiB tidak bisa di-deploy ke worker, dan pesan yang terlalu besar memutus seluruh kanal. Sejak protokol kanal versi 9:

- `stage_env` membawa `part` (mulai dari 0) dan `last`. Main memecah env agar setiap pesan muat dalam satu frame; satu nilai boleh terbelah ke dua bagian. Worker mengumpulkannya (paling banyak 2 MiB, 1024 variabel, 16 app sekaligus) dan menulis berkas env setelah bagian terakhir. Bagian yang tidak diharapkan membuang seluruh kumpulan.
- Pesan yang tetap tidak muat (mis. tabel rute yang sangat besar) hanya menggagalkan panggilannya sendiri; kanal tetap hidup.
- Batas frame tidak dinaikkan.
