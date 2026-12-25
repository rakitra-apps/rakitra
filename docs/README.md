# Dokumentasi Rakitra

Dokumen di folder ini adalah sumber kebenaran untuk desain Rakitra. Kode harus mengikuti dokumen. Kalau ternyata kode perlu berbeda, perbarui dokumennya dulu (atau buat ADR) di PR yang sama.

## Produk & arsitektur

| No | Dokumen | Isi |
|---|---|---|
| 00 | [Ringkasan](00-overview.md) | Visi, prinsip desain, perbandingan dengan Dokploy, daftar keputusan |
| 01 | [Arsitektur](01-architecture.md) | Binary, diagram, komunikasi antar binary, multi-server, struktur repo |
| 02 | [Runtime](02-runtime.md) | Native (systemd/OpenRC), container, hybrid, database, deploy, anggaran resource |
| 03 | [Proxy](03-proxy.md) | `rakitra-proxy`, ACME, DNS-01 |
| 04 | [Keamanan](04-security.md) | Hardening server, autentikasi, otorisasi, secrets, supply chain, mode panel |
| 05 | [Akses remote](05-remote-access.md) | HTTPS, SSH tunnel, WireGuard, `rakitra-vpn` |
| 06 | [Antarmuka](06-interfaces.md) | CLI, TUI, config as code |
| 07 | [Desain Web UI](07-web-ui-design.md) | Design token, tipografi, logo, komponen, aksesibilitas |
| 08 | [Data](08-data.md) | SQLite, skema, migrasi, backup |
| 09 | [Dukungan platform](09-platform-support.md) | Distro, init system, arsitektur CPU |
| 10 | [Roadmap](10-roadmap.md) | Fase 0–5 |
| — | [Rencana Fase 1](roadmap/fase-1.md) | Langkah, checklist, dan progres Fase 1 |
| 11 | [Risiko](11-risks.md) | Risiko dan mitigasinya |
| — | [ADR](adr/README.md) | Catatan keputusan arsitektur |

## Panduan pengguna

| Panduan | Isi |
|---|---|
| [Instalasi](panduan/instalasi.md) | Pasang di server, amankan, hubungkan CLI, tambah worker |
| [Deploy pertama](panduan/deploy-pertama.md) | App, sumber, env, domain, rollback |
| [Troubleshooting](panduan/troubleshooting.md) | Kegagalan umum dan tindakannya |

## Proses pengembangan

| Dokumen | Isi |
|---|---|
| [Kolaborasi](../CONTRIBUTING.md) | Peran, alur kerja, komunikasi, DCO |
| [Aturan untuk Claude Code](../CLAUDE.md) | Aturan wajib bagi agent yang mengerjakan repo ini |
| [Gitflow](dev/gitflow.md) | Branch, commit, merge, rilis, versi |
| [Changelog](dev/changelog.md) | Kapan dan bagaimana mencatat perubahan |
| [Standar kode](dev/coding-standards.md) | Aturan Rust, Svelte/TypeScript, shell, dependensi |
| [Testing](dev/testing.md) | Coverage ≥ 95 %, lapisan test, katalog kasus aneh |
| [Code review](dev/code-review.md) | Gate otomatis, review mandiri, persetujuan owner |

## Referensi desain

- `referensi/Rakitra · Panduan identitas.pdf`: logo, tipografi, peran warna shadcn/ui (rujukan utama)
- `referensi/Rakitra · Foundations.pdf`: warna status, tipografi, spasi, radius
- `referensi/Rakitra · Sistem logo.pdf`: komposisi dan pemakaian logo

Ketiganya dirangkum menjadi aturan di [07-web-ui-design.md](07-web-ui-design.md).

## Bahasa

- Dokumen di `docs/`, `CHANGELOG.md`, dan `CONTRIBUTING.md` ditulis dalam Bahasa Indonesia. Versi Inggris dibuat di Fase 5 bersama situs dokumentasi.
- Kode, komentar kode, pesan commit, judul PR, dan pesan error di log memakai bahasa Inggris.
- Teks antarmuka (Web UI, TUI, CLI) disiapkan untuk i18n sejak awal. Bahasa default: Indonesia dan Inggris.
