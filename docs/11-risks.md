# 11 · Risiko & mitigasi

| Risiko | Mitigasi |
|---|---|
| Isolasi native lebih lemah dibanding container | User per app + sandbox systemd + `SocketBindAllow`. Opsi network namespace per app di fase lanjut. Container tetap tersedia untuk workload yang tidak dipercaya |
| Antar app native bisa saling akses `127.0.0.1` | Fase lanjut: `IPAddressDeny=localhost` + allow hanya ke dependensi yang dideklarasikan, atau unix socket |
| Maintenance builder native per bahasa itu berat | Mulai dari sedikit bahasa (static, Node, Go, binary). Selebihnya pakai Dockerfile |
| Build di 512 MB gagal karena OOM | Build lokal/CI sebagai jalur utama di server kecil; antrian + swap |
| Proxy sendiri = permukaan serangan baru | Rust + rustls, fuzzing parser, fitur minimal, tes integrasi dengan h2spec/autobahn |
| Cakupan proyek besar | Disiplin roadmap: setiap fase harus berguna sendiri sebelum lanjut |
| `rakitra-helper` sebagai root | Kode sekecil mungkin, protokol bertipe ketat, tanpa shell, tanpa jaringan, diaudit terpisah |
| Sandbox OpenRC (`rakitra-run`) lebih lemah dari systemd | Test suite isolasi yang sama dijalankan di kedua init system. Fitur yang tidak setara ditampilkan jelas di UI |
| Banyak provider DNS = banyak integrasi yang bisa rusak | Test kontrak per provider di CI (akun sandbox), RFC 2136/acme-dns sebagai jalur cadangan |
| Multi-server di MVP memperbesar cakupan | Kerjakan setelah single-server stabil (lihat urutan di Fase 1) |
| Satu agent (Claude Code) mengerjakan hampir semua kode | Aturan ketat di `CLAUDE.md`, gate CI yang tidak bisa dilewati, review independen untuk kode sensitif, persetujuan owner untuk setiap merge ([dev/code-review](dev/code-review.md)) |
| Target coverage 95 % mendorong test asal-asalan | Mutation testing menjadi gate, larangan test tautologis, review kualitas test ([dev/testing](dev/testing.md)) |
| Kontras `border`/`input` di bawah 3:1 (standar shadcn) | Label input selalu terlihat, focus ring wajib, diuji axe ([07-web-ui-design](07-web-ui-design.md#standar-shadcnui)) |
| File SVG logo belum ada | Disiapkan owner sesuai [spesifikasi](../design/brand/README.md) |
