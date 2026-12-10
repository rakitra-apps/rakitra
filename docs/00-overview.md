# 00 · Ringkasan

> Rakitra adalah platform self-hosted PaaS (sekelas Dokploy/Coolify) yang ringan, aman secara default, dan **tidak mewajibkan Docker**.
> Lisensi: **AGPL-3.0** · Situs: **rakitra.app** · Status konsep: v0.3

## Visi

Satu platform untuk deploy dan mengelola aplikasi, database, domain, dan SSL di server sendiri. Harus nyaman dipakai di VPS paling kecil (1 vCPU, 512 MB RAM) dan aman sejak instalasi pertama.

## Prinsip desain

1. **Secure by default.** Konfigurasi default sudah aman; yang longgar harus diaktifkan secara sadar.
2. **Ringan.** Komponen Rakitra idle di bawah ~45 MB RAM total. Sisanya untuk aplikasi pengguna.
3. **Docker opsional.** Aplikasi bisa jalan native (systemd/OpenRC), di container (Podman/Docker), atau campuran keduanya.
4. **Satu API, tiga antarmuka.** CLI, TUI, dan Web UI memakai API yang sama, jadi fiturnya selalu setara.
5. **Data plane tetap hidup walau control plane mati.** Kalau `rakitrad` crash atau di-upgrade, proxy dan aplikasi tetap melayani trafik.
6. **Least privilege.** Tidak ada komponen besar yang berjalan sebagai root.

## Masalah Dokploy yang ingin diselesaikan

| Aspek | Dokploy | Rakitra |
|---|---|---|
| Runtime | Wajib Docker (Swarm) | Native systemd/OpenRC, Podman, atau Docker. Bebas pilih per aplikasi |
| Database internal | PostgreSQL + Redis | SQLite (WAL), embedded |
| Reverse proxy | Traefik (fitur jauh lebih banyak dari yang dipakai) | `rakitra-proxy`, hanya fitur yang dibutuhkan, dikonfigurasi langsung oleh control plane |
| Kebutuhan minimum | Direkomendasikan ~2 GB RAM | Target 1 vCPU / 512 MB RAM |
| Akses panel | Panel terbuka di port publik (default 3000) | Mode public (443 + auth kuat) atau private (hanya SSH tunnel/VPN) |
| Hak akses | Panel punya akses ke Docker socket (setara root) | Control plane unprivileged; operasi root lewat helper kecil dengan allowlist |
| Hardening server | Di luar cakupan | Bagian dari setup: firewall, SSH, update otomatis |
| Akses remote | Web UI | Web UI, CLI/TUI via HTTPS, SSH tunnel, atau WireGuard dengan identitas yang sama |

## Keputusan

Keputusan produk yang sudah disetujui owner. Keputusan baru dicatat sebagai [ADR](adr/README.md).

| # | Topik | Keputusan |
|---|---|---|
| 1 | Lisensi | **AGPL-3.0**. Kontribusi memakai **DCO** (`Signed-off-by`). Kalau suatu saat ingin dual-license komersial, perlu CLA. Putuskan sebelum menerima kontribusi eksternal pertama |
| 2 | Multi-server | **Masuk MVP** ([01-architecture](01-architecture.md#multi-server)) |
| 3 | DNS-01 provider | **Masuk MVP** ([03-proxy](03-proxy.md#acme--sertifikat)) |
| 4 | Distro | **Lintas distro**, termasuk Alpine/OpenRC ([09-platform-support](09-platform-support.md)) |
| 5 | Domain | **rakitra.app** (menggantikan rakitra.org sejak 2026-12-10, DNS di Cloudflare): `get.rakitra.app` (installer), `docs.rakitra.app` (dokumentasi), `releases.rakitra.app` (binary + signature) |
| 6 | Mode panel | **public & private didukung**, dipilih saat setup dan bisa diubah kapan saja. Default: strict → private, standard → public + MFA ([04-security](04-security.md#mode-panel-public--private)) |
| 7 | Proses kerja | Semua implementasi dikerjakan Claude Code dengan aturan di [CLAUDE.md](../CLAUDE.md); owner menyetujui merge dan rilis ([CONTRIBUTING](../CONTRIBUTING.md)) |
| 8 | Branching | **Gitflow** ([dev/gitflow](dev/gitflow.md)) |
| 9 | Changelog | Setiap perubahan wajib tercatat di `CHANGELOG.md` ([dev/changelog](dev/changelog.md)) |
| 10 | Kualitas | Coverage ≥ 95 %, semua test hijau, test positif + negatif + kasus aneh ([dev/testing](dev/testing.md)) |
| 11 | Landing page & docs | Fase 5 ([10-roadmap](10-roadmap.md#fase-5-landing-page--situs-dokumentasi)) |
| 12 | Struktur repository | **Monorepo tanpa submodule** ([ADR 0001](adr/0001-monorepo.md)) |

## Glosarium

| Istilah | Arti |
|---|---|
| **Control plane** | `rakitrad`: menyimpan state, menerima perintah, mengatur deploy |
| **Data plane** | `rakitra-proxy` + aplikasi pengguna: yang melayani trafik |
| **Main / worker** | Server utama (punya database & panel) dan server tambahan (agent) |
| **Panel** | Web UI + API Rakitra |
| **App** | Aplikasi pengguna yang di-deploy (web, API, worker) |
| **Release** | Hasil build immutable dari satu deploy |
| **ADR** | Architecture Decision Record, catatan keputusan teknis |
