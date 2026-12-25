# 02 · Runtime: native, container, atau campuran

Semua runtime diimplementasikan lewat satu trait `RuntimeDriver` di crate `rakitra-runtime`, sehingga UI dan API tidak perlu tahu aplikasi jalan di mana. Sejak langkah 3.2 isinya: menyiapkan app (user), memasang env file, menulis instance, start/stop/restart, menghapus instance dan app, serta membaca status. `build`, `health`, `logs`, dan `stats` masuk di langkah yang membawanya. Implementasi native (`NativeDriver`) meminta operasi root ke `rakitra-helper` dan membaca status lewat `systemctl show`, yang tidak butuh root ([ADR 0010](adr/0010-native-runtime-systemd.md)).

## Native (systemd atau OpenRC)

Default untuk server kecil. Proses native dikelola lewat trait `ServiceManager` dengan dua implementasi:

| Init system | Distro | Supervisi | Sandbox |
|---|---|---|---|
| **systemd** | Debian, Ubuntu, RHEL/Rocky/Alma, Fedora, Arch, openSUSE | unit systemd | direktif sandbox systemd |
| **OpenRC** | Alpine (dan Gentoo, best effort) | `supervise-daemon` | `rakitra-run` |

- Setiap aplikasi punya **user Linux sendiri** (`rk-<app>`) dan service sendiri.
- Di systemd, hardening diterapkan otomatis:
  `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `ProtectKernel*`, `RestrictSUIDSGID`, `RestrictNamespaces`, `LockPersonality`, `SystemCallFilter=@system-service`, `CapabilityBoundingSet=` (kosong), `SocketBindAllow=tcp:<port>` + `SocketBindDeny=any`.
- Limit resource: `MemoryMax`, `CPUQuota`, `TasksMax`. Inilah alasan utama memakai systemd: isolasi dan limit setara cgroup container tanpa overhead daemon.
- Di OpenRC tidak ada direktif sandbox seperti itu, jadi Rakitra menyediakan launcher kecil **`rakitra-run`** yang membungkus proses app sebelum `exec`:
  - pindah ke user `rk-<app>`, `no_new_privs`, buang semua capability
  - cgroup v2 untuk limit memori/CPU/pids
  - mount namespace: root filesystem read-only, `/tmp` privat, hanya direktori app & `data/` yang writable
  - **Landlock** untuk membatasi akses file, **seccomp** (profil setara `@system-service`)
  - helper menulis satu script `/etc/init.d/rakitra-<app>--<port>` per instance (`supervise-daemon`, hanya memanggil `rakitra-run` dengan path spec) dan spec `/etc/rakitra/run/<app>--<port>.json` (root, `0600`); start/stop lewat `rc-service` dan `rc-update` pada runlevel `default` ([ADR 0040](adr/0040-openrc-service-manager.md)). `--allow-degraded` hanya aktif bila owner membuat `/etc/rakitra/run.allow-degraded`
  - status dibaca `rakitrad` tanpa root lewat `rc-service <unit> status`; log dibaca helper dari `/var/log/rakitra/<app>.log` (rotasi 8 MiB, satu salinan `.1`). Di OpenRC log tidak punya prioritas dan waktu entri adalah waktu tulis berkas; tidak ada hitungan restart
  - build dan `git clone` memakai `rakitra-run --job /etc/rakitra/run/build-<app>.json` dengan sandbox dan batas yang sama dengan unit sementara systemd; setelah tiap langkah helper mematikan cgroup `rakitra/build-<app>` lewat `cgroup.kill`
  - tujuannya level isolasi yang kurang lebih sama dengan versi systemd, dan diuji dengan test suite yang sama
- Aplikasi hanya listen di `127.0.0.1:<port>` (port dialokasikan dari range 20000–29999) atau di unix socket. Hanya proxy yang boleh terbuka ke publik.
- Struktur file app ([ADR 0010](adr/0010-native-runtime-systemd.md)). Data dir `rakitrad` (`/var/lib/rakitra`, mode `0700`) tidak dipakai, karena user `rk-<app>` tidak bisa masuk ke sana:
  ```
  /srv/rakitra/apps/<app>/        # rakitrad:rk-<app>, 0750, dibuat helper; root tidak bekerja di dalamnya
    releases/<release-id>/        # hasil build immutable, juga working directory
    current -> releases/…         # symlink
    sources/<deployment-id>/      # sumber yang di-build (sejak 3.4)
    sources/.<deployment-id>.part/ # upload yang sedang diekstrak (sejak 3.5)
  /srv/rakitra/toolchains/        # toolchain per versi, misalnya node@24.24.0
  /var/cache/rakitra-build/<app>/ # direktori build: rk-<app>:rakitrad, 0750, dibuat helper
  /var/lib/rakitra-apps/<app>/    # data persisten: StateDirectory, milik rk-<app>, 0700
  /etc/rakitra/env/<app>.env      # env file berisi secret: root, 0600, di direktori root 0700
  ```
- Unit systemd ditulis `rakitra-helper`, bukan `rakitrad`: `/etc/systemd/system/rakitra-<app>--<port>.service`, satu unit per instance. Helper menyusun seluruh isi unit dari spec bertipe (app, port, rilis, program dan argumennya, batas resource), sehingga `User=`, sandbox, dan path tidak bisa diubah dari luar. Argumen ditulis apa adanya tanpa shell: `$VAR`, `~`, dan glob tidak diekspansi.
- **Builder** mendeteksi tipe proyek (mirip Nixpacks/Railpack tapi native):
  static site, Node/Bun, Go, Rust, Python, PHP, dan binary jadi. Toolchain diinstall per versi di `/srv/rakitra/toolchains/` (misalnya `node@24.24.0`), bukan lewat paket global OS.
  Sejak langkah 3.4 ([ADR 0012](adr/0012-builds-and-toolchains.md)), crate `rakitra-build` membaca `rakitra.toml` di akar sumber bila ada ([ADR 0013](adr/0013-rakitra-toml.md)): file itu bisa menetapkan tipe, versi Node, `npm run build`, package Go, dan perintah start, serta satu-satunya cara memilih tipe **binary** (program jadi yang disalin ke rilis tanpa build dan tanpa toolchain). Tanpa file itu, atau dengan `build = "auto"`, tiga tipe dikenali dari file di akar sumber, sesuai urutan ini:
  | File | Tipe | Build | Start |
  |---|---|---|---|
  | `go.mod` | Go | `go build -o .rakitra/app` untuk package `main` di akar, atau satu-satunya direktori di `cmd/` (nama polos: huruf, angka, `._-`) | `.rakitra/app` |
  | `package.json` (+ `package-lock.json` wajib) | Node | `npm ci`, lalu `npm run build` bila ada script `build` | script `start` yang hanya `node <argumen polos>` dijalankan langsung dengan `node`; script `start` lain lewat `npm start`; tanpa script `start`: `node <main>`, atau `node server.js` |
  | `index.html` | static | tidak ada | tidak ada proses; dilayani `rakitra-proxy` dari salinan rilis ([ADR 0020](adr/0020-static-sites.md)) |

  File penanda dibaca hanya bila berupa file biasa (symlink ditolak, tidak diikuti) dan dengan batas ukuran. Versi Node diambil dari `engines.node` bila cocok dengan versi yang di-pin, selain itu versi terbaru yang di-pin. Go selalu memakai versi terbaru yang di-pin, karena Go menjaga kompatibilitas ke belakang; `go.mod` yang meminta versi lebih baru ditolak dengan pesan yang menyebut kedua versi.
  Build berjalan sebagai `rk-<app>` lewat request helper `run_build`: setiap langkah adalah unit sementara `rakitra-build-<app>` (`systemd-run --wait`) dengan sandbox yang sama seperti unit app, `MemoryMax=1G`, `CPUQuota` sebanyak core server, dan sisa dari 30 menit untuk seluruh build. Satu build berjalan sekaligus di seluruh server. Helper menghentikan unit build yang tertinggal dan menghapus `work/` build sebelumnya, lalu langkah pertama menyalin sumber ke sana sebagai user app, sehingga root tidak pernah menyalin isi sumber. Menghapus app ikut menghapus direktori build-nya, dan ditolak selama sebuah build berjalan. Yang bisa ditulis build hanya direktori cache-nya dan `/tmp` privatnya; jaringan tetap terbuka untuk `npm ci` dan `go mod download`. Sumber dari repo Git diambil lewat request helper `fetch_git` dengan unit dan slot yang sama: `git clone --depth=1` sebagai `rk-<app>` ke `fetch/` di cache, paling lama 10 menit, paling besar 1 GiB, tanpa `.git` ([ADR 0011](adr/0011-deployments-and-releases.md#amandemen-35b)).
  Toolchain yang di-pin (Node 22, 24, 26 dan Go 1.26, 1.27, untuk x86_64 dan aarch64) diunduh `rakitrad` dengan `curl` sistem, dicek SHA-256-nya, diekstrak, lalu di-`rename` ke tempatnya. Arsip diekstrak tanpa path absolut atau `..`, tanpa hard link, device, atau FIFO, dengan symlink yang hanya boleh menunjuk ke dalam, dan dengan batas ukuran dan jumlah entri.
- **Static site** tidak butuh proses sama sekali. File langsung dilayani oleh `rakitra-proxy`, jadi biayanya 0 MB RAM. Deploy memeriksa dulu bahwa folder yang dilayani (akar sumber, atau `[static] dir` di `rakitra.toml`) punya `index.html` berupa file biasa, lalu `rakitrad` meminta helper menyalinnya ke `/srv/rakitra/sites/<rilis>` (`publish_site`). Saat go live, `sites` menunjuk rilis itu, route table dikirim ulang, lalu instance lama app (bila ada) dihapus setelah drain ([zero-downtime deploy](#zero-downtime-deploy)); retensi menghapus salinan rilis yang terpangkas lewat `remove_site`. Saat start, `rakitrad` meminta helper menghapus salinan yang tidak dimiliki rilis mana pun (`prune_sites`), termasuk milik app yang sudah dihapus.

## Container (opsional)

- **Podman rootless** direkomendasikan: tanpa daemon dan tanpa socket root.
- **Docker** didukung lewat API-nya (crate `bollard`, kompatibel dengan Podman API). Karena akses ke Docker socket setara root, `rakitrad` **tidak** dimasukkan ke grup `docker`. Akses lewat helper dengan API yang difilter (hanya endpoint yang dibutuhkan).
- Mendukung: Dockerfile, image dari registry, dan Docker Compose.

## Hybrid

Satu server bisa menjalankan, misalnya, API Go secara native, Postgres dari paket OS, dan satu tool pihak ketiga dari image Docker. Runtime dipilih per aplikasi.

## Database terkelola

PostgreSQL, MySQL/MariaDB, Redis/Valkey, MongoDB (container saja). Mode native memakai paket OS + service yang di-hardening. Mode container memakai image resmi. Backup terjadwal ke penyimpanan S3-compatible, dengan enkripsi sebelum upload.

## Zero-downtime deploy

Rancangannya di [ADR 0021](adr/0021-zero-downtime-deploy.md): instance baru jalan di port baru dan diperiksa lebih dulu, proxy dipindah dengan satu table, dan instance lama baru dihentikan setelah request-nya diberi waktu selesai. Rollback = deploy tanpa build ke rilis sebelumnya.

Setiap langkah harus aman bila terputus di tengah (crash, mati listrik). Saat `rakitrad` start, deploy yang belum selesai dideteksi dan dibereskan: dilanjutkan atau digagalkan, tidak pernah dibiarkan setengah jadi.

Sejak langkah 3.3 ([ADR 0011](adr/0011-deployments-and-releases.md)), deploy dikerjakan mesin deploy di `rakitrad`, satu deploy per app, berurutan menurut antrean. Deploy dari sumber (upload atau Git) dimulai dengan tahap build ([amandemen 3.4c](adr/0012-builds-and-toolchains.md#amandemen-34c)):

0. Deteksi tipe proyek di `sources/<deployment-id>`, pastikan toolchain-nya terpasang (diunduh bila belum), lalu minta helper menjalankan build. Hasilnya, `/var/cache/rakitra-build/<app>/work`, disalin ke `releases/<id>` baru (paling besar 2 GiB dan 200 000 entri), dan rilis beserta perintah start-nya dicatat di database. Sumber dihapus setelah tahap ini, berhasil atau tidak. Langkah yang gagal di sini berarti `build_failed`, kecuali helper yang tidak bisa menjalankan request (`helper_failed`); log langkah build ada di journal unit `rakitra-build-<app>`.
1. Siapkan user `rk-<app>`, pasang env file berisi env var app saat itu (juga untuk rollback; [ADR 0015](adr/0015-env-file-and-app-logs.md#env-file)), dan buka instance `next` di port terkecil yang bebas. Env var yang tidak bisa dibuka berarti `start_failed`.
2. Tulis dan start unit-nya lewat helper. Unit app yang sama yang tertinggal di port itu dihapus dulu. Instance harus `active` menurut `systemctl show`, lalu tetap `active` tanpa restart selama 3 detik, semuanya dalam 30 detik, dengan health check yang lulus: koneksi TCP ke port-nya, atau `GET <path>` yang dijawab 2xx/3xx bila rilisnya punya `[healthcheck] path`. Paling lama 5 detik per percobaan. Service `Type=simple` sudah `active` begitu prosesnya dibuat, walaupun langsung crash saat boot. `failed`, `inactive`, unit yang tidak bisa dimuat, restart berulang, atau waktu habis berarti `start_failed`.
3. Satu transaksi database memindahkan app: instance `next` menjadi `live`, baris instance lama dihapus, dan deployment masuk state `switching`.
4. `current` diarahkan ke rilisnya (dihapus bila rilisnya site statis), route table dikirim, dan `rakitrad` menunggu proxy menerimanya, paling lama 30 detik. Proxy yang tidak menjawab, atau tidak bisa memakai table itu (misalnya disknya penuh), tidak menahan deploy: ia mendapat table itu nanti, dan sampai saat itu domain app bisa menjawab 502.
5. Bila ada instance lama, request yang masih berjalan diberi 10 detik, lalu instance itu dihentikan dan dihapus. Direktori rilis yang dipangkas retensi dihapus, dan deployment menjadi `live`.

Tanpa `--proxy-uid`, tidak ada proxy yang ditunggu dan tidak ada drain. Request yang lebih lama dari 10 detik dan WebSocket ke instance lama terputus.

Gagal sebelum langkah 3 berarti deploy `failed`, dan instance `next` dihapus. Pekerjaan disk (menghapus rilis, mengganti `current`) berjalan di thread terpisah, sehingga direktori besar tidak menahan API.

Saat start, sebelum antrean dikerjakan, `rakitrad` memulihkan diri:

- deploy di `switching` diselesaikan lebih dulu: table dikirim, proxy ditunggu, drain, lalu ditandai `live`;
- deploy di `building` atau `starting` digagalkan (`interrupted`);
- unit app yang tidak punya baris instance dihapus;
- `current` diarahkan ke rilis yang live, atau dihapus bila app tidak menjalankan program;
- direktori rilis yang tidak tercatat dihapus;
- sumber dan upload setengah jadi (`.part`) milik deploy yang tidak lagi `queued` (termasuk id yang tidak dikenal) dihapus.

Upload yang masih diterima saat `rakitrad` berhenti digagalkan (`interrupted`) sebelum socket API dibuka ([amandemen 3.5a](adr/0011-deployments-and-releases.md#amandemen-35a)).

Pemulihan berjalan setelah API siap, karena bisa menunggu helper, tetapi tidak ada deploy yang dikerjakan sebelum pemulihan selesai. Setiap langkah yang gagal (misalnya helper tidak menjawab) dicatat di log, langkah lain tetap berjalan, dan semuanya diulang pada start berikutnya.

Unit dan direktori milik app yang tidak dikenal database tidak pernah disentuh, hanya dicatat sebagai peringatan. Jadi `rakitrad` yang dijalankan dengan database baru atau milik instalasi lain tidak menghapus app yang sungguhan ada.

## Anggaran resource

| Komponen | RAM (target) | Ukuran binary |
|---|---|---|
| `rakitrad` | ≤ 25 MB | ≤ 15 MB |
| `rakitra-proxy` | ≤ 15 MB | ≤ 6 MB |
| `rakitra-helper` | ≤ 3 MB | ≤ 2 MB |
| `rakitra` (CLI; RAM untuk `rakitra bridge`) | ≤ 4 MB | ≤ 8 MB |
| **Total Rakitra** (tanpa bridge) | **≤ ~45 MB** | |

`rakitra bridge` hanya hidup selama sesi CLI remote terbuka (satu proses per koneksi), jadi tidak masuk total tetap. Di VPS 512 MB, sekitar 400 MB lebih tetap tersedia untuk aplikasi. Angka ini diukur di CI dan menjadi gate ([dev/testing](dev/testing.md#lapisan-test)): PR yang melewati anggaran gagal.

Cara mengukurnya:
- Yang diukur adalah build release musl statis, yaitu binary yang dirilis.
- RAM adalah RSS (`VmRSS`) saat binary siap melayani, dan RSS puncak (`VmHWM`) setelah dibebani. Keduanya harus di bawah target. MB di sini berarti MiB.
- Untuk helper, beban berupa 8 klien paralel × 1000 request (masing-masing satu koneksi), termasuk request di luar allowlist yang harus ditolak.
- Untuk `rakitrad`, beban berupa 16 klien paralel × 250 request HTTP lewat socket API (masing-masing satu koneksi). Sepersepuluhnya meminta path yang tidak ada. Database-nya baru setiap kali diukur.
- Untuk `rakitra-proxy`, beban berupa 4 klien × 24 request lewat socket kontrol (masing-masing satu koneksi, dilayani satu per satu). Sepertiganya tabel rute yang memenuhi satu frame (1 MiB) dan selalu berbeda dari sebelumnya, sehingga proxy men-decode, menulis ke disk, dan menukarnya selagi tabel lama masih dipegang; sisanya permintaan status dan request yang harus ditolak. Direktori state-nya baru setiap kali diukur. Setelah itu datang tiga gelombang pengunjung ke sebuah app palsu yang jawabannya 16 KiB, masing-masing 32 pengunjung sekaligus:
  - HTTP: 64 request berurutan di satu koneksi, dengan satu WebSocket terbuka di sampingnya.
  - HTTPS: sama, ditambah 4 sertifikat berbeda per pengunjung, sehingga cache 128 sertifikat penuh.
  - HTTP/2: satu koneksi per pengunjung dengan 2 request bersamaan, jadi 64 request bersamaan seluruhnya.
- Target 15 MB untuk proxy berlaku untuk beban itu, bukan untuk semua yang diterimanya. Setiap request HTTP/2 yang sedang dilayani memegang satu koneksi ke app (sekitar 23 KiB). Pada pengukuran 2026-12-19, 96 request bersamaan masih di bawah 15 MB, 128 memakai sampai 15,9 MB, dan 192 sampai 18,6 MB. Batas 1.024 request bersamaan ([03-proxy](03-proxy.md#http2-53c)) membatasi jumlahnya, tetapi tidak menjaga RAM di bawah 15 MB.
- Beban serangan yang terukur 2026-12-20, dengan pengunjung yang meminta jawaban 1 MiB lalu tidak membaca apa pun. Pada dua baris pertama, "Sebelum" adalah tanpa batas 2 MiB untuk jawaban yang menunggu. Pada dua baris terakhir, batas itu sudah ada, tetapi kelebihan request masih dijawab dengan halaman 503, bukan tanpa isi; tanpa kedua batas, beban itu tidak diukur:

  | Beban HTTP/2 | Sebelum | Sesudah |
  |---|---|---|
  | 256 request di 4 koneksi | 39 MiB | 18 MiB |
  | 1.024 request di 16 koneksi | 133 MiB | 48 MiB |
  | 25.600 request di 256 koneksi (jatah satu alamat IP) | 132 MiB | 82 MiB |
  | 100.000 request di 1.000 koneksi (hampir batas seluruh proxy) | 393 MiB | 195 MiB |

  Sisanya adalah buffer TLS, catatan HTTP/2 per koneksi, dan koneksi ke app. Semuanya dibatasi jumlah koneksi (1.024) dan request (1.024), bukan oleh anggaran 15 MB. Lewat HTTP/1.1, 1.000 koneksi TLS seperti itu memakai sekitar 46 MiB.
- Untuk `rakitra bridge`, beban berupa 512 potongan 64 KiB (32 MiB) yang dikirim lewat stdin, di-echo oleh socket palsu, dan harus kembali utuh lewat stdout. Karena path socket-nya tetap, bridge dijalankan di user dan mount namespace (`unshare --user --map-root-user --mount`) dengan tmpfs di `/run`, sehingga pengukuran tidak butuh root dan tidak menyentuh `/run` milik host. Runner yang menolak user namespace membuat pengukuran gagal, bukan dilewati.
- Log proses yang diukur tidak dibaca lagi setelah proses siap, sehingga pipe stderr-nya tertutup. Binary harus tetap melayani walau log-nya tidak bisa ditulis lagi, dan setiap pengukuran ikut membuktikannya.
- Untuk `rakitrad --role agent` (batas 15 MiB), alat ini menjalankan main palsu dengan CA sementara, lalu mengirim 2.000 ping lewat kanal sungguhan dan menghitung pong-nya.
- Alatnya `rakitra-budget` di `tools/budget/`, dijalankan dengan `just budget`.

**Masalah terbesar di server kecil adalah build, bukan runtime.** Build Node/Rust bisa butuh >1 GB RAM. Solusinya:
1. **Build lokal**: `rakitra deploy --build-local` membangun di laptop lalu upload artefak.
2. **Build di CI**: GitHub Actions membangun artefak/image, lalu Rakitra hanya menarik & menjalankan.
3. **Build server terpisah** (fase lanjut).
4. Build di server tetap bisa dengan swap otomatis + antrian build (1 build sekaligus) + limit memori build.
