# 06 · Antarmuka

CLI, TUI, dan Web UI memakai API yang sama. Fitur baru belum dianggap selesai sebelum tersedia di ketiganya, kecuali dicatat di roadmap bahwa salah satunya menyusul.

## CLI

```bash
# Instalasi (1 baris)
curl -fsSL https://get.rakitra.org | sh

# Setup interaktif (wizard TUI): domain panel, admin, profil hardening, runtime, akses remote
sudo rakitra setup

# Dari laptop
rakitra login https://panel.example.com        # device flow, SSO/passkey
rakitra app create web --git https://github.com/me/web --branch main
rakitra domain add web app.example.com
rakitra env set web DATABASE_URL=postgres://…  # terenkripsi
rakitra deploy web                              # atau: git push → webhook
rakitra logs web -f
rakitra rollback web
rakitra db create pg-main --type postgres --runtime native
rakitra server add worker-a                     # token join untuk server baru
rakitra app create api --server worker-a …      # deploy ke worker tertentu
rakitra dns add cloudflare --token …            # provider DNS-01
rakitra panel mode private                      # atau: public
rakitra tui                                     # dashboard interaktif
```

**Prinsip CLI**
- Perintah pendek dan konsisten: `rakitra <resource> <aksi>`.
- Output tabel untuk manusia, `--json` untuk script. Format JSON dianggap API publik: perubahan yang merusak = breaking change.
- Prompt interaktif kalau argumen kurang, kecuali `--no-input` atau stdin bukan TTY.
- Exit code konsisten: `0` sukses, `1` error umum, `2` argumen salah, `3` tidak terautentikasi, `4` tidak berwenang, `5` tidak ditemukan.
- Secret tidak pernah diterima lewat argumen di riwayat shell bila bisa dihindari: dukung `--from-file` dan stdin.

## TUI (`ratatui`)

Dashboard: daftar app + status, CPU/RAM per app, log streaming, deploy/rollback, serta manajemen domain & env. Bisa dipakai langsung di server (via socket lokal) atau dari laptop (via remote mana pun).

TUI memakai token semantik yang sama dengan Web UI ([07-web-ui-design](07-web-ui-design.md#tui)): status selalu tampil sebagai label + warna, dan tetap terbaca di terminal 16 warna.

## Web UI

SvelteKit + `adapter-static`, di-embed ke binary `rakitrad`. Detail desain ada di [07-web-ui-design](07-web-ui-design.md).

Halaman: Overview server, Projects → Apps/Databases, Deployments (log build live), Domains & SSL, Env & Secrets, Backups, Servers, Users & Akses, VPN devices, Audit log, Settings.

## Config as code (opsional)

`rakitra.toml` di repo aplikasi:

```toml
[app]
name    = "web"
runtime = "native"          # native | podman | docker
build   = "auto"            # auto | node | go | rust | python | php | static | dockerfile
start   = "node build/index.js"
port    = 3000

[resources]
memory = "256M"
cpu    = "50%"

[healthcheck]
path = "/health"

[[domains]]
host = "app.example.com"
```

File ini di-parse dengan `deny_unknown_fields`: key yang salah ketik menghasilkan error yang menunjuk baris dan kolomnya, bukan diabaikan diam-diam.
