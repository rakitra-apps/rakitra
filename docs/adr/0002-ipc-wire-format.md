# 0002 · Format wire IPC: JSON dengan length prefix

- **Status**: Diusulkan
- **Tanggal**: 2026-12-09
- **Pengusul**: Claude Code (format dipilih owner saat perencanaan Fase 0)
- **Disetujui oleh**: owner (diisi saat diterima)

## Konteks

Binary Rakitra saling berbicara lewat Unix domain socket ([01-architecture](../01-architecture.md#komunikasi-antar-binary)):

- `rakitrad` ke `rakitra-helper`, yang berjalan sebagai root;
- `rakitrad` ke `rakitra-proxy`.

Jalur ke helper adalah batas privilege terpenting di sistem. Karena itu formatnya harus memenuhi syarat berikut:

- **Ketat**: setiap pesan di-parse menjadi enum Rust bertipe, dan field yang tidak dikenal ditolak.
- **Terbatas**: penerima tahu ukuran pesan sebelum membacanya, sehingga peer tidak bisa membuatnya menahan memori tanpa batas. Ini penting karena anggaran RAM helper ≤ 3 MB.
- **Berversi**: binary dengan versi protokol berbeda, misalnya saat upgrade bertahap, harus menolak dengan error yang jelas. Salah tafsir tidak boleh terjadi.
- **Mudah diperiksa**: pesan bisa dibaca saat debugging dan di-fuzz.
- **Hemat dependensi**: hanya `serde` dan `serde_json`, yang memang sudah dipakai di tempat lain.

## Pilihan yang dipertimbangkan

1. **JSON dengan length prefix u32**: panjang payload dalam 4 byte big-endian, lalu satu objek JSON.
   - Kelebihan: bisa dibaca manusia; ukuran diketahui sebelum dibaca; parser `serde_json` sudah teruji dan punya batas kedalaman (128).
   - Kekurangan: lebih besar dan sedikit lebih lambat daripada format biner. Pesan IPC kecil dan jarang, jadi ini tidak berpengaruh.
2. **Format biner (`postcard`/`bincode`)**:
   - Kelebihan: kecil dan cepat.
   - Kekurangan:
     - Tidak menyimpan nama field. Perubahan urutan field atau varian bisa terbaca diam-diam sebagai pesan lain kalau versi tidak dicek.
     - Sulit dibaca saat debugging.
     - Menambah dependensi.
3. **JSON per baris (NDJSON)**:
   - Kelebihan: sederhana.
   - Kekurangan: ukuran pesan baru diketahui setelah ketemu newline, sehingga penerima harus menampung data tanpa tahu batasnya.
4. **HTTP di atas UDS**:
   - Kelebihan: sudah familiar.
   - Kekurangan: parser HTTP dan dependensi `hyper` di helper terlalu berat untuk anggaran 3 MB. Permukaan serangannya juga lebih luas dari yang dibutuhkan.
5. **Protobuf / Cap'n Proto**:
   - Kelebihan: evolusi skema yang matang.
   - Kekurangan: butuh codegen dan dependensi tambahan. Fitur evolusinya juga tidak terpakai, karena semua binary dirilis bersama dari satu repo ([ADR 0001](0001-monorepo.md)).

## Keputusan

Pilihan 1, dengan aturan berikut. Implementasinya ada di `crates/rakitra-ipc`.

**Transport**
- Unix domain socket (`SOCK_STREAM`).
- Satu request mendapat satu response, berurutan dalam satu koneksi. Tidak ada multiplexing di versi 1.

**Frame**
- Panjang payload `u32` big-endian, diikuti payload sepanjang itu.
- Panjang yang sah: 1 byte sampai 1 MiB (1.048.576 byte).
- Panjang 0 atau di atas batas ditolak **sebelum** payload dibaca atau memori dialokasikan.

**Payload**
- Satu objek JSON UTF-8: `{"v":1,"id":"<UUIDv7>","body":<pesan>}`.
- `deny_unknown_fields` berlaku di envelope dan di setiap struct pesan.
- Payload yang bukan objek ditolak, termasuk bentuk array yang sebenarnya juga diterima `serde`.

**Versi**
- `v` (`u16`) adalah satu-satunya field yang dijamin ada di semua versi protokol. Penerima membaca `v` lebih dulu dan mengabaikan sisa payload. Kalau nilainya berbeda dari versinya sendiri, penerima melaporkan `VersionMismatch { ours, theirs }`, bukan error parsing.
- Setiap perubahan pada envelope atau pada tipe pesan mana pun (field, varian, atau tipe baru) menaikkan `PROTOCOL_VERSION`.
- Tidak ada negosiasi: kedua sisi harus memakai versi yang sama persis.

**Ketidakcocokan versi**
- Server yang menerima versi lain mencatatnya, lalu membalas dengan pesan error dalam versinya sendiri (kalau bisa) dan menutup koneksi.
- Klien juga membaca `v` lebih dulu, sehingga kedua sisi melihat ketidakcocokan versi yang jelas.

**ID request**
- `id` adalah `RequestId` dari `rakitra-core`. Response membawa `id` yang sama, sehingga log `rakitrad` dan helper bisa dihubungkan.

**Bentuk pesan**
- Enum pesan memakai representasi bawaan `serde` (externally tagged) dengan `rename_all = "snake_case"`, misalnya `"ping"` atau `{"write_unit":{…}}`.

**Peer**
- Server memanggil `require_peer_uid` (`SO_PEERCRED`) sebelum membaca byte apa pun.
- Di `helper.sock`, hanya UID `rakitrad` yang diterima.

**Batas waktu**
- Setiap baca dan tulis frame punya batas waktu yang mencakup seluruh frame, dari byte pertama sampai byte terakhir. Peer yang mengirim pelan-pelan tidak bisa menahan koneksi melewati batas itu.

**Error**
- Error parsing hanya menyimpan posisi (baris dan kolom), bukan pesan asli `serde_json`. Pesan asli bisa mengutip nilai dari payload, dan payload bisa berisi secret yang lalu masuk ke log.

## Konsekuensi

- **Lebih mudah**:
  - Pesan bisa dilihat dan dibuat dengan tangan untuk debugging.
  - Ketidakcocokan versi selalu terdeteksi dengan pesan yang jelas.
  - Penerima tidak pernah menahan lebih dari 1 MiB per koneksi.
- **Lebih sulit**:
  - Payload biner (misalnya isi file) harus di-encode, misalnya base64, dan tetap di bawah 1 MiB. Data yang lebih besar dikirim lewat file di direktori yang hak aksesnya dibatasi, dan pesan IPC hanya membawa path-nya. Kebutuhan seperti ini dibahas di ADR tersendiri.
  - Perubahan kecil pada pesan mana pun menaikkan versi, sehingga upgrade bertahap antar binary harus dilakukan bersamaan.
- **Dokumen**:
  - [01-architecture](../01-architecture.md#komunikasi-antar-binary) merujuk ADR ini.
  - [ADR README](README.md) mendaftarkannya.
- **Test dan CI**:
  - `rakitra-ipc` mengetes:
    - semua batas frame (0, 1, 1 MiB, 1 MiB + 1, `u32::MAX`);
    - koneksi tertutup di setiap posisi byte;
    - timeout, ketidakcocokan versi, field tak dikenal, key ganda, nesting sangat dalam, dan UTF-8 tidak valid;
    - pengecekan UID peer.
  - Target fuzz untuk decode frame dan envelope ditambahkan bersama `rakitra-testkit` (Fase 0).
  - Mutation testing mingguan untuk seluruh crate dengan target 100 % ([testing](../dev/testing.md#mutation-testing)).
