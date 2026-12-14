# 0011 · Deployment, rilis, dan instance: data, state machine, dan pemulihan

- **Status**: Diterima
- **Tanggal**: 2026-12-12
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-12 (deploy terputus digagalkan lalu dibereskan, deploy kedua diantrekan, 5 rilis terakhir disimpan, API asinkron dengan rollback di 3.3)
- **Memperbarui**: [08-data](../08-data.md) (tabel baru), [02-runtime](../02-runtime.md) (zero-downtime dan pemulihan)

## Konteks

Langkah 3.3 butuh tiga hal yang belum dirancang di `docs/`:

1. **Skema data** untuk deployment, rilis, dan port per instance.
2. **State machine deploy**: urutan langkahnya, dan apa yang terjadi kalau `rakitrad` mati di tengah jalan. 02-runtime meminta deploy yang terputus "dilanjutkan atau di-rollback, tidak pernah dibiarkan setengah jadi".
3. **Endpoint API deployment**, yang dipindah dari 2.5 ke 3.3.

Batasan yang berlaku:

- Sumber deploy (upload, Git) baru datang di 3.5, dan build di 3.4. Jadi di 3.3 belum ada cara membuat rilis baru dari luar.
- Zero-downtime (instance baru di port baru, health check, proxy pindah) adalah langkah 5.6. Namun data dan state machine sebaiknya sudah mendukungnya sekarang, agar tidak perlu migrasi ulang.
- Unit systemd dan path ditulis helper per instance (`rakitra-<app>--<port>.service`, [ADR 0010](0010-native-runtime-systemd.md)). Working directory instance adalah `releases/<id>` sendiri, bukan `current`.
- Database adalah satu-satunya sumber kebenaran. Disk dan systemd disesuaikan dengan database, bukan sebaliknya.

## Pilihan yang dipertimbangkan

### A. Deploy yang terputus

1. **Dilanjutkan.** `rakitrad` mengingat langkah terakhir dan meneruskannya saat start.
   - Kelebihan: deploy yang hampir selesai tidak perlu diulang.
   - Kekurangan: setiap langkah harus bisa dilanjutkan dari titik mana pun. Build yang terputus pun tidak bisa dilanjutkan, hanya diulang. Kodenya jauh lebih rumit, dan lebih banyak tempat untuk bug.
2. **Digagalkan lalu dibereskan.** Deploy yang belum mencapai titik switch ditandai `failed` dengan alasan `interrupted`. Instance dan direktori rilis setengah jadi dihapus. Rilis yang live sebelumnya tetap live, karena belum pernah diganti.
   - Kelebihan: satu jalur pemulihan, sederhana dan mudah dites. Hasilnya selalu sama dengan "deploy gagal".
   - Kekurangan: deploy yang terputus harus diulang pengguna.

### B. Deploy kedua saat deploy pertama masih berjalan

1. **Ditolak** dengan `409 deploy_in_progress`.
2. **Antre** di belakang yang pertama.
3. **Membatalkan** yang pertama.

Antrean dan pembatalan menambah state dan kasus tepi. Antrean build global (3.4) adalah hal lain: itu soal satu build sekaligus untuk seluruh server.

### C. Berapa rilis lama yang disimpan

1. **Semua.** Disk penuh perlahan.
2. **5 rilis terakhir yang pernah live, ditambah yang sedang live.** Rollback instan ke 5 rilis sebelumnya, dan rilis yang lebih lama dihapus dari disk dan database setelah deploy berhasil.
3. **Bisa diatur per app.** Butuh setting baru; bisa ditambahkan nanti di atas pilihan 2.

## Keputusan

Pilihan **A2, B2, dan C2**. Rinciannya sebagai berikut.

### Data (migrasi `0007`)

| Tabel | Kolom | Aturan |
|---|---|---|
| `releases` | `id`, `app_id`, `program_kind`, `program`, `args`, `created_at`, `live_at` | Satu build yang tidak berubah lagi, di `/srv/rakitra/apps/<app>/releases/<id>`. `program_kind` berisi `release` atau `toolchain`, `program` berisi path relatif dengan aturan `ReleasePath`, dan `args` berisi array JSON argumen (`CommandArg`, paling banyak 64). `live_at` terisi saat rilis pertama kali live. |
| `deployments` | `id`, `app_id`, `release_id`, `kind`, `state`, `failure`, `actor`, `created_at`, `finished_at` | `kind` berisi `rollback` (sejak 3.3), `upload` atau `git` (sejak 3.5). `release_id` boleh `NULL` selama build berjalan. `state` dan `failure` dijelaskan di bawah. |
| `instances` | `id`, `app_id`, `release_id`, `port`, `role`, `created_at` | `port` unik di seluruh server (20000–29999). `role` berisi `live` atau `next`, dan paling banyak ada satu `live` dan satu `next` per app (unique index parsial). |

- Semua `CHECK` menuliskan aturan tipe di `rakitra-core`, seperti migrasi sebelumnya.
- Penghapusan tetap `RESTRICT`: app yang masih punya rilis, deployment, atau instance tidak bisa dihapus.
- **Antrean per app (B2).** Deploy yang datang saat deploy lain untuk app yang sama sedang berjalan masuk ke state `queued` dan dikerjakan berurutan menurut waktu dibuatnya. Satu deployment yang sedang dikerjakan per app dijaga unique index parsial pada `deployments(app_id) WHERE state IN ('building', 'starting', 'switching')`, sehingga aturan ini berlaku juga untuk query di luar kode Rust.
- Antrean dibatasi: paling banyak 10 deployment `queued` per app. Yang berikutnya ditolak `409 deploy_queue_full`, dan tidak ada yang tersimpan.

### State machine

```
queued → building → starting → switching → live
   └─────────┴──────────┴───────────→ failed
```

| State | Yang terjadi | Kalau `rakitrad` mati di sini |
|---|---|---|
| `queued` | menunggu giliran di antrean app | tetap `queued`, dan antrean dilanjutkan setelah start, karena belum ada yang diubah |
| `building` | build ke `releases/<id>` (3.4); rollback langsung lompat ke `starting` | `failed`; direktori rilis setengah jadi dihapus |
| `starting` | port dialokasikan, instance `next` ditulis dan di-start lewat helper, lalu dicek hidup | `failed`; instance `next` dihapus (unit, port), rilis tetap ada bila sudah lengkap |
| `switching` | satu transaksi: `next` menjadi `live`, `live` lama dihapus dari tabel, deployment menjadi `live`; setelah itu symlink `current` diganti dan instance lama dihentikan | dilanjutkan sampai selesai, karena database sudah memutuskan |
| `live` | selesai | — |
| `failed` | selesai, dengan `failure`: `interrupted`, `build_failed`, `start_failed`, `helper_failed` | — |

- **Titik switch adalah satu transaksi database.** Sebelum transaksi itu, deploy yang terputus selalu digagalkan (A2). Sesudahnya, pemulihan menyelesaikan sisanya (mengganti `current`, menghentikan dan menghapus instance lama), karena langkah itu idempoten dan hasilnya sudah ditentukan database. Jadi tidak ada kasus "setengah live".
- **Pemulihan saat start**, sebelum socket API dibuka:
  1. Deployment di `building` atau `starting` menjadi `failed` (`interrupted`), dicatat di log audit sebagai `deployment.fail`. Deployment di `switching` diselesaikan. Deployment `queued` tetap di antrean.
  2. Instance `next` tanpa deployment aktif dihapus lewat helper.
  3. Unit `rakitra-<app>--<port>.service` di disk yang tidak punya baris `instances` dihapus lewat helper, dan sebaliknya.
  4. Symlink `current` setiap app disamakan dengan rilis instance `live`.
  5. Direktori di `releases/` yang tidak punya baris `releases` dihapus.
- **"Dicek hidup" di 3.3** berarti unit berstatus `active` menurut `systemctl show` dalam 30 detik. Health check HTTP/TCP datang di 5.6.
- **Mengganti `current`** dilakukan dengan symlink baru bernama sementara lalu `rename`, sehingga pembaca selalu melihat target lama atau baru.
- Di 3.3, instance lama dihentikan sesudah switch, bukan setelah proxy pindah dan koneksi di-drain. Urutan zero-downtime penuh menunggu 5.6, di atas state yang sama.

### Alokasi port

- Port terkecil di 20000–29999 yang tidak ada di `instances`, dipilih di transaksi yang sama dengan pembuatan instance `next`. Unique index menolak dua alokasi bersamaan.
- Port yang sedang dipakai proses lain di server tidak terdeteksi dari database. Instance seperti itu gagal start (`SocketBindAllow` tidak mengizinkan port lain), deploy menjadi `failed` (`start_failed`), dan percobaan berikutnya memakai port lain karena port gagal dilepas lagi.

### Retensi rilis (C2)

- Setelah deploy berhasil, rilis yang tidak live dan tidak termasuk 5 rilis terakhir yang pernah live (`live_at` terbaru) dihapus: barisnya di transaksi yang sama, direktorinya sesudahnya. Rilis yang belum pernah live (deploy gagal) dihapus bersama deploy-nya.

### API (langkah 3.3)

| Endpoint | Isi | Otorisasi |
|---|---|---|
| `GET /v1/apps/{id}/deployments` | daftar deployment app, terbaru dulu, per halaman (`before`, `limit`) | sesi |
| `GET /v1/deployments/{id}` | satu deployment | sesi |
| `GET /v1/apps/{id}/releases` | rilis yang disimpan, dengan penanda live | sesi |
| `POST /v1/apps/{id}/deployments` | body `{"kind": "rollback", "release_id": …}`. Jawabannya `202` dengan deployment `queued`, dan deploy berjalan di latar belakang, setelah deploy lain untuk app itu selesai (B2). | sesi; `409 deploy_queue_full` bila sudah ada 10 yang menunggu |

- Kode error baru: `deploy_queue_full` (409) dan `release_not_found` (404, untuk rilis milik app lain atau yang sudah dihapus).
- `kind` lain (`upload`, `git`) ditambahkan di 3.5 pada endpoint yang sama ([amandemen 3.5a](#amandemen-35a), [amandemen 3.5c](#amandemen-35c)).
- Setiap perubahan dicatat di log audit: `deployment.create`, `deployment.live`, `deployment.fail`, `release.prune`.

## Konsekuensi

- **Lebih mudah**:
  - Satu jalur pemulihan untuk semua kegagalan sebelum switch, dan satu langkah idempoten sesudahnya.
  - Zero-downtime (5.6) hanya mengubah isi state `starting` dan `switching`, bukan skemanya.
- **Lebih sulit**:
  - Deploy yang terputus harus diulang pengguna.
  - Antrean menambah satu state yang menunggu. Batas 10 per app menahan ukurannya, dan deploy yang menunggu tidak memegang resource apa pun.
  - Rollback lebih jauh dari 5 rilis butuh deploy ulang dari sumbernya.
- **Dokumen yang diperbarui**: 08-data (migrasi 0007), 02-runtime (pemulihan, retensi rilis), 04-security dan `docs/api/authorization.md` (baris endpoint baru), openapi.json, roadmap 3.3, CHANGELOG.
- **Test**:
  - Pemulihan dites untuk setiap state dengan failpoint di setiap langkah, termasuk tepat sebelum dan sesudah transaksi switch.
  - Property test alokasi port: tidak pernah ada port ganda, dan selalu port terkecil yang bebas.
  - Test sistem di VM untuk instance sungguhan menyusul bersama 3.4/3.5, saat sudah ada rilis untuk dijalankan.

## Amandemen 3.3a

Perjelasan saat implementasi, tanpa mengubah keputusan:

- Argumen start disimpan di tabel `release_args` (satu baris per argumen), bukan sebagai array JSON. `rakitra-db` tidak memakai parser JSON, dan setiap argumen jadi bisa diberi `CHECK` sendiri.
- `instances` memakai `port` sebagai kunci, tanpa kolom `id`: port sudah unik di seluruh server dan menamai unit-nya.
- Kolom `actor` di `deployments` mengikuti aturan teks audit (1–256 byte). Bagian aturan yang bisa ditulis di SQL dicek `CHECK`, sisanya oleh `Actor::new`.
- Di 3.3, transaksi switch membawa deployment langsung dari `starting` ke `live`. State `switching` disediakan untuk 5.6, saat proxy pindah upstream di antara dua langkah itu.
- Langkah sesudah transaksi switch (mengganti `current`, menghentikan instance lama, menghapus direktori rilis yang dipangkas) dikerjakan mesin deploy, lalu sekali lagi oleh pemulihan saat start, yang menyamakan disk dan systemd dengan database.
- Menghapus app (yang tidak punya instance dan deployment yang belum selesai lagi) ikut menghapus deployment dan rilisnya di transaksi yang sama, secara eksplisit dan bukan lewat cascade. Direktori rilisnya dihapus oleh pemulihan saat start.
- Rollback hanya boleh ke rilis yang pernah live. Rilis yang belum pernah live hanya milik deployment build yang membuatnya, dan ikut dihapus bila deployment itu gagal.
- `live_at` berisi saat terakhir rilis itu live, sehingga rilis hasil rollback dihitung sebagai yang paling baru. Retensi menyimpan 5 rilis di luar rilis yang dipakai instance, dan tidak menghapus rilis yang dirujuk deployment yang belum selesai.
- Build yang selesai menyimpan rilisnya lewat `release_built`, di transaksi yang sama dengan pencatatan rilis itu di deployment, lalu membawa deployment dari `building` ke `starting`. Hanya rollback yang menyebut rilis saat masuk antrean.
- Deployment di `switching` tidak digagalkan oleh pemulihan 3.3: state itu baru dipakai di 5.6, yang menentukan pemulihannya karena proxy mungkin sudah pindah ke instance `next`.
- Entri audit `deployment.live` menyebut rilisnya, dan `deployment.fail` menyebut alasannya, karena baris deployment ikut terhapus bersama app-nya.

## Amandemen 3.3b

- "Dicek hidup" berarti `active`, lalu tetap `active` tanpa restart selama 3 detik, semuanya dalam 30 detik. Service `Type=simple` sudah `active` begitu prosesnya dibuat, termasuk app yang langsung crash saat boot. `inactive` atau `deactivating` setelah start langsung dihitung gagal.
- Sebelum unit instance baru ditulis, unit app yang sama yang tertinggal di port itu dihapus. Unit seperti itu bisa tertinggal bila penghapusan instance sebelumnya gagal setelah database melepas port-nya.
- Bagian pemulihan yang menyentuh helper dan disk berjalan di task mesin deploy, setelah socket API siap dan sebelum antrean dikerjakan, sehingga helper yang lambat tidak menahan start `rakitrad`. Langkah pemulihan yang gagal dicatat di log, dan langkah lain tetap berjalan.
- Pemulihan hanya menyentuh app yang dikenal database. Unit dan direktori app lain dibiarkan dengan peringatan, sehingga database baru atau milik instalasi lain tidak pernah menghapus app sungguhan. Direktori app yang dihapus lewat API dibereskan saat penghapusan itu (langkah 3.3c).
- Mencatat kegagalan deploy dicoba sampai 5 kali dengan jeda yang berlipat. Bila tetap gagal, antrean app itu menunggu pemulihan pada start berikutnya.
- Env file di-stage di `<data-dir>/env-staging/<app>.env`, sesuai default `--env-staging-dir` helper. Di 3.3 file itu kosong; isinya datang di 3.7.
- Anggaran binary `rakitrad` naik dari 5 MiB ke 6 MiB (keputusan owner, 2026-12-12). Mesin deploy dan crate `rakitra-runtime` membawa build musl x86_64 ke 5422 KiB. `opt-level = "s"` akan memberi 3686 KiB, tetapi di bawah `lto = "fat"` override per paket tidak berlaku, sehingga Argon2id juga ikut melambat. Owner memilih tetap `opt-level = 3`.

## Amandemen 3.3c

- `GET /v1/apps/{id}/deployments` membaca per halaman dengan `before` (id deployment terakhir yang sudah dibaca) dan `limit` (1–100, default 20). Query dengan parameter lain, parameter ganda, nilai kosong, atau `limit` yang bukan angka desimal polos dijawab `400 bad_request`.
- Rollback ke rilis yang belum pernah live dijawab `409 conflict`, sedangkan rilis yang tidak disimpan app itu (termasuk teks yang bukan id) dijawab `404 release_not_found`.
- `GET /v1/apps/{id}/releases` menandai rilis yang sedang live dengan `"live": true`.
- Menghapus app (`DELETE /v1/apps/{id}`) juga menghapus instance-nya dari database, sehingga app yang pernah live bisa dihapus. Hanya deployment yang belum selesai yang menahannya.
- Nama app yang dihapus dicatat di tabel `app_cleanups` (migrasi `0008`), di transaksi yang sama dengan penghapusannya. Mesin deploy, saat dibangunkan dan saat start, menghapus unit app itu, data, env file, dan user-nya lewat helper, direktorinya, serta env file yang di-stage. Baris itu baru dihapus (dicatat sebagai `app.cleanup`) bila semua langkah berhasil. Langkah yang gagal diulang, juga setelah restart.
- Selama namanya masih di `app_cleanups`, app baru tidak bisa memakai nama itu (`409 name_taken`), sehingga pembersihan tidak pernah mengenai app baru yang sama namanya. Port instance-nya dicatat di `cleanup_ports` dan tidak diberikan ke instance baru sampai pembersihan selesai, karena unit-nya mungkin masih memakainya.
- Mesin deploy mengerjakan antrean deploy lebih dulu, lalu pembersihan, sehingga helper yang macet di satu pembersihan tidak menahan deploy. Pembersihan yang gagal dicoba lagi setiap 60 detik, atau lebih cepat bila mesin dibangunkan.
- Enum `DeploymentKind`, `DeploymentState`, dan `DeploymentFailure` di `rakitra-db` (crate internal) tidak lagi `non_exhaustive`, agar pemetaannya ke API diperiksa compiler: varian baru yang belum dipetakan gagal di-build, bukan menjadi `500` saat runtime.

## Amandemen 3.5a

Upload artefak sebagai sumber deploy (langkah 3.5, keputusan owner 2026-12-13):

- `POST /v1/apps/{id}/deployments` dengan `Content-Type: application/gzip` membawa arsip `.tar.gz` sebagai body. Body JSON tetap untuk rollback. Otorisasinya sama (`Change`, token CSRF untuk cookie, tanpa mode sudo), dan body baru dibaca setelah pemanggil boleh deploy.
- Batas: body paling besar 512 MiB (`Content-Length` yang lebih besar dijawab `413` tanpa dibaca, body chunked dipotong di batas itu). Isi arsip paling besar 2 GiB dan 200 000 entri, sama dengan batas salinan rilis. Paling banyak 2 upload diterima bersamaan di seluruh `rakitrad`. Upload ketiga dijawab `503 unavailable` tanpa dibaca. Body yang diam 60 detik, atau upload yang belum selesai dalam 15 menit, dihentikan.
- Batas waktu request (30 detik) dan koneksi diperpanjang menjadi 15 menit 30 detik hanya setelah otorisasi dan slot upload didapat. Perpanjangan tidak pernah memperpendek batas waktu.
- Upload diantrekan **sebelum** body dibaca, dengan baris di tabel `receiving_uploads` (migrasi `0009`). Selama baris itu ada, mesin deploy tidak mengambil deployment tersebut, dan trigger menolak keluarnya dari `queued`. Batas antrean 10 per app berlaku juga untuk upload. Deploy lain yang masuk antrean sesudahnya boleh berjalan lebih dulu selama upload masih diterima.
- Arsip diekstrak dengan `rakitra-build` (path absolut, `..`, hard link, entri ganda, dan symlink yang keluar dari sumber atau dilewati ditolak). Gzip boleh terdiri dari beberapa anggota dan dibaca semuanya. Arsip wajib diakhiri blok akhir tar, sehingga arsip yang terpotong di batas entri atau anggota gzip ditolak, begitu pula gzip yang kosong sama sekali (tar kosong yang sah tetap berisi blok akhir). Setelah akhir arsip hanya boleh ada byte nol di dalam aliran gzip; data lain, termasuk arsip kedua atau padding di luar gzip, ditolak agar isi tidak terpotong diam-diam. Hasilnya ditulis ke `sources/.<deployment-id>.part`, lalu dipindah ke `sources/<deployment-id>` dengan satu `rename`. Sumber yang sudah ada tidak pernah diganti. Setelah itu baris `receiving_uploads` dihapus dan mesin deploy dibangunkan.
- Penerimaan berjalan di task sendiri, sehingga klien yang memutus koneksi tidak meninggalkan upload setengah jadi. Upload yang gagal menghapus direktori `.part` miliknya lebih dulu (agar disk yang penuh lega), baru digagalkan di database. Slot upload dilepas lebih dulu, lalu pencatatan itu dicoba ulang 5 kali; kalau tetap gagal, upload dibiarkan di antrean dan digagalkan saat start berikutnya. Sumber yang sudah ada tidak pernah dihapus oleh upload yang gagal:

  | Sebab | Jawaban | `failure` |
  |---|---|---|
  | lebih dari 512 MiB, atau isi melewati 2 GiB / 200 000 entri | `413 payload_too_large` | `build_failed` |
  | bukan `.tar.gz` yang aman (kode baru) | `400 archive_invalid` | `build_failed` |
  | terlalu banyak upload, body diam, waktu habis, klien pergi | `503 unavailable` | `interrupted` |
  | helper gagal menyiapkan direktori app | `503 unavailable` | `helper_failed` |
  | galat lain | `500 internal` | `interrupted` |

- Saat start, sebelum socket API dibuka, setiap upload yang masih di `receiving_uploads` digagalkan (`interrupted`, dicatat `deployment.fail`). Pemulihan sumber juga menghapus direktori `.part` yang deployment-nya tidak lagi `queued`.
- Anggaran binary `rakitrad` naik dari 6 MiB ke 7 MiB (keputusan owner, 2026-12-14). Penerima upload membuat gzip dan tar ikut masuk ke binary: build musl x86_64 naik dari 6014 KiB ke 6222 KiB. RAM tidak berubah (idle 5720 KiB, puncak 6944 KiB dari 25 MiB).

## Amandemen 3.5b

Mengambil repo Git lewat helper (langkah 3.5, keputusan owner 2026-12-13). Bagian ini mencakup tipe dan request helper. Database, API, dan mesin deploy menyusul di [3.5c](#amandemen-35c), dan token repo privat di 3.5d.

- **URL repo** (`GitUrl` di `rakitra-core`) hanya `https://<hostname>[:<port>]/<path>`. Hostname mengikuti aturan domain app: minimal dua label dan bukan alamat IP, jadi `localhost` dan `127.0.0.1` ditolak. Path terdiri dari 1–32 segmen berisi huruf, angka, dan `._~+@-`, tanpa segmen kosong, `.`, atau `..`. Panjang seluruh URL paling banyak 512 karakter. Userinfo, query, fragment, dan percent-encoding ditolak, sehingga token tidak pernah tersimpan di URL dan `%` atau `$` tidak pernah sampai ke `systemd-run`. Hostname disimpan dalam huruf kecil. Server Git di jaringan lokal dengan nama DNS tetap boleh dipakai: pemilihan URL adalah hak pemanggil yang boleh deploy.
- **Branch** (`GitBranch`) berisi 1–255 karakter huruf, angka, dan `._/+-`, mengikuti `git check-ref-format`: tidak diawali `-`, `.`, atau `/`, tanpa `..` atau `//`, tanpa segmen yang diawali `.` atau diakhiri `.lock`, tidak diakhiri `/` atau `.`, dan bukan `HEAD`.
- **Request** `fetch_git { spec }` dengan `spec` berisi app, id deployment, URL, dan branch. Jawaban `done` berarti repo ada di `/var/cache/rakitra-build/<app>/fetch` tanpa direktori `.git`. Kegagalan karena repo (tidak ditemukan, branch tidak ada, autentikasi ditolak, jaringan, waktu, memori, atau ukuran) dijawab `fetch_failed`. Protokol IPC versi 3 belum dirilis, jadi versinya tidak naik. Jawaban ditunggu `rakitrad` selama 10 menit + 150 detik.
- **Clone** berjalan sebagai `rk-<app>` dalam satu `systemd-run --wait --collect` dengan unit `rakitra-build-<app>`, sandbox yang sama dengan build, `MemoryMax=512M`, dan `RuntimeMaxSec=600`. Perintahnya tetap: `git clone --depth=1 --single-branch --no-tags --branch=<branch> -- <url> <cache>/fetch`, tanpa submodule. Git sistem (`/usr/bin/git`) dipakai, tanpa dependensi Rust baru.
- **Konfigurasi Git** hanya berasal dari helper: config sistem dan global dimatikan (`GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`), tidak ada prompt (`GIT_TERMINAL_PROMPT=0`), dan lewat `GIT_CONFIG_*` diatur `protocol.allow=never` dengan `protocol.https.allow=always`, `http.followRedirects=false`, `core.hooksPath=/dev/null`, serta `transfer.fsckObjects=true`. Redirect dimatikan karena server tujuan bisa mengalihkan git ke host yang tidak boleh ditulis di URL, misalnya `127.0.0.1`. Akibatnya, repo yang sudah dipindah atau diganti nama harus didaftarkan dengan URL barunya. Karena config sistem dan global tidak terbaca, filter LFS tidak pernah aktif dan file LFS tetap berupa pointer. `HOME` dan direktori kerja clone adalah `/tmp` privat unit yang selalu kosong, jadi `.git` atau `.netrc` yang mungkin ditinggalkan build app di cache tidak pernah dibaca git.
- **Ukuran** dijaga helper: selama clone setiap 2 detik, dan sekali lagi setelah `.git` dihapus, helper menjumlahkan ukuran file di `fetch/` tanpa mengikuti symlink. Lebih dari 1 GiB, lebih dari 200 000 entri, atau direktori yang bersarang lebih dari 32 tingkat membuat unit dihentikan dan jawaban `fetch_failed`. Penghitungan berhenti begitu batas terlewati. Batas kedalaman menjaga memori helper: penghitungan membuka satu direktori per tingkat, sekitar 32 KiB per tingkat, sehingga paling banyak sekitar 1 MiB. User app bisa menukar direktori dengan symlink di tengah penghitungan (tanpa `unsafe`, helper tidak bisa memakai `openat`); akibat paling buruknya clone dibatalkan, karena hasil penghitungan hanya dibandingkan dengan batas. Path yang terlalu panjang untuk kernel atau komponen yang bukan direktori (`ENAMETOOLONG`, `ENOTDIR`) adalah isi repo: kapan pun ditemukan, unit dihentikan dan jawabannya `fetch_failed`, sehingga isi di bawahnya tidak lolos dari hitungan. Kesalahan I/O lain dilewati selama clone dan penghitungan berlanjut; pada pemeriksaan terakhir kesalahan itu dianggap masalah host dan dijawab `io`.
- **Slot build** yang sama dipegang selama fetch, sehingga fetch tidak pernah berbarengan dengan build atau penghapusan data app. Seperti build, helper memastikan direktori app, menghentikan unit build yang tertinggal, lalu menghapus `fetch/` lama sebelum clone: direktori dengan `remove_dir_all`, entri lain (file atau symlink yang mungkin ditinggalkan build app) dihapus entrinya saja, tanpa mengikuti symlink. Setelah clone berhasil, `fetch/.git` dihapus dengan `remove_dir_all`. `fetch/` atau `fetch/.git` yang tidak ada atau bukan direktori (termasuk symlink) dijawab `fetch_failed`. Setelah unit selesai tidak ada proses user app yang bisa menulis ke cache, jadi pemeriksaan ini tidak berlomba dengan clone.
- **Batas 10 menit** mencakup penghentian unit yang tertinggal, penghapusan `fetch/` lama, clone, dan penghapusan `.git`. Clone yang dihentikan systemd karena `RuntimeMaxSec`, atau waktu yang habis saat menghapus atau memeriksa file, dijawab `fetch_failed`. `systemd-run` atau `systemctl stop` yang tidak selesai dalam batasnya sendiri adalah masalah host dan dijawab `timed_out`. Pekerjaan file tidak bisa dipotong di tengah, jadi saat waktu habis helper menyuruhnya berhenti dan menunggunya paling lama 60 detik lagi, sehingga jawaban tetap datang sebelum `rakitrad` berhenti menunggu. Penghitungan berhenti di entri berikutnya. Penghapusan yang melewati 60 detik itu berjalan terus lewat direktori yang sudah dibukanya, jadi isi `fetch/` milik fetch berikutnya tidak tersentuh. Langkah terakhirnya menghapus `fetch` lewat path; paling buruk `fetch/` baru yang masih kosong ikut terhapus, dan clone itu gagal dengan `fetch_failed`. Penghitungan yang masih berjalan saat clone selesai juga disuruh berhenti di entri berikutnya. Bila pekerjaan yang terlambat itu sempat menemukan kegagalan, kegagalan itulah yang dijawab.
- **Log**: detail kegagalan di log helper menyebut id deployment, URL, dan branch. URL tidak pernah berisi kredensial. Bila menghentikan unit gagal setelah batas ukuran terlewati, alasan ukuran tetap dijawab dan kegagalan penghentian ditambahkan ke detail.

## Amandemen 3.5c

Sumber Git per app dan deploy `git` (langkah 3.5, keputusan owner 2026-12-13). Token repo privat menyusul di 3.5d.

- **Data (migrasi `0010`)**: tabel `git_sources` dengan kolom `app_id` (primary key, `RESTRICT` ke `apps`), `url`, `branch`, `created_at`, dan `updated_at`. Satu app punya paling banyak satu sumber Git. URL dan branch divalidasi di Rust sebagai `GitUrl` dan `GitBranch` ([amandemen 3.5b](#amandemen-35b)). Skema menjaga panjang dan awalan `https://`. Baris yang tidak lolos parse saat dibaca dilaporkan `Corrupt`. Sumber Git ikut dihapus bersama app-nya di transaksi `app.delete`, karena tidak ada yang berjalan di server untuknya.
- **API**:

  | Endpoint | Isi | Otorisasi |
  |---|---|---|
  | `GET /v1/apps/{id}/git` | sumber Git app; `404 not_found` bila belum ada | baca |
  | `PUT /v1/apps/{id}/git` | body `{"url": …, "branch": …}`, membuat atau mengganti sumber; jawaban `200` | ubah |
  | `DELETE /v1/apps/{id}/git` | menghapus sumber; `204` | ubah |
  | `POST /v1/apps/{id}/deployments` | body `{"kind": "git"}`; jawaban `202` dengan deployment `queued` | ubah |

  - URL atau branch yang melanggar aturan dijawab `422 git_source_invalid`.
  - Deploy `git` untuk app tanpa sumber Git dijawab `409 no_git_source`. Pemeriksaan ini satu transaksi dengan antrean.
  - Perubahan dicatat di audit sebagai `git_source.set` dan `git_source.delete`, dengan target nama app.
- **Sumber dibaca saat fetch, bukan saat antre.** Deploy `git` membangun sumber yang terpasang ketika gilirannya tiba. Sumber yang diganti selama deploy menunggu dipakai versi barunya. Sumber yang dihapus membuat deploy gagal dengan `build_failed`.
- **Tahap fetch** di mesin deploy, untuk deployment `git` yang mulai `building`:
  1. `prepare_app`.
  2. `fetch_git` ke helper. Seperti build, jawaban `in_use` dicoba lagi setiap 15 detik, sampai batas jawaban build (30 menit + 150 detik), karena slot helper yang satu itu bisa sedang dipegang build app lain. `fetch_failed` menjadi `build_failed`, karena isi repo, branch, atau jaringanlah yang gagal. Kegagalan helper lain menjadi `helper_failed`.
  3. `rakitrad` menyalin `/var/cache/rakitra-build/<app>/fetch` ke `sources/.<deployment-id>.part` dengan aturan salinan hasil build: semua entri milik pemilik `fetch/` (`rk-<app>`), symlink hanya bila tetap di dalam, paling banyak 1 GiB dan 200 000 entri.
  4. Salinan dipindah ke `sources/<deployment-id>` dengan satu `rename`. Salinan yang gagal dihapus dan deploy gagal dengan `build_failed`.

  `fetch/` tidak dihapus setelah disalin. Isinya tetap di cache build app itu (paling besar 1 GiB) sampai fetch berikutnya menggantinya, atau sampai app dihapus. Biaya disk ini diterima, sama seperti direktori build yang juga tetap di cache.

  Setelah itu deploy berjalan sama seperti upload: deteksi, build, rilis, dan sumber dihapus apa pun hasilnya. `.part` yang tertinggal karena proses berhenti dihapus pemulihan sumber, karena deployment-nya tidak lagi `queued`.

## Amandemen 3.5d

Token HTTPS untuk repo Git privat (langkah 3.5, keputusan owner 2026-12-13, rinciannya 2026-12-14). Penyegelan token ada di [ADR 0008, amandemen 3.5d](0008-secret-encryption.md#amandemen-35d).

- **Cara token sampai ke git berbeda dari keputusan 2026-12-13.** Keputusan itu menyebut `GIT_CONFIG_*` env. Env yang sekarang dipasang helper lewat `--property=Environment=` adalah property unit, dan property unit bisa dibaca setiap user lokal lewat `systemctl show`. Karena itu token tidak pernah menjadi property unit. Helper menulis file env tersendiri yang dibaca systemd sebagai root lewat `EnvironmentFile=`. Isi file itu masuk ke environment proses git, sedangkan `systemctl show` hanya menampilkan path-nya.
- **Data (migrasi `0011`)**: tabel `git_tokens` dengan kolom `app_id` (primary key, `RESTRICT` ke `git_sources`), `username`, `sealed`, `key_id`, `created_at`, dan `updated_at`. Satu sumber Git punya paling banyak satu token. Token ikut dihapus di transaksi yang menghapus sumber Git atau app-nya.
- **Tipe** di `rakitra-core`:
  - `GitToken`: 1–1024 karakter ASCII yang terlihat (`0x21`–`0x7E`), disimpan sebagai `SecretString`, dengan `Debug` yang tidak menampilkan isinya.
  - `GitUsername`: 1–64 karakter huruf, angka, dan `._@+-`, jadi tanpa `:`. Username tidak rahasia dan disimpan apa adanya. Bila tidak diisi, dipakai `x-access-token`. GitHub dan GitLab menerima username apa pun bersama token; Bitbucket (`x-token-auth`) dan sebagian Gitea butuh username tertentu.
- **API**:

  | Endpoint | Isi | Otorisasi |
  |---|---|---|
  | `PUT /v1/apps/{id}/git/token` | body `{"url": …, "token": …, "username": …}` (`username` opsional), membuat atau mengganti token; `204` | ubah |
  | `DELETE /v1/apps/{id}/git/token` | menghapus token; `204`, atau `404 not_found` bila tidak ada | ubah |
  | `GET /v1/apps/{id}/git` | sumber Git ditambah `has_token` dan `username` (`null` tanpa token); nilai token tidak pernah dijawab | baca |

  - `url` adalah URL sumber Git yang dilihat pengguna saat mengisi token. Token hanya disimpan bila sumber yang tersimpan masih menunjuk ke *origin* yang sama; bila tidak, dijawab `409 git_source_changed`. Tanpa syarat ini, sumber yang diarahkan ke server lain tepat sebelum token disimpan akan menerima token yang diberikan untuk server pertama, karena aturan hapus-saat-origin-berubah di bawah hanya melindungi token yang sudah tersimpan.
  - Token untuk app tanpa sumber Git dijawab `409 no_git_source`. Token atau username yang melanggar aturan dijawab `422 git_token_invalid`, tanpa menyebut nilainya. `url` yang tidak valid dijawab `422 git_source_invalid`, sama seperti di `PUT /v1/apps/{id}/git`. Body diperiksa sebelum app dicari, jadi app yang tidak dikenal dengan body yang salah tetap dijawab `422`.
  - Perubahan dicatat di audit sebagai `git_source.token_set` dan `git_source.token_delete`, dengan target nama app. Detail audit tidak pernah memuat token.
- **Token dihapus bila tujuannya berubah.** `PUT /v1/apps/{id}/git` yang mengganti *origin* URL (hostname atau port; port 443 sama dengan tanpa port) menghapus token di transaksi yang sama dan mencatat `git_source.token_delete`. Tanpa aturan ini, token yang diberikan untuk satu server akan terkirim ke server lain yang ditulis di URL baru. Mengganti path atau branch di host yang sama tidak menghapus token.
- **Request helper.** `FetchSpec` mendapat field `auth` (opsional) berisi username dan token. Protokol IPC versi 3 belum dirilis, jadi versinya tidak naik. Token di request dan di memori helper selalu `SecretString`, dan `Debug` request tidak menampilkannya.
  - Dua `auth` dibandingkan dengan `ctutils` (constant-time), seperti rahasia lain di Rakitra.
  - Buffer frame IPC, baik yang dikirim maupun yang diterima, dibungkus `Zeroizing` di `rakitra-ipc` dan dihapus saat di-drop. Buffer kirim yang perlu tumbuh selalu pindah ke alokasi baru, lalu alokasi lama dihapus, sehingga tidak ada salinan yang tertinggal tanpa dihapus.
- **Di helper**, untuk fetch dengan `auth`:
  1. Helper memastikan direktori `/run/rakitra-helper/git` (tmpfs) ada, milik root, bermode `0700`, dan bukan symlink, sampai ke `/run/rakitra-helper`. Direktori yang tidak memenuhi syarat itu membuat fetch gagal dengan `io`.
  2. File `<app>.env` lama dihapus, lalu file baru dibuat dengan `O_CREAT | O_EXCL | O_NOFOLLOW` dan mode `0600`. Isinya dua baris: `GIT_CONFIG_KEY_5=http.extraHeader` dan `GIT_CONFIG_VALUE_5="Authorization: Basic <base64(username:token)>"`. Karakter base64 tidak pernah perlu di-escape oleh parser file env systemd.
  3. Unit clone mendapat `EnvironmentFile=<path>` dan `GIT_CONFIG_COUNT=6`. Bila file itu hilang, systemd menolak start unit, dan bila key ke-5 tidak ada, git menolak berjalan. Jadi clone tidak pernah berjalan dengan setengah konfigurasi.
  4. File dihapus setelah unit selesai, apa pun hasilnya, termasuk saat waktu habis. Saat start, helper menghapus semua file di direktori itu yang mungkin tertinggal karena proses berhenti.

  `http.extraHeader` berlaku untuk semua URL, tetapi redirect sudah dimatikan ([amandemen 3.5b](#amandemen-35b)), jadi header hanya terkirim ke host di URL. Encoder base64 ditulis di helper (sekitar 30 baris). Isi file env dirakit dalam buffer `Zeroizing` yang ukurannya pas sejak awal. Helper dan `rakitra-ipc` memakai `zeroize`, dan `rakitra-ipc` juga memakai `ctutils`. Keduanya sudah ada di workspace, jadi tidak ada crate baru (disetujui owner 2026-12-14).
- **Batas yang diterima.** Selama clone, token ada di environment proses git dan proses anaknya. Proses lain dengan uid `rk-<app>`, termasuk instance app yang sedang berjalan, bisa membacanya lewat `/proc`. Hanya root dan uid itu yang bisa membacanya. Token itu milik app itu sendiri, jadi user lain dan app lain tetap tertutup. Build app tidak pernah melihatnya, karena build berjalan di unit lain setelah file env dihapus. Ada salinan yang berada di luar jangkauan `zeroize` dan hanya bisa dibaca root:
  - buffer socket kernel dan buffer internal Tokio;
  - untuk token yang memuat `"` atau `\`, buffer scratch `serde_json` yang dipakai saat membuka escape JSON di helper.
- **Di `rakitrad`.** Saat fetch, sumber Git dan token dibaca bersama. Token yang tidak bisa dibuka (key hilang atau data diubah) membuat deploy gagal dengan `build_failed` sebelum helper dipanggil. Log deployment memintanya di-set ulang, tanpa menyebut isi token.
- **Key saat start.** Token Git diperiksa dan dirotasi seperti secret TOTP ([04-security](../04-security.md#memuat-master-key)). Key lama yang hilang hanya menghasilkan peringatan berisi jumlah token yang perlu di-set ulang, karena yang terdampak hanya deploy dari Git untuk app itu. Key yang lebih baru dari key aktif, atau key aktif yang tidak membuka satu pun token sementara tidak ada env var yang membuktikannya benar, menolak start. Rotasi saat start menyegel ulang token setelah env var dan secret TOTP.
- **Langkah 3.5d dipecah tiga PR**: (1) tipe, penyegelan, migrasi, dan rotasi di `rakitra-core`, `rakitra-crypto`, dan `rakitra-db`; (2) `auth` di request `fetch_git` dan file env di helper; (3) API, deploy, dan pemeriksaan serta rotasi saat start di `rakitrad`.

