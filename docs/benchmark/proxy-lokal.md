# Proxy: pengukuran awal di mesin lokal (10.7a–d, sebagian)

Tanggal 2026-12-25. Skrip: [tools/bench/proxy.sh](../../tools/bench/proxy.sh) (butuh `oha`, Go untuk upstream, sertifikat uji dari `openssl`).

## Batasan (jujur)

- **Bukan VM.** `rakitra-proxy` rilis (5,7 MiB) dijalankan langsung di host, dipaku ke 1 core (`taskset -c 0`) dan dibatasi `MemoryMax=512M`. Upstream (Go, 1 KiB per respons) di core 4–5, `oha` di core 8–13. Satu mesin, 14 core; hasil absolut tidak setara VPS.
- Hanya proxy yang diukur. `rakitrad`, helper, build, dan deploy belum.
- Idle hanya 2 menit (target roadmap: berjam-jam). Soak 12 jam, chaos, dan beban deploy belum dikerjakan.
- Semua beban dari satu IP (127.0.0.1), jadi batas 256 koneksi per IP berlaku.
- Pesaing belum diukur, jadi tabel perbandingan belum ada.

## Hasil

| Profil | Beban | Hasil (3 putaran bila disebut) |
|---|---|---|
| Idle | 120 detik tanpa trafik | RSS 5,4 → 5,6 MiB; 1 thread; 13 fd; sekitar 15 context switch sukarela per 120 detik (kira-kira 0,12 wakeup per detik) |
| Minimal | 100 rps, 10 koneksi, 30 detik | 100 rps, 100 % sukses; p50 0,73–0,95 ms, p95 0,83–1,11 ms, p99 0,90–1,18 ms; RSS 7,8 MiB |
| Menengah | 200 koneksi, tanpa batas laju, 30 detik | 26,9–27,9 ribu rps, 100 % sukses; p50 4,9–5,6 ms, p95 17,9–26,0 ms, p99 42–53 ms; RSS naik ke 22,2 MiB |
| Ekstrem | 10.000 koneksi serentak, 30 detik | 2,6 % sukses: 256 koneksi dilayani, sisanya ditolak oleh batas per IP (handshake ditutup). Tanpa crash, RSS tetap 22,2 MiB |
| Ekstrem | 20.000 koneksi, 30 detik | 1,3 % sukses, sama; tanpa crash dan tanpa lonjakan memori |
| Pemulihan | 100 rps setelah ekstrem | 100 % sukses, p50 0,94 ms |

## Temuan

1. **RSS proxy 22,2 MiB setelah 200 koneksi aktif** (puncak 22,6 MiB) dan tidak turun saat idle. Ini sesuai dengan yang sudah dicatat di [02-runtime](../02-runtime.md): anggaran 15 MiB berlaku untuk beban tipikal, dan 192 request bersamaan HTTP/2 sudah 18,6 MiB. Di bawah beban menengah anggaran itu terlampaui sekitar 50 %, dibatasi oleh batas koneksi, bukan oleh anggaran. Baseline idle (5,6 MiB) dan beban minimal (7,9 MiB) di bawah anggaran. Memori yang tidak kembali setelah beban adalah kandidat perbaikan (alokator), belum diselidiki.
2. Degradasi di bawah koneksi berlebih anggun: proxy menolak, tidak menumpuk memori, dan langsung pulih.
3. Satu core menahan sekitar 27 ribu rps TLS ke upstream lokal.
