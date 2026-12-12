# 0012 · Build dan toolchain: di mana build berjalan, dari mana toolchain datang

- **Status**: Diterima
- **Tanggal**: 2026-12-13
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-13 (build sebagai `rk-<app>` lewat helper, `curl` sistem, checksum di-pin, crate `tar` dan `flate2`)
- **Memperbarui**: [02-runtime](../02-runtime.md) (builder), [ADR 0010](0010-native-runtime-systemd.md) (allowlist helper)

## Konteks

Langkah 3.4 membuat crate `rakitra-build`: mendeteksi tipe proyek (static, Node, Go, binary), mengunduh toolchain per versi ke `/srv/rakitra/toolchains/` dengan verifikasi checksum, satu build sekaligus, dan batas memori build. Hasilnya adalah rilis di `/srv/rakitra/apps/<app>/releases/<id>` yang disimpan lewat `release_built` ([ADR 0011](0011-deployments-and-releases.md)).

Batasan yang berlaku:

- **Build menjalankan kode pengguna.** `npm ci` menjalankan script `postinstall` dari paket mana pun, dan `go build` bisa menjalankan `go generate`. Build harus dianggap sama tidak tepercayanya dengan app itu sendiri.
- **`rakitrad` adalah control plane.** Ia memegang master key dan database. Kode pengguna tidak boleh berjalan sebagai `rakitrad`.
- **Anggaran.** Sisa anggaran binary `rakitrad` sekitar 630 KiB dari 6 MiB. Crate TLS (`rustls` beserta backend kriptonya) belum ada di dependency tree dan kemungkinan besar melebihi sisa itu.
- **Server kecil.** Build Node bisa makan lebih dari 1 GB RAM. Satu build sekaligus, dengan batas memori, adalah syarat roadmap.
- Sumber deploy (upload, Git) baru datang di 3.5, sehingga di 3.4 build diuji dengan direktori sumber yang disiapkan test.

## Pilihan yang dipertimbangkan

### A. Di mana build berjalan

1. **Sebagai `rakitrad`.** Ditolak: kode pengguna bisa membaca master key dan database.
2. **Sebagai `rk-<app>` dalam unit systemd sementara, lewat helper.** Request baru `run_build { app, release }`. Helper menjalankan `systemd-run --wait --collect` dengan `User=rk-<app>`, sandbox yang sama dengan unit app ([ADR 0010](0010-native-runtime-systemd.md)), `MemoryMax`, `CPUQuota`, `TasksMax`, dan `RuntimeMaxSec`. Direktori yang bisa ditulis hanyalah direktori build rilis itu dan cache paket milik app. Jaringan diizinkan, karena `npm ci` dan `go mod download` membutuhkannya.
   - Kelebihan: kode pengguna berjalan dengan hak yang sama seperti app-nya nanti; tidak lebih.
   - Kekurangan: satu request helper baru, dan perintah build harus disusun helper dari spec bertipe, sama seperti `ExecStart`.

### B. Cara mengunduh toolchain

1. **Klien HTTPS di `rakitrad`** (`hyper` mode klien, `rustls`, sertifikat CA).
   - Kekurangan: dependensi besar di control plane, dan kemungkinan besar melewati anggaran binary.
2. **`curl` sistem, dijalankan `rakitrad`** dengan path absolut, argumen tetap (`--proto =https --tlsv1.2 --fail --max-filesize`), environment kosong, dan batas waktu. Tanpa shell. `curl` dipasang installer di semua distro tier 1.
   - Kelebihan: tanpa dependensi dan tanpa tambahan ukuran binary. Integritas tidak bergantung pada TLS, karena setiap arsip dicek dengan checksum (C).
   - Kekurangan: bergantung pada program sistem.

### C. Dari mana checksum dipercaya

1. **Daftar toolchain yang di-pin di repo** (`toolchains.toml`: versi, URL, SHA-256), ikut di-build ke dalam binary. Menambah versi toolchain berarti merilis Rakitra baru.
2. **`SHASUMS256.txt` upstream, diunduh saat itu juga.** Keamanannya hanya setara TLS ke upstream, kecuali tanda tangan GPG-nya ikut diverifikasi, dan itu butuh dependensi OpenPGP.

### D. Membuka arsip

1. **`tar` sistem.**
2. **Crate `tar` dan `flate2` (backend `miniz_oxide`, Rust murni).**
   - Kelebihan: bisa di-fuzz, dan path traversal, symlink, serta ukuran bisa dicek per entri. Langkah 3.5 juga membutuhkannya untuk artefak upload yang tidak tepercaya, jadi dipakai dua kali.
   - Kekurangan: dua dependensi baru, keduanya kecil.

## Keputusan

**A2, B2, C1, D2.**

- **Deteksi tipe proyek**, sesuai urutan berikut:
  1. `rakitra.toml` di sumber, bila ada, menentukan tipe dan perintahnya;
  2. `go.mod` → Go: `go build -o .rakitra/app ./…`, start `.rakitra/app`;
  3. `package.json` → Node: `npm ci`, lalu `npm run build` bila ada script `build`. Start `node` dengan `main` dari `package.json`, atau `npm start` bila ada script `start`;
  4. `index.html` di akar sumber → static. Tanpa proses; dilayani proxy di M5.
  5. Selain itu, build ditolak dengan pesan yang menyebut file yang dicari.
- **Versi toolchain**: diambil dari `engines.node` atau `go` di `go.mod` bila cocok dengan daftar yang di-pin; bila tidak, versi LTS terbaru di daftar.
- **Toolchain** diunduh `rakitrad` ke `/srv/rakitra/toolchains/.download/`, dicek SHA-256-nya, dibuka ke direktori sementara, lalu di-`rename` ke `/srv/rakitra/toolchains/<nama>@<versi>`. Tidak ada toolchain setengah jadi.
- **Antrean build**: satu build di seluruh server. Batas default: `MemoryMax=1G`, `CPUQuota` sesuai jumlah core, `RuntimeMaxSec=30min`. Log build dibaca dari journal unit build-nya.
- **Rilis** disalin dari direktori build ke `releases/<id>` milik `rakitrad` setelah build sukses, sehingga app tidak bisa menulis ke rilisnya sendiri.

## Konsekuensi

- **Dependensi baru**: `tar` dan `flate2`, bila D2 disetujui.
- **Request helper baru**: `run_build`, dengan fuzz target dan test VM sendiri.
- **Program sistem**: `curl` menjadi kebutuhan, dipasang installer di M6.
- **Dokumen yang diperbarui**: 02-runtime (builder), ADR 0010 (amandemen allowlist), dan testing (fuzz target baru).
