# 0013 · Skema `rakitra.toml` dan tipe binary

- **Status**: Diterima
- **Tanggal**: 2026-12-13
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-13 (langkah 3.4d: `rakitra.toml` dengan dependensi `toml` yang hanya mem-parse, dan tipe binary; detail skema dipilih Claude Code atas mandat owner "pilih yang terbaik")
- **Memperbarui**: [ADR 0012](0012-builds-and-toolchains.md) (deteksi langkah 1), [06-interfaces](../06-interfaces.md#config-as-code-opsional), [02-runtime](../02-runtime.md) (builder)

## Konteks

[ADR 0012](0012-builds-and-toolchains.md) menetapkan bahwa `rakitra.toml` di akar sumber, bila ada, menentukan tipe proyek dan perintahnya, tetapi menunda skema dan parsernya ([amandemen 3.4a](0012-builds-and-toolchains.md#amandemen-34a)). Tipe **binary** (program jadi yang diunggah, tanpa build) juga belum ada. Sketsa di [06-interfaces](../06-interfaces.md#config-as-code-opsional) memuat banyak key (`runtime`, `port`, `[resources]`, `[healthcheck]`, `[[domains]]`) yang fiturnya baru datang di milestone lain.

Batasan:

- File ini datang dari sumber yang tidak dipercaya (upload atau repo Git). Parsernya harus menolak key yang tidak dikenal, membatasi ukuran dan kedalaman, dan pesan error-nya tidak boleh mengulang isi file.
- Build tetap berupa langkah bertipe yang disusun helper ([amandemen 3.4b](0012-builds-and-toolchains.md#amandemen-34b)). `rakitra.toml` tidak boleh menjadi jalan untuk perintah build bebas tanpa keputusan baru.
- Anggaran binary `rakitrad` 6 MiB.

## Pilihan yang dipertimbangkan

### A. Parser

1. **Crate `toml` dengan fitur `std`, `serde`, `parse` saja** (tanpa `display`, tanpa `preserve_order`). Parser standar TOML 1.1, batas rekursi bawaan aktif. Kekurangan: dependensi baru (`toml`, `toml_parser`, `toml_datetime`, `serde_spanned`, `winnow`).
2. **Parser buatan sendiri** untuk subset TOML. Tanpa dependensi, tetapi TOML punya banyak bentuk (inline table, dotted key, string literal), dan parser setengah jadi adalah sumber bug keamanan.

### B. Bentuk skema

1. **Hanya key yang sudah ada fiturnya**, dengan `deny_unknown_fields`. Key dari sketsa yang fiturnya belum ada ditolak sampai milestone-nya menambahkannya lewat amandemen.
2. **Seluruh sketsa diterima, key yang belum didukung diabaikan.** Pengguna mengira `port` atau `[resources]` berlaku padahal tidak.

### C. Perintah build

1. **Tetap langkah bertipe**: `rakitra.toml` hanya memilih tipe, versi Node, apakah `npm run build` dijalankan, dan package Go.
2. **Perintah build bebas** (mis. `build = "make release"`). Butuh request helper baru; ditunda.

### D. Cara tipe binary masuk ke rilis

1. **Sumber disalin langsung ke rilis** oleh `rakitrad` dengan aturan salinan yang sama seperti hasil build (pemilik entri sama dengan pemilik direktori sumber, symlink hanya ke dalam, tanpa device/FIFO/socket, batas ukuran dan jumlah). Tidak ada toolchain dan tidak ada `run_build`.
2. **Lewat `run_build` dengan nol langkah.** Mengubah protokol helper hanya untuk menyalin.

## Keputusan

**A1, B1, C1, D1.**

### Skema (fase 1)

```toml
[app]
build = "auto"                        # auto (default) | node | go | binary | static
start = "node dist/server.js"         # atau array: ["bin/server", "--mode", "prod"]

[node]                                # hanya untuk tipe node
version = "22"                        # rentang seperti engines.node
run_build = true                      # npm run build; default: bila ada script build

[go]                                  # hanya untuk tipe go
package = "cmd/api"                   # package main; default: deteksi seperti ADR 0012
```

- **Semua tabel dan key opsional**, dan semua tabel memakai `deny_unknown_fields`. File kosong sama dengan tanpa file. Key yang tidak dikenal, termasuk key dari sketsa yang fiturnya belum ada, ditolak dengan nomor baris dan kolomnya.
- **`build`** memilih tipe. `auto` menjalankan deteksi ADR 0012 (`go.mod`, `package.json`, `index.html`). Tipe `node` dan `go` tetap membutuhkan file penandanya (`package.json` + `package-lock.json`, atau `go.mod`), karena build-nya memakainya. Tabel `[node]` atau `[go]` untuk tipe lain ditolak.
- **`start`** menggantikan perintah start yang dideteksi. Bentuk string dipecah di spasi, dan karakter kutip atau backslash ditolak dengan saran memakai array. Bentuk array dipakai apa adanya. Total 1–65 kata: program ditambah paling banyak 64 argumen, batas tabel `releases`, dan paling banyak 8 KiB untuk semua kata, agar perintah tetap muat dalam satu frame helper 64 KiB setelah di-escape sebagai JSON. Script `start` di `package.json` yang melewati batas yang sama dijalankan lewat `npm start`. Tanpa shell: `$VAR`, `~`, dan glob tidak diekspansi.
  - Program `node` atau `npm` berarti program dari toolchain Node, dan hanya boleh untuk tipe `node`. Program rilis dengan nama itu ditaruh di direktori, mis. `bin/node`.
  - Program lain adalah path relatif di dalam rilis (`ReleasePath`: tanpa `/` di depan, tanpa `.` dan `..`), misalnya `.rakitra/app` atau `bin/server`.
  - Tipe `static` tidak punya proses, jadi `start` ditolak.
- **`[node] version`** yang tidak cocok dengan versi yang di-pin ditolak dengan pesan yang menyebut versi yang tersedia, berbeda dengan `engines.node` yang jatuh ke versi terbaru. Nilai di `rakitra.toml` ditulis khusus untuk Rakitra, jadi salahnya harus terlihat. Karena itu nilai kosong atau alternatif kosong di antara `||` (yang bagi npm berarti "versi apa saja") juga ditolak.
- **`[go] package`** memakai aturan nama package yang sama dengan request helper (nama polos: huruf, angka, `._-`, dipisah `/`). Setiap nama diawali huruf atau angka dan tidak memuat `..`, sehingga pola seperti `./...` atau `cmd/api...` tidak lolos. Helper menegakkan aturan yang sama pada request build.

### Tipe binary

- **Hanya lewat `rakitra.toml`** (`build = "binary"`), karena tidak ada file penanda yang andal untuk program jadi. `start` wajib.
- **Program** harus file biasa (bukan symlink) di sumber dengan bit eksekusi. Ini dicek saat deteksi, sehingga salah path terlihat sebelum deploy dimulai.
- **Tanpa build dan toolchain**: sumber disalin langsung ke `releases/<id>` (D1), lalu perintah start dicatat seperti tipe lain.

### Batas file

- Ukuran paling besar 64 KiB, dibaca sebagai file biasa tanpa mengikuti symlink, sama seperti file penanda lain.
- Pesan error menyebut file, baris, kolom, dan aturan yang dilanggar, tidak pernah nilai yang ditolak.
- Fuzz target `build_config` mem-parse isi sembarang.

## Konsekuensi

- **Dependensi baru**: `toml` (fitur `std`, `serde`, `parse`) beserta `toml_parser`, `toml_datetime`, `serde_spanned`, dan `winnow`. Ukuran binary `rakitrad` dicek dengan `just budget`.
- **Key lain dari sketsa** (`runtime`, `port`, `[resources]`, `[healthcheck]`, `[[domains]]`) ditambahkan lewat amandemen ADR ini di milestone fiturnya.
- **Perintah build bebas** butuh ADR baru.
- **Dokumen**: 06-interfaces (skema), 02-runtime (builder), ADR 0012 (amandemen 3.4a tentang `rakitra.toml`), testing (fuzz target baru).

## Amandemen 5.6

Disetujui owner 2026-12-21 bersama [ADR 0021](0021-zero-downtime-deploy.md).

```toml
[healthcheck]                         # hanya untuk tipe yang punya proses
path = "/health"                      # GET harus 2xx atau 3xx; tanpa tabel ini: cukup port bisa disambung
```

- `path` diawali `/`, paling panjang 256 byte, dan hanya berisi huruf, angka, serta `/ . _ - ~`. Query, fragment, dan percent-encoding ditolak, sehingga nilainya tidak bisa menyisipkan apa pun ke baris request.
- Tabel `[healthcheck]` tanpa `path` sama dengan tanpa tabel. Untuk tipe `static` tabel ini ditolak, karena tidak ada proses yang diperiksa.
- Key lain di tabel ini ditolak (`deny_unknown_fields`).
