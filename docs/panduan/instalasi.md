# Instalasi

Panduan ini memasang Rakitra di satu server, lalu menghubungkan laptop Anda ke server itu. Setelah selesai, lanjutkan ke [deploy pertama](deploy-pertama.md).

> Perintah `get.rakitra.app` dan rilis `v0.2.0` baru berlaku setelah rilis itu terbit. Panel web belum ada: semua langkah di sini memakai CLI `rakitra`.

## Syarat server

- Debian 12 atau 13, Ubuntu 22.04 atau 24.04 (systemd), atau Alpine 3.25 (OpenRC).
- CPU x86_64 atau aarch64.
- Minimal 1 vCPU, 512 MB RAM, dan 5 GB disk kosong di luar kebutuhan app Anda ([dukungan platform](../09-platform-support.md)).
- Akses root, dan sebaiknya login SSH dengan kunci.
- Akses ke repositori paket distro. Installer memasang `git` dan `nftables`, serta `libatomic1` di Debian dan Ubuntu (dibutuhkan Node), bila belum ada.

## 1. Pasang

Di server, sebagai root:

```sh
curl -fsSL https://get.rakitra.app | sh
```

Installer mengunduh arsip rilis, **memverifikasi tanda tangan cosign dan checksum**, baru menjalankan isinya. Kalau verifikasi gagal, tidak ada yang dipasang.

Opsi:

```sh
curl -fsSL https://get.rakitra.app | sh -s -- --version 0.2.0 --no-start
```

**Cadangkan master key.** Di akhir instalasi ditampilkan lokasi master key. Tanpa key itu, semua secret tidak bisa dibuka di server baru. Salin ke luar server, lalu hapus salinan sementaranya bila installer memintanya.

## 2. Amankan server dan buat owner pertama

```sh
rakitra setup --admin nama-anda
```

`setup` memasang firewall, pengerasan kernel, swap (server kecil), update keamanan otomatis, mematikan login SSH dengan password (hanya bila sudah ada kunci yang diizinkan), dan membuat owner pertama.

Firewall **dibatalkan otomatis setelah 60 detik** kalau Anda tidak mengonfirmasi dari sesi SSH baru. Jangan tutup sesi yang lama sebelum konfirmasi.

Profil:

| Profil | Panel |
|---|---|
| `strict` (default) | hanya bisa dicapai lewat SSH |
| `standard` | publik, wajib faktor kedua (TOTP) |
| `custom` | pilih langkah dengan `--steps` |

Port SSH selain 22: tambahkan `--ssh-port`. `setup` aman diulang.

## 3. Hubungkan dari laptop

Pasang CLI `rakitra` di laptop, lalu:

```sh
rakitra login ssh://user@server-anda
rakitra version
```

Di server sendiri, masukkan user Linux Anda ke grup `rakitra` supaya tidak perlu `sudo`:

```sh
sudo usermod -aG rakitra "$USER"   # berlaku setelah login ulang
rakitra login
```

Lupa password atau kehilangan faktor kedua? Sebagai root di server: `rakitra user reset-password <nama>` atau `rakitra user reset-second-factor <nama>`.

## Menambah server worker (opsional)

Di server utama, sesudah panel punya domain:

```sh
rakitra server add worker-a     # mencetak token, hanya sekali
```

Join dikirim ke domain panel, jadi panel harus **public** selama join. Di mode private, domain panel tidak menjawab sama sekali. Pindahkan dengan `rakitra panel mode public` lalu `rakitra panel confirm` (lihat mode panel di [keamanan](../04-security.md#mode-panel-public--private)). Sesudah semua worker join, panel boleh dikembalikan ke private: kanal worker tetap jalan.

Di server baru, sebagai root:

```sh
curl -fsSL https://get.rakitra.app | sh -s -- join https://panel.example.com --name worker-a
```

Installer meminta token tanpa menampilkannya. Token hanya berlaku sekali.

### Melepas server worker

Hapus dulu domain dan app di worker itu selagi worker masih tersambung, tunggu instance-nya berhenti (paling lama sekitar satu menit), baru jalankan `rakitra server remove <nama>`. Perintah itu mencabut sertifikat worker dan membuang pekerjaan bersih-bersih yang masih tertunda. Kalau worker sedang tidak tersambung, apa yang masih berjalan di sana **terus berjalan dan melayani** sampai server itu dibersihkan atau dipasang ulang.
