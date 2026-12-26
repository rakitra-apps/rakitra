# Laporan keamanan Fase 1

Tanggal: 2026-12-25. Mencakup kode di branch M10 sebelum rilis `v0.2.0`. Rincian tiap pengujian ada di [m10-temuan](m10-temuan.md).

## Batas laporan ini

- Belum ada audit pihak ketiga. Review dikerjakan Claude, yang juga menulis hampir semua kode, beserta subagent-nya.
- Pengujian dilakukan di satu komputer: proses lokal dan VM. Bukan server di internet, bukan jaringan antar-server asli, dan hanya x86_64.
- Pentest proxy dan API memakai build debug.
- Mutation testing dilewati atas perintah owner.
- Panel web belum dibuat, jadi tidak diuji.

## Yang diuji

| Area | Cara | Hasil |
|---|---|---|
| Dependensi | `cargo audit`, `cargo deny` | bersih |
| Review kode | `/security-review`, `/code-review`, review per modul | temuan penting diperbaiki |
| Isolasi app | VM Debian 12: izin file, socket, capability, seccomp, `/proc` | semua cek lolos |
| Proxy | `testssl.sh`, request smuggling, slowloris, Autobahn, HTTP/2 flood | tidak ada smuggling atau kerentanan TLS yang dikenal |
| API panel | brute force, TOTP, session fixation, CSRF, IDOR, injeksi, traversal | tanpa temuan |
| Multi-server | token join, mTLS, replay, worker jahat, partisi | dua cacat ditemukan dan diperbaiki |
| Kebocoran secret | log, journal, argumen proses, core dump, database | satu temuan 🟢 (core dump), diperbaiki |
| Memory safety | `unsafe` nol, AddressSanitizer, fuzzing 29 target × 1 jam | tanpa error memori |

## Temuan keamanan yang diperbaiki

| Temuan | Tingkat |
|---|---|
| Kanal lama worker tetap hidup: satu sertifikat worker bocor bisa menghabiskan 256 tempat kanal | 🟡 |
| Menghapus app di worker tidak menghentikan instance-nya, secret tetap di sana | 🟡 |
| Satu klien lambat bisa memegang semua tempat baca webhook dan join | 🟡 |
| Firewall hardening memblokir jawaban DHCPv6 | 🟡 |
| Upgrade worker tanpa `--role` bisa menjadikannya server utama dengan master key sendiri | 🟡 |
| `rakitra server add` dan galat `--json` meneruskan karakter kendali terminal dari daemon | 🟢 |
| Proses service bisa menaikkan sendiri batas core dump | 🟢 |

Cacat fungsi yang ditemukan selama pengujian (deploy ke worker selalu gagal, proxy tidak start di bawah unit dari installer, thread di bawah seccomp, dan lainnya) ada di [m10-temuan](m10-temuan.md).

## Jaminan memory safety

Kode Rakitra tidak memuat satu pun blok `unsafe`, dan `unsafe_code = "forbid"` menjaganya. Jaminan ini **tidak** mencakup dependensi (rustls, aws-lc-rs, SQLite, hyper, dan lainnya), yang memakai `unsafe` atau C. Untuk dependensi hanya ada AddressSanitizer dan fuzzing, sebatas jalur yang dilalui. Miri dan ThreadSanitizer tidak dijalankan.

## Risiko tersisa

| Risiko | Penjelasan | Yang bisa dilakukan pengguna |
|---|---|---|
| App bisa menyambung ke port loopback app lain | Landlock hanya membatasi `bind`; koneksi TCP keluar tidak dibatasi | Jangan menjalankan app yang saling tidak dipercaya di satu server; app harus mengautentikasi pemanggilnya |
| Worker yang dilepas tetap berjalan | `server remove` mencabut kepercayaan, bukan mematikan mesin | Hapus app dulu selagi worker tersambung, atau bersihkan server itu |
| Sertifikat worker lama berlaku sampai kedaluwarsa | pembaruan tidak mencabut ([ADR 0038](../adr/0038-worker-certificate-renewal.md)) | Bila kunci worker bocor, `server remove` lalu join ulang |
| Panel harus public selama join | mode private tidak menjawab apa pun | Kembalikan ke private sesudah join |
| Serangan HTTP/2 terburuk memakai RAM jauh di atas anggaran | terukur 195 MiB pada 1.000 koneksi yang tidak membaca jawaban | Server 512 MB masih punya sisa, tetapi app ikut terdesak |
| Batas per IP dibagi satu NAT | 256 koneksi per alamat | Perhitungkan bila semua pengunjung lewat satu load balancer |
| Empat alamat lambat atau lebih bisa membuat webhook dan join dijawab 503 | hanya selama mereka mengirim | Batasi di firewall |
| Proxy tanpa `RestrictSUIDSGID` | direktif itu membuat proxy tidak bisa start; ditutup lewat kepemilikan direktori, tidak diuji dengan exploit | Tidak ada |
| OpenRC tidak punya sandbox sekelas systemd | service berjalan dengan pembatasan lebih sedikit | Pilih distro systemd bila bisa |
| Batas DNS-01 | TXT sisa setelah timeout; kredensial RFC 2136 dan acme-dns tidak diperiksa saat ditambahkan | Periksa zona dan kredensial |

## Yang belum diuji

- aarch64.
- BIND/Knot dan akun penyedia DNS sungguhan untuk DNS-01.
- Nilai batas rlimit di Alpine.
- Beban panjang (soak) terhadap kebocoran sumber daya: menyusul di [10.7](../roadmap/fase-1.md).

Kerentanan dilaporkan sesuai [SECURITY.md](../../SECURITY.md).
