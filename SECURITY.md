# Kebijakan keamanan

*English summary below.*

Keamanan adalah prioritas nomor satu Rakitra ([docs/04-security.md](docs/04-security.md)). Terima kasih sudah membantu menjaga pengguna tetap aman.

## Cara melapor

**Jangan melaporkan kerentanan lewat issue, pull request, atau diskusi publik.**

Laporkan secara privat lewat salah satu jalur berikut:

1. **GitHub Security Advisories** (diutamakan): tab *Security* di repo → *Report a vulnerability*.
2. **Email**: `security@rakitra.org`.

Sertakan sebisa mungkin:

- versi Rakitra (`rakitra --version`), distro, dan arsitektur CPU;
- komponen yang terdampak (`rakitrad`, `rakitra-proxy`, `rakitra-helper`, installer, …);
- langkah reproduksi atau proof of concept yang minimal;
- dampak yang Anda perkirakan (mis. eskalasi ke root, kebocoran secret, bypass autentikasi);
- apakah dan kapan Anda berencana mempublikasikan temuan ini.

Jangan menguji terhadap server milik orang lain, dan jangan mengakses, mengubah, atau menghapus data yang bukan milik Anda.

## Target waktu respons

| Tahap | Target |
|---|---|
| Konfirmasi laporan diterima | ≤ 3 hari kerja |
| Penilaian awal (valid/tidak, tingkat keparahan) | ≤ 7 hari |
| Perbaikan untuk keparahan kritis/tinggi | ≤ 30 hari |
| Perbaikan untuk keparahan sedang/rendah | rilis terjadwal berikutnya |

Kami memberi kabar perkembangan minimal setiap 14 hari sampai laporan selesai.

## Pengungkapan

- Kami memakai *coordinated disclosure*: perbaikan dikerjakan secara privat (branch `hotfix/*` di fork privat / security advisory), dirilis, lalu diumumkan bersama advisory (GHSA, dan CVE bila relevan).
- Batas waktu pengungkapan adalah **90 hari** sejak laporan diterima, atau lebih cepat bila perbaikan sudah dirilis. Perpanjangan disepakati bersama pelapor.
- Pelapor dicantumkan di advisory dan `CHANGELOG.md` (kategori `Security`), kecuali meminta anonim.

## Versi yang didukung

Sebelum `1.0.0`, perbaikan keamanan hanya dirilis untuk **versi minor terbaru** (`0.x`). Kebijakan untuk versi `1.0` ke atas ditetapkan sebelum rilis `1.0.0`.

## Cakupan

Termasuk: semua kode di repo ini (binary, crate, Web UI, installer, unit/service yang dipasang) dan artefak rilis resmi (`releases.rakitra.org`, `get.rakitra.org`).

Tidak termasuk: kerentanan pada aplikasi pengguna yang di-deploy dengan Rakitra, konfigurasi yang sengaja dilonggarkan pengguna (profil `custom`), serta serangan yang membutuhkan akses root di server.

---

## English summary

**Do not report vulnerabilities in public issues, pull requests or discussions.** Report privately through GitHub Security Advisories (*Security* tab → *Report a vulnerability*, preferred) or by email to `security@rakitra.org`. Include the version, distribution, affected component, minimal reproduction steps and the expected impact.

We acknowledge reports within 3 business days, give an initial assessment within 7 days, and aim to fix critical and high severity issues within 30 days. We follow coordinated disclosure with a 90-day deadline and credit reporters unless they ask to stay anonymous. Before `1.0.0`, only the latest minor release receives security fixes.
