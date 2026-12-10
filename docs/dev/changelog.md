# Kebijakan changelog

`CHANGELOG.md` ditulis untuk **pengguna Rakitra**, bukan pengembang. Isinya hanya perubahan penting dan hal yang perlu mereka ketahui: fitur baru, perubahan perilaku, perbaikan bug yang pernah dirilis, dan masalah keamanan.

Perubahan yang tidak terasa oleh pengguna tidak dicatat: refactor, test, CI, tooling, dependensi, dan dokumentasi pengembang. Semua itu sudah tercatat di riwayat git dan PR.

## Format

Mengikuti [Keep a Changelog 1.1.0](https://keepachangelog.com/id-ID/1.1.0/) dan [SemVer](https://semver.org/lang/id/), dikelompokkan per versi rilis:

```markdown
## [Unreleased]

### Added
- …

## [0.1.0] - 2026-12-20

### Added
- …
```

Judul kategori memakai bahasa Inggris agar bisa dibaca tooling. Isi entri memakai Bahasa Indonesia.

| Kategori | Untuk |
|---|---|
| `Added` | Fitur atau kemampuan baru |
| `Changed` | Perubahan perilaku yang sudah ada |
| `Deprecated` | Fitur yang akan dihapus di versi mendatang |
| `Removed` | Fitur yang dihapus |
| `Fixed` | Perbaikan bug yang ada di versi yang sudah dirilis |
| `Security` | Perbaikan atau penguatan keamanan |

Kategori yang kosong tidak ditulis.

## Bentuk entri

Satu baris, satu kalimat dari sudut pandang pengguna, ditutup nomor PR:

```markdown
- <apa yang berubah dan dampaknya bagi pengguna>. (#<PR>)
```

Contoh:

```markdown
### Added
- Sertifikat wildcard lewat DNS-01 Cloudflare, tanpa membuka port 80. (#42)

### Changed
- **BREAKING** `rakitra env list` menyembunyikan nilai; pakai `--reveal` untuk melihatnya. (#57)

### Security
- Login gagal dijawab sama untuk user yang ada maupun tidak, agar akun tidak bisa ditebak. Terdampak v0.2.0–v0.2.3. (GHSA-xxxx-xxxx-xxxx, #61)
```

## Aturan isi

1. **Singkat dan jelas tanpa membaca kode.** Tulis apa yang berubah bagi pengguna, bukan bagaimana kodenya diubah. Dilarang: "fix bug", "update code", "misc", "refactor".
2. **Hanya yang dirilis yang diperbaiki.** Bug pada fitur yang belum pernah dirilis tidak masuk `Fixed`.
3. **Breaking change** diawali `**BREAKING**` dan menyebut langkah migrasinya.
4. **Security** menyebut versi yang terdampak dan ID advisory bila ada.
5. **Rujukan**: nomor PR (`#8`). Beberapa PR dipisah koma (`#5, #8`). Perubahan yang di-merge sebelum ada PR memakai hash commit pendek (`deea72f`).
6. Entri ditulis di PR yang sama dengan perubahannya, di bawah `## [Unreleased]`. Apakah sebuah PR perlu entri diputuskan saat review.

## Saat rilis

Di branch `release/X.Y.Z`, isi `[Unreleased]` dipindah ke `## [X.Y.Z] - YYYY-MM-DD`, lalu tautan perbandingan di bagian bawah file diperbarui. Catatan rilis (GitHub Release, situs) diambil dari bagian ini, bukan ditulis ulang.

## Penegakan

`cargo xtask changelog <base>` (atau `just changelog`) memeriksa format secara lokal dan di CI. CI menolak changelog yang:
- tidak diawali `## [Unreleased]`, atau judul versinya bukan `## [X.Y.Z] - YYYY-MM-DD`;
- memakai kategori di luar daftar di atas, kategori ganda atau kosong dalam satu versi;
- punya entri di luar kategori, entri lebih dari satu baris, entri tanpa rujukan, atau teks lepas di antara entri;
- mengubah atau menghapus bagian versi yang sudah dirilis (kecuali koreksi salah ketik yang disetujui owner).

Branch `release/*` menjalankannya dengan `--release`, yang mengizinkan isi `[Unreleased]` dipindah ke bagian versi baru.
