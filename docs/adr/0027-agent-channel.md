# 0027 · Kanal agent: ALPN di port 443 dan mTLS di rakitrad

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-23 (rencana M7; pilihan "Proxy meneruskan per ALPN")
- **Memperbarui**: [ADR 0026](0026-internal-ca-and-join.md) (memakai CA dan sertifikat worker-nya)

## Konteks

Worker menghubungi main lewat 443 ([arsitektur](../01-architecture.md#multi-server)). Port 443 dipegang `rakitra-proxy`, dan kanal ini harus tetap jalan walau panel private serta tanpa port atau aturan firewall baru.

## Keputusan

1. **Satu port, dibedakan oleh ALPN.** Worker memakai TLS 1.3 dengan ALPN `rakitra-agent/1`. Proxy mengintip ClientHello (`peek`, tidak dikonsumsi, paling banyak 4 KiB dan 10 detik) dan, bila ALPN itu ditawarkan, menyambungkan byte mentahnya ke `agent.sock`. Selain itu koneksi berjalan seperti biasa. Proxy tidak menghentikan TLS ini, tidak memegang kunci untuknya, dan tidak membaca pesannya.
2. **mTLS berakhir di rakitrad.** Sertifikat klien wajib, diperiksa hanya terhadap CA internal (`WebPkiClientVerifier`), TLS 1.3 saja. Setelah handshake, nama dan serial sertifikat dibaca (`identity_of`) lalu dicocokkan dengan `worker_certificates`: serial harus ada, tidak dicabut, belum kedaluwarsa, dan milik worker dengan nama yang sama. Selain itu koneksi ditutup.
3. **Sertifikat main** dibuat di memori dari CA (`issue_endpoint`, `serverAuth`, nama `main.rakitra.internal`), tidak pernah disimpan, dan dibuat ulang tiap jam. Worker hanya mempercayai CA yang disematkan dan nama tetap itu, bukan nama domain panel: kanal tidak bergantung pada DNS atau sertifikat publik.
4. **Pesan** adalah frame rakitra-ipc berisi JSON (`hello`, `welcome`, `refused`, `ping`, `pong`), versi protokol 1, frame paling besar 64 KiB. Pesan pertama harus `hello`; versi lain ditolak dengan `refused`. Main mengirim `ping` tiap 30 detik; kanal yang sunyi 90 detik ditutup.
5. **Pencabutan.** Worker yang dihapus ditolak seketika pada koneksi baru, dan kanal yang sedang terbuka ditutup paling lambat 5 detik kemudian (sertifikat dicek ulang tiap 5 detik). Gagal membaca database dianggap tidak sah.
6. **Batas.** Paling banyak 256 kanal sekaligus (global), handshake dan hello dibatasi 10 detik. `agent.sock` ada di direktori sendiri (`/run/rakitra/agent`, mode 2750, grup `rakitra-proxy`) dan hanya melayani uid proxy.
7. **Tanpa CA** (belum ada worker ditambahkan) koneksi ditutup tanpa jawaban.

## Konsekuensi

- Proxy menjadi pipa buta: ia tidak tahu alamat apa pun selain miliknya sendiri, jadi batas per-IP proxy tetap berlaku di depan kanal ini, tetapi rakitrad hanya punya batas global.
- Pencabutan pada kanal terbuka tidak seketika (maksimal 5 detik).
- Belum ada pembaruan sertifikat worker (lihat ADR 0026).
- Kanal baru membawa jabat tangan dan detak jantung. Desired state, secret, status, dan log menyusul di 7.3–7.5. Sisi worker (menyambung dengan `Backoff` 1–60 detik plus jitter) sudah ada di crate `rakitra-link` tetapi baru dijalankan oleh `rakitrad --role agent` di 7.3.
- Belum diuji di VM sungguhan (10.2).
