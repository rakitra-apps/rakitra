# Perbandingan dengan Dokploy dan Coolify (10.8)

Diukur 2026-12-26 di [lab](lab.md): tiap platform di VM Debian 12 sendiri, dengan dua situs yang sama dan profil beban yang sama ([tools/bench/vm.sh](../../tools/bench/vm.sh)). Yang dibandingkan hanya pemakaian sumber daya dan ketahanan proxy, bukan kelengkapan fitur.

| Platform | Versi | Cara jalan |
|---|---|---|
| Rakitra | build dari branch `feature/10.0-final-test-lab` | proses native di bawah systemd, proxy sendiri |
| Dokploy | 0.32.0 | Docker, Traefik |
| Coolify | 4.7.13 | Docker, Traefik |

Situs uji: `site.lab` (halaman statis sekitar 5 KiB) dan `app.lab` (aplikasi uji satu thread). Semua platform dipakai dengan setelan bawaan, tanpa penyetelan.

## Ringkasan

- **RAM saat diam:** di VM 2 GiB, Rakitra memakai sekitar 220 MiB (seluruh sistem), Dokploy 570 MiB, Coolify 1.000 MiB. Di VM 512 MiB: Rakitra 76 MiB, Dokploy 320 MiB.
- **512 MiB:** Coolify tidak bisa dipakai. Dokploy terpasang dan melayani beban ringan, tetapi pada 200 koneksi proxy-nya dibunuh karena kehabisan memori. Rakitra melewati semua profil tanpa satu pun OOM kill.
- **Beban 200 koneksi di 2 GiB:** ketiganya bertahan. Untuk halaman statis Rakitra paling cepat. Untuk aplikasi, Dokploy dan Coolify sedikit lebih tinggi rps-nya dan tanpa galat, sedangkan Rakitra menjawab 502/504 pada sekitar 0,07 % request dengan p99 jauh lebih rendah.
- **10.000 koneksi di 2 GiB:** Traefik milik Dokploy dan Coolify membengkak sampai 0,8–1,4 GiB lalu dibunuh kernel (22 kali pada masing-masing). Rakitra tidak kehilangan proses, tetapi menolak koneksi di atas batasnya.
- **Satu alamat dengan 1.000 koneksi:** di sini Rakitra kalah jika dihitung persentase sukses. Proxy-nya sengaja membatasi 256 koneksi per alamat, sedangkan Traefik melayani semuanya.

## Memori saat diam

"RAM terpakai" adalah `MemTotal` dikurangi `MemAvailable` di dalam VM, jadi termasuk sistem operasi.

| Platform | VM 1 vCPU / 512 MiB | VM 2 vCPU / 2 GiB | Proses platform di VM 2 GiB |
|---|---|---|---|
| Rakitra | 76 MiB | 218–223 MiB | `rakitrad` 9 MiB, `rakitra-proxy` 5 MiB, `rakitra-helper` 1 MiB |
| Dokploy | 321–323 MiB | 564–580 MiB | `dockerd` 101 MiB, `containerd` 51 MiB, dashboard 199 MiB, Postgres 49 MiB, Traefik 29 MiB |
| Coolify | tidak bisa dipakai | 977–1.000 MiB | `dockerd` 120 MiB, `containerd` 60 MiB, `coolify` 458 MiB, Postgres 50 MiB, Traefik 28 MiB, Redis 15 MiB, sentinel 9 MiB |

Angka proses `dockerd` dan `containerd` adalah RSS; angka kontainer dari `docker stats`. Jendela diam: 3 × 20 menit di 512 MiB, 3 × 5 menit di 2 GiB.

## VM 1 vCPU / 512 MiB

Coolify: pemasang berakhir dengan `Coolify container is not healthy after 60s`. Sekitar 20 menit kemudian VM hanya menjawab ping; SSH dan panel tidak merespons, dan kernel sudah membunuh 99 proses ([rincian](perbandingan/coolify-512-pemasangan.txt)). Persyaratan minimum resminya memang sekitar 2 GB.

| Profil (30 detik) | Target | Rakitra | Dokploy |
|---|---|---|---|
| 100 rps, 10 koneksi | statis | 100 %, p99 0,46–0,50 ms | 98,6–100 %, p99 0,75–1,44 ms |
| 100 rps, 10 koneksi | aplikasi | 100 %, p99 0,51–0,53 ms | 100 % dari yang selesai (66–100 rps), p99 1,1–5,5 ms |
| 200 koneksi | statis | 24.000 rps, 100 %, p99 13 ms | 900–6.200 rps, 97–100 %, p99 60–360 ms |
| 200 koneksi | aplikasi | 8.500–11.400 rps, di atas 99,9 %, p99 16–17 ms | 60–77 rps, p99 7–15 detik |
| 1 alamat, 1.000 / 10.000 koneksi | statis | 65 % / 12 % (ditolak batas per alamat) | 29 % / 18 % |
| 1 alamat, 1.000 / 10.000 koneksi | aplikasi | 24 % / 26 % (idem) | 3 % / 0 % |
| 40 alamat, 1.000 koneksi | statis | 100 %, p99 59–65 ms | 0–9 % |
| 40 alamat, 1.000 koneksi | aplikasi | 98,5–99,1 %, p99 5 s | 0–2 % |
| 40 alamat, 10.000 koneksi | statis | 93–94 % (lihat batasan) | 0–17 % |
| 40 alamat, 10.000 koneksi | aplikasi | 79–80 %, p99 9–10 s | di bawah 1 % |
| 2.000 header setengah jadi: masih terbuka setelah 60 detik | | 0 | 2.000 |
| OOM kill selama uji | | 0 | 25 (Traefik 20, dashboard 5) |

Pada profil ekstrem Dokploy sebagian besar menolak koneksi atau menjawab 404, dan SSH beberapa kali tidak merespons. Setelah beban berhenti, kedua situs pulih dalam 10 detik. Angka Dokploy di tabel ini berasal dari putaran kedua, di VM yang sudah mengalami satu OOM kill pada [putaran pertama](perbandingan/dokploy-512-load-pertama.txt).

## VM 2 vCPU / 2 GiB

| Profil (30 detik) | Target | Rakitra | Dokploy | Coolify |
|---|---|---|---|---|
| 100 rps | statis | 100 %, p99 1,0–1,1 ms | 100 %, p99 0,9–1,0 ms | 100 %, p99 1,0 ms |
| 100 rps | aplikasi | 100 %, p99 1,0 ms | 100 %, p99 2,3–2,5 ms | 100 %, p99 2,4–2,5 ms |
| 200 koneksi | statis | 34.000–41.000 rps, p99 8 ms | 22.000 rps, p99 25–27 ms | 17.000–18.500 rps, p99 33–35 ms |
| 200 koneksi | aplikasi | 7.200–9.500 rps, 99,9 %, p99 8–9 ms | 9.600–9.800 rps, 100 %, p99 27–28 ms | 9.400–9.600 rps, 100 %, p99 30–31 ms |
| 1 alamat, 1.000 koneksi | statis | 20 % (ditolak batas per alamat) | 100 %, p99 114 ms | 100 %, p99 164 ms |
| 1 alamat, 1.000 koneksi | aplikasi | 25 % (idem) | 99,9 %, p99 3,0 s | 100 %, p99 3,1 s |
| 1 alamat, 10.000 koneksi | statis | 14 % | 2 % | 2 % |
| 1 alamat, 10.000 koneksi | aplikasi | 26 % | 23 % | 1 % |
| 40 alamat, 1.000 koneksi | statis | 100 %, p99 41–45 ms | 66–100 %, p99 109–167 ms | 25–100 %, p99 157–1.233 ms |
| 40 alamat, 1.000 koneksi | aplikasi | 98,5–99,5 %, p99 1,9–5,0 s | 99,8–99,9 %, p99 2,8–7,2 s | 99,7–100 %, p99 3,1 s |
| 40 alamat, 10.000 koneksi | statis | 95–96 % (lihat batasan) | 1 % | 1–2 % |
| 40 alamat, 10.000 koneksi | aplikasi | 85–88 % | 7–10 % | 2–6 % |
| Body 1 GiB ke aplikasi | | 200 | 200 | gagal, tanpa jawaban |
| 2.000 header setengah jadi: masih terbuka setelah 60 detik | | 0 | 39 | 48 |
| OOM kill selama uji | | 0 | 22 (Traefik) | 22 (Traefik) |

Ketiganya melayani lagi setelah beban berhenti, tanpa campur tangan.

Body 1 GiB pada Coolify dikirim tepat setelah profil ekstrem, saat proxy baru saja dibunuh berkali-kali. Ini tidak diuji terpisah, jadi tidak boleh dibaca sebagai batas ukuran.

## Batasan

- Satu mesin (Intel Core Ultra 5 245K, kernel host 7.0, QEMU 10.2) menjalankan VM dan alat beban (`oha` 1.17 di core 8–13). Angka absolut tidak setara VPS.
- Hanya HTTP. TLS tidak diukur di perbandingan ini.
- Di Dokploy dan Coolify aplikasi berjalan sebagai image Docker yang dibangun lokal (`nginx:alpine` untuk halaman statis, image `scratch` untuk aplikasi uji). Alur build mereka tidak diukur.
- Aplikasi uji hanya satu thread, jadi p99 detikan pada beban ekstrem sebagian berasal dari aplikasi itu.
- Batas koneksi bawaan berbeda: Rakitra 256 per alamat dan 1.024 total; Traefik tidak membatasi. Profil ekstrem membandingkan setelan bawaan, bukan kemampuan setelah disetel.
- Pada 10.000 koneksi dari 40 alamat, hanya 13–29 (512 MiB) dan 13–16 (2 GiB) dari 40 sumber beban Rakitra yang pernah mendapat jawaban di halaman statis. Sumber lain menunggu sampai time-out, sehingga persentase di baris itu lebih bagus daripada pengalaman semua pengunjung.
- Profil dijalankan berurutan pada VM yang sama. Setelah proxy sebuah platform dibunuh, angka profil berikutnya ikut terpengaruh.
- Puncak RSS `rakitra-proxy` pada beban ekstrem sekitar 57–61 MiB, di atas anggaran 15 MB yang berlaku untuk beban `just budget`.
- CPU saat diam tidak dibandingkan, karena untuk platform berbasis Docker yang tercatat hanya sebagian prosesnya.
- Coolify hanya satu kali dicoba di 512 MiB, dan tanpa swap.

## Cara mengulang

```sh
just system-build
tools/lab/lab.sh net-up && tools/lab/lab.sh governor performance
tools/bench/vm.sh setup                                    # Rakitra, 512 MiB
tools/lab/lab.sh nat on                                    # pemasang pesaing butuh internet
tools/bench/rivals.sh dokploy dok2 14 2,3 2048 2
tools/bench/rivals.sh coolify cool2 15 2,3 2048 2
BENCH_VM=dok2 BENCH_IP=10.77.0.14 BENCH_OUT=target/lab/results/dokploy-2g tools/bench/vm.sh idle 300
BENCH_VM=dok2 BENCH_IP=10.77.0.14 BENCH_OUT=target/lab/results/dokploy-2g tools/bench/vm.sh load
tools/lab/lab.sh governor restore
```

VM diukur satu per satu; VM lain dimatikan atau dijeda. Untuk Rakitra di 2 GiB, jalankan `vm.sh setup`, `idle 300`, dan `load` dengan `BENCH_VM=rak2 BENCH_IP=10.77.0.16 BENCH_NUM=16 BENCH_MEM=2048 BENCH_VCPUS=2 BENCH_CPUS=2,3 BENCH_OUT=target/lab/results/rakitra-2g`.

## Data mentah

| Platform | 512 MiB | 2 GiB |
|---|---|---|
| Rakitra | [idle](rakitra-vm/idle.txt), [load](rakitra-vm/load.txt) | [idle](perbandingan/rakitra-2g-idle.txt), [load](perbandingan/rakitra-2g-load.txt) |
| Dokploy | [idle](perbandingan/dokploy-512-idle.txt), [load](perbandingan/dokploy-512-load.txt) | [idle](perbandingan/dokploy-2g-idle.txt), [load](perbandingan/dokploy-2g-load.txt) |
| Coolify | [pemasangan](perbandingan/coolify-512-pemasangan.txt) | [idle](perbandingan/coolify-2g-idle.txt), [load](perbandingan/coolify-2g-load.txt) |
