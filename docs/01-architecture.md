# 01 · Arsitektur

## Komponen (binary)

| Binary | Jalan sebagai | Tugas |
|---|---|---|
| `rakitrad` | user `rakitra` (unprivileged) | Control plane: API, SQLite, auth, build, orkestrasi deploy, serve Web UI (asset Svelte di-embed). Di worker jalan sebagai `--role agent` |
| `rakitra-helper` | root, sangat kecil | Hanya menjalankan operasi privileged dari allowlist: tulis unit service, nftables, buat user per-app, WireGuard, paket OS. Tidak punya akses jaringan |
| `rakitra-proxy` | user `rakitra-proxy` + `CAP_NET_BIND_SERVICE` | Reverse proxy, TLS/ACME, routing domain, load balancing, rate limit |
| `rakitra-run` | dijalankan oleh init system | Launcher sandbox untuk app native di OpenRC ([02-runtime](02-runtime.md#native-systemd-atau-openrc)) |
| `rakitra` | user (lokal/remote) | CLI + TUI (`rakitra tui`) dalam satu binary |
| `rakitra-vpn` | client (butuh hak admin untuk TUN) | Client WireGuard dengan login SSO/passkey; peer config otomatis dan berumur pendek |

Kenapa dipecah: setiap binary punya hak akses minimal. Kalau `rakitrad` ditembus, penyerang **tidak** langsung jadi root. Proxy juga bisa di-restart atau di-upgrade terpisah tanpa mengganggu control plane.

## Diagram

```
                Internet
                   │  TCP 80/443  (+ UDP 443 untuk WireGuard, opsional)
        ┌──────────▼──────────┐
        │   nftables (deny)   │
        └──────────┬──────────┘
                   │
        ┌──────────▼──────────┐        ┌─────────────────────┐
        │   rakitra-proxy     │◄───────│ route table (push)  │
        │ TLS · ACME · routing│  UDS   │                     │
        └───┬───────────┬─────┘        │      rakitrad       │
            │           │              │  API · SQLite · Web │
   panel.domain    app.domain          │  build · deploy     │
            │           │              └───┬─────────────┬───┘
            ▼           ▼                  │ UDS         │ UDS / API
       rakitrad    ┌──────────────┐ ┌──────▼───────┐ ┌───▼──────────────┐
       (Web/API)   │ app native   │ │rakitra-helper│ │ Podman / Docker  │
                   │ (systemd/    │ │   (root)     │ │   (opsional)     │
                   │  OpenRC)     │ └──────────────┘ └──────────────────┘
                   ├──────────────┤
                   │ app container│
                   └──────────────┘

 Client:  rakitra (CLI/TUI) ── HTTPS | SSH tunnel | WireGuard ──► rakitrad
          rakitra-vpn ── WireGuard ──► jaringan privat server
          Browser ── HTTPS ──► Web UI (Svelte)
```

## Komunikasi antar binary

- **Unix Domain Socket** untuk semua komunikasi lokal. Siapa yang boleh menyambung ditentukan izin file socket, dan `SO_PEERCRED` dibaca untuk mengenali pemanggil. Tidak ada port TCP internal yang terbuka.
  - `/run/rakitra` milik `root:root` dengan mode `0755`, dibuat installer (tmpfiles.d). Tidak ada proses Rakitra yang bisa menulis langsung di sana. Setiap proses punya subdirektori sendiri, sehingga proses yang dibobol tidak bisa menukar socket milik proses lain.
  - `/run/rakitra/rakitrad/api.sock`: API `rakitrad` (dipakai CLI lokal), aturannya di [ADR 0004](adr/0004-local-api.md) dan [ADR 0009](adr/0009-api-authentication.md). Client yang menutup sisi tulisnya setelah mengirim request tetap mendapat jawaban ([ADR 0005](adr/0005-fuzzing-harness.md#konsekuensi)).
    - Direktorinya dibuat installer, milik `rakitrad:rakitra`, mode `2750`. Bit setgid membuat socket mewarisi grup `rakitra`, tanpa `rakitrad` perlu menjadi anggotanya. Direktori yang dibuat `rakitrad` sendiri (untuk pengembangan) bermode `0700`. `rakitrad` menolak start kalau direktori itu bukan miliknya, dicapai lewat symlink, terbuka untuk user lain, bisa ditulis grupnya, atau memberi izin ke grup tanpa setgid atau ke grup selain `rakitra`. Grup itu dicari di `/etc/group` saja (installer membuatnya sebagai grup sistem lokal), dan hanya bila direktori memberi izin ke grup.
    - Socket bermode `0660` dan lock file `0600`. Anggota grup `rakitra` (`usermod -aG rakitra <user>`) dan root bisa menyambung, tetapi setiap request tetap wajib sesi, kecuali `health`, `version`, login, dan jalur darurat root ([04-security](04-security.md#otorisasi)). Uid pemanggil (`SO_PEERCRED`) dibaca sebelum satu byte pun dibaca dan menjadi asal request (`socket:uid=<uid>`). `rakitrad` sendiri menolak berjalan sebagai root.
    - Skemanya ada di [docs/api/openapi.json](api/openapi.json), digenerate dari `rakitra-api` dengan `cargo xtask openapi`.
  - `/run/rakitra/helper/helper.sock`: hanya `rakitrad` yang boleh bicara ke helper. Helper sendiri yang membuat direktori `helper/` (mode `0750`, grup `rakitrad`) dan socket-nya (`0660`), lalu memeriksa UID setiap koneksi. UID dan GID `rakitrad` diberikan lewat `--allowed-uid` dan `--allowed-gid` oleh unit service yang ditulis installer. Nilai `0` (root) ditolak, karena `rakitrad` yang berjalan sebagai root atau dengan grup root menghapus pemisahan privilege.
    - Helper berjalan sebagai root dan mengubah grup serta mode, jadi jalurnya harus aman. `--socket-dir` harus path absolut tanpa `.` atau `..`. Setiap direktori di atasnya harus direktori sungguhan (bukan symlink), milik root (atau helper), dan tidak bisa ditulis grup/user lain kecuali ber-sticky bit. Itulah sebabnya `/run/rakitra` milik root.
    - Grup dan mode direktori diubah lewat handle yang sudah dicek sama dengan direktori yang diperiksa.
    - File `helper.lock` (`0600`) di direktori itu mencegah helper kedua mengambil alih socket helper yang masih hidup. Saat berhenti, helper hanya menghapus socket yang dibuatnya sendiri.
    - Allowlist-nya ada di `rakitra_ipc::helper` ([ADR 0010](adr/0010-native-runtime-systemd.md)): membuat dan menghapus user `rk-<app>`, menulis dan menghapus unit systemd, start/stop/restart instance, memasang env file, menjalankan langkah build dan clone Git sebagai `rk-<app>`, dan menghapus data app. Path, nama user, dan nama unit dibentuk helper dari nama app dan port yang sudah bertipe. `useradd`, `userdel`, dan `systemctl` dijalankan dengan path absolut, tanpa shell, dengan environment kosong, tanpa output, dan dengan batas waktu 60 detik.
    - Env file di-stage `rakitrad` di direktori yang diberikan lewat `--env-staging-dir` (default `/var/lib/rakitra/env-staging`; installer mengarahkannya ke `/var/lib/rakitra-agent/env-staging` di server worker), lalu disalin helper ke `/etc/rakitra/env`. Helper membukanya tanpa mengikuti symlink dan tanpa memblokir, lalu menolak yang bukan file biasa milik `rakitrad` dengan satu link, atau yang lebih besar dari 2 MiB.
    - Status service tidak lewat helper: membacanya tidak butuh root.
    - Token repo Git privat sampai ke clone lewat file env di `/run/rakitra-helper/git` (tmpfs, milik root, mode `0700`), bukan lewat property unit yang bisa dibaca semua user lewat `systemctl show`. File itu bermode `0600`, dihapus setelah clone selesai apa pun hasilnya, dan disapu saat helper start ([ADR 0011, amandemen 3.5d](adr/0011-deployments-and-releases.md#amandemen-35d)).
  - `/run/rakitra/proxy/proxy.sock`: `rakitrad` mendorong konfigurasi ke proxy. Direktorinya dibuat installer, milik `rakitra-proxy:rakitrad` dengan mode `2750` (pola yang sama seperti direktori API `rakitrad`), dan proxy hanya melayani UID `rakitrad` ([ADR 0017](adr/0017-proxy-config.md)).
- **API publik**: REST/JSON (axum) + SSE/WebSocket untuk log & event realtime. Skema OpenAPI digenerate dari kode Rust (utoipa); client TypeScript untuk Svelte dan client Rust untuk CLI digenerate dari skema yang sama.
- **Helper protocol**: request bertipe ketat (enum Rust, serde, `deny_unknown_fields`), bukan perintah shell bebas. Contoh: `WriteUnit { app_id, spec }`, `ApplyFirewall { profile }`, `AddWgPeer { pubkey, ip, ttl }`.
- **Proxy config**: `rakitrad` push route table lengkap yang berversi. Proxy menyimpan *last known good config* ke disk, jadi tetap jalan walau `rakitrad` mati. Reload atomik (`RwLock<Arc<…>>`), tanpa drop koneksi. Isi table, pesan, dan file config ada di [ADR 0017](adr/0017-proxy-config.md).
- **Versi protokol**: setiap pesan IPC membawa nomor versi. Binary dengan versi berbeda (saat upgrade bertahap) harus menolak dengan error yang jelas, bukan salah tafsir.
- **Format wire**: frame dengan panjang `u32` big-endian (maksimal 1 MiB) berisi satu objek JSON `{"v":1,"id":…,"body":…}`. Detail dan alasannya ada di [ADR 0002](adr/0002-ipc-wire-format.md); implementasinya di `crates/rakitra-ipc`.

## Multi-server

Satu server menjadi **main** (punya SQLite, Web UI, API). Server lain menjadi **worker** yang menjalankan `rakitrad --role agent`. Agent tidak punya database atau Web UI, jadi footprint-nya lebih kecil lagi ([ADR 0028](adr/0028-agent-role.md)): ia menyimpan desired state sebagai file berversi dan tetap menjalankan app saat main mati.

```
          ┌──────────── main ─────────────┐
          │ rakitrad (role=main) · SQLite │
          │ Web UI · API · scheduler      │
          └──────▲──────────────▲─────────┘
                 │ mTLS 443     │ mTLS 443   (koneksi dibuka DARI worker)
       ┌─────────┴───┐    ┌─────┴───────┐
       │  worker A   │    │  worker B   │
       │ rakitrad    │    │ rakitrad    │
       │ (agent)     │    │ (agent)     │
       │ helper·proxy│    │ helper·proxy│
       └─────────────┘    └─────────────┘
```

- **Join**: di main, `rakitra server add worker-a` menghasilkan token sekali pakai (berlaku singkat). Di worker: `curl -fsSL https://get.rakitra.app | sh -s -- join https://panel.example.com --name worker-a`; installer meminta token tanpa gema lalu menjalankan `rakitra join` ([ADR 0036](adr/0036-worker-join-client.md), [ADR 0037](adr/0037-agent-unit-installer.md)).
  Worker membuat keypair sendiri, main menandatangani sertifikat client (CA internal Rakitra). Selanjutnya koneksi memakai **mTLS** ([ADR 0027](adr/0027-agent-channel.md)): proxy di main meneruskan koneksi ber-ALPN `rakitra-agent/1` apa adanya ke `rakitrad`, yang memeriksa sertifikat worker terhadap CA internal dan database.
- **Arah koneksi**: worker yang menghubungi main (outbound, lewat 443, WebSocket/HTTP2 persisten). Worker tidak perlu membuka port tambahan; port 80/443-nya tetap hanya untuk aplikasi.
- **Desired state**: main mengirim spesifikasi (app, domain, env terenkripsi untuk worker tsb). Agent menyimpan salinan terakhir ke disk, jadi app & proxy di worker tetap jalan saat main mati atau koneksi putus. Agent mengirim balik status, metrik, dan log.
- **Proxy per server**: setiap worker punya `rakitra-proxy` sendiri dan sertifikatnya sendiri. Domain app diarahkan ke IP worker tempat app berjalan.
- **Secrets**: env var dienkripsi ulang ke public key worker tujuan. Worker hanya bisa membaca secret app miliknya.
- **Pencabutan**: `rakitra server remove` mencabut sertifikat worker, dan koneksinya langsung ditolak.
- **Main saat panel private**: endpoint agent tetap di 443 tetapi hanya menerima koneksi dengan sertifikat client yang valid (mTLS), terpisah dari route panel.
- **Fase lanjut**: WireGuard mesh antar server untuk trafik privat app↔database lintas server, serta pemindahan app antar server.

## Struktur repository

```
rakitra/
├── Cargo.toml                # workspace
├── CLAUDE.md                 # aturan untuk Claude Code
├── CONTRIBUTING.md           # aturan kolaborasi
├── CHANGELOG.md
├── LICENSE                   # AGPL-3.0
├── crates/
│   ├── rakitra-core/         # domain model, validasi, error
│   ├── rakitra-api/          # tipe API + OpenAPI (utoipa)
│   ├── rakitra-db/           # SQLite, migrasi, repository
│   ├── rakitra-auth/         # argon2, totp, webauthn, oidc, sesi, rbac
│   ├── rakitra-runtime/      # trait RuntimeDriver: native (helper + systemctl show), lalu podman, docker
│   ├── rakitra-build/        # deteksi & build per bahasa
│   ├── rakitra-ipc/          # protokol UDS antar binary
│   ├── rakitra-crypto/       # enkripsi secret (ADR 0008), signing
│   ├── rakitra-dns/          # trait DnsProvider + implementasinya
│   ├── rakitra-wg/           # util WireGuard (server & client)
│   ├── rakitra-tokens/       # warna TUI, dibuat dari design/tokens.json oleh `cargo xtask tokens`
│   └── rakitra-testkit/      # fixture, fake, generator proptest (khusus dev-dependency)
├── bins/
│   ├── rakitrad/
│   ├── rakitra-helper/
│   ├── rakitra-proxy/
│   ├── rakitra-run/
│   ├── rakitra/              # CLI + TUI
│   └── rakitra-vpn/
├── fuzz/                     # target cargo-fuzz
├── web/                      # SvelteKit (adapter-static) — panel
├── site/                     # SvelteKit — landing page & docs (Fase 5)
├── installer/install.sh
├── packaging/                # unit systemd, script OpenRC, deb/rpm/apk (nfpm)
├── docs/
└── referensi/                # PDF desain
```

**Crate utama**: `tokio`, `axum`, `hyper`, `rustls`, `instant-acme`, `rusqlite` (SQLite bundled, [ADR 0003](adr/0003-rusqlite.md)), `argon2`, `totp-rs`, `webauthn-rs`, `openidconnect`, `clap`, `ratatui`, `bollard`, `gix` (git), `nftables` (JSON API), `tracing`, `rust-embed`, `utoipa`, `secrecy`, `thiserror`.

Setiap dependensi baru harus lolos aturan di [dev/coding-standards](dev/coding-standards.md#dependensi).
