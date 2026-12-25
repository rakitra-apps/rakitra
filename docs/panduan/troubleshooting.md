# Troubleshooting

## Langkah pertama

```sh
rakitra version
rakitra deployment list <app>
rakitra deployment show <id>
rakitra logs <app> -n 200
rakitra audit --help
```

Di server, log layanan:

```sh
journalctl -u rakitrad -u rakitra-proxy -u rakitra-helper -n 200   # systemd
rc-service rakitrad status                                         # OpenRC
```

## Instalasi

| Pesan | Sebab dan tindakan |
|---|---|
| `run this as root` | Jalankan sebagai root (`sudo sh`). |
| `unsupported distro` / `unsupported CPU` | Lihat [dukungan platform](../09-platform-support.md). |
| `this host does not run systemd` | Debian dan Ubuntu butuh systemd; container tanpa init tidak didukung. |
| `the signature of SHA256SUMS is not valid` atau `does not match SHA256SUMS` | Unduhan rusak atau diubah. Tidak ada yang dipasang. Coba lagi; kalau terulang, laporkan ke `security@rakitra.app`. |
| `no terminal to ask the token on` | Saat join dari skrip, isi `RAKITRA_JOIN_TOKEN`. |
| `the join failed` | Token sudah dipakai atau kedaluwarsa. Buat ulang worker, lalu ulangi perintah yang sama. |

Di Alpine, setelah instalasi pertama **boot ulang sekali** agar cgroup `unified` aktif.

Di Alpine, **app Node belum bisa dibuild atau dijalankan**: binary Node yang dipakai dibangun untuk glibc ([dukungan platform](../09-platform-support.md)). Pakai Debian atau Ubuntu untuk app Node; Go, binary, dan situs statis berjalan di Alpine.

## Terkunci dari SSH

Firewall dari `rakitra setup` dibatalkan otomatis bila tidak dikonfirmasi dalam 60 detik. Tunggu satu menit, lalu sambung lagi dan ulangi dengan `--ssh-port` yang benar.

## Login

| Gejala | Tindakan |
|---|---|
| `401` di server sebagai root tanpa login | Normal: jalankan `rakitra login`. |
| Terlalu banyak percobaan (429) | Tunggu selama `Retry-After`. |
| Lupa password | Sebagai root: `rakitra user reset-password <nama>`. |
| Kehilangan TOTP | Pakai kode pemulihan, atau sebagai root: `rakitra user reset-second-factor <nama>`. |

## Deploy gagal

1. `rakitra deployment show <id>` menampilkan langkah yang gagal.
2. Build kehabisan memori: server 512 MB sebaiknya punya swap (`rakitra setup` membuatnya).
3. Rilis tidak sehat: app harus mendengarkan di `$PORT`; bila ada `[healthcheck]`, path itu harus menjawab 2xx atau 3xx. Rilis lama tetap melayani.
4. Kembali ke rilis sebelumnya: `rakitra rollback <app>`.

## Sertifikat tidak terbit

- Pastikan DNS domain sudah mengarah ke server dan port 80 serta 443 terbuka.
- Wildcard hanya lewat DNS-01: perlu `rakitra dns add`.
- `rakitra domain renew --help` untuk meminta ulang.

## Melaporkan bug

Sertakan versi (`rakitra version`), distro, perintah, dan log. **Hapus token, password, dan key** sebelum mengirim. Kerentanan keamanan dilaporkan lewat [SECURITY.md](../../SECURITY.md), bukan issue publik.
