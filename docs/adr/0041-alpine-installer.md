# 0041 · Installer Alpine: skrip OpenRC, master key berupa file, dan pengerasan host tanpa systemd

- **Status**: Diterima
- **Tanggal**: 2026-12-24
- **Pengusul**: pengelola proyek
- **Disetujui oleh**: owner, 2026-12-23 ("kerjakan M8 sampai selesai; lakukan yang kamu rekomendasikan"; master key ditunda ke 8.4 pada persetujuan rencana 8.2)

## Konteks

Setelah [ADR 0040](0040-openrc-service-manager.md), app bisa berjalan di OpenRC, tetapi Rakitra sendiri belum bisa dipasang di Alpine: `install.sh` menolak host tanpa systemd, tidak ada skrip untuk `rakitrad`, helper, dan proxy, `sysusers.d`/`tmpfiles.d` tidak ada di busybox, dan `rakitrad` hanya menerima master key dari `LoadCredential=` systemd ([ADR 0008](0008-secret-encryption.md)). `hardening.rs` juga memakai `systemd-run`, `systemctl`, dan `apt`.

## Keputusan

1. **Skrip OpenRC per layanan** di `packaging/openrc/` (`rakitra-helper`, `rakitra-proxy`, `rakitrad`, `rakitra-agent`, `rakitra-firewall`), dipasang ke `/etc/init.d` dengan placeholder yang sama seperti unit systemd. Semuanya `supervise-daemon` dengan `respawn_max=0`, `command_user=` dan `umask=0077` yang sama dengan unit. Direktori di `/run/rakitra` dibuat `checkpath` di `start_pre` helper (satu tempat, karena tiap daemon butuh direktori daemon lain). Proxy mengikat port 80/443 lewat file capability `cap_net_bind_service` (`setcap`, dipasang ulang tiap install), karena `supervise-daemon` tidak bisa memberi ambient capability.
2. **User dan direktori** dibuat `install-files.sh` dengan `addgroup`/`adduser` busybox dan `mkdir`/`chmod`/`chown`, dengan user, group, dan mode yang sama dengan `sysusers.d` dan `tmpfiles.d`. Paket yang dipasang `apk add`: `git`, `nftables`, `libcap-utils`, `su-exec`, `shadow` (untuk `useradd` yang dipakai helper).
3. **Master key di OpenRC adalah file milik `rakitrad`**: `/etc/rakitra/keys/master-1.key`, mode `0400`, direktori `0700`, keduanya milik `rakitrad`; `rakitrad` dijalankan dengan `--key-dir /etc/rakitra/keys`, jadi aturan `keys.rs` (milik root atau `rakitrad`, tertutup untuk lainnya, 32 byte) tetap berlaku. **Jaminan yang lebih lemah dari systemd**: tidak ada penyegelan ke TPM atau kunci host, dan `rakitrad` yang dibobol bisa membaca file itu. Instalasi mencetak peringatan agar kunci dicadangkan di luar server. `MemorySwapMax=0` tidak ada padanannya; Alpine tidak memakai swap kecuali owner menyalakan langkah swap.
4. **cgroup v2**: `install-files.sh` menyetel `rc_cgroup_mode="unified"` di `/etc/rc.conf` (OpenRC memasang hybrid secara default). Perubahannya baru berlaku setelah boot ulang; bila `/sys/fs/cgroup` belum cgroup2, installer mencetak instruksi boot ulang. Sebelum itu `rakitra-run` menolak mulai (fail-closed, [ADR 0039](0039-rakitra-run.md)). Installer juga mendaftarkan layanan `cgroups` di runlevel `sysinit`, karena image cloud Alpine tidak melakukannya, dan memeriksa hasilnya lewat `/proc/mounts` (`stat` busybox tidak mengenali cgroup2). Layanan dinyalakan dengan `stop` lalu `start` berurutan: `restart` helper menyalakan ulang layanan turunannya di latar belakang sehingga perintah berikutnya bertabrakan.
5. **Pengerasan host di OpenRC** (`hardening.rs`, dipilih lewat `Init`):
   - *Jalan kembali firewall*: tanpa `systemd-run`, helper menulis skrip tetap (`/run/rakitra/firewall-revert.sh`, `0700`: `sleep 60` lalu `exec nft ...`) dan memulainya di latar belakang dengan `start-stop-daemon --background --make-pidfile`. Proses itu hidup lebih lama dari helper, sama seperti timer transient. "Masih terjadwal" = `start-stop-daemon --status`; konfirmasi = `--stop`.
   - Firewall saat boot: skrip `rakitra-firewall`, ditambahkan dengan `rc-update add` saat dikonfirmasi.
   - `sshd`: `rc-service sshd reload`. Berkas konfigurasi tetap `sshd_config.d/00-rakitra.conf`.
   - `sysctl`, `mkswap`, `swapon` memakai path Alpine (`/sbin/...`).
   - *Update keamanan otomatis*: Alpine tidak punya `unattended-upgrades` dan `apk` tidak punya mode "hanya keamanan". Langkahnya menulis `/etc/periodic/daily/rakitra-security-updates` (`apk upgrade`) dan memastikan `crond` berjalan. Artinya semua paket dinaikkan dalam cabang rilis Alpine yang sama, bukan hanya yang bertalian keamanan; tidak ada boot ulang otomatis.
6. **`install.sh`** menerima `alpine 3.25` (`3.25.x`) dan memilih init dari distro, lalu memeriksa bahwa init itu yang berjalan. `install-files.sh` mendapat `--init systemd|openrc` (tanpa `--init`: dideteksi dari host; dengan `--root`: systemd). `join` memakai `su-exec` dan `rc-service` di Alpine.

## Konsekuensi

- Sandbox unit systemd untuk `rakitrad`, helper, dan proxy (`ProtectSystem`, `SystemCallFilter`, `MemoryDenyWriteExecute`, dan sebagainya) tidak ada di Alpine. Jaminan yang tersisa: user terpisah, mode direktori, `command_user`, dan sandbox `rakitra-run` untuk app. Daftarnya ada di [09-platform-support](../09-platform-support.md#fitur-yang-tidak-setara-di-openrc).
- Alpine 3.20 tidak lagi disebut didukung installer: yang diuji di `tools/vm` adalah 3.25.
- Belum terbukti di Alpine nyata (dikerjakan di 8.5): teks `rc-service status`, `capabilities`/`setcap` pada proxy, `umask=` di `supervise-daemon`, `Include sshd_config.d` di sshd Alpine, dan `rc-update add` pada skrip yang sudah ada.
