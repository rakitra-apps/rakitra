# 10 · Roadmap

Setiap fase punya kriteria selesai. Fase berikutnya baru dimulai setelah kriteria fase sebelumnya terpenuhi dan dirilis (atau owner memutuskan lain lewat ADR).

## Fase 0: Fondasi

- Cargo workspace sesuai struktur di [01-architecture](01-architecture.md#struktur-repository), `rust-toolchain.toml`, lint workspace
- `LICENSE` (AGPL-3.0), `SECURITY.md`, template PR & issue
- `rakitra-ipc` (protokol UDS berversi), skema SQLite awal, API dasar
- `rakitra-helper` dengan allowlist minimal
- `rakitra-testkit` + kerangka fuzzing
- CI lengkap sesuai [dev/testing](dev/testing.md) dan [dev/code-review](dev/code-review.md): fmt, clippy, test, coverage ≥ 95 %, mutation testing, `cargo deny`, cek CHANGELOG
- `design/tokens.json` + generator token

**Selesai bila**: semua gate CI berjalan dan hijau di `develop`, rilis `v0.1.0`.

## Fase 1: MVP (deploy native end-to-end, multi-server)

**Status**: ditutup oleh owner (2026-12-26) dengan utang; `v0.2.0` belum dirilis. Rinciannya di [rencana kerja](roadmap/fase-1.md).

- Installer 1 baris (`get.rakitra.app`) + `rakitra setup` (profil strict/standard, nftables)
- Distro tier 1: Debian, Ubuntu, Alpine → `ServiceManager` systemd **dan** OpenRC + `rakitra-run`, dengan matriks test CI per distro (syarat rilis di [gitflow](dev/gitflow.md#rilis))
- `rakitra-proxy`: routing, ACME HTTP-01 + **DNS-01 (semua provider MVP + RFC 2136 + acme-dns)**, redirect, static file
- Deploy native: static, Node, Go, binary. Deploy via Git (webhook GitHub/GitLab) & upload
- **Multi-server**: role main/agent, join token, mTLS, desired state yang di-cache di worker
- Env vars terenkripsi, log, zero-downtime deploy, rollback
- Auth: password + TOTP, sesi aman, audit log
- Mode panel public & private (private via SSH tunnel)
- CLI lengkap (Web UI dasar menyusul di Fase 2)
- Dokumentasi pengguna minimum di `docs/` (instalasi, deploy pertama, troubleshooting)

Urutan pengerjaan di dalam fase ini: single-server Debian/Ubuntu → proxy + ACME → installer & `rakitra setup` → multi-server → Alpine/OpenRC → DNS provider tambahan → uji akhir, dokumentasi, rilis. Dengan urutan ini, setiap langkah sudah bisa dipakai sendiri.

**Selesai bila**: di VPS 1 vCPU / 512 MB, dengan anggaran RAM terpenuhi, app Node bisa di-deploy ke main dan worker di Debian dan Ubuntu, dan static site ke main di ketiga distro tier 1. Rilis `v0.2.0`.

Rincian langkah dan progresnya: [roadmap/fase-1.md](roadmap/fase-1.md).

## Fase 2: Container, database, auth lengkap, Web UI dasar

- Web UI dasar (SvelteKit `adapter-static` di `web/`, asset di-embed ke `rakitrad` dengan CSP ketat, client TypeScript dari OpenAPI, gate lint web + axe): login + TOTP, overview server, apps, deployments (log build live), domains & SSL, env & secrets, servers, DNS, audit log, settings (akses panel), sesi aktif, dan tautan "Source" (AGPL pasal 13)
- Driver Podman & Docker, Dockerfile, Compose
- Utang Fase 1: app Node di Alpine, dan static site di worker
- Database terkelola + backup S3
- Passkey, API token, RBAC
- TUI

## Fase 3: Akses remote & SSO

- WireGuard server + `rakitra-vpn` (Linux/macOS)
- OIDC/GitHub SSO, device flow untuk CLI
- Forward auth di proxy, scanner guard
- Distro tier 2 (RHEL-family, Fedora)

## Fase 4: Skala & ekosistem

- WireGuard mesh antar server, pemindahan app antar server
- Template one-click app, preview deployment per PR
- Notifikasi (email, Telegram, Discord, webhook), monitoring & alert
- Client VPN Windows

## Fase 5: Landing page & situs dokumentasi

Situs publik di **rakitra.app**, dibangun dengan stack yang sama (SvelteKit `adapter-static`) di folder `site/`, dan di-deploy memakai Rakitra sendiri sebagai static site (dogfooding).

**Landing page (`rakitra.app`)**
- Hero: apa itu Rakitra + perintah instalasi 1 baris yang bisa disalin
- Masalah & perbandingan (Dokploy/Coolify) secara jujur: hanya angka yang terukur dan bisa direproduksi, disertai cara mengukurnya
- Fitur utama: tanpa Docker wajib, keamanan, multi-server, mode panel, VPN
- Tangkapan layar Web UI & TUI (light dan dark)
- Bagian keamanan: model ancaman ringkas, kebijakan pelaporan kerentanan
- Open source AGPL-3.0, tautan repo, changelog terbaru
- Mengikuti [07-web-ui-design](07-web-ui-design.md) dan sistem logo

**Situs dokumentasi (`docs.rakitra.app`)**
- Sumber konten: Markdown di repo (mdsvex), jadi dokumentasi ikut di-review di PR yang sama dengan kodenya
- Bagian: Mulai cepat, Instalasi per distro, Konsep, Panduan (deploy, domain, DNS-01, database, backup, multi-server, VPN), Referensi CLI (digenerate dari `clap`), Referensi API (digenerate dari OpenAPI), Referensi `rakitra.toml`, Keamanan, Troubleshooting, Changelog
- Versi dokumentasi per rilis (`/v0.2/`, `/latest/`)
- Pencarian offline dengan Pagefind (statis, tanpa layanan pihak ketiga)
- Bahasa Indonesia & Inggris
- Tanpa tracker pihak ketiga; analytics (kalau ada) self-hosted dan tanpa cookie

**Installer & rilis**
- `get.rakitra.app` menyajikan `install.sh` + signature-nya
- `releases.rakitra.app` menyajikan binary, checksum, signature, dan SBOM

**Selesai bila**: Lighthouse ≥ 95 di semua kategori, lolos axe tanpa pelanggaran, semua contoh perintah di dokumentasi diuji otomatis di CI (doc-test), dan tidak ada tautan mati.
