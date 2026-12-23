# 0036 · Klien join di worker: `rakitra join`

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7, "lanjut ke 7.5d dan 7.5e sampai selesai")

## Konteks

Main sudah menerbitkan token join dan menandatangani CSR ([ADR 0026](0026-internal-ca-and-join.md)), dan agent membaca kredensialnya dari direktori status ([ADR 0028](0028-agent-role.md)). Yang belum ada adalah pihak yang membuat kunci di worker, memanggil `POST /v1/agent/join`, dan menulis file kredensial itu. `rakitrad` tidak punya klien TLS ke domain publik (tidak memuat root CA sistem), sedangkan CLI `rakitra` sudah punya, dan petunjuk yang dicetak `rakitra server add` sudah menyebut `rakitra join`.

## Keputusan

1. **`rakitra join <https://panel> --name <nama> [--state-dir <dir>]`** ada di CLI, memakai transport `https://` yang sama dengan `rakitra login` (root CA sistem, tanpa opsi melewati verifikasi). Alamat selain `https://` ditolak: token tidak boleh lewat jalur lain. Alamat IPv6 ditolak karena agent membaca `main` sebagai `host:port`.
2. **Dijalankan sebagai user agent, bukan root** (ADR 0028). Root ditolak; direktori status (default `/var/lib/rakitra-agent`) dibuat 0700 bila belum ada, dan ditolak bila bukan direktori, tautan, milik user lain, atau bisa ditulis orang lain.
3. **Kunci dibuat di worker**: kunci dan CSR sertifikat lewat `WorkerRequest::generate`, kunci kotak X25519 lewat `WorkerSecretKey::generate` ([ADR 0029](0029-worker-secrets.md)). Hanya CSR dan bagian publik kunci kotak yang dikirim.
4. **Token tidak lewat argumen** (terlihat di `ps` dan riwayat shell): dibaca dari prompt tanpa gema, atau satu baris stdin. Token tidak masuk ke pesan galat.
5. **File ditulis sebagai file biasa baru** (`create_new`, tanpa mengikuti tautan): `worker.key` dan `box.key` mode 0600; `ca.pem`, `worker.pem`, dan `main` mode 0644; `main` ditulis terakhir. Bila satu penulisan gagal, file yang sudah ditulis dihapus. Direktori yang sudah berisi salah satu file itu ditolak, supaya join ulang tidak menimpa kredensial yang masih hidup: operator menghapusnya dengan sadar.
6. Jawaban main diperiksa sebelum ditulis: dua PEM sertifikat, masing-masing ≤ 64 KiB. Kepercayaan pada `ca.pem` bertumpu pada TLS ke domain panel (kepercayaan pada pemakaian pertama lewat kanal yang terverifikasi).

## Konsekuensi

- CLI `rakitra` kini bergantung pada `rakitra-pki` (rcgen, x509-parser) dan `rakitra-crypto`, dan `rustix` memakai fitur `process`; tidak ada crate luar baru. Biner CLI menjadi lebih besar; anggarannya belum diukur.
- Nama sertifikat tidak diperiksa di worker setelah join (main yang menentukan nama); pemeriksaan itu menyusul bersama pembaruan sertifikat.
- Unit systemd agent dan subperintah `join` di installer ada di [ADR 0037](0037-agent-unit-installer.md).
