# 0029 · Secret untuk worker: disegel ke kunci publik worker

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, dan jawaban "X25519 terpisah + aws-lc-rs langsung" untuk 7.4)
- **Memperbarui**: [ADR 0008](0008-secret-encryption.md) (secret at-rest), [ADR 0026](0026-internal-ca-and-join.md) (join)

## Konteks

Worker tidak punya master key dan tidak boleh punya: ia hanya boleh membaca secret milik app yang ditempatkan di dalamnya. Main menyimpan secret terenkripsi dengan master key, jadi untuk dikirim ke worker nilainya harus dibuka lalu disegel lagi ke sesuatu yang hanya dimiliki worker itu. Kanal TLS saja tidak cukup: secret juga tidak boleh terbaca oleh proxy atau siapa pun di sepanjang jalur, dan tidak boleh bisa dipindahkan ke worker, app, atau nama variabel lain.

## Keputusan

1. **Kunci terpisah.** Worker membuat satu kunci X25519 berumur panjang yang hanya dipakai untuk secret. Kunci TLS-nya tidak dipakai ulang. Bagian publiknya (32 byte) dikirim ke main bersama CSR saat `join` (`box_public_key`, 64 digit hex huruf kecil) dan disimpan di tabel `worker_keys` (migrasi 0022). Kunci yang bukan 32 byte, bukan hex huruf kecil, atau semuanya nol ditolak dengan 400 sebelum token dibelanjakan.
2. **Format segel** (`rakitra-crypto`, `WorkerPublicKey::seal` dan `WorkerSecretKey::open`): `0x01 ‖ kunci publik efemeral (32) ‖ nonce (24) ‖ ciphertext (1–65536) ‖ tag (16)`. Kunci simetris dari ECDH efemeral-statis, HKDF-SHA256 dengan salt = kunci efemeral ‖ kunci penerima dan info `rakitra worker-box v1`; cipher XChaCha20-Poly1305. AAD = versi ‖ konteks. Titik berorde rendah (hasil ECDH nol) ditolak.
3. **Konteks** = `rakitra worker-secret v1` ‖ nama worker ‖ id app ‖ nama variabel (dipisah byte nol). Nilai yang dipindah ke worker, app, atau nama lain tidak bisa dibuka.
4. **Hanya app milik worker.** Main hanya membaca env var app dengan `apps.server_id` = worker itu (`Database::server_env_values`), membukanya dengan master key, lalu menyegelnya (`worker_secrets::seal_for_worker`). Worker tanpa kunci tidak mendapat apa pun; satu nilai yang gagal disegel menggagalkan seluruh set.
5. **Dependensi**: `aws-lc-rs` menjadi dependensi langsung `rakitra-crypto` (sudah ada di graf lewat rustls; disetujui owner). Kunci publik diturunkan dengan ECDH terhadap titik dasar karena `compute_public_key` hanya ada untuk test.
6. Mencabut worker menghapus barisnya di `worker_keys`.

## Konsekuensi

- Pesan di kanal yang membawa secret, klien `join` di sisi worker yang membuat kunci ini, dan penulisan kunci privat ke direktori state menyusul di 7.5. Sampai itu belum ada yang mengirim secret.
- **Kunci privat worker di disk hanya dilindungi mode 0600** (agent tidak punya master key). Siapa pun yang bisa membaca direktori state worker bisa membuka secret yang dikirim ke worker itu; itu sama dengan batas yang memang sudah berlaku bagi root di worker, karena app-nya berjalan di sana.
- Belum ada rotasi kunci worker; mengganti kunci berarti mencabut dan menambah worker lagi.
- Skema database naik ke 22. Sekaligus memperbaiki `SCHEMA_VERSION` yang tertinggal di 20 padahal migrasi 0021 sudah ada (#153).
- Belum diuji di VM sungguhan (10.2).
