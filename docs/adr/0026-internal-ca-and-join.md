# 0026 · CA internal dan join worker

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7)
- **Memperbarui**: [ADR 0008](0008-secret-encryption.md) (kunci CA disegel master key)

## Konteks

Worker menyambung ke main lewat mTLS ([arsitektur](../01-architecture.md)). Main perlu CA sendiri untuk menerbitkan sertifikat worker, cara aman memasukkan worker baru tanpa mengirim private key lewat jaringan, dan cara mencabut worker yang langsung berlaku.

## Keputusan

1. **Satu CA internal**, dibuat saat worker pertama ditambahkan, berlaku 10 tahun. Private key-nya disegel Keyring (HKDF `rakitra ca-key v1`, nama CA sebagai AAD) dan disimpan di tabel `ca`; di memori ia `Zeroizing`.
2. **Keypair dibuat di worker.** Worker mengirim CSR; CA hanya mengambil public key-nya. CN dan SAN ditentukan CA dari nama worker pada token, bukan dari CSR, sehingga worker tidak bisa meminta identitas lain.
3. **Sertifikat worker** hanya `clientAuth`, berlaku 1 tahun, serial acak 16 byte.
4. **Token join**: `rjt1_` + 64 heks acak, berlaku 15 menit, dipakai sekali, disimpan hanya sebagai hash SHA-256 dan ditampilkan sekali oleh `rakitra server add`. Menambah token untuk worker yang sudah join ditolak.
5. **Pencabutan = menghapus baris.** Sertifikat hanya dianggap sah selama barisnya di `worker_certificates` ada, `revoked_at` kosong, dan `not_after` belum lewat. `rakitra server remove` menghapus token dan sertifikat worker beserta barisnya dalam satu transaksi, sehingga pencabutan langsung berlaku dan gagal tertutup. Server main tidak bisa dihapus.
6. **Endpoint join** `POST /v1/agent/join` tanpa sesi (tokennya buktinya). Semua penolakan token menjawab 401 yang sama; kegagalan dibatasi per klien (memakai ulang throttle webhook, instance terpisah) dan pembacaan body dibatasi 4 sekaligus. CSR yang rusak tidak menghanguskan token.
7. **Audit**: `ca.create`, `server.token`, `server.join`, `server.remove`.

## Konsekuensi

- **Belum ada pembaruan sertifikat**: setelah 1 tahun worker harus di-join ulang (hapus lalu tambah). Pembaruan menyusul.
- **Rotasi master key belum menyegel ulang kunci CA**; sampai itu ditambahkan, rotasi master key mengharuskan CA dibuat ulang.
- Listener mTLS di main (yang memakai CA ini) dibuat di 7.2; sampai itu sertifikat belum dipakai untuk apa pun.
- Belum diuji di VM sungguhan (10.2).
