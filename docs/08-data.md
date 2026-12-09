# 08 · Data (SQLite)

## Konfigurasi

- Mode WAL, `synchronous=NORMAL`, `foreign_keys=ON`, `busy_timeout` diset.
- Satu writer (task tunggal yang menerima perintah tulis lewat channel bounded) + pool reader.
- Semua query memakai parameter binding (`sqlx::query!` yang dicek saat compile). Tidak ada SQL yang dirangkai dari string input.
- Database hanya ada di server **main**. Worker menyimpan desired state dalam file berversi, bukan SQLite.

## Migrasi

- Migrasi berversi dengan `sqlx migrate`, disimpan di `crates/rakitra-db/migrations/`.
- Migrasi hanya maju (forward-only). Sebelum migrasi, `rakitrad` membuat backup otomatis (`VACUUM INTO`).
- Setiap migrasi punya test: skema sebelum → migrasi → data lama tetap valid dan terbaca.
- Migrasi yang sudah dirilis **tidak boleh diubah**. Koreksi dibuat sebagai migrasi baru.

## Tabel inti (sketsa)

| Kelompok | Tabel |
|---|---|
| Identitas | `users`, `credentials` (password/passkey/totp), `sessions`, `api_tokens`, `devices`, `vpn_peers` |
| Workload | `projects`, `environments`, `apps`, `deployments`, `releases`, `databases` |
| Jaringan | `domains`, `certificates`, `dns_providers` |
| Konfigurasi | `env_vars` (terenkripsi), `settings` |
| Infrastruktur | `servers`, `backups` |
| Jejak | `audit_log` (append-only) |

ID memakai UUIDv7 (terurut waktu) dan dibungkus newtype di Rust (`AppId`, `UserId`, …) sehingga tidak bisa tertukar. Tipe ID ada di `rakitra-core`. Bentuk teksnya hanya satu: 36 karakter heksadesimal huruf kecil dengan tanda hubung (`0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f`). Huruf besar, kurung kurawal, awalan `urn:uuid:`, tanpa tanda hubung, versi selain 7, dan varian selain RFC 9562 ditolak saat parsing, sehingga satu ID tidak punya dua ejaan.

## Backup

- Backup internal: `VACUUM INTO` terjadwal + opsi upload terenkripsi ke S3-compatible.
- Restore diuji di CI: backup → hapus → restore → isi identik.
- `audit_log` tidak bisa diubah lewat API; penghapusan hanya lewat kebijakan retensi yang tercatat di log itu sendiri.
