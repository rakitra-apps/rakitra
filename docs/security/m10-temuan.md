# Temuan keamanan M10 (sementara)

Laporan ini dilengkapi di langkah 10.6h. Isinya baru bagian yang sudah dikerjakan; yang belum ditandai jelas.

## Selesai

| Langkah | Hasil |
|---|---|
| 10.6a Dependensi | `cargo audit` (249 crate) dan `cargo deny` bersih. `web/` belum punya `pnpm-lock.yaml`, jadi audit pnpm belum bisa dijalankan; ini harus ada sebelum rilis. |
| 10.4 `/security-review` | Tidak ada temuan berkeyakinan tinggi. |
| 10.4 `/code-review high` | Dua temuan penting dan enam nit, semuanya diperbaiki. |
| 10.6b Seccomp | Allowlist dibaca per syscall. **Temuan:** `clone3` tidak ada di allowlist, jadi proses yang membuat thread lewat glibc modern dibunuh (`SIGSYS`), bukan dijawab `ENOSYS`. Diperbaiki, dengan test yang gagal sebelum perbaikan (`an_app_can_still_start_a_thread_under_the_filters`). |
| 10.6b Landlock | Aturan dibaca. Tidak ada celah. Catatan desain di bawah. |

## Catatan desain (bukan cacat)

- `/tmp` dan data dir app boleh ditulis dan dieksekusi (Landlock `from_all`).
- Landlock hanya membatasi `bind` TCP; koneksi TCP keluar tidak dibatasi, jadi app bisa menjangkau port loopback app lain.
- Sertifikat worker yang diperbarui membiarkan yang lama berlaku sampai kedaluwarsa (ADR 0038).
- Batas DNS-01 yang diterima: TXT sisa setelah timeout, zona hanya halaman pertama, kredensial RFC 2136 dan acme-dns tidak diperiksa saat ditambahkan.

## Belum dikerjakan

- 10.6b di VM: batas privilege dan capability pada proses yang berjalan, setgid per app.
- 10.6c sampai 10.6h: pentest proxy dan API (`testssl.sh`, Autobahn, smuggling, slowloris), pentest panel, serangan multi-server, kebocoran secret, memory safety. Butuh VM lab dan alat yang belum terpasang (`testssl.sh`, Autobahn, `slowhttptest`).
- File yang belum dibaca per baris: `conn.rs`, `http2.rs`, `strict.rs`, dan sebagian `forward.rs` di proxy; sebagian besar `rakitra-crypto` dan penyedia DNS.
