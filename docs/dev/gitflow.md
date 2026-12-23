# Gitflow

Semua pekerjaan, termasuk perubahan dokumentasi, memakai Gitflow. Kolaborator (kontributor eksternal dan Claude Code) tidak boleh commit langsung ke `main` atau `develop`. Owner dikecualikan supaya tetap leluasa bekerja dari CLI lokal; lihat [Proteksi branch](#proteksi-branch).

## Branch

| Branch | Dibuat dari | Digabung ke | Isi |
|---|---|---|---|
| `main` | — | — | Kode yang sudah dirilis. Setiap commit di `main` punya tag `vX.Y.Z` |
| `develop` | `main` (sekali, di awal) | — | Integrasi. Harus selalu hijau semua gate (`just check`) |
| `feature/<id>-<slug>` | `develop` | `develop` | Fitur baru, refactor, dokumentasi, CI, dependensi |
| `bugfix/<id>-<slug>` | `develop` | `develop` | Perbaikan bug yang belum dirilis atau tidak mendesak |
| `release/X.Y.Z` | `develop` | `main` **dan** `develop` | Persiapan rilis: bump versi, finalisasi changelog, perbaikan kecil |
| `hotfix/X.Y.Z` | `main` | `main` **dan** `develop` | Perbaikan mendesak untuk versi rilis (termasuk kerentanan keamanan) |

**Penamaan**
- Huruf kecil, kebab-case, maksimal 50 karakter.
- `<id>` = nomor issue bila ada; kalau belum ada issue, hilangkan (`feature/acme-dns01-cloudflare`).
- Contoh: `feature/12-ipc-protocol`, `bugfix/31-proxy-ws-timeout`, `release/0.2.0`, `hotfix/0.2.1`.

**Satu branch = satu tujuan.** Jangan menggabungkan fitur yang tidak berhubungan dalam satu branch. Kalau di tengah jalan menemukan masalah lain, catat sebagai issue atau buat branch terpisah.

## Commit

Format **Conventional Commits 1.0**, dalam bahasa Inggris:

```
<type>(<scope>): <ringkasan, huruf kecil, tanpa titik, ≤ 72 karakter>

<body: kenapa perubahan ini dibuat dan apa dampaknya>

<footer>
```

- **type**: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`, `chore`, `revert`
- **scope**: komponen yang disentuh: `proxy`, `helper`, `rakitrad`, `agent`, `cli`, `tui`, `vpn`, `run`, `core`, `auth`, `db`, `ipc`, `runtime`, `build`, `dns`, `wg`, `crypto`, `web`, `site`, `installer`, `design`, `docs`, `ci`, `deps`
- **Breaking change**: tambahkan `!` setelah scope dan footer `BREAKING CHANGE: <penjelasan + cara migrasi>`
- **Perbaikan keamanan**: `fix(<scope>)` + footer `Security: <ringkasan, GHSA/CVE bila ada>`
- **Footer wajib**: `Signed-off-by: <owner>` (DCO). Commit yang dibuat Claude Code juga menambahkan `Co-Authored-By: Claude …`.

**Aturan commit**
- Atomik: satu commit = satu perubahan logis.
- Setiap commit harus bisa di-build dan lolos test (agar `git bisect` bisa dipakai).
- Commit tidak boleh berisi secret, file besar biner, atau file hasil build.
- Body menjelaskan **kenapa**, bukan mengulang diff.

**Pengecualian.** Riwayat `main` dan `develop` tidak pernah ditulis ulang. Commit yang melanggar aturan dan terlanjur masuk dicatat satu per satu, dengan id penuh dan alasannya, di daftar `EXEMPT` di `xtask/src/commits.rs`. `cargo xtask commits` tetap menampilkan commit itu beserta alasannya, tetapi tidak gagal karenanya. Menambah entri butuh persetujuan owner. Saat ini isinya satu: `c2f6682` (#7), yang subjeknya 77 karakter karena akhiran ` (#7)` dari squash merge.

## Alur feature / bugfix

```bash
git switch develop && git pull --ff-only
git switch -c feature/12-ipc-protocol

# kerjakan: test dulu, lalu implementasi (lihat docs/dev/testing.md)
# commit kecil-kecil dengan format di atas

git fetch origin && git rebase origin/develop   # jaga branch tetap mutakhir
# gate penuh ditunda sampai akhir fase (lihat docs/dev/code-review.md)
# buka PR ke develop
```

- Branch feature diperbarui dengan **rebase**, bukan merge dari `develop`.
- Force-push hanya ke branch milik sendiri, selalu dengan `--force-with-lease`.
- CI GitHub tidak berjalan untuk PR ke `develop` ([alasannya](#ci-hanya-untuk-main)). Sejak 2026-12-23 PR ke `develop` tidak menunggu `just check`, review independen, atau `just fuzz-all`: semuanya dijalankan sekali di akhir fase, sebelum rilis ([urutan kerja](code-review.md#urutan-kerja)). Per PR cukup `cargo fmt` dan `cargo check` untuk package yang berubah; test ditulis tetapi tidak dijalankan, begitu pula mutation.
- Merge ke `develop` memakai **squash merge**. Judul PR harus berformat Conventional Commit, karena judul itu menjadi pesan commit di `develop`. Bersama akhiran ` (#N)` yang ditambahkan GitHub, panjangnya tidak boleh lebih dari 72 karakter. Periksa sebelum merge dengan `cargo xtask title "<judul> (#N)"`.
- Setelah merge, branch feature dihapus.

## Rilis

1. Dari `develop` yang hijau: `git switch -c release/X.Y.Z`.
2. Bump versi di `Cargo.toml` (workspace) dan `package.json` (web, site).
3. Di `CHANGELOG.md`, pindahkan isi `[Unreleased]` ke `[X.Y.Z] - YYYY-MM-DD` dan perbarui tautan perbandingan.
4. Jalankan matriks test penuh di lokal: `just check`, `just long` (fuzz 1 jam per target, semua sekaligus, lalu proptest 100 000 kasus), dan `just mutants-all` (mutation testing seluruh workspace). Lalu `just system-all` (test sistem di VM semua distro tier 1, [test sistem](testing.md#test-sistem)); tier 2 menyusul setelah image-nya dipin (dicatat di [roadmap](../10-roadmap.md)). PR rilis ke `main` lalu menjalankan semua gate di CI, termasuk test dan build di aarch64. Run panjang yang sama juga bisa dijalankan di GitHub bila perlu: `gh workflow run ci.yml --ref release/X.Y.Z -f long=true`.
5. Di branch rilis hanya boleh: bump versi, changelog, dan perbaikan bug kecil. Tidak ada fitur baru.
6. Owner menyetujui → merge `--no-ff` ke `main` → tag beranotasi & bertanda tangan `vX.Y.Z` (`git tag -s vX.Y.Z -m "Rakitra vX.Y.Z"` di commit merge itu, lalu push tag-nya).
7. Merge `--no-ff` `main` kembali ke `develop` lewat PR dari `main`. Changelog-nya diperiksa di lokal seperti PR rilis, karena PR itu membawa bagian versi yang ditambahkan rilis: `cargo xtask changelog origin/develop --release`.
8. CI (`.github/workflows/release.yml`) membangun, menandatangani, dan menerbitkan artefak rilis: memeriksa bahwa tag sama dengan versi workspace dan ada di `main`, membangun `rakitrad`, `rakitra-helper`, `rakitra-proxy`, dan `rakitra` static musl untuk x86_64 dan aarch64, bersama `packaging/` (arsip `.tar.gz` yang byte-nya sama untuk commit yang sama), menulis `SHA256SUMS`, menandatanganinya dengan cosign tanpa kunci, memverifikasi tanda tangan itu, lalu membuat GitHub release dengan isi bagian versi itu dari `CHANGELOG.md`. Cara pengguna memeriksa rilis ada di [keamanan](../04-security.md#supply-chain). PR yang mengubah `release.yml` menjalankan semua langkah itu kecuali penerbitan.

## Hotfix

1. Dari `main`: `git switch -c hotfix/X.Y.Z` (patch version naik).
2. Perbaiki dengan test regresi yang gagal sebelum perbaikan.
3. Catat di `CHANGELOG.md` (kategori `Fixed` atau `Security`).
4. Owner menyetujui → merge `--no-ff` ke `main` + tag → merge `--no-ff` ke `develop`.
5. Untuk kerentanan keamanan: kerjakan di repo privat / security advisory sampai rilis, lalu umumkan.

## Versi

- **SemVer** dengan satu versi untuk seluruh workspace (semua binary punya versi yang sama).
- Sebelum `1.0.0`: kenaikan minor (`0.x.0`) untuk fitur dan breaking change, patch (`0.x.y`) untuk perbaikan.
- Versi protokol IPC dan versi skema database dicatat terpisah dan dinaikkan setiap ada perubahan format.

## Proteksi branch

Default branch repository adalah `main`.

**Untuk kolaborator** (kontributor eksternal dan Claude Code):
- Tidak ada commit atau push langsung ke `main` maupun `develop`.
- `develop` hanya menerima PR dari branch kerja (`feature/*`, `bugfix/*`), tidak pernah dari `main`.
- `main` hanya menerima merge dari `develop`, dan merge itu dilakukan owner saat rilis.
- `release/*`, `hotfix/*`, dan tag dibuat oleh owner.

**Owner** tidak terikat aturan di atas. Owner boleh commit, merge, membuat rilis dan hotfix, serta memberi tag langsung dari CLI lokal. Alur [Rilis](#rilis) dan [Hotfix](#hotfix) dijalankan oleh owner.

**Di GitHub**, ruleset hanya memasang pengaman yang tidak pernah menghalangi owner:
- `main` dan `develop`: tanpa force-push, tanpa penghapusan branch;
- tag `v*` hanya bisa dibuat oleh owner atau CI rilis.

Ruleset tidak mewajibkan approval PR. Claude Code bekerja dengan akun GitHub owner, dan GitHub tidak mengizinkan seseorang meng-approve PR-nya sendiri. Kewajiban approval di GitHub hanya akan memaksa bypass admin di setiap merge (diputuskan owner, 2026-12-10). Penggantinya:
- persetujuan merge diberikan owner secara eksplisit (di chat atau review), sesuai [CLAUDE.md](../../CLAUDE.md#izin);
- Claude Code me-merge PR ke `develop` dengan `gh pr merge --squash` setelah owner menyetujuinya; `just check` tidak lagi disyaratkan per PR (ditunda ke akhir fase). PR ke `main` hanya di-merge bila semua status check CI-nya hijau.

### CI hanya untuk `main`

CI GitHub ([`ci.yml`](../../.github/workflows/ci.yml)) hanya berjalan untuk PR ke `main` (rilis dan hotfix), dan saat dijalankan manual. Tidak ada CI untuk PR atau push ke `develop`, dan tidak ada jadwal malam atau mingguan. Gate yang sama dijalankan di lokal dengan `just check` sebelum setiap merge ke `develop`, dan run panjang (`just long`, `just mutants-all`) sebelum setiap rilis (diputuskan owner, 2026-12-10, supaya tidak menunggu CI di setiap PR).

Akibatnya:
- Test dan build aarch64 baru berjalan di PR ke `main`, karena mesin lokal x86_64. Masalah khusus aarch64 baru terlihat saat rilis.
- Build musl dan uji anggaran di lokal butuh `musl-gcc` (paket `musl-tools`).
- Tidak ada bukti independen di GitHub untuk PR ke `develop`; buktinya adalah output gate lokal yang dicantumkan di laporan.
- PR dari kontributor luar tidak boleh dijalankan begitu saja di mesin lokal, karena build dan test-nya menjalankan kode mereka. Baca diff-nya dulu, atau jalankan di VM/container sekali pakai.

Aturan asal branch ("`main` hanya dari `develop`", "`develop` tidak dari `main`") juga dijaga lewat persetujuan owner, karena ruleset GitHub tidak bisa membatasinya.

Claude Code tetap mengikuti tabel izin di [CLAUDE.md](../../CLAUDE.md#izin): merge dan push butuh persetujuan owner, kecuali yang tercakup izin tetap.
