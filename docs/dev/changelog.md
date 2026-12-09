# Kebijakan changelog

**Setiap perubahan apa pun wajib tercatat di `CHANGELOG.md`**: fitur, perbaikan, refactor, test, CI, dependensi, dokumentasi, desain. Tidak ada pengecualian dan tidak ada label "skip changelog".

## Format

Mengikuti [Keep a Changelog 1.1.0](https://keepachangelog.com/id-ID/1.1.0/) dan [SemVer](https://semver.org/lang/id/). Judul kategori memakai bahasa Inggris (agar bisa dibaca tooling); isi entri memakai Bahasa Indonesia.

| Kategori | Untuk |
|---|---|
| `Added` | Fitur atau kemampuan baru |
| `Changed` | Perubahan perilaku yang sudah ada |
| `Deprecated` | Fitur yang akan dihapus di versi mendatang |
| `Removed` | Fitur yang dihapus |
| `Fixed` | Perbaikan bug |
| `Security` | Perbaikan atau penguatan keamanan |
| `Internal` | Perubahan yang tidak terlihat pengguna: refactor, test, CI, tooling, dokumentasi pengembang. (Tambahan dari Rakitra, di luar 6 kategori standar.) |

Kategori yang kosong tidak ditulis.

## Bentuk entri

```markdown
- **<scope>**: <apa yang berubah>. <kenapa / dampaknya bagi pengguna>. (<PR atau branch>)
```

Contoh:

```markdown
### Added
- **proxy**: dukungan DNS-01 untuk Cloudflare, sehingga sertifikat wildcard bisa diterbitkan tanpa membuka port 80. (#42)

### Changed
- **cli**: **BREAKING** `rakitra env list` kini menyembunyikan nilai secara default; gunakan `--reveal` (butuh re-auth). Migrasi: script yang membaca nilai env harus menambahkan `--reveal`. (#57)

### Security
- **auth**: respons login gagal kini identik untuk user yang ada maupun tidak, untuk mencegah enumerasi akun. Terdampak: v0.2.0–v0.2.3. (GHSA-xxxx-xxxx-xxxx, #61)

### Internal
- **ci**: mutation testing (`cargo-mutants`) dijalankan untuk crate yang berubah di setiap PR. (feature/ci-mutants)
```

## Aturan isi

1. **Jelas tanpa membaca kode.** Orang yang tidak mengikuti PR harus paham apa yang berubah dan apa dampaknya. Dilarang: "fix bug", "update code", "misc", "perbaikan kecil", "refactor".
2. **Scope wajib**, memakai daftar scope di [gitflow](gitflow.md#commit).
3. **Breaking change** ditandai `**BREAKING**` dan wajib menyertakan langkah migrasi.
4. **Security** menyebut versi yang terdampak dan ID advisory bila ada.
5. **Rujukan** ke nomor PR; sebelum ada remote, ke nama branch.
6. Satu PR boleh punya beberapa entri, tetapi setiap entri berdiri sendiri.
7. Entri ditulis di PR yang sama dengan perubahannya, di bawah `## [Unreleased]`.

## Saat rilis

Di branch `release/X.Y.Z`, isi `[Unreleased]` dipindah ke `## [X.Y.Z] - YYYY-MM-DD`, lalu tautan perbandingan di bagian bawah file diperbarui. Catatan rilis (GitHub Release, situs) digenerate dari bagian ini, bukan ditulis ulang.

## Penegakan

`cargo xtask changelog <base>` (atau `just changelog`) menjalankan pemeriksaan ini secara lokal dan di CI. CI menolak PR yang:
- tidak mengubah `CHANGELOG.md`,
- menambah entri di luar `[Unreleased]`,
- mengubah entri versi yang sudah dirilis (kecuali koreksi salah ketik yang disetujui owner),
- memakai kategori di luar daftar di atas, atau entri tanpa scope.

Pemeriksaan yang sama juga menolak kategori ganda atau kosong dalam satu versi, entri di luar kategori, dan teks lepas di antara entri. Branch `release/*` menjalankannya dengan `--release`, yang mengizinkan isi `[Unreleased]` dipindah ke bagian versi baru.
