# Rakitra di VM 1 vCPU / 512 MiB (10.7)

Diukur 2026-12-26 di [lab](lab.md) dengan [tools/bench/vm.sh](../../tools/bench/vm.sh): Debian 12, `rakitrad`, `rakitra-proxy`, `rakitra-helper`, satu situs statis (`site.lab`, sekitar 5 KiB) dan satu aplikasi uji (`app.lab`). Governor `performance`, alat beban `oha` di core host 8 sampai 13, trafik HTTP (tanpa TLS).

## Batasan

- Satu mesin menjalankan VM dan alat beban, jadi angka absolut tidak setara VPS.
- HTTPS tidak diukur di sini. Pengukuran TLS ada di [proxy-lokal](proxy-lokal.md).
- Aplikasi uji hanya satu thread. Angka `app.lab` di bawah beban berat (504, p99 detikan) mencerminkan batas aplikasi uji itu juga, bukan hanya proxy.
- Proxy membatasi 256 koneksi per alamat dan 1.024 total. Beban dari satu alamat dengan 1.000 koneksi atau lebih sebagian besar ditolak dengan sengaja.
- Pada 10.000 koneksi dari 40 alamat, hanya 13 sampai 29 dari 40 sumber beban yang menghasilkan ringkasan. Persentase sukses di baris itu hanya dari sumber yang melapor, jadi lebih bagus dari kenyataan.
- Perbandingan dengan pesaing ada di [perbandingan](perbandingan.md).

## Beban

Tiga putaran untuk tiap baris, kecuali ekstrem dari satu alamat (satu putaran). Setiap putaran 30 detik.

| Profil | Target | rps | Sukses | p99 |
|---|---|---|---|---|
| Minimal: 100 rps, 10 koneksi | statis | 100 | 100 % | 0,46–0,50 ms |
| Minimal | aplikasi | 100 | 100 % | 0,51–0,53 ms |
| Menengah: 200 koneksi | statis | 23.952–24.281 | 100 % | 13,3–13,4 ms |
| Menengah | aplikasi | 8.533–11.432 | di atas 99,9 % (91 jawaban 502/504) | 16,2–17,1 ms |
| Ekstrem, 1 alamat, 1.000 koneksi | statis | 29.061 | 65 % | 21 ms |
| Ekstrem, 1 alamat, 1.000 koneksi | aplikasi | 28.036 | 24 % | 1,0 s |
| Ekstrem, 1 alamat, 10.000 koneksi | statis | 55.322 | 12 % | 0,44 s |
| Ekstrem, 1 alamat, 10.000 koneksi | aplikasi | 21.707 | 26 % | 1,0 s |
| Ekstrem, 40 alamat, 1.000 koneksi | statis | 19.497–21.663 | 100 % | 59–65 ms |
| Ekstrem, 40 alamat, 1.000 koneksi | aplikasi | 5.184–7.168 | 98,5–99,1 % | 5,0 s |
| Ekstrem, 40 alamat, 10.000 koneksi | statis | 20.765–24.403 | 93–94 % | 67–72 ms |
| Ekstrem, 40 alamat, 10.000 koneksi | aplikasi | 6.979–7.227 | 79–80 % | 8,9–10 s |

Pada dua baris ekstrem 1 alamat, rps mencakup koneksi yang ditolak.

Lainnya:

- Body request 1 GiB ke aplikasi: jawaban 200 dalam 0,37 detik (jaringan virtual, bukan jaringan nyata).
- 2.000 koneksi dengan header setengah jadi: request biasa pada detik ke-15 dijawab 200, dan tidak ada koneksi lambat yang masih terbuka setelah 60 detik.
- Setelah semua beban ekstrem, kedua situs langsung menjawab dan 100 rps kembali 100 % sukses.
- Tidak ada OOM kill dan tidak ada unit yang gagal.

## Memori

| Komponen | RSS saat diam | RSS puncak | Anggaran |
|---|---|---|---|
| `rakitra-helper` | 1,4 MiB | 1,4 MiB | 3 MB |
| `rakitrad` | 9–12 MiB | 22,8 MiB | 30 MB |
| `rakitra-proxy` | 3–4 MiB | 17 MiB (1 alamat), 57 MiB (40 alamat) | 15 MB |

Puncak proxy melampaui 15 MB di bawah beban ekstrem. Anggaran itu berlaku untuk beban yang didefinisikan `just budget`, dan angka beban serangan yang lebih tinggi sudah dicatat di [02-runtime](../02-runtime.md). Setelah beban, RSS turun kembali ke 3–10 MiB. VM masih menyisakan sekitar 380 MiB `MemAvailable` pada tiap potret.

## Chaos (10.7f)

| Gangguan | Hasil |
|---|---|
| `kill -9 rakitrad` atau `rakitra-helper` | Situs tetap menjawab |
| `kill -9 rakitra-proxy` | Pulih dalam 1,25 detik |
| `kill -9` aplikasi | Pulih dalam 1,30 detik |
| Disk penuh | Situs dan aplikasi tetap 200; deploy gagal dengan `rakitrad failed to answer` |
| RAM habis | Proses penghabis memori dibunuh (1 OOM kill); situs tetap menjawab. Unit gagal yang tercatat hanya scope proses penghabis itu |
| `systemctl restart rakitrad` saat deploy | Deployment yang berjalan tercatat `failed (interrupted)`; deploy berikutnya menjadi live |
| Reboot | Pulih sendiri |
| Tiga deploy lalu satu rollback saat 500 rps (10.7g) | 45.000 dari 45.000 request sukses, p99 0,85 ms; semua deployment dan rollback menjadi live |

Pesan CLI saat disk penuh tidak menyebut bahwa disknya penuh.

Deploy di uji ini memakai biner siap pakai (`build = "binary"`); beban kompilasi diukur di bagian berikut.

## Build di bawah beban (10.7g)

Aplikasi Go kecil (`net/http` saja) dikompilasi di VM. Build pertama, termasuk mengunduh toolchain, selesai dalam 55 detik. Lalu tiga build berikutnya (14–15 detik masing-masing) dan satu rollback dijalankan sambil aplikasi yang diganti menerima 500 rps.

| Hasil | Nilai |
|---|---|
| Request selama build dan rollback | 40.000 dari 40.000 sukses |
| p99 | 0,42–0,99 ms |
| Versi setelah tiap build dan rollback | v2, v3, v4, lalu kembali ke v3 |
| `MemAvailable` terendah | 351 MiB |
| OOM kill, unit gagal | 0 |

Beban dikirim dalam potongan 20 detik, jadi ada jeda sangat singkat di antara potongan yang tidak terukur. Aplikasi uji ini kecil; proyek dengan banyak dependensi, atau build Node, akan memakai lebih banyak memori dan waktu.

## Idle (10.7a)

Tiga jendela 20 menit tanpa trafik, total 1 jam.

| Komponen | RSS | fd | Wakeup per detik | Waktu CPU dalam 1 jam |
|---|---|---|---|---|
| `rakitrad` | 11,6 MiB, tetap | 24, tetap | sekitar 2 | 0,26 detik |
| `rakitra-proxy` | 3,0–3,2 MiB | 13, tetap | sekitar 0,2 | 0,04 detik |
| `rakitra-helper` | 1,3 MiB, tetap | 11, tetap | 0 | 0 |

Tidak ada kenaikan memori atau fd. Rentang 1 jam terlalu pendek untuk melihat hal yang muncul per hari, seperti perpanjangan sertifikat.

## Soak (10.7e)

Beban tanpa batas laju, 50 koneksi ke situs statis dan 50 ke aplikasi secara bersamaan, sembilan potongan 10 menit (90 menit). Potret diambil di antara potongan.

| Target | rps per potongan | p50 | p99 | Jumlah request | Status |
|---|---|---|---|---|---|
| statis | 11.865–12.226 | 4,0–4,1 ms | 6,25–6,39 ms | 64,8 juta | semua 200 |
| aplikasi | 5.150–5.340 | 9,4–9,8 ms | 11,25–11,72 ms | 28,2 juta | semua 200 |

Satu-satunya galat adalah request yang masih berjalan saat potongan berakhir (sekitar 50 per potongan, dibatalkan oleh alat beban).

| Komponen | RSS di antara potongan | fd |
|---|---|---|
| `rakitrad` | 11,6 MiB, tetap sejak potongan pertama | 24 |
| `rakitra-proxy` | 2,9–3,2 MiB (puncak 7,6 MiB) | 13 |
| `rakitra-helper` | 1,3 MiB | 11 |

`MemAvailable` tetap sekitar 393 MiB, tanpa OOM kill dan tanpa unit gagal. Tidak ada tanda kebocoran.

**Belum 12 jam.** Target 10.7e adalah soak 12 jam; yang dijalankan 90 menit, sehingga kebocoran atau fragmentasi yang lambat belum bisa disingkirkan.

## Uji penerimaan (10.2)

VM 1 vCPU / 512 MB yang bersih, dipasang dari layout rilis (`tools/lab/multi.sh accept <image>`, 2026-12-26).

| Distro | Node di main | Node di worker | Static di main | Puncak `rakitrad` | Puncak `rakitra-proxy` | `rakitra-helper` |
|---|---|---|---|---|---|---|
| Debian 12 | lulus | lulus | lulus | 25,3 MiB | 5,0 MiB | 1,4 MiB |
| Ubuntu 24.04 | lulus | lulus | lulus | 25,6 MiB | 5,0 MiB | 1,4 MiB |
| Alpine 3.25 | tidak didukung | tidak didukung | lulus | 23,1 MiB | 3,3 MiB | 1,4 MiB |

Puncak `rakitrad` berasal dari login: Argon2id memakai 12 MiB, dan login dikerjakan satu per satu. Di Debian 12, puncak per operasi adalah 26,2–26,6 MiB saat login, 14,7 MiB saat membaca, dan 14,7 MiB saat upload dan deploy static. Semua di bawah anggaran 30 MiB ([ADR 0019](../adr/0019-acme.md#tambahan-2026-12-26-anggaran-ram-rakitrad-30-mib)). Data mentah: [penerimaan.txt](rakitra-vm/penerimaan.txt).

## Data mentah

[load.txt](rakitra-vm/load.txt), [idle.txt](rakitra-vm/idle.txt), [soak.txt](rakitra-vm/soak.txt), [chaos.txt](rakitra-vm/chaos.txt), [builds.txt](rakitra-vm/builds.txt). Waktu di dalamnya adalah UTC.
