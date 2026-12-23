# 0028 · Peran agent: `rakitrad --role agent` dan desired state berupa file berversi

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "kerjakan M7 sampai selesai termasuk merge")
- **Memperbarui**: [ADR 0027](0027-agent-channel.md) (memakai kanalnya dari sisi worker)

## Konteks

Worker harus tetap menjalankan app dan proxy-nya saat main mati atau tidak terjangkau, dan harus lebih ringan dari main. Ia tidak boleh membawa database, API, atau Web UI.

## Keputusan

1. **`rakitrad --role agent`** (bawaan `--role main`). Peran agent tidak membuka SQLite, tidak membuat `api.sock`, tidak menyajikan Web UI, dan tidak membutuhkan master key (maka `--key-dir` tidak wajib). Ia tetap menolak berjalan sebagai root.
2. **Direktori state** `--agent-state-dir` (bawaan `/var/lib/rakitra-agent`) berisi `main` (satu baris `host:port`), `ca.pem`, `worker.pem`, `worker.key`, dan `desired/`. Kunci wajib file biasa (bukan symlink) milik user agent dengan mode tanpa akses grup/lainnya; file lain juga harus file biasa, paling besar 64 KiB. Salah satu yang tidak memenuhi membuat agent menolak start.
3. **Menyambung terus.** Agent menyambung ke main lewat `rakitra-link` dengan `Backoff` 1 detik sampai 60 detik plus jitter, menjawab `ping` dengan `pong`, dan menyambung ulang saat kanal putus. App yang sedang berjalan tidak bergantung pada kanal.
4. **Desired state = file berversi** `desired/<versi 20 digit>.json`. Penulisan: file sementara, fsync, rename, fsync direktori. Versi harus naik ketat. Yang terbaru dan valid dipakai; bila yang terbaru rusak, agent jatuh ke versi sebelumnya. Tiga versi terakhir disimpan. File paling besar 1 MiB dan harus JSON; dibuka dengan `O_NOFOLLOW`; direktorinya mode 0700.
5. **Anggaran**: RSS idle dan puncak ≤ 15 MiB, diukur oleh `rakitra-budget agent` terhadap main palsu (`just budget`).

## Konsekuensi

- Kanal baru membawa jabat tangan dan detak jantung saja. Pesan desired state, secret (7.4), status, log, dan penulisan file kredensial (lewat `join`) menyusul di 7.5; `Store::commit` belum dipanggil sampai saat itu.
- Unit systemd untuk agent dan perintah `join` di installer menyusul di 7.5. Sampai itu, direktori state diisi tangan.
- Sertifikat worker belum diperbarui (lihat ADR 0026).
- Belum diuji di VM sungguhan (10.2).
