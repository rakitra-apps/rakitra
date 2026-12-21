# 0010 · Runtime native di systemd: operasi helper, unit, dan tata letak file

- **Status**: Diterima
- **Tanggal**: 2026-12-12
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-12 (`systemctl` tanpa `zbus`, env file disalin helper, file app di luar data dir, status lewat `rakitrad`)
- **Memperbarui**: [02-runtime](../02-runtime.md) (struktur rilis), [09-platform-support](../09-platform-support.md) (letak `ServiceManager`)

## Konteks

M3 menjalankan app sebagai service systemd di bawah user Linux `rk-<app>` ([02-runtime](../02-runtime.md#native-systemd-atau-openrc)). Langkah 3.1 dan 3.2 butuh ADR sebelum kode ditulis: operasi apa saja yang ditambahkan ke allowlist `rakitra-helper`, dan bagaimana systemd dikendalikan (D-Bus lewat `zbus` atau `systemctl`).

Batasan yang berlaku:

- **Batas privilege.** `rakitrad` dianggap bisa dibobol ([04-security](../04-security.md)). `rakitrad` yang dibobol memang menguasai semua app, karena ia yang men-deploy kodenya. Namun ia tidak boleh mendapat lebih dari itu: tidak boleh menjadi root, membaca file milik root, atau menjalankan sesuatu sebagai user lain selain `rk-<app>` dengan sandbox penuh.
- **Anggaran.** Helper ≤ 3 MB RAM dan ≤ 2 MB binary. Sisa anggaran binary `rakitrad` sekitar 170 KiB dari 5 MiB.
- **Batas frame helper** 64 KiB ([ADR 0002](0002-ipc-wire-format.md)). Env var sebuah app bisa jauh lebih besar: 256 var × 64 KiB = 16 MiB.
- **Data dir `rakitrad`** (`/var/lib/rakitra`) bermode `0700` ([08-data](../08-data.md)). User `rk-<app>` tidak bisa masuk ke sana, padahal 02-runtime menaruh rilis app di `/var/lib/rakitra/apps/<app>/`.
- **Dua dokumen berbeda soal letak `ServiceManager`.** Roadmap 3.2 menaruhnya di crate baru `rakitra-runtime`, sedangkan 09-platform-support menaruhnya di `rakitra-helper`.
- **Root tidak boleh bekerja di path yang bisa diubah `rakitrad`.** Kalau helper atau systemd (yang juga root) membaca, menulis, atau mengubah pemilik sesuatu di direktori milik `rakitrad`, `rakitrad` bisa memasang symlink ke `/etc/shadow` atau file root lain.

## Pilihan yang dipertimbangkan

### A. Siapa yang menyusun isi unit systemd

1. **`rakitrad` menyusun teks unit, helper hanya menulisnya.**
   - Kelebihan: helper tetap kecil.
   - Kekurangan: `rakitrad` yang dibobol cukup menulis `User=root` atau `ExecStartPre=+/bin/sh` untuk menjadi root. Helper harus mem-parse ulang teks unit untuk mencegahnya, dan parser seperti itu sulit dibuat benar.
2. **Helper menyusun unit dari spec bertipe.** `rakitrad` hanya mengirim nilai yang memang boleh berbeda antar app: nama app, port, program dan argumennya, serta batas resource. Semua direktif lain, termasuk `User=`, hardening, dan path, ditulis tetap oleh helper.
   - Kelebihan: tidak ada direktif yang bisa disisipkan dari luar, dan tidak ada parser unit.
   - Kekurangan: kode render unit berjalan sebagai root, jadi harus dites ketat dan di-fuzz.

### B. Cara mengendalikan systemd

1. **Helper menjalankan `/usr/bin/systemctl`** dengan path absolut, argumen tetap, environment kosong, dan batas waktu. Tidak ada shell.
   - Kelebihan: tanpa dependensi baru, binary helper tetap kecil, dan perilakunya sama dengan yang dilihat admin di terminal.
   - Kekurangan: satu proses baru per operasi (beberapa milidetik, dan operasinya jarang). Status harus di-parse dari output teks `systemctl show`, yang formatnya stabil (`key=value`).
2. **`zbus` di helper** (D-Bus bertipe).
   - Kelebihan: panggilan bertipe, dan bisa berlangganan perubahan status unit.
   - Kekurangan: dependensi besar di proses root. Anggaran helper 2 MB binary dan 3 MB RAM hampir pasti terlampaui, dan permukaan serangan di root bertambah.
3. **`zbus` di `rakitrad` dengan aturan polkit** yang mengizinkan user `rakitrad` mengendalikan unit `rakitra-*`.
   - Kelebihan: helper tidak terlibat sama sekali.
   - Kekurangan: sisa anggaran binary `rakitrad` sekitar 170 KiB tidak cukup untuk `zbus`. Aturan polkit berupa JavaScript yang tidak ada di server minimal. Selain itu, unit tetap harus ditulis root.

### C. Env file berisi secret

1. **Helper menerima isi env file dalam pesan IPC.** Tidak muat, karena isinya bisa 16 MiB sedangkan frame paling besar 64 KiB.
2. **`rakitrad` menulis env file di data dir-nya, lalu systemd membacanya lewat `EnvironmentFile=`.** Tidak aman, karena systemd membaca file itu sebagai root. `rakitrad` bisa mengganti file itu dengan symlink ke file root, sehingga isinya masuk ke environment app yang ia kuasai.
3. **`rakitrad` menyiapkan file staging, lalu helper menyalinnya ke direktori milik root.**
   - Helper membuka file staging tanpa mengikuti symlink dan tanpa memblokir. Setelah dibuka, helper memeriksa file itu lewat `fstat`: harus file biasa, milik uid `rakitrad`, satu link, dan tidak melewati batas ukuran.
   - Dengan begitu, `rakitrad` hanya bisa menyuruh helper membaca file yang memang sudah bisa ia baca sendiri.
   - Salinannya ditulis sebagai `root:root 0600` di direktori root `0700`, sehingga systemd hanya membaca dari path milik root.
   - Helper menyalin per blok kecil dan tidak menampung seluruh file di memori.

### D. Letak file app

1. **Tetap di `/var/lib/rakitra/apps/<app>/`**, dengan mode data dir dilonggarkan menjadi `0711`.
   - Kelebihan: struktur di 02-runtime tidak berubah.
   - Kekurangan: data dir yang berisi database dan file key tidak lagi tertutup penuh. Keamanannya tinggal bergantung pada mode setiap file di dalamnya.
2. **Data dir `rakitrad` tetap `0700`, dan file app dipindah ke luar:**
   - rilis di `/srv/rakitra/apps/<app>/releases/<id>` dan symlink `current`, milik `rakitrad` dengan mode `0755`. Root tidak pernah bekerja di pohon ini;
   - data persisten di `/var/lib/rakitra-apps/<app>`, dibuat systemd lewat `StateDirectory=rakitra-apps/<app>` dan dimiliki `rk-<app>` dengan mode `0700`. Induknya milik root;
   - env file di `/etc/rakitra/env/<app>.env`, `root:root 0600`, di dalam direktori root `0700`.

## Keputusan

Pilihan **A2, B1, C3, dan D2**. Rinciannya sebagai berikut.

### Allowlist helper baru

Semua field berupa tipe tervalidasi dari `rakitra-core`: `AppName` dan `AppPort`, ditambah newtype baru untuk path program dan argumen. Path dan nama user dibentuk helper dari nilai bertipe itu, tidak pernah diterima utuh dari `rakitrad`.

| Request | Yang dilakukan helper |
|---|---|
| `create_app_user { app }` | `useradd --system --no-create-home --shell /usr/sbin/nologin --user-group --comment "rakitra app <app>" rk-<app>`. Idempoten: user yang sudah ada dengan komentar itu dianggap berhasil, sedangkan user yang ada tanpa komentar itu ditolak. |
| `delete_app_user { app }` | `userdel rk-<app>`, hanya bila komentarnya cocok. Gagal bila masih ada proses milik user itu. |
| `write_unit { spec }` | Menyusun unit dari spec, menulisnya secara atomik (file sementara lalu `rename`, `root:root 0644`), lalu `systemctl daemon-reload`. |
| `remove_unit { app, port }` | Menghentikan dan menonaktifkan unit, menghapus filenya, lalu `daemon-reload`. |
| `service { app, port, action }` | `systemctl start`, `stop`, atau `restart`, dengan `--no-ask-password` dan batas waktu. |
| `install_env_file { app, staging }` | Menyalin file staging (C3) ke `/etc/rakitra/env/<app>.env`. Batas ukuran 2 MiB, sesuai batas kernel untuk environment sebuah proses. |
| `remove_app_data { app }` | Menghapus `/var/lib/rakitra-apps/<app>` dan `/etc/rakitra/env/<app>.env` tanpa mengikuti symlink. Ditolak bila masih ada unit untuk app itu. |

- **Nama unit**: `rakitra-<app>--<port>.service`. Nama app tidak boleh memuat `--`, jadi nama unit selalu bisa dipecah kembali menjadi app dan port. Satu unit per instance memungkinkan dua rilis berjalan bersamaan di port berbeda, yang dibutuhkan zero-downtime deploy (5.6).
- **Status service tidak lewat helper.** Membaca status tidak butuh hak root, jadi `rakitrad` menjalankan sendiri `systemctl show --property=… <unit>`. Allowlist helper hanya berisi operasi yang memang butuh root. Ini menyimpang dari roadmap 3.1, yang menaruh status di helper.
- **Program eksternal** dijalankan dengan path absolut tetap (`/usr/sbin/useradd`, `/usr/sbin/userdel`, `/usr/bin/systemctl`), `env_clear`, stdin kosong, output dibatasi ukurannya, dan batas waktu. Kode keluar selain 0 menjadi error bertipe, tanpa mengutip output ke log.
- **Protokol.** `PROTOCOL_VERSION` naik dari 1 ke 2, karena sudah ada rilis v0.1.0 ([ADR 0002](0002-ipc-wire-format.md#keputusan)).
- **Fuzzing.** Setiap request baru mendapat fuzz target untuk parsing pesan, ditambah satu target untuk render unit.

### Unit yang disusun helper

Unit berisi direktif tetap dari 02-runtime, ditambah nilai dari spec:

- `User=rk-<app>` dan `Group=rk-<app>`;
- `ExecStart=<program> <argumen…>`, dengan setiap argumen di-escape untuk aturan quoting systemd, `%` menjadi `%%`, dan `$` menjadi `$$`. Karakter kontrol dan NUL ditolak saat parsing;
- `WorkingDirectory=/srv/rakitra/apps/<app>/releases/<id>`;
- `Environment=PORT=<port>` dan `EnvironmentFile=/etc/rakitra/env/<app>.env`;
- `StateDirectory=rakitra-apps/<app>`;
- `SocketBindAllow=tcp:<port>` dan `SocketBindDeny=any`;
- `MemoryMax`, `CPUQuota`, dan `TasksMax` dari batas resource app;
- `LogExtraFields=RAKITRA_APP=<app>` (sejak 3.7b), supaya helper bisa membaca log instance tanpa entri build;
- hardening lengkap dari [02-runtime](../02-runtime.md#native-systemd-atau-openrc).

Program harus berupa path absolut yang sudah dinormalisasi, berada di bawah direktori rilis app itu atau `/srv/rakitra/toolchains/`. Program itu berjalan sebagai `rk-<app>` dengan sandbox penuh, jadi pembatasan ini hanyalah lapisan tambahan.

### Pembagian kode

- **`rakitra-helper`**: `ServiceManager` (systemd sekarang, OpenRC di M9), render unit, operasi user, dan penyalinan env file, sesuai 09-platform-support.
- **`rakitra-runtime`** (3.2): trait `RuntimeDriver` di sisi `rakitrad` ([02-runtime](../02-runtime.md)) dan implementasi native-nya. Implementasi itu memanggil helper untuk operasi yang butuh root dan `systemctl show` untuk status.
- **3.2 tidak butuh dependensi baru** (`zbus` tidak dipakai), sehingga tanda 📦 di langkah itu hilang. `zbus` dihapus dari daftar crate utama di 01-architecture.

## Konsekuensi

- **Lebih mudah**:
  - `rakitrad` yang dibobol tidak bisa menjadi root lewat unit atau env file. Paling jauh, ia menjalankan kode sebagai `rk-<app>` dalam sandbox, sesuatu yang memang sudah bisa ia lakukan.
  - Helper dan `rakitrad` tidak bertambah dependensi.
- **Lebih sulit**:
  - Render unit dan escaping `ExecStart` adalah kode root yang harus benar. Kode ini dites per karakter, dengan property test, fuzz, dan pemeriksaan `systemd-analyze verify` di VM test sistem.
  - Operasi yang menjalankan `useradd` dan `systemctl` hanya bisa dites sungguhan di VM ([ADR 0006](0006-system-test-vm.md)). Di unit test, program eksternal diganti runner palsu yang merekam argumen.
  - `rakitrad` perlu batas total env var per app, agar env file selalu muat dalam batas 2 MiB. Ini masuk langkah 3.7, termasuk perubahan di `rakitra-db` dan API. Batasnya 1 MiB per app, dihitung seperti environment proses ([ADR 0015](0015-env-file-and-app-logs.md#env-file)).
  - Installer (M6) harus membuat `/srv/rakitra/apps` dan `/srv/rakitra/toolchains` milik `rakitrad`, serta `/etc/rakitra/env` milik root `0700`.
- **Dokumen yang diperbarui** (setelah ADR diterima, di branch yang sama dengan kode 3.1):
  - 02-runtime (struktur rilis);
  - 09-platform-support (`ServiceManager` di helper);
  - 01-architecture (`zbus` dihapus, path baru);
  - roadmap 3.1 (status lewat `rakitrad`) dan 3.2 (tanpa 📦, `RuntimeDriver`);
  - 04-security (env file milik root, bukan milik user app).
- **Test dan CI**:
  - Fuzz target baru untuk setiap request helper dan untuk render unit.
  - Test anggaran helper diperluas dengan request baru.
  - Test sistem di VM untuk user, unit, dan service.

## Amandemen 3.1

Perjelasan saat implementasi, tanpa mengubah keputusan:

- `install_env_file` hanya membawa `{ app }`. Direktori staging tidak dikirim `rakitrad`, tetapi diberikan ke helper lewat `--env-staging-dir` oleh unit service yang ditulis installer (default `/var/lib/rakitra/env-staging`). Dengan begitu, sesuai aturan di atas, tidak ada path yang diterima utuh dari `rakitrad`. Pemeriksaan kepemilikan file tetap berlaku.
- Flag `O_NOFOLLOW` dan `O_NONBLOCK` diambil dari crate `libc`, yang ditambahkan sebagai dependensi langsung helper. Persetujuan owner: 2026-12-12. Crate ini sudah ada di dependency tree lewat `tokio`, dan hanya konstantanya yang dipakai.
- Start mengaktifkan unit (`systemctl enable --now`) agar app hidup lagi setelah reboot. Stop menonaktifkannya (`disable --now`), sedangkan restart hanya `restart`. Unit memuat `[Install] WantedBy=multi-user.target`, `TasksMax=512`, `TimeoutStopSec=30`, dan `UMask=0077`.
- `remove_unit` untuk unit yang tidak ada dianggap selesai tanpa memanggil `systemctl`. Unit yang gagal dihentikan tidak dihapus.
- Program milik helper dijalankan dengan batas waktu 60 detik. `userdel` yang keluar dengan kode 8 (user masih punya proses) dijawab `in_use`.
- `remove_unit` untuk unit yang filenya sudah tidak ada tetap menjalankan `disable --now` dan `daemon-reload`, karena percobaan sebelumnya mungkin sudah menghapus file lalu gagal me-reload. Kegagalan `disable` di jalur ini hanya dicatat di log, karena berarti systemd sudah tidak mengenal unit itu.
- Helper baru menjawab setelah request selesai dikerjakan. Request terpanjang menjalankan dua program berturut-turut, jadi `rakitrad` menunggu jawaban sampai 150 detik (`HELPER_ANSWER_TIMEOUT`, dibaca dengan `helper_answer_limits()`). Saat berhenti, helper juga menunggu request yang sedang berjalan selama 150 detik, sehingga unit service helper yang ditulis installer (M6) harus memakai `TimeoutStopSec=` lebih dari itu.
- File sementara untuk unit dan env file diberi nomor unik per penulisan, sehingga dua penulisan bersamaan masing-masing mengganti file secara utuh. Yang terakhir menang, dan tidak ada file yang terpotong. `useradd` yang keluar dengan kode 9 (nama sudah dipakai) dicek ulang di `/etc/passwd`: user bertanda Rakitra berarti selesai, dan user tanpa tanda itu berarti `not_rakitra`. Kegagalan `useradd` lain, termasuk yang dihentikan karena batas waktu, tetap gagal. File sementara yang tertinggal (setelah crash, atau karena gagal dihapus) dihapus saat helper start, dan sisa env file sebuah app ikut dihapus bersama datanya.
- `/etc/passwd` dibaca sebagai byte, karena komentar user lain belum tentu UTF-8.
- `EnvironmentFile=` wajib ada: `rakitrad` selalu memasang env file sebelum start, termasuk file kosong untuk app tanpa env var. Dengan begitu, app tidak pernah berjalan tanpa secret-nya karena salah urutan.
- Variabel dari env file menimpa `Environment=PORT=`. `rakitrad` tidak pernah menulis `PORT` ke env file, karena `EnvVarName` menolaknya, dan port-nya sendiri tetap dikunci `SocketBindAllow=`.
- `SocketBindAllow=` hanya membatasi port, bukan alamat. App yang listen di `0.0.0.0:<port>` belum tertahan oleh unit, sementara direktif yang membatasi alamat (`IPAddressAllow=`) juga memblokir koneksi keluar app. Menahan port 20000–29999 dari interface selain loopback menjadi tugas firewall di langkah 6.3, untuk semua profil keamanan.


## Amandemen 3.4b

Allowlist helper bertambah satu request, `run_build`, yang menjalankan langkah build sebagai `rk-<app>` lewat `systemd-run` ([ADR 0012](0012-builds-and-toolchains.md#amandemen-34b)). Programnya `/usr/bin/systemd-run`, dengan batas waktu sisa build ditambah 60 detik, bukan 60 detik seperti program helper lain. Unit instance yang programnya dari toolchain mendapat `Environment=PATH=` dengan `bin` toolchain itu di depan. Langkah 3.5b menambah `fetch_git`, yang meng-clone repo Git sebagai `rk-<app>` dengan unit yang sama dan batas 10 menit ditambah 60 detik ([ADR 0011](0011-deployments-and-releases.md#amandemen-35b)).

## Amandemen 3.7b

Allowlist helper bertambah satu request, `read_logs { app, after, max }`, yang membaca log app dengan `/usr/bin/journalctl` dan hanya mengembalikan entri unit instance app itu ([ADR 0015](0015-env-file-and-app-logs.md#request-helper-read_logs)). `rakitrad` tetap bukan anggota grup `systemd-journal`. Unit instance kini membawa `LogExtraFields=RAKITRA_APP=<app>`, sehingga helper mencocokkan `_UID` dan `RAKITRA_APP` dan entri build milik user yang sama tidak ikut terbaca. Request ini menaikkan protokol IPC ke versi 4, dan mendapat fuzz target `helper_logs` untuk pembaca output `journalctl`.

## Amandemen 5.5d: `publish_site` dan `remove_site`

Allowlist helper bertambah dua request untuk static site: `publish_site { app, deployment, release, dir }` dan `remove_site { release }`. Rinciannya, termasuk penyalinan tahan symlink dan batasnya, ada di [ADR 0020](0020-static-sites.md#request-helper). Dua kode kegagalan baru: `site_invalid` dan `site_too_large`.

## Amandemen isolasi direktori app

Disetujui owner (2026-12-13). Ini mengubah D2: direktori app tidak lagi terbuka untuk user app lain.

- **`/srv/rakitra/apps/<app>`** kini milik `rakitrad` dengan grup `rk-<app>` dan mode `0750`, bukan `0755`. `rakitrad` tetap pemiliknya dan menulis sumber serta rilis di sana. `rk-<app>` membaca lewat grupnya, sedangkan user app lain tidak bisa masuk. Isi di bawahnya (`releases/`, `sources/`) tetap `0755`/`0644`, karena penutupnya cukup di direktori teratas.
- **Helper yang membuat direktori itu**, saat `create_app_user`, setelah user ada. `rakitrad` tidak bisa memberi direktori ke grup `rk-<app>` karena ia bukan anggota grup itu. `rakitrad` tidak lagi membuat direktori app. Ia hanya membuat `releases/` di dalamnya, dan salinan build ditolak bila direktori app belum ada. Request IPC tidak berubah.
- **Pemeriksaan helper**:
  - direktori dibuka dengan `O_DIRECTORY | O_NOFOLLOW`, lalu pemilik dan mode diubah lewat handle itu (`fchown`, `fchmod`), sehingga symlink atau direktori yang ditukar setelah diperiksa tidak pernah ikut diubah;
  - direktori app hanya diambil bila milik `rakitrad`, atau milik root dan masih kosong (sisa panggilan lain yang berjalan bersamaan, atau helper yang berhenti sebelum menyerahkannya). Direktori milik user lain ditolak `not_rakitra`.
- **Tanpa setgid**: kernel menghapus bit `S_ISGID` saat `chmod` dilakukan oleh bukan anggota grup, dan `rakitrad` mengubah mode direktori di bawahnya. Isolasi cukup dari direktori teratas.
- **User app** dengan uid atau gid 0 di `/etc/passwd` tidak dianggap buatan Rakitra, walaupun komentarnya cocok. `useradd` yang berhasil tetapi tidak meninggalkan user di `/etc/passwd` dianggap gagal (`command_failed`).
- Untuk app yang sudah ada, direktorinya ditutup pada `create_app_user` berikutnya, yaitu deploy atau start berikutnya.

