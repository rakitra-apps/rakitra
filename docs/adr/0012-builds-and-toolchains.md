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
- **Program sistem**: `curl` menjadi kebutuhan, dipasang installer di M9.
- **Dokumen yang diperbarui**: 02-runtime (builder), ADR 0010 (amandemen allowlist), dan testing (fuzz target baru).

## Amandemen 3.4a

Perjelasan saat implementasi crate `rakitra-build`, tanpa mengubah keputusan:

- **Daftar toolchain** ditulis sebagai tabel Rust di `crates/rakitra-build/src/toolchain.rs`, bukan `toolchains.toml`, sehingga tidak butuh parser TOML dan kesalahan ketik tertangkap saat kompilasi. Isinya Node 22.24.0, 24.24.0, 26.15.0 dan Go 1.26.12, 1.27.5 untuk x86_64 dan aarch64, dengan SHA-256 dari `SHASUMS256.txt` Node dan `go.dev/dl/?mode=json` (2026-12-13). Nama direktorinya memakai versi lengkap, misalnya `node@24.24.0`, sehingga versi baru tidak pernah mengubah direktori yang sudah dipakai rilis.
- **Go** selalu memakai versi terbaru yang di-pin. Baris `go` di `go.mod` hanya dipakai untuk menolak modul yang meminta versi lebih baru dari semua yang di-pin. Package `main` dicari di akar modul, lalu di satu-satunya direktori di `cmd/`, yang namanya hanya boleh berisi huruf, angka, dan `._-` karena masuk ke baris perintah; perintahnya `go build -o .rakitra/app ./<package>`. Symlink di akar dan di `cmd/` tidak diikuti.
- **Node** butuh `package-lock.json`, karena `npm ci` membutuhkannya. Script `start` yang hanya `node` diikuti kata polos (huruf, angka, dan `._/@=:,+-`) dijalankan langsung dengan `node`, tanpa proses `npm` yang ikut hidup (sekitar 50 MB di server 512 MB). Script lain dijalankan lewat `npm start`. Tanpa script `start`, yang dijalankan `node <main>`, atau `node server.js` seperti default npm.
- **`curl`** dipanggil dengan `--disable` sebagai argumen pertama, supaya `.curlrc` tidak dibaca, dan tanpa `--location`: URL yang di-pin tidak di-redirect.
- **Arsip** dibaca entri per entri dalam mode *raw*: long name GNU dan header pax dibaca sendiri dengan batas 64 KiB, karena crate `tar` akan membaca header seukuran apa pun ke memori. Pax `size` ditolak. Aliran hasil dekompresi juga dibatasi, sehingga data yang dilewati (misalnya isi entri direktori) tidak bisa menjadi zip bomb. Symlink hanya boleh berbentuk `../` di depan lalu nama biasa, dengan jumlah `../` tidak lebih dari kedalamannya, dan tidak ada entri yang ditulis lewat symlink. Gzip multi-anggota dibaca sampai habis. Arsip tanpa blok akhir tar ditolak (`Truncated`), dan setelahnya hanya byte nol yang diterima (ikut dihitung dalam batas aliran); data lain ditolak (`TrailingData`).
- **Menyalin hasil build** ke `releases/<id>` hanya menerima entri milik user pemilik direktori build (menutup hard link ke file milik pihak lain), membuka file tanpa mengikuti symlink dan memeriksa bahwa yang dibuka adalah entri yang dilihat, menyalin symlink sebagai symlink dengan aturan yang sama, dan menolak socket, FIFO, serta device.
- **Static site** dideteksi di 3.4, tetapi baru bisa di-deploy di M5, saat `rakitra-proxy` melayaninya. Tabel `releases` menyimpan program start yang wajib ada, jadi rilis tanpa proses butuh perubahan skema di langkah itu.
- **`rakitra.toml`** (langkah 1 dari deteksi) dan tipe **binary** belum dikerjakan: membacanya butuh parser TOML, dependensi yang belum disetujui, dan skemanya diatur ADR tersendiri ([adr/README](README.md)). Sampai itu diputuskan, deteksi mulai dari `go.mod`. Keduanya dikerjakan di langkah 3.4d ([ADR 0013](0013-rakitra-toml.md)).
- Binary Node resmi dibangun untuk glibc, sehingga tidak berjalan di Alpine. Toolchain Node untuk musl menyusul di M7.

## Amandemen 3.4b

Perjelasan saat implementasi request helper `run_build`, tanpa mengubah keputusan:

- **Request** `run_build { spec }` dengan `spec` berisi app, id deployment ([amandemen 3.4c](#amandemen-34c)), nama direktori toolchain (`<nama>@<x.y.z>`), dan 1–8 langkah bertipe: `npm_ci`, `npm_run_build`, `go_build { package }`. Package Go hanya berisi nama polos (huruf, angka, `._-`). Semua nilai ini diperiksa saat request di-parse. Protokol IPC naik ke versi 3, dan jawaban build ditunggu `rakitrad` selama 30 menit + 150 detik.
- **Sumber** diletakkan `rakitrad` di `/srv/rakitra/apps/<app>/sources/<deployment-id>` dan **direktori build** adalah `/var/cache/rakitra-build/<app>`, dibuat systemd dari `CacheDirectory=` milik `rk-<app>` dengan mode `0755` dan `UMask=0022`, supaya `rakitrad` bisa membaca hasilnya. Cache npm dan Go ada di direktori yang sama.
- **Satu build sekaligus** di seluruh server, dijaga helper: build lain yang diminta selama itu langsung dijawab `in_use`. Dengan begitu build yang ditinggalkan `rakitrad` (misalnya karena restart) tidak pernah berbagi direktori dengan build berikutnya, dan build tidak memakai lebih dari satu slot koneksi helper.
- **Setiap langkah** adalah satu `systemd-run --wait --collect` dengan unit `rakitra-build-<app>`, `RuntimeMaxSec` sebesar sisa dari 30 menit, dan `TimeoutStopSec=15`. Sebelum langkah pertama, helper menghapus `work/` build sebelumnya dengan `remove_dir_all`, yang tidak mengikuti symlink, karena user app tidak bisa menghapus direktori yang ia buat read-only. Langkah pertama (`cp -R <sumber> work`) dijalankan sebagai user app, sehingga helper tidak pernah menyalin isi sumber.
- **Environment** build tetap: `PATH` dengan `bin` toolchain di depan, `HOME` dan cache npm/Go di direktori build, `GOTOOLCHAIN=local` (Go lain tidak pernah diunduh), `CGO_ENABLED=0`, `GOTELEMETRY=off`, dan tanpa notifikasi npm. Go dibangun dengan `-trimpath`.
- **Kegagalan** langkah milik app yang keluar dengan kode selain 0 (`npm`, `go`, waktu habis, memori habis) dilaporkan sebagai `build_failed`. `systemd-run` yang tidak bisa dijalankan atau yang melewati batas waktunya sendiri, kegagalan menyalin sumber, serta user dan toolchain yang tidak ada dilaporkan sebagai kegagalan helper. Build berhenti di langkah pertama yang gagal.
- **Unit build yang tertinggal**, misalnya karena helper berhenti di tengah build (helper hanya menunggu 150 detik) atau `systemd-run` melewati batas waktunya, dihentikan helper (`systemctl stop rakitra-build-*.service`) sebelum build berikutnya menyentuh direktori apa pun, dan sebelum data app dihapus. Saat slot build dipegang, setiap unit build yang masih berjalan pasti tertinggal.
- **Batas waktu 30 menit** mencakup penghentian unit yang tertinggal dan penghapusan `work/` lama. Pemeriksaan user, toolchain, dan sumber dilakukan sebelum slot diambil, sehingga kesalahan itu tidak tertutup `in_use`.
- **Menghapus app** (`remove_app_data`) juga menghapus `/var/cache/rakitra-build/<app>`, sehingga app baru dengan nama yang sama tidak mewarisi sumber dan cache-nya. Penghapusan ini memegang slot build yang sama, jadi ditolak `in_use` selama sebuah build berjalan.
- **Program toolchain** di spec unit harus berada di dalam direktori toolchain yang namanya valid (`<nama>@<x.y.z>/…`). Ini diperiksa saat request di-parse, karena nama direktori itu ikut ditulis ke `PATH` unit.
- **Unit instance** dengan program dari toolchain kini mendapat `Environment=PATH=<toolchain>/bin:/usr/local/bin:/usr/bin:/bin`, karena `npm` adalah script `#!/usr/bin/env node` dan `npm start` menjalankan perintah yang juga butuh `node` di `PATH`.
- **Sandbox** unit instance dan unit build memakai satu daftar direktif di helper, sehingga keduanya tidak bisa berbeda tanpa disengaja.

## Amandemen 3.4c

Perjelasan saat menyambungkan build ke mesin deploy `rakitrad`, disetujui owner (2026-12-13):

- **Sumber dinamai id deployment**, bukan id rilis: `sources/<deployment-id>`, dan field `BuildSpec.release` diganti `deployment`. Id rilis baru dibuat setelah build berhasil, sehingga build yang gagal tidak pernah memakai id rilis. Protokol IPC versi 3 belum dirilis, jadi versinya tidak naik.
- **Tahap build** dikerjakan deploy `upload` dan `git` yang diambil dari antrean (state `building`): deteksi, toolchain (diunduh dengan batas waktu 10 menit bila belum ada), `prepare_app`, `run_build`, lalu salinan `work/` ke `releases/<id>` baru dengan batas 2 GiB dan 200 000 entri. Direktori app dan `releases` dibuat dengan mode `0755` tanpa mengikuti symlink, karena unit app membaca rilisnya sebagai `rk-<app>`. Rilis yang sudah ada tidak pernah ditimpa, dan salinan yang gagal dihapus lagi. Setelah salinan, `release_built` mencatat rilis dan perintah start-nya; bila database menolaknya (misalnya lebih dari 64 argumen), direktori rilis dihapus.
- **Helper yang sibuk**: build yang dijawab `in_use` (misalnya karena build yang ditinggalkan `rakitrad` saat restart masih berjalan) diminta lagi setiap 15 detik, paling lama 32,5 menit, yaitu batas jawaban build. Setelah itu deploy gagal `helper_failed`.
- **Satu antrean untuk semua app**: mesin deploy mengerjakan deploy satu per satu untuk seluruh server, sehingga build yang lama (sampai 10 menit unduhan toolchain ditambah 32,5 menit build) menahan deploy app lain, termasuk rollback. Ini batas yang diketahui; apakah build dipisah dari antrean deploy diputuskan owner.
- **Kegagalan**: sumber yang tidak ada atau bukan direktori, tipe yang tidak dikenali, static site (baru bisa di-deploy di M5), arsitektur tanpa toolchain, unduhan yang gagal, langkah build yang gagal, dan salinan yang gagal adalah `build_failed`. Request helper yang gagal (`prepare_app` atau `run_build` di luar langkah app) adalah `helper_failed`. Rinciannya hanya dicatat di log `rakitrad`; log langkah build ada di journal.
- **Sumber dihapus** setelah tahap build, berhasil atau tidak. Saat start, pemulihan menghapus sumber milik deploy yang tidak lagi `queued`, termasuk id yang tidak dikenal database. Nama yang bukan id dibiarkan. Karena itu langkah 3.5 harus mencatat deploy di antrean sebelum, atau bersamaan dengan, menulis sumbernya.

## Amandemen isolasi direktori build

Disetujui owner (2026-12-13), bersama [amandemen isolasi direktori app di ADR 0010](0010-native-runtime-systemd.md#amandemen-isolasi-direktori-app). Ini mengubah amandemen 3.4b tentang direktori build:

- **`/var/cache/rakitra-build/<app>`** kini milik `rk-<app>` dengan grup `rakitrad` dan mode `0750`, bukan `0755`. Build tetap menulis di sana sebagai `rk-<app>`, `rakitrad` membaca hasilnya lewat grupnya, dan user app lain tidak bisa masuk. `UMask=0022` tetap dipakai, sehingga isi di dalamnya terbaca oleh `rakitrad`.
- **Helper yang membuatnya**, bersama direktori app, saat `create_app_user`. Helper juga memastikannya lagi di setiap `run_build`, setelah slot build diambil, sehingga build tidak pernah berlomba dengan `remove_app_data` yang memegang slot yang sama. `create_app_user` tidak memegang slot itu, karena slot berlaku untuk seluruh server: `rakitrad` tidak boleh mengirim `create_app_user` untuk app yang datanya sedang dihapus. Unit build tidak lagi memakai `CacheDirectory=`, karena systemd akan mengembalikan mode `0755`. Penggantinya `ReadWritePaths=` untuk direktori itu, yang tetap menjadi satu-satunya tempat yang bisa ditulis build selain `/tmp` privatnya.
- **Direktori induk** `/var/cache/rakitra-build` dibuat helper bila belum ada (root, `0755` dikurangi umask). Bila izin masuk untuk user lain hilang, helper menambahkannya lewat handle supaya `rakitrad` tetap bisa masuk. Mode lain yang dipilih root dibiarkan. Direktori induk yang bukan milik root, atau yang bisa ditulis grup atau user lain, ditolak, karena siapa pun yang bisa menulis di sana bisa menukar direktori sebuah app. Direktori build sebuah app hanya diambil bila milik `rk-<app>` atau root.

