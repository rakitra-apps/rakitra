# rakitra-vm · test sistem di VM

`rakitra-vm` menyalakan cloud image resmi distro tier 1 di QEMU dan menjalankan test sistem Rakitra di dalamnya. Keputusannya ada di [ADR 0006](../../docs/adr/0006-system-test-vm.md); cara memakainya dalam alur kerja ada di [testing](../../docs/dev/testing.md#test-sistem).

## Kebutuhan

- `qemu-system-x86_64` dan `qemu-img` (Debian/Ubuntu: `apt install qemu-system-x86 qemu-utils`)
- OpenSSH client: `ssh` dan `ssh-keygen`
- `curl` dan `sha512sum` (coreutils); `curl` juga mengunduh Pebble untuk skenario `acme`
- Akses baca-tulis ke `/dev/kvm`. Biasanya lewat grup `kvm`: `sudo usermod -aG kvm "$USER"`, lalu login ulang. Tanpa KVM, `--tcg` mengemulasi CPU, tetapi jauh lebih lambat dan hanya untuk keadaan darurat.

Program dicari hanya di `/usr/local/bin`, `/usr/bin`, dan `/bin`, tidak lewat `PATH`.

## Pemakaian

```sh
just system debian-12        # build musl x86_64, lalu skenario smoke, deploy, dan acme di Debian 12
just system-all              # semua image tier 1, berhenti di kegagalan pertama

cargo run -p rakitra-vm -- list            # image yang dipin
cargo run -p rakitra-vm -- fetch           # unduh & verifikasi semua image
cargo run -p rakitra-vm -- smoke alpine-3.25 --rakitrad <path> --helper <path> \
    --proxy <path> --cli <path> --app <path> [--cpus N] [--memory-mib N] [--tcg]
```

Semua file ada di `target/vm/`:

| Path | Isi |
|---|---|
| `images/` | image yang sudah diverifikasi. Dicek ulang SHA-512-nya setiap kali dipakai; yang tidak cocok dihapus |
| `runs/<image>XXXX/` | direktori privat (`0700`) satu run: kunci SSH, seed cloud-init, disk overlay. Dihapus setelah run |
| `logs/<image>/` | log run terakhir: `console.log` (serial VM), `qemu.log`, `session.log` (setiap perintah di VM beserta exit code dan outputnya) |

## Skenario `smoke`

Memastikan image memenuhi [kebutuhan minimum](../../docs/09-platform-support.md#kebutuhan-minimum) dan binary rilis berjalan di sana:

- kernel ≥ 5.15;
- init system sesuai pin (systemd atau OpenRC, tidak keduanya);
- kernel mendukung cgroup v2 (`/proc/filesystems`);
- `rakitrad` dan `rakitra-helper` build musl statis berjalan dan melaporkan versi build ini.

Fakta yang dibutuhkan langkah berikutnya juga dicatat tanpa menggagalkan run: apakah cgroup v2 sudah menjadi hierarki di `/sys/fs/cgroup`, LSM yang aktif (Landlock), dan ada tidaknya `nft`. Cgroup v2 tidak diwajibkan ter-mount karena OpenRC di Alpine memasang hierarki hybrid secara default. `rakitra setup` yang akan mengubahnya menjadi `unified` (langkah 8.4).

## Skenario `alpine`

Berjalan setelah `smoke` di image **OpenRC** bila `--packaging <dir>` diberikan (`just system` memberikannya), dan sebelum `isolation`. Skenario ini menjalankan `packaging/install-files.sh` yang asli ([ADR 0041](../../docs/adr/0041-alpine-installer.md)) pada binary dan skrip OpenRC yang diunggah ke `/root/release`:

1. **main**: installer dijalankan dua kali. `rakitra-helper`, `rakitra-proxy`, dan `rakitrad` harus `started`; direktori `/run/rakitra/*` bermode dan berpemilik seperti yang diperiksa daemon; kunci `master-1.key` berpemilik `rakitrad` dengan mode `0400` dan tidak berubah pada run kedua; `rakitra-proxy` punya file capability `cap_net_bind_service`.
2. **cgroup v2**: installer menyetel `rc_cgroup_mode="unified"`. Bila image boot dengan hierarki hybrid, VM di-reboot, lalu `/sys/fs/cgroup` harus `cgroup2fs` dan ketiga layanan harus naik sendiri dari runlevel `default`.
3. **worker**: peran main dilepas (`rc-service stop`, `rc-update del rakitrad`), installer dijalankan dengan `--role worker`. Helper dan proxy berjalan, agent ada di runlevel tetapi menolak start sebelum `rakitra join`.

Skenario `deploy`, `acme`, dan `panel` belum jalan di OpenRC: ketiganya menyalakan daemon lewat `systemd-run`. Menjalankannya di Alpine butuh penulisan ulang pemicu daemon (dengan skrip OpenRC yang dipasang skenario ini); itu dicatat di roadmap 8.5.

## Skenario `isolation`

Berjalan setelah `smoke` (dan `alpine` di OpenRC) di **semua** image (systemd dan OpenRC) bila `--run <rakitra-run>` diberikan (`just system` selalu memberikannya). `rakitra-run` sama di kedua init, jadi suite-nya sama: skenario membuat akun `rk-probe`, menjalankan `rakitra-run --job` pada mode `probe` dari `rakitra-vm-app`, lalu memeriksa apa yang dilihat proses di dalam sandbox: uid app, `no_new_privs=1`, capability kosong, seccomp mode 2, cgroup `rakitra/build-probe`, root dan `/etc` read-only, `/tmp` dan direktori data bisa ditulis, dan file di luar izin tidak bisa dibaca. Terakhir cgroup-nya di-`cgroup.kill` dan dihapus seperti yang dilakukan helper setelah build. Di Alpine skenario ini butuh cgroup v2 di `/sys/fs/cgroup` (`rc_cgroup_mode="unified"`, langkah 8.4); tanpa itu `rakitra-run` menolak (fail-closed) dan pesan galatnya menyebut 8.4.

## Skenario `deploy`

Berjalan setelah `smoke` di VM yang sama, hanya di image systemd. Di Alpine (OpenRC) skenario ini dilewati dengan catatan, karena runtime native untuk OpenRC baru ada di M8. Skenario ini memastikan app yang di-deploy lewat CLI bisa dijangkau pengunjung lewat `rakitra-proxy` ([ADR 0017](../../docs/adr/0017-proxy-config.md)):

1. Memasang secara manual, meniru installer (M6):
   - user `rakitrad` dan `rakitra-proxy`, serta grup CLI `rakitra`;
   - direktori socket `/run/rakitra/rakitrad` (`rakitrad:rakitra`, `2750`) dan `/run/rakitra/proxy` (`rakitra-proxy:rakitrad`, `2750`);
   - direktori data, `/srv/rakitra/apps`, `/srv/rakitra/toolchains`, dan `/etc/rakitra/env`;
   - master key acak 32 byte di `/etc/rakitra-test/keys`.
2. Menjalankan `rakitra-helper`, `rakitra-proxy` (`--listen 127.0.0.1:8080`), lalu `rakitrad` (`--key-dir`, `--proxy-uid`) sebagai unit sementara `systemd-run`, masing-masing ditunggu sampai socket-nya ada.
3. Lewat CLI `rakitra`:
   - membuat owner pertama (jalur darurat root), lalu login;
   - membuat project `demo`, environment `prod`, dan app `web`;
   - menambah domain `web.test`.
4. Sebelum deploy, lewat proxy, `other.test` harus menjawab `404` (proxy sudah menerima table dari `rakitrad`) dan `web.test` harus menjawab `503` (route ada, instance live belum ada). `rakitrad` mengirim table di latar belakang, jadi setiap cek diulang dengan batas yang sama seperti langkah 6.
5. Men-deploy `/root/web` dengan `rakitra deploy --dir`. Isinya app uji `rakitra-vm-app` dan `rakitra.toml` dengan `build = "binary"`.
6. Request `GET /` dengan `Host: web.test` ke `127.0.0.1:8080` diulang sampai menjawab `200` dengan isi dari app, paling banyak 60 kali dengan jeda 2 detik (600 kali dengan `--tcg`). Batas yang sama berlaku saat menunggu socket setiap daemon.
7. Deploy tanpa downtime ([ADR 0021](../../docs/adr/0021-zero-downtime-deploy.md)): `rakitra.toml` diganti agar app menyebut dirinya `v2` (`serve v2`), lalu `rakitra deploy web` dan `rakitra rollback web` masing-masing dijalankan lewat `rakitra-vm-app watch`. `watch` mengirim request ke `web.test` tanpa henti sejak perintahnya jalan sampai 15 detik setelah versi baru pertama menjawab, sehingga drain dan penghentian instance lama ikut teruji. Satu jawaban selain versi lama atau baru, atau versi lama sesudah versi baru, menggagalkan skenario.
8. Situs statis ([ADR 0020](../../docs/adr/0020-static-sites.md)): membuat app `docs` dengan domain `docs.test`, mengisi `/root/docs` (`index.html`, `app.css`, `app.css.gz` berisi penanda, `404.html`), lalu `rakitra deploy docs --dir /root/docs`. Lewat proxy, diulang seperti langkah 6:
   - `/` menjawab `200` dengan `index.html`; `/app.css` menjawab `200` dengan file polos;
   - `/app.css` dengan `Accept-Encoding: gzip` menjawab isi `app.css.gz`;
   - `/missing` menjawab `404` dengan isi `404.html` situs;
   - `/../../../etc/passwd` dan `/%2e%2e/%2e%2e/%2e%2e/etc/passwd` ditolak (`400` atau `404`) tanpa isi `/etc/passwd`.

App uji `rakitra-vm-app` ([`src/app.rs`](src/app.rs)) hanya memakai std:

- `serve [VERSION]` mendengarkan di `127.0.0.1:$PORT` dan menjawab setiap request dengan `200`, ditambah baris `VERSION` bila diberikan;
- `get ADDR HOST [PATH [ENCODING]]` adalah client yang dipakai langkah 4, 6, dan 8, sehingga image tidak butuh `curl`. `PATH` bawaannya `/`; `ENCODING` mengisi `Accept-Encoding`;
- `watch ADDR HOST FROM TO -- COMMAND...` dipakai langkah 7. `-` berarti versi tanpa nama. Ia menyerah setelah 3 menit.

Kalau sebuah daemon tidak membuat socket-nya, atau app tidak pernah menjawab, journal unit dan `rakitra deployment list` ditulis ke `session.log`.

## Skenario `acme`

Berjalan setelah `deploy` di VM yang sama (app `web` dan domain `web.test` sudah ada), hanya di image systemd. Skenario ini memastikan `rakitrad` memesan sertifikat dari CA ACME dan proxy memakainya ([ADR 0019](../../docs/adr/0019-acme.md)). CA-nya Pebble, bukan Let's Encrypt; VM tidak punya jaringan, jadi host mengunduh Pebble v2.10.3 dengan SHA-512 terpin (`src/acme.rs`, [amandemen ADR 0006](../../docs/adr/0006-system-test-vm.md#amandemen-2026-12-20)) ke `<work>/pebble/` sebelum VM menyala, lalu mengirimnya lewat SSH:

1. Memasang Pebble di `/opt/pebble` dengan dua konfigurasi: instance `HTTP` (port `14000`, validasi HTTP-01 ke port proxy `8080`) dan instance `ALPN` (port `14001`, port HTTP-01 `8081` yang tidak didengarkan siapa pun). Keduanya memvalidasi TLS-ALPN-01 di port TLS proxy `8443`. `web.test` dan `alpn.test` diarahkan ke `127.0.0.1` di `/etc/hosts`.
2. Menjalankan instance `HTTP`, lalu menjalankan ulang `rakitrad` dengan `--acme-terms-agreed --acme-directory https://localhost:14000/dir --acme-ca-file /opt/pebble/pebble.minica.pem`. Database tetap, jadi penjadwal langsung memesan untuk `web.test`.
3. `rakitra domain list web` diulang sampai `web.test` punya `valid until` (HTTP-01), lalu `web.test` lewat proxy harus menjawab `308` (HTTP dialihkan ke HTTPS karena sertifikat sudah ada), dan `rakitra domain renew` harus ditolak karena sertifikat baru berlaku lebih dari 30 hari.
4. Menjalankan instance `ALPN`, menambah domain `alpn.test`, dan menjalankan ulang `rakitrad` dengan directory `https://localhost:14001/dir` (akun ACME terikat pada directory, jadi akun baru dibuat). HTTP-01 ditolak di sana, jadi `alpn.test` hanya bisa mendapat sertifikat lewat TLS-ALPN-01 yang dijawab proxy saat handshake.

Batas tunggu sama dengan `deploy`. Kalau gagal, journal `rakitrad` dan kedua Pebble ditulis ke `session.log`. Yang belum diuji di sini: koneksi TLS dari klien ke proxy (`rakitra-vm-app` tidak punya klien TLS), diuji di tingkat crate.

## Skenario `panel`

Berjalan setelah `acme` di VM yang sama ([ADR 0022](../../docs/adr/0022-panel-mode.md), [ADR 0023](../../docs/adr/0023-panel-domain-row.md)). `panel.test` diarahkan ke `127.0.0.1` di `/etc/hosts` (ditulis oleh `acme`, sebelum Pebble hidup, karena Pebble menyimpan file itu beberapa detik) dan sertifikatnya dipesan dari instance Pebble `ALPN`:

1. Owner masuk lagi (jendela sudo dari `deploy` sudah lewat), lalu `rakitra panel domain panel.test` diulang sampai domain punya `valid until`. `rakitra panel status` harus menunjukkan `mode: private`.
2. `rakitra panel mode public` oleh owner harus ditolak (`second factor`): tidak ada owner dengan TOTP.
3. Root tanpa sesi (jalur darurat, `XDG_CONFIG_HOME` kosong) memindahkan panel ke `public` tanpa konfirmasi.
4. Python mengambil root Pebble dari `https://127.0.0.1:15001/roots/0` (tanpa verifikasi, sekali) ke `/opt/pebble/panel-root.pem`. `rakitra login https://panel.test:8443` dengan `SSL_CERT_FILE` ke root itu harus sampai ke panel dan ditolak karena owner tanpa TOTP tidak boleh masuk lewat `panel.sock`; tanpa `SSL_CERT_FILE`, login ditolak karena sertifikatnya tidak dipercaya.
5. Owner memindahkan panel ke `private`; `rakitra panel status` menunjukkan `waiting: goes back to public`, `rakitra panel confirm` menyelesaikannya.

Yang tidak bisa diuji di sini: tidak ada perintah CLI untuk mendaftarkan TOTP, jadi owner yang masuk lewat HTTPS, konfirmasi lewat jalur baru, dan pengembalian otomatis setelah 5 menit hanya diuji di tingkat crate.

## Isolasi

- QEMU berjalan sebagai user biasa dengan sandbox seccomp-nya (`-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`).
- Jaringan user-mode dengan `restrict=on`: VM tidak bisa menghubungi host maupun internet. Satu-satunya jalur adalah SSH yang diteruskan ke `127.0.0.1` pada port acak.
- Image dasar tidak pernah ditulis. Setiap run memakai disk overlay baru.
- Kunci SSH client **dan** host dibuat baru setiap run. Kunci host dipasang lewat cloud-init dan dipin di `known_hosts` run itu (`StrictHostKeyChecking=yes`), jadi SSH tidak pernah menerima kunci host yang tidak dikenal. Konfigurasi SSH milik user diabaikan (`-F /dev/null`).
- Seed cloud-init (`NoCloud`) diberikan sebagai disk FAT read-only berlabel `CIDATA` lewat driver `vvfat` QEMU, sehingga tidak butuh alat pembuat ISO.
- Semua program host dijalankan tanpa shell dan dengan environment kosong. Perintah di VM melewati shell login VM, jadi setiap argumennya di-quote sebagai satu kata (`guest::quote`).

## Mengganti image

Image dipin di [`src/image.rs`](src/image.rs): URL bertanggal dan SHA-512. Mengganti image berarti PR yang mengubah keduanya, setelah langkah verifikasi di bawah dijalankan. Pakai keyring sementara (`GNUPGHOME=$(mktemp -d)`) agar keyring pribadi tidak tersentuh.

| Distro | Sumber | Verifikasi | Kunci (sidik jari) |
|---|---|---|---|
| Debian | `cloud.debian.org/images/cloud/<codename>/<tanggal>/` | `SHA512SUMS` diambil lewat HTTPS. **Debian tidak menandatangani checksum cloud image**, jadi asal-usulnya hanya dijamin TLS `cloud.debian.org` | — |
| Ubuntu | `cloud-images.ubuntu.com/releases/<codename>/release-<tanggal>/` | `gpg --verify SHA256SUMS.gpg SHA256SUMS`, cocokkan SHA-256 image, lalu catat `sha512sum` image yang sudah terverifikasi itu | UEC Image Automatic Signing Key, `D2EB 4462 6FDD C30B 513D 5BB7 1A5D 6C4C 7DB8 7C81` |
| Alpine | `dl-cdn.alpinelinux.org/alpine/v<versi>/releases/cloud/`, varian `cloudinit` (BIOS, x86_64) | `gpg --verify <image>.asc <image>`, lalu cocokkan dengan `<image>.sha512` | kunci di [alpinelinux.org/cloud](https://alpinelinux.org/cloud/) (`/keys/tomalok.asc`), `F26A DFAD BAE7 02EF 7AF6 3745 9DA7 EF23 BFFC DF22` |

Sidik jari kunci harus sama dengan yang tertera di tabel ini dan di situs distro. Kalau berbeda, jangan ganti image dan laporkan ke owner.

Image yang dipin saat ini (2026-12-10): Debian 12 & 13 `20261209-2687`, Ubuntu 22.04 `release-20261109`, Ubuntu 24.04 `release-20261017`, Alpine `3.25.0`.
