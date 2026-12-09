# Changelog

Semua perubahan pada Rakitra dicatat di file ini.

Format mengikuti [Keep a Changelog 1.1.0](https://keepachangelog.com/id-ID/1.1.0/) (ditambah kategori `Internal`) dan versi mengikuti [Semantic Versioning](https://semver.org/lang/id/). Aturan lengkap: [docs/dev/changelog.md](docs/dev/changelog.md).

## [Unreleased]

### Added
- **docs**: konsep dan arsitektur Rakitra, dipecah per topik di `docs/00-overview.md` sampai `docs/11-risks.md` dengan indeks di `docs/README.md`, supaya setiap bagian bisa dirujuk dan diperbarui terpisah. (pra-git)
- **design**: aturan desain Web UI dari referensi *Foundations* dan *Sistem logo* (`docs/07-web-ui-design.md`): token warna light/dark, tipografi, spasi, radius, pemakaian logo, aturan kontras, dan pemetaan ke TUI. (pra-git)
- **docs**: Fase 5 di roadmap untuk landing page `rakitra.org` dan situs dokumentasi `docs.rakitra.org`. (pra-git)
- **docs**: berkas `LICENSE` berisi teks resmi AGPL-3.0. (pra-git)
- **design**: token warna dari *Panduan identitas*: peran shadcn/ui (`primary`, `background`, `card`, `muted`, `muted-foreground`, `border`, `ring`, dst.) untuk tema terang & gelap, peran turunan tanpa warna baru, tabel kontras WCAG terukur, dan Outfit sebagai font wordmark. Komponen Web UI kini mengikuti shadcn/ui lewat shadcn-svelte. Kontras `border` (1,3–1,9:1) dicatat sebagai hal terbuka untuk batas input. (feature/design-identity-tokens)
- **design**: spesifikasi 26 file SVG logo (simbol, horizontal, vertikal, wordmark, ikon aplikasi termasuk versi 16/24/32 px dan maskable, gambar media sosial) beserta aturan teknis dan keamanan SVG di `design/brand/README.md`, sebagai panduan menyiapkan aset logo. (feature/design-identity-tokens)
- **docs**: ADR 0001: Rakitra memakai satu repository (monorepo) tanpa git submodule; repo terpisah hanya untuk tap Homebrew, katalog template, dan fork perbaikan keamanan. (feature/adr-0001-monorepo)
- **design**: 26 file SVG logo di `design/brand/` (simbol, horizontal, vertikal, wordmark, ikon aplikasi 16/24/32 px yang pas di grid piksel dan versi maskable, serta gambar media sosial), dibuat oleh `design/brand/source/generate.py` dari frame Figma *Rakitra · Sistem logo*. Semua file lolos aturan teknis dan keamanan SVG di `design/brand/README.md`. (feature/brand-logo-svg)

### Changed
- **docs**: aturan branch untuk kolaborator (kontributor eksternal dan Claude Code) di `CONTRIBUTING.md` dan `docs/dev/gitflow.md`: default branch `main`, tidak ada commit langsung ke `main`/`develop`, `develop` hanya menerima PR dari branch kerja, dan `main` hanya menerima merge dari `develop` oleh owner. Owner dikecualikan agar tetap leluasa bekerja dari CLI lokal; rilis, hotfix, dan tag dikerjakan owner. (feature/collab-branch-rules)
- **design**: UI resmi mengikuti standar shadcn/ui + Tailwind CSS. Warna `input` dan palet grafik `chart-1`…`chart-5` memakai bawaan shadcn-svelte; aksesibilitas input dijaga lewat label yang selalu terlihat dan focus ring wajib. Penyimpangan dari bawaan shadcn butuh persetujuan owner. (feature/design-shadcn-defaults)

### Removed
- **docs**: `docs/CONCEPT.md` dihapus; seluruh isinya dipindah ke dokumen per topik di atas. (pra-git)

### Internal
- **ci**: Cargo workspace sebagai fondasi semua crate Rakitra: edition 2024, resolver 3, MSRV 1.100, toolchain dipin ke 1.100.1 (`rust-toolchain.toml`), lint workspace persis seperti `docs/dev/coding-standards.md` dengan semua warning dianggap error, profil release (`lto = "fat"`, `panic = "abort"`, `strip`), dan cooldown dependensi 7 hari di `.cargo/config.toml`. (feature/workspace-skeleton)
- **ci**: gate lokal `just check` menjalankan fmt, clippy, test, `cargo doc`, coverage, mutation testing, `cargo deny`, dan `cargo audit`, sehingga hasil lokal sama dengan CI. Crate `xtask` menambahkan pemeriksaan yang tidak tersedia sebagai alat siap pakai: coverage line/region/function ≥ 95 % **per crate dan total** dari laporan `cargo llvm-cov`. Cara pakainya dicatat di `docs/dev/code-review.md`. (feature/workspace-skeleton)
- **ci**: `cargo xtask commits <base>` (juga `just commits`) memeriksa setiap commit sejak `<base>`: format Conventional Commits dengan type dan scope dari `docs/dev/gitflow.md`, subjek ≤ 72 karakter berhuruf kecil tanpa titik, baris kedua kosong, footer `BREAKING CHANGE:` untuk perubahan bertanda `!`, dan `Signed-off-by: Nama <email>` (DCO). Commit yang melanggar disebut beserta semua aturannya, jadi bisa diperbaiki sekaligus. (feature/commit-check)
- **ci**: `cargo xtask changelog <base>` (juga `just changelog`) menegakkan kebijakan changelog: `CHANGELOG.md` wajib berubah, `## [Unreleased]` harus menjadi bagian versi pertama, entri berbentuk `- **<scope>**: <teks>` dengan scope dari `docs/dev/gitflow.md` di bawah salah satu dari tujuh kategori, tanpa kategori ganda atau kosong, dan bagian versi yang sudah dirilis tidak boleh berubah. Setiap masalah disebut dengan nomor barisnya. (feature/changelog-check)
- **ci**: `cargo xtask links` (juga `just links`) memeriksa semua tautan relatif dan `#anchor` di file Markdown yang dilacak git: file tujuan harus ada di dalam repo, dan anchor harus cocok dengan judul bagian menurut aturan GitHub. Tautan di blok kode diabaikan, URL eksternal tidak diambil agar cek tetap offline, dan konten skill di `.claude/` dilewati karena tautannya menunjuk ke repo asalnya. (feature/link-check)
- **deps**: kebijakan `cargo deny` di `deny.toml`: hanya lisensi yang kompatibel dengan AGPL-3.0, semua advisory (kerentanan, unmaintained, unsound, yanked) menggagalkan cek, duplikasi versi ditolak, `openssl`/`native-tls` dilarang, dan sumber hanya crates.io. Dependensi pertama: `serde`, `serde_json`, dan `tempfile` (dev). `serde_json` 1.0.157 sengaja melewati cooldown 7 hari karena versi sebelumnya terkena RUSTSEC-2026-0649, RUSTSEC-2026-0650, dan RUSTSEC-2026-0659. (feature/workspace-skeleton)
- **docs**: izin tetap baru di `CLAUDE.md`: Claude boleh melakukan squash-merge ke `develop` untuk branch yang hanya mengubah dokumentasi, setelah semua cek hijau, lalu melaporkannya ke owner. Kode, CI, dependensi, ADR baru, `CLAUDE.md`/`.claude/`, rilis, tag, dan push tetap butuh persetujuan. (feature/claude-standing-permission)
- **docs**: teks Mandarin di 10 file referensi skill `code-review-guide` (sekitar 1.600 baris: judul, penjelasan, komentar kode, checklist) diterjemahkan ke bahasa Inggris, daftar isi disesuaikan dengan judul baru, dan tautan ke panduan bahasa yang tidak diikutkan diubah menjadi teks biasa. Contoh kode tidak berubah. (feature/translate-review-guide)
- **docs**: baris kosong di tengah daftar `Added` pada `CHANGELOG.md` dihapus, agar semua entri terbaca sebagai satu daftar. (bugfix/changelog-list-format)
- **docs**: aturan pengembangan: gitflow (`docs/dev/gitflow.md`), kebijakan changelog (`docs/dev/changelog.md`), standar kode (`docs/dev/coding-standards.md`), testing dengan coverage minimal 95 % dan katalog kasus aneh (`docs/dev/testing.md`), serta proses code review (`docs/dev/code-review.md`). (pra-git)
- **docs**: `CLAUDE.md` (aturan wajib untuk Claude Code), `CONTRIBUTING.md` (aturan kolaborasi), template ADR, dan template PR. (pra-git)
- **docs**: skill `rust-rules` (239 dari 268 aturan [leonardomso/rust-skills](https://github.com/leonardomso/rust-skills), MIT) dan `code-review-guide` (panduan Rust, Svelte, TypeScript, dan lintas-bahasa dari [awesome-skills/code-review-skill](https://github.com/awesome-skills/code-review-skill), MIT) di `.claude/skills/`, ditambah aturan khusus Rakitra. (pra-git)
