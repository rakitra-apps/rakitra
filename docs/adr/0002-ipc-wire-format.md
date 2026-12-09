# 0002 · Format wire IPC: JSON dengan length prefix

- **Status**: Diterima
- **Tanggal**: 2026-12-09
- **Pengusul**: Claude Code (format dipilih owner saat perencanaan Fase 0)
- **Disetujui oleh**: owner, 2026-12-09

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

**Transport dan koneksi**
- Unix domain socket (`SOCK_STREAM`).
- Satu koneksi membawa tepat satu request dan satu response, lalu ditutup. Tidak ada multiplexing dan tidak ada koneksi yang menunggu request berikutnya. Membuka koneksi UDS itu murah, sedangkan aturan ini menghapus dua masalah sekaligus: koneksi idle, dan stream yang posisinya tidak jelas setelah error.

**Frame**
- Panjang payload `u32` big-endian, diikuti payload sepanjang itu.
- Setiap link menetapkan batasnya sendiri lewat `Limits`: panjang maksimum frame (1 byte sampai paling banyak 1 MiB) dan batas waktu. Helper memakai batas kecil (puluhan KiB) agar muat di anggaran RAM 3 MB.
- Panjang 0 atau di atas batas ditolak **sebelum** payload dibaca atau memori dialokasikan.
- Pengirim berhenti meng-encode begitu payload melewati batas, sehingga pesan yang terlalu besar tidak pernah memenuhi memori.
- Memori per koneksi di penerima: payload (paling banyak sebesar batas link) ditambah nilai hasil decode-nya, yang bisa lebih besar dari JSON-nya. Server membatasi jumlah koneksi yang dilayani bersamaan.

**Payload**
- Satu objek JSON UTF-8, salah satu dari dua bentuk:
  - pesan: `{"v":1,"id":"<UUIDv7>","body":<pesan>}`;
  - penolakan: `{"v":1,"rejected":"version_mismatch" | "invalid_frame" | "invalid_message"}`.
- Kedua bentuk memakai `deny_unknown_fields`. Payload yang bukan objek ditolak, termasuk bentuk array yang sebenarnya juga diterima `serde`.
- `Envelope` tidak punya `Deserialize` publik. Satu-satunya jalan masuk adalah `Envelope::from_payload`, yang mengecek versi lebih dulu.

**Versi**
- `v` (`u16`) adalah satu-satunya field yang dijamin ada di semua versi protokol. Penerima membaca `v` lebih dulu dan mengabaikan sisa payload. Kalau nilainya berbeda dari versinya sendiri, penerima melaporkan `VersionMismatch { ours, theirs }`, bukan error parsing.
- Setiap perubahan pada envelope atau pada tipe pesan mana pun (field, varian, atau tipe baru) menaikkan `PROTOCOL_VERSION`.
  - Aturan ini berlaku sejak rilis pertama (v0.1.0). Sebelum itu tidak ada binary terpasang yang bisa salah tafsir, jadi pesan yang ditambahkan selama fase 0 (misalnya `rakitra_ipc::helper`) tetap masuk versi `1`. Perjelasan ini disetujui owner pada 2026-12-10.
- Tidak ada negosiasi: kedua sisi harus memakai versi yang sama persis.

**Penolakan**
- Server yang gagal menerima pesan karena isinya (versi lain, frame kosong atau terlalu besar, pesan tidak valid) membalas dengan frame penolakan dalam versinya sendiri, lalu menutup koneksi. `Rejection::for_error` menentukan balasannya.
- Masalah koneksi (tertutup, timeout, error socket) tidak dibalas.
- Klien juga membaca `v` lebih dulu. Klien dengan versi lain melihat `VersionMismatch`, sedangkan klien dengan versi yang sama melihat `Rejected { reason }`. Kedua sisi mendapat error yang jelas.

**ID request**
- `id` adalah `RequestId` dari `rakitra-core`. Response membawa `id` yang sama, sehingga log `rakitrad` dan helper bisa dihubungkan. Penolakan tidak membawa `id`, karena request yang ditolak belum tentu terbaca.

**Aturan untuk tipe pesan**

Envelope sudah ketat. Tipe pesan di dalamnya ditulis oleh crate lain dan harus mengikuti aturan ini, karena perilaku bawaan `serde` lebih longgar:
- Enum pesan memakai representasi bawaan `serde` (externally tagged) dengan `rename_all = "snake_case"`, misalnya `"ping"` atau `{"write_unit":{…}}`. Setiap struct dan enum memakai `deny_unknown_fields`.
- Field `Option` tetap wajib ditulis (boleh `null`): pakai `#[serde(deserialize_with = "Option::deserialize")]`. Tanpa itu, field yang tidak ada diam-diam menjadi `None`.
- Map (`HashMap`, `BTreeMap`) tidak dipakai di pesan ke helper. Kalau sangat perlu, pakai deserializer yang menolak key ganda, karena bawaan `serde_json` memakai nilai terakhir.
- String yang diteruskan ke sistem operasi (path, nama user, argumen) dibungkus newtype yang memvalidasi isinya dan menolak byte NUL.
- `serde` juga menerima struct di dalam pesan dalam bentuk array (`["hi"]` untuk `{"text":"hi"}`). Ini tidak melanggar tipe dan tidak dianggap celah, tetapi validasi tidak boleh bergantung pada nama field.
- Secret di dalam pesan dibungkus `SecretString`/`SecretBox`, karena `Debug` milik `Envelope` mencetak isi pesan.

**Peer**
- Kedua sisi memeriksa UID lawan lewat `require_peer_uid` (`SO_PEERCRED`) sebelum membaca atau menulis apa pun:
  - di `helper.sock`, server hanya menerima UID `rakitrad`, dan `rakitrad` hanya bicara ke server ber-UID 0;
  - di `proxy.sock`, `rakitrad` hanya bicara ke server ber-UID `rakitra-proxy`.
- Cek di sisi klien mencegah `rakitrad` mengirim data sensitif ke proses lain yang kebetulan memakai path socket yang sama.

**Batas waktu**
- Setiap baca dan tulis frame punya batas waktu yang mencakup seluruh frame: dari menunggu byte pertama sampai byte terakhir. Peer yang mengirim pelan-pelan tidak bisa menahan koneksi melewati batas itu.
- Karena satu koneksi hanya membawa satu request, tidak ada waktu idle yang perlu dibedakan. Batas waktu klien untuk menunggu response ditentukan per panggilan, sesuai lamanya operasi.

**Cancel safety**
- Fungsi baca dan tulis tidak cancel-safe. Setelah error, timeout, atau future yang dibatalkan, posisi di stream tidak diketahui, sehingga koneksi harus ditutup.

**Error**
- Error parsing hanya menyimpan posisi (baris dan kolom), bukan pesan asli `serde_json`. Pesan asli bisa mengutip nilai dari payload, dan payload bisa berisi secret yang lalu masuk ke log.

## Konsekuensi

- **Lebih mudah**:
  - Pesan bisa dilihat dan dibuat dengan tangan untuk debugging.
  - Ketidakcocokan versi selalu terdeteksi dengan pesan yang jelas di kedua sisi.
  - Memori per koneksi dibatasi oleh batas frame link itu.
- **Lebih sulit**:
  - Payload biner (misalnya isi file) harus di-encode, misalnya base64, dan tetap di bawah batas link. Data yang lebih besar dikirim lewat file di direktori yang hak aksesnya dibatasi, dan pesan IPC hanya membawa path-nya. Kebutuhan seperti ini dibahas di ADR tersendiri.
  - Perubahan kecil pada pesan mana pun menaikkan versi, sehingga upgrade bertahap antar binary harus dilakukan bersamaan.
  - Penulis tipe pesan harus mengikuti aturan di atas, karena `serde` tidak menegakkannya sendiri.
- **Dokumen**:
  - [01-architecture](../01-architecture.md#komunikasi-antar-binary) merujuk ADR ini.
  - [ADR README](README.md) mendaftarkannya.
- **Test dan CI**:
  - `rakitra-ipc` mengetes:
    - batas frame (0, 1, batas link, batas + 1, `u32::MAX`);
    - koneksi tertutup di setiap posisi byte;
    - timeout untuk peer yang diam, berhenti di tengah, atau mengirim sedikit demi sedikit;
    - ketidakcocokan versi, penolakan, field tak dikenal, key ganda, nesting sangat dalam, angka dalam berbagai penulisan, dan UTF-8 tidak valid;
    - pengecekan UID peer.
  - Target fuzz `ipc_envelope` dan `ipc_frame` ada di `fuzz/`.
  - Mutation testing mingguan untuk seluruh crate dengan target 100 % ([testing](../dev/testing.md#mutation-testing)).
