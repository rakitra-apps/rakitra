# 0005 · Kerangka fuzzing: lisensi libFuzzer dan entry point `rakitrad`

- **Status**: Diterima
- **Tanggal**: 2026-12-10
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-10. Feature `fuzzing` disetujui di rencana testkit; penanganan lisensi diserahkan ke Claude Code dengan syarat "tidak ada kemungkinan masalah sama sekali".

## Konteks

Fase 0 meminta kerangka fuzzing ([roadmap](../10-roadmap.md#fase-0-fondasi)), dan [testing](../dev/testing.md#fuzzing) mewajibkan target fuzz untuk setiap parser input yang tidak dipercaya. Ada dua hal yang belum diputuskan:

1. **Lisensi.** `cargo-fuzz` memakai `libfuzzer-sys`, yang menulis lisensinya `(MIT OR Apache-2.0) AND NCSA`. NCSA tidak ada di allowlist `deny.toml`, dan lisensi di luar allowlist butuh ADR ([coding-standards](../dev/coding-standards.md#dependensi)).
2. **Akses ke router API.** Target `api_request` harus memakai router, batas, dan tenggat yang sama dengan socket API. Semua itu ada di modul `pub(crate)` milik `rakitrad`.

## Pilihan yang dipertimbangkan

**Lisensi**
1. **Pengecualian khusus untuk `libfuzzer-sys` 0.4.13, ditambah ban untuk crate lain.**
   - Kelebihan: NCSA hanya diizinkan untuk satu crate di satu versi yang sudah diperiksa. Crate lain yang memakai NCSA tetap ditolak.
   - Kekurangan: upgrade `libfuzzer-sys` harus diperiksa ulang.
2. **NCSA masuk allowlist global.** Lebih ringkas, tetapi crate mana pun boleh memakai NCSA tanpa diperiksa.
3. **`fuzz/` tidak dicek `cargo deny`.** Lisensi dan advisory di `fuzz/Cargo.lock` lolos tanpa dilihat.

**Akses ke router**
1. **Feature `fuzzing` yang membuka `rakitrad::fuzzing` (tersembunyi dari dokumentasi), mati secara default.** Yang di-fuzz adalah jalur produksi itu sendiri, cukup lewat satu fungsi.
2. **Router dipindah ke crate library sendiri.** Perubahan arsitektur yang lebih besar untuk satu kebutuhan test.
3. **Salinan router di `fuzz/`.** Yang di-fuzz bukan kode yang berjalan di produksi.

## Keputusan

**Lisensi: pilihan 1.**
- Di `libfuzzer-sys` 0.4.13, ke-55 file libFuzzer yang dibundel berkepala `SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception`. LLVM sudah melisensi ulang kodenya, dan label NCSA di metadata adalah sisa sebelum itu. Kedua lisensi permisif dan kompatibel dengan AGPL-3.0.
- `deny.toml` mengizinkan NCSA hanya untuk `libfuzzer-sys@0.4.13`. Selain itu `libfuzzer-sys` di-ban untuk setiap crate selain `rakitra-fuzz`, sehingga tidak bisa masuk ke binary yang dirilis.
- `just deny` dan `just audit` juga memeriksa `fuzz/`.

**Akses ke router: pilihan 1.**
- `rakitrad::fuzzing::answer` melayani satu koneksi lewat `UnixStream::pair()` dengan `connection()` produksi: router, batas ukuran, keep-alive, dan tenggat yang sama. Yang dilewati hanya cek uid peer, karena kedua ujung milik proses yang sama.
- `lib.rs` menolak di-compile dengan feature `fuzzing` tanpa debug assertions. Build release mematikan debug assertions, sehingga build release dengan feature ini gagal. Build fuzz memakai `cargo fuzz --debug-assertions`.

## Konsekuensi

- Target fuzz:
  - `ipc_envelope`, `ipc_frame`, `helper_request` (sudah ada);
  - `core_id`, `db_setting_key`, `db_audit_event`, `api_answer`, `api_request` (baru).
- CI (job `fuzz`): setiap PR mem-build semua target. Sebuah target berjalan 5 menit bila PR menyentuh yang ia parse, `fuzz/`, atau `Cargo.lock`, dan 1 jam setiap malam. Jadwal GitHub berjalan di branch default (`main`), jadi run malam baru aktif setelah rilis pertama.
- `cargo mutants` berjalan dengan `--all-features`, agar kode di balik feature `fuzzing` ikut diuji.
- Temuan fuzzing pertama: hyper menutup koneksi tanpa jawaban bila request dan EOF dari client terbaca dalam satu `read` (`half_close` mati). Koneksi API kini memakai `half_close(true)`: client yang menutup sisi tulisnya setelah mengirim request tetap mendapat jawaban. Tenggat request (10 detik) dan koneksi (30 detik) tetap membatasi.
- Dokumen yang diperbarui: [testing](../dev/testing.md#fuzzing), [coding-standards](../dev/coding-standards.md#dependensi), [01-architecture](../01-architecture.md).
