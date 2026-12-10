# 0007 · Retensi `audit_log` dan backup pra-migrasi

- **Status**: Diterima
- **Tanggal**: 2026-12-10
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-10
- **Amandemen**: disetujui owner, 2026-12-10, setelah langkah 1.3a dibangun (PR #31). Lihat [Amandemen 2026-12-10](#amandemen-2026-12-10).

## Konteks

`audit_log` saat ini *append-only* penuh: trigger dari migrasi `0001` menolak setiap `UPDATE` dan `DELETE` ([08-data](../08-data.md#yang-sudah-ada-migrasi-0001)). Tanpa retensi, tabel ini tumbuh tanpa batas di VPS 1 vCPU / 512 MB dengan disk kecil. Satu entri berukuran sekitar 200–800 byte. Instalasi sibuk dengan 1.000 entri per hari menambah sekitar 100–300 MB per tahun.

Backup pra-migrasi (`<data>/rakitra-v<versi lama>-<unix ms>.db`) juga belum pernah dihapus. Setiap upgrade yang membawa migrasi menambah satu salinan penuh database.

Batasan:
- Log audit adalah bukti. Retensi tidak boleh menjadi jalan untuk menghapus jejak. Ancaman yang dihadapi adalah sesi owner yang dicuri lewat panel, bug, atau query yang salah. Proses root yang bisa langsung mengubah file database berada di luar jangkauan perlindungan ini (seperti yang sudah dicatat di 08-data).
- Penghapusan harus tercatat di log itu sendiri ([roadmap 1.3](../roadmap/fase-1.md#m1--domain-data-dan-crypto)).
- Writer hanya satu. Penghapusan besar tidak boleh menahan penulisan lain terlalu lama.
- Tanpa dependensi baru.

## Pilihan yang dipertimbangkan

**Siapa yang menegakkan aturan penghapusan**

1. **Hanya kode Rust.** Trigger `0001` dihapus dan `rakitra-db` menghapus entri di atas batas umur. Sederhana, tetapi bug atau query yang salah bisa menghapus apa saja, termasuk entri kemarin.
2. **Trigger baru yang hanya mengizinkan penghapusan tertentu, ditambah kode Rust untuk kebijakannya.** Database sendiri menolak penghapusan yang melanggar aturan dasar, apa pun asal query-nya. Kekurangannya: aturan dasar hanya bisa diubah lewat migrasi baru.
3. **Tabel arsip atau rotasi file** (entri lama dipindah ke file lain). Menambah format penyimpanan baru dan tetap butuh kebijakan penghapusan untuk arsipnya. Terlalu besar untuk masalah ini.

**Di mana batas umur diatur**

1. **Setting di database** (`settings`), bisa diubah lewat API. Pencuri sesi owner bisa memendekkan retensi lalu menunggu penghapusan berikutnya.
2. **Argumen `rakitrad`** di unit systemd/OpenRC milik root, seperti `--data-dir`. Hanya orang yang punya akses root ke server yang bisa mengubahnya.

## Keputusan

Trigger baru (pilihan 2) dan argumen `rakitrad` (pilihan 2).

### Aturan dasar di database (migrasi `0003`)

Trigger `audit_log_no_delete` diganti. Sebuah baris `audit_log` hanya boleh dihapus kalau **kedua** syarat ini terpenuhi:

- **Sudah berumur minimal 90 hari** menurut jam database: `OLD.at <= unixepoch('subsec') * 1000 - 90 hari`. Batas 90 hari ini adalah lantai keras. Mengubahnya butuh migrasi baru.
- **Baris itu adalah yang tertua yang tersisa**: `OLD.seq = (SELECT min(seq) FROM audit_log)`. Riwayat hanya bisa dipotong dari awal, tidak pernah dibolongi di tengah. Satu entri yang memberatkan tidak bisa dihapus sendirian sambil tetangganya dibiarkan.

Trigger baru `audit_log_no_replace` menolak `INSERT` yang `seq` atau `id`-nya sudah ada. Tanpa trigger ini, `INSERT OR REPLACE` pada entri lama bisa menghapus entri itu lalu memasukkan versi palsu dengan nomor yang sama. Trigger `audit_log_no_update` tetap seperti sekarang.

Semua ini sudah dicoba di SQLite 3.54 dengan `trusted_schema=OFF`. `unixepoch()` boleh dipakai di trigger, dan `min(seq)` memakai primary key sehingga murah. Test migrasi akan mengunci perilakunya.

### Kebijakan di `rakitrad`

- Argumen `--audit-retention-days <N>`, dengan N antara 90 dan 3650. Default **365**. Nilai di luar rentang ditolak saat start dengan pesan yang menyebut rentangnya.
- `Database::purge_audit(retention)` di `rakitra-db` menghapus entri tertua yang lebih tua dari batas. Penghapusan berhenti di entri pertama yang masih terlalu muda, jadi tidak pernah membuat lubang walaupun jam pernah mundur.
- Setiap batch berisi paling banyak 5.000 entri dan dijalankan dalam satu transaksi bersama entri baru `audit.purge`:
  - actor `rakitrad`, source `retention`;
  - target misalnya `1234 events, seq 1-1234`. Target hanya berisi jumlah dan rentang nomor, tanpa isi entri yang dihapus.
- Entri `audit.purge` adalah entri terbaru, jadi tidak ikut terhapus. Kalau entri audit gagal ditulis, penghapusannya ikut batal.
- Batch berikutnya adalah pekerjaan writer yang terpisah, sehingga penulisan lain bisa masuk di antaranya. Kalau tidak ada yang perlu dihapus, tidak ada entri yang ditulis.
- `rakitrad` menjalankan retensi saat start lalu setiap 24 jam. Kegagalannya dicatat di log `rakitrad` dan tidak menghentikan daemon. Data yang tidak terhapus tetap aman.

### Backup pra-migrasi

- Setelah migrasi **berhasil**, `rakitra-db` menyimpan **3** backup pra-migrasi terbaru dan menghapus yang lebih lama. Kalau migrasi gagal, tidak ada yang dihapus, karena backup itu dibutuhkan untuk pemulihan.
- Yang dihitung dan dihapus hanya file di direktori data yang:
  - namanya persis `rakitra-v<angka>-<angka>.db`;
  - berupa file biasa milik user proses, dicek dengan `lstat` sehingga symlink tidak pernah diikuti.
  
  File lain tidak pernah disentuh.
- Urutan "terbaru" diambil dari angka milidetik di nama file, bukan dari mtime yang bisa berubah karena alat lain.
- Penghapusan berjalan selama `rakitra.lock` dipegang. Kegagalan menghapus tidak menghentikan pembukaan database. Kegagalan itu dikembalikan ke `rakitrad` untuk dicatat sebagai peringatan, tanpa isi database.

### Yang dijamin dan yang tidak

- **Dijamin:** tidak ada entri yang berumur kurang dari 90 hari yang hilang lewat SQL. Tidak ada lubang di tengah riwayat. Entri lama tidak bisa ditimpa. Setiap penghapusan meninggalkan entri `audit.purge` di transaksi yang sama.
- **Bergantung pada jam sistem:** kalau jam server melompat jauh ke depan, entri bisa dianggap tua lebih cepat. Jam yang mundur hanya menunda penghapusan. Server dianjurkan memakai NTP (catatan instalasi di M6).
- **Salinan tetap ada:** entri yang sudah dihapus masih ada di backup pra-migrasi sampai backup itu dirotasi, dan di file WAL sampai checkpoint. Di file utama, `secure_delete=ON` menimpa halaman yang dihapus.
- **Di luar jangkauan:** proses yang punya akses langsung ke file database, atau root yang mengubah argumen `rakitrad`. Ekspor log audit ke tempat lain dibahas bersama backup S3 di fase 2.

## Konsekuensi

- Migrasi `0003` menambah dan mengganti trigger. Belum ada kolom baru. Test migrasi membuktikan:
  - penghapusan entri muda ditolak;
  - penghapusan dari tengah ditolak;
  - `INSERT OR REPLACE` ditolak;
  - pemotongan dari awal diterima.
- Langkah 1.3 dibagi menjadi dua PR:
  - **1.3a** di `rakitra-db`: migrasi `0003`, `purge_audit`, dan rotasi backup pra-migrasi.
  - **1.3b** di `rakitrad`: argumen `--audit-retention-days`, jadwal 24 jam, dan pencatatan peringatan.
- Dokumen yang diperbarui:
  - [08-data](../08-data.md): bagian audit_log, migrasi, dan backup;
  - [04-security](../04-security.md): jaminan audit log;
  - roadmap fase 1;
  - CHANGELOG, karena retensi mengubah perilaku yang terlihat pengguna.
- Mengubah lantai 90 hari, atau aturan potong-dari-awal, di kemudian hari butuh ADR dan migrasi baru.

## Amandemen 2026-12-10

Membangun dan me-review langkah 1.3a (PR #31) memperlihatkan beberapa hal yang tidak sesuai dengan rincian di atas. Owner menyetujui perubahan ini. Bagian ini mengalahkan teks di atasnya bila keduanya berbeda.

1. **Batas jaminan pencatatan.** Database memaksakan tiga aturan:
   - lantai 90 hari;
   - potong dari awal;
   - larangan `UPDATE` dan `REPLACE`.

   Entri `audit.purge` ditulis oleh `Database::purge_audit` di transaksi yang sama, tetapi **tidak** dipaksakan database. Jadi poin "Dijamin" tentang pencatatan hanya berlaku untuk penghapusan lewat retensi. `DELETE` lain yang lolos kedua aturan trigger, misalnya akibat bug, tidak meninggalkan jejak. Mitigasinya: tidak ada kode lain yang menghapus dari `audit_log`, semua SQL berupa konstanta di `sql.rs`, dan setiap `DELETE` baru terlihat saat review. Memaksakan pencatatan di database butuh kolom atau tabel baru, dan baru dipertimbangkan lewat ADR baru bila diperlukan.
2. **Jam yang dipakai purge.** Umur entri diukur dengan ekspresi jam SQLite yang sama dengan trigger (`CAST(unixepoch('subsec') * 1000 AS INTEGER)`), bukan dengan jam Rust. Dengan begitu, pembulatan atau selisih antar-pembacaan jam tidak bisa membuat satu batch ditolak trigger.
3. **Batas per pemanggilan.** Satu pemanggilan `purge_audit` menjalankan paling banyak 1.000 batch (5 juta entri). Sisanya menunggu jadwal berikutnya, sehingga pemanggilan selalu selesai.
4. **Backup yang baru dibuat selalu disimpan.** Dari 3 backup pra-migrasi yang disimpan, satu adalah backup yang dibuat oleh migrasi barusan. Dua lainnya adalah yang terbaru. Backup lama yang waktunya di masa depan, karena jam pernah terlalu maju, tidak bisa menggeser backup yang baru.
5. **Entri dari masa depan.** Satu entri yang ditulis saat jam terlalu maju menahan semua penghapusan di belakangnya. Langkah 1.3b mencatat peringatan untuk kasus ini.
