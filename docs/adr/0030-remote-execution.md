# 0030 · Deploy ke worker: build di worker, perintah dari main

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "kerjakan 7.5 sampai selesai", pilihan "Build di worker")
- **Memperbarui**: [ADR 0027](0027-agent-channel.md), [ADR 0028](0028-agent-role.md)

## Konteks

Mesin deploy ([ADR 0011](0011-deployments-and-releases.md)) hidup di main: ia memegang SQLite, antrean, rilis, dan keputusan. Worker tidak punya database dan tidak boleh punya. Tetapi build, unit systemd, dan file rilis harus ada di worker, karena app berjalan di sana. Menjalankan mesin deploy kedua di worker berarti membawa database ke sana; membangun di main lalu mengirim artefak memberatkan main (1 vCPU / 512 MB).

## Keputusan

1. **Mesin deploy tetap satu, di main.** Yang berpindah ke worker adalah *pekerjaannya*: build, menulis unit, memulai dan menghentikan instance, menaruh file. Main memerintah, worker mengerjakan dengan `rakitra-helper` miliknya sendiri, jadi build berjalan di worker.
2. **Perintah ke helper lewat kanal** (langkah 7.5a): `Call { id, request }` berisi `HelperRequest` yang sama dengan yang dikirim rakitrad ke helper lokal, dan `Reply { id, outcome }` berisi jawabannya (`answered`, `unavailable`, `not_allowed`, `busy`). Versi pesan naik ke 2; sisi yang berbicara versi lain ditolak.
3. **Hanya main yang memerintah, dan tidak semuanya.** Worker meneruskan permintaan ke helper-nya, kecuali firewall dan hardening host (`ApplyFirewall`, `ConfirmFirewall`, `Harden`): keduanya dikonfirmasi dari sesi kedua di host itu sendiri dan tidak boleh lewat kanal (`not_allowed`). Helper tetap memvalidasi setiap permintaan seperti biasa; kanal tidak melonggarkan apa pun.
4. **Batas.** Satu kanal membawa paling banyak 32 panggilan terbuka (antrean kirim 16); worker mengerjakan paling banyak 4 sekaligus dan menjawab `busy` untuk sisanya, supaya build lama tidak menahan detak jantung. Panggilan yang tak dijawab dalam batas waktunya gagal di sisi penanya; worker yang tidak tersambung langsung `Away`, tidak ada antrean untuk worker yang pergi.
5. **Urutan pengerjaan (7.5)**: a) panggilan helper lewat kanal; b) file: sumber (upload/Git), env file dari secret tersegel ([ADR 0029](0029-worker-secrets.md)), rilis; c) mesin deploy memilih target (`--server`), health check dan route proxy di worker; d) status, log, dan metrik kembali ke main; e) installer `join`, unit agent, klien join di worker, pembaruan sertifikat.

## Konsekuensi

- Main yang dibobol bisa memerintah helper di semua worker, dalam batas daftar di butir 3. Itu sudah inheren: main memegang CA dan secret semua worker ([04-security](../04-security.md)).
- Bila main mati, app di worker tetap jalan, tetapi tidak ada deploy ke worker itu sampai main kembali.
- Saat 7.5a saja, belum ada yang memanggil kanal ini; mesin deploy memakainya mulai 7.5b–c.
- Belum diuji di VM sungguhan (10.2).
