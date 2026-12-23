# 0024 · Hardening host lewat helper: firewall dengan konfirmasi

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-23 (rencana M6, langkah 6.3)
- **Memperbarui**: [ADR 0010](0010-native-runtime-systemd.md) (daftar request helper) dan [04-security](../04-security.md#profil-hardening-server)

## Konteks

Profil hardening ([04-security](../04-security.md#profil-hardening-server)) butuh perubahan di luar direktori Rakitra: firewall, `sshd`, sysctl, swap, dan update otomatis. Semuanya hanya bisa dilakukan root, jadi lewat `rakitra-helper`. Dua hal membuatnya berbeda dari request helper lain:

1. **Salah ubah firewall atau `sshd` memutus administrator dari server**, dan server tanpa konsol (VPS murah) tidak bisa dipulihkan dari jarak jauh.
2. Request ini mengubah seluruh host, bukan satu app. Daftar request helper adalah allowlist ([ADR 0002](0002-ipc-wire-format.md)), jadi setiap perubahan harus punya request sendiri dengan field bertipe, bukan perintah.

## Pilihan yang dipertimbangkan

1. **Muat aturan lalu berharap.** Sederhana, tetapi satu salah ketik port memutus akses.
2. **Konfirmasi dengan pengatur waktu di dalam helper.** Helper yang mati (OOM, restart) membawa serta pengatur waktunya, dan aturan yang salah tertinggal.
3. **Konfirmasi dengan timer systemd sementara.** Jalan kembali dijadwalkan sebelum aturan dimuat, dan timer hidup tanpa helper.

## Keputusan

Pilihan 3.

### Request

| Request | Isi |
|---|---|
| `apply_firewall { ssh_port }` | Memuat tabel `inet rakitra`. |
| `confirm_firewall` | Menyimpan aturan yang sedang diuji. |
| `harden { step }` | Satu langkah: `sysctl`, `swap`, `auto_updates`, atau `ssh`. |

`ssh_port` adalah tipe `SshPort`: 1–65535, bukan 80, bukan 443, dan bukan port app (20000–29999). Tidak ada string bebas, path, atau argumen yang berasal dari `rakitrad`; semua isi file dan baris perintah adalah teks tetap di helper. Protokol IPC naik ke 13.

### Firewall

Aturan (tabel `inet rakitra`, satu chain `input`): policy `drop`; loopback diterima; state `invalid` dibuang; `established,related` diterima; **TCP 20000–29999 dibuang** (port app hanya terjangkau lewat loopback oleh proxy, [ADR 0010](0010-native-runtime-systemd.md#amandemen-31)); ICMPv6 diterima (NDP); ping dibatasi 10 per detik; TCP 80, 443, dan port SSH diterima. Chain `forward` dan `output` tidak disentuh.

Berkas aturan diawali `add table` dan `delete table`, jadi memuatnya mengganti tabel, ada atau tidak.

Urutan `apply_firewall`:

1. Tolak (`firewall_pending`) bila timer jalan kembali masih aktif: satu perubahan pada satu waktu.
2. Tulis aturan ke `/etc/rakitra/firewall.nft.pending` (0600) dan periksa dengan `nft -c`.
3. **Jadwalkan jalan kembali** dengan `systemd-run --on-active=60s`: memuat `/etc/rakitra/firewall.nft` bila ada (aturan yang pernah dikonfirmasi), atau menghapus tabel bila belum pernah.
4. Muat aturan baru. Bila gagal, batalkan timer.

`confirm_firewall` hanya berhasil bila timer masih aktif (jendela 60 detik belum habis). Ia memindahkan berkas pending menjadi `firewall.nft`, mengaktifkan `rakitra-firewall.service` (memuatnya saat boot), lalu menghentikan timer. Setelah jendela habis, `confirm_firewall` ditolak (`nothing_pending`): aturan lama sudah kembali, dan aturan yang tidak lagi aktif tidak boleh disimpan.

Pemanggil (wizard `rakitra setup`, 6.4) memuat aturan, lalu meminta pengguna membuka sesi SSH **baru** dan mengonfirmasi dari sesi itu. Sesi yang sudah terbuka bertahan karena `ct state established` diterima, jadi ia tidak membuktikan apa pun; sesi baru yang membuktikan.

SSH tertutup dari publik (profil strict) menunggu WireGuard di M7. Sampai itu, port SSH selalu terbuka.

### Langkah hardening

- **sysctl**: `/etc/sysctl.d/90-rakitra.conf` (rp_filter, tanpa redirect dan source route, syncookies, `kptr_restrict`, `dmesg_restrict`, `protected_*`, `suid_dumpable`), dimuat dengan `sysctl -e -p`. `ip_forward` tidak disentuh (WireGuard di M7 mengaturnya sendiri).
- **swap**: berkas 1 GiB `/var/swap/rakitra.swap`, dibuat 0600 sejak awal, `fallocate`, `mkswap`, `swapon`, dan baris di `/etc/fstab`. Sekali saja: berkas yang sudah ada dianggap selesai. Gagal di tengah menghapus berkasnya agar tidak dianggap selesai.
- **auto_updates**: menulis `/etc/apt/apt.conf.d/52rakitra-auto-upgrades` dan menyalakan timer apt. Ditolak (`not_installed`) bila `unattended-upgrades` belum terpasang; paket itu dipasang pemanggil, bukan helper (helper tidak mengakses jaringan paket).
- **ssh**: `/etc/ssh/sshd_config.d/00-rakitra.conf` (`00` agar menjadi nilai pertama yang dibaca `sshd`): tanpa password, tanpa login password root, `MaxAuthTries 3`. **Ditolak (`no_ssh_key`) bila tidak ada login (root, atau user uid ≥ 1000 dengan shell) yang punya baris kunci di `authorized_keys` berkas biasa** (bukan symlink). File diperiksa dengan `sshd -t`; bila ditolak, isi lama dikembalikan. Lalu `systemctl reload ssh`, yang tidak memutus sesi yang terbuka.

## Konsekuensi

- Jaminan yang diberikan: aturan yang salah kembali sendiri dalam 60 detik tanpa helper hidup, dan password SSH tidak dimatikan bila tidak ada kunci sama sekali.
- **Batas jaminan:** pemeriksaan kunci hanya memastikan *ada* kunci, bukan bahwa pemegang kunci itu adalah administrator yang sedang mengetik. Administrator yang hanya punya password dan menambahkan kunci milik orang lain akan terkunci. Wizard menampilkan sidik jari kunci yang ditemukan sebelum menjalankan langkah ini.
- Unit helper memakai `ProtectHome=read-only` (sebelumnya `yes`) agar bisa membaca `authorized_keys`. Helper berjalan sebagai root dan tetap tidak menulis ke `/home`.
- Helper menulis di `/etc/ssh`, `/etc/sysctl.d`, `/etc/apt`, `/etc/fstab`, dan `/var/swap`. Semua path tetap dan tidak bisa diatur dari luar.
- Jalan kembali firewall memakai `systemd-run`, yang sudah dipakai build dan fetch; tidak ada dependensi baru.
- ufw dan firewalld tidak dikelola di sini; menonaktifkannya adalah bagian wizard (6.4).
- Distro yang tidak memakai `ssh.service` (mis. nama `sshd.service`) tidak didukung; installer hanya menerima Debian dan Ubuntu ([ADR 0008](0008-secret-encryption.md#amandemen-61-host-tanpa-systemd-creds)).
