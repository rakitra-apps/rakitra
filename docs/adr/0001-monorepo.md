# 0001 · Satu repository (monorepo), tanpa submodule

- **Status**: Diterima
- **Tanggal**: 2026-12-09
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner

## Konteks

Rakitra terdiri dari beberapa binary (`rakitrad`, `rakitra-helper`, `rakitra-proxy`, `rakitra-run`, `rakitra`, `rakitra-vpn`), crate bersama, Web UI, situs, installer, dan dokumentasi. Pilihannya: satu repository, atau satu repo pusat yang memuat repo lain sebagai git submodule.

Batasan yang berlaku:
- Semua binary memakai satu versi dan satu `CHANGELOG.md`.
- Protokol IPC antar binary harus selalu sinkron dan diuji bersama.
- Alur kerja memakai Gitflow, dengan review dan persetujuan owner untuk setiap merge.
- Sebagian besar implementasi dikerjakan Claude Code, yang bekerja paling andal bila seluruh konteks ada di satu tempat.

## Pilihan yang dipertimbangkan

1. **Monorepo**: satu Cargo workspace + `web/` + `site/` + `docs/` dalam satu repo.
   - Kelebihan: satu perubahan lintas komponen = satu branch, satu PR, satu review; versi dan changelog tunggal; CI, coverage, dan e2e lintas binary dalam satu pipeline.
   - Kekurangan: repo lebih besar; CI perlu menjalankan job berdasarkan path yang berubah agar tetap cepat.
2. **Repo pusat + submodule**: setiap komponen di repo sendiri.
   - Kelebihan: pemisahan akses per komponen.
   - Kekurangan: setiap perubahan lintas komponen butuh beberapa PR yang harus di-merge berurutan ditambah commit "bump submodule"; setiap submodule butuh branch Gitflow sendiri; risiko pointer basi, detached HEAD, dan clone tanpa `--recursive`; versi tunggal sulit dijaga.

## Keputusan

**Monorepo, tanpa submodule.**

Repo terpisah hanya untuk hal yang siklus hidupnya memang berbeda, dan berdiri sendiri (bukan submodule):
- `homebrew-rakitra`: tap Homebrew untuk CLI di macOS (Homebrew mewajibkan repo tersendiri)
- `rakitra-templates`: katalog aplikasi one-click (Fase 4), diperbarui tanpa menunggu rilis Rakitra
- Fork privat untuk perbaikan kerentanan sebelum diumumkan (GitHub Security Advisory)

## Konsekuensi

- Struktur repo mengikuti [01-architecture](../01-architecture.md#struktur-repository).
- CI memakai filter path agar PR yang hanya menyentuh `web/` tidak menjalankan e2e VM, dan sebaliknya. Gate wajib (changelog, lint, test yang relevan, coverage) tetap berjalan.
- Git submodule tidak boleh ditambahkan tanpa ADR baru yang menggantikan ADR ini.
