# 0003 · Akses SQLite lewat `rusqlite`, bukan `sqlx`

- **Status**: Diterima
- **Tanggal**: 2026-12-10
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-10

## Konteks

[08-data](../08-data.md) semula menetapkan `sqlx` untuk SQLite, dengan dua alasan: query dicek saat compile (`sqlx::query!`) dan migrasi lewat `sqlx migrate`. Saat `rakitra-db` mulai dibangun di fase 0, ternyata `sqlx` 0.9.1 dengan fitur SQLite membawa masalah berikut:

- **Banyak dependensi.** Ia menarik sekitar 105 crate, antara lain `url`, `idna`, dan seluruh keluarga `icu` untuk normalisasi Unicode. Semua itu tidak dibutuhkan untuk SQLite lokal. Setiap crate tambahan memperluas permukaan serangan rantai pasok dan menambah ukuran `rakitrad`, yang anggaran RAM-nya ≤ 25 MB.
- **Bentrok dengan `deny.toml`.** Ia membawa `syn` 3 (lewat `displaydoc`, `synstructure`, `yoke-derive`, dan lainnya) dan dua versi `hashbrown`, padahal `serde_derive` masih memakai `syn` 2. `deny.toml` menolak versi ganda, jadi `sqlx` hanya bisa dipakai dengan banyak pin versi atau pengecualian kebijakan.
- **Alat tambahan untuk query yang dicek.** `query!` butuh `DATABASE_URL` saat build, atau metadata offline yang dibuat dengan `sqlx-cli` dan disimpan di repo.

Kedua pilihan di bawah sama-sama menyertakan SQLite (kode C) lewat `libsqlite3-sys`. Belum ada implementasi SQLite dalam Rust murni yang cukup matang untuk dipakai.

## Pilihan yang dipertimbangkan

1. **`sqlx`, dengan pengecualian versi ganda.**
   - Kelebihan: query dicek saat compile, API async.
   - Kekurangan: sekitar 105 crate, pengecualian di `deny.toml`, `sqlx-cli` di CI, binary lebih besar.
2. **`rusqlite` (fitur `bundled`).**
   - Kelebihan: hanya 10 crate termasuk SQLite, tanpa versi ganda, API kecil dan sinkron yang cocok dengan desain satu writer.
   - Kekurangan: tanpa cek query saat compile dan tanpa migrator bawaan.

## Keputusan

Pilihan 2: **`rusqlite`** dengan SQLite yang di-bundle, sehingga versinya dikunci oleh `Cargo.lock`, bukan bergantung pada distro.

Dua kekurangannya ditutup di `rakitra-db` sebagai berikut.

**Pengganti cek query saat compile:**
- Semua pernyataan SQL adalah konstanta di satu modul.
- Sebuah test mem-*prepare* setiap konstanta itu terhadap skema hasil migrasi, sehingga salah nama tabel atau kolom gagal di test.
- Nilai hanya masuk lewat parameter binding. SQL tidak pernah dirangkai dari input.

**Pengganti `sqlx migrate`:**
- Migrator kecil yang hanya maju. File SQL di `crates/rakitra-db/migrations/` di-embed ke binary.
- Versi skema disimpan di `PRAGMA user_version`.
- Setiap migrasi berjalan dalam satu transaksi.
- Isi migrasi yang sudah dirilis dikunci oleh test checksum.

**API async untuk `rakitrad` tetap ada:**
- Satu thread writer menerima pekerjaan lewat channel tokio yang ber-batas.
- Pembacaan memakai pool koneksi read-only di `spawn_blocking`.

## Konsekuensi

- [08-data](../08-data.md) diperbarui: `sqlx::query!` dan `sqlx migrate` diganti dengan aturan di atas. [coding-standards](../dev/coding-standards.md) menyebut query berparameter lewat `rusqlite`.
- Build `rakitrad` butuh compiler C untuk SQLite yang di-bundle. Ini juga berlaku untuk build musl, yang akan ditangani saat job build musl `rakitrad` dibuat.
- Pembaruan SQLite datang lewat pembaruan `libsqlite3-sys`, diawasi `cargo audit`. Advisory SQLite (CVE) juga harus dipantau, karena tidak semuanya muncul sebagai advisory RustSec.
