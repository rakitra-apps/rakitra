# Aturan kolaborasi

Rakitra dikembangkan oleh **owner** bersama **Claude Code** sebagai pelaksana utama. Kontributor eksternal mengikuti aturan yang sama setelah repo dibuka untuk publik.

## Peran

| Peran | Tanggung jawab | Wewenang |
|---|---|---|
| **Owner** | Arah produk, prioritas, keputusan arsitektur & keamanan, persetujuan desain | Menyetujui/menolak PR, merge, rilis, ADR, dan izin tetap di `CLAUDE.md` |
| **Claude Code** | Merencanakan, menulis kode, test, dan dokumentasi; review mandiri; mengusulkan ADR; melaporkan hasil secara jujur | Bekerja di branch `feature/*` / `bugfix/*`; semua yang lain sesuai tabel izin di [CLAUDE.md](CLAUDE.md#izin) |
| **Kontributor eksternal** | Issue, diskusi, PR | Sama seperti Claude Code; PR mereka juga di-review Claude Code sebelum owner memutuskan |

## Siklus sebuah tugas

```
 Owner: permintaan / issue
        │
        ▼
 Claude Code: pahami → (ambigu? tanya) → (besar? rencana → persetujuan owner)
        │
        ▼
 Branch feature/* → test dulu → implementasi → CHANGELOG + docs
        │
        ▼
 Gate otomatis → review mandiri → (sensitif? review independen)
        │
        ▼
 Laporan / PR ke owner ──► setuju → merge (gitflow)
                       └─► minta perubahan → kembali ke implementasi
```

Rincian: [gitflow](docs/dev/gitflow.md), [testing](docs/dev/testing.md), [code review](docs/dev/code-review.md), [changelog](docs/dev/changelog.md).

## Aturan branch untuk kolaborator

Aturan ini berlaku untuk kontributor eksternal dan Claude Code. Owner tidak terikat aturan ini, supaya tetap leluasa bekerja dari CLI lokal: commit, merge, rilis, dan hotfix langsung.

- Default branch repository adalah `main`.
- Tidak ada commit atau push langsung ke `main` maupun `develop`.
- `develop` hanya menerima PR dari branch kerja (`feature/*`, `bugfix/*`), tidak pernah dari `main`.
- `main` hanya menerima merge dari `develop`, dan merge itu dilakukan owner saat rilis.
- Kolaborator tidak membuat `release/*`, `hotfix/*`, maupun tag. Kalau versi rilis butuh perbaikan mendesak, laporkan ke owner (untuk celah keamanan, lewat jalur di [Keamanan](#keamanan)); owner yang menangani hotfix.

Di GitHub, ruleset hanya melarang force-push dan penghapusan `main`/`develop`; aturan lain dijaga lewat persetujuan owner sebelum merge. Rinciannya ada di [gitflow](docs/dev/gitflow.md#proteksi-branch).

## Komunikasi

- Bahasa kerja dengan owner: Bahasa Indonesia.
- **Kejujuran laporan**: hasil gate ditulis apa adanya dengan angka yang sebenarnya. Langkah yang dilewati atau gagal disebut terang-terangan. Tidak ada klaim "selesai" tanpa Definition of Done terpenuhi.
- **Eskalasi segera** (jangan diputuskan sendiri) bila: permintaan bertentangan dengan `docs/`, ada trade-off keamanan, butuh dependensi baru, cakupan ternyata jauh lebih besar dari perkiraan, atau ditemukan bug/celah di luar tugas.
- **Satu pertanyaan, satu keputusan.** Pertanyaan ke owner disertai konteks singkat, pilihan, dan rekomendasi, supaya bisa dijawab tanpa membuka kode.
- Keputusan yang diambil di percakapan dan berdampak jangka panjang dicatat sebagai ADR atau diperbarui di `docs/`, bukan hanya diingat.

## Issue

Saat repo sudah di GitHub, setiap pekerjaan punya issue.

**Label**
- Jenis: `type:feature`, `type:bug`, `type:security`, `type:docs`, `type:chore`, `type:design`
- Area: `area:proxy`, `area:helper`, `area:rakitrad`, `area:cli`, `area:tui`, `area:web`, `area:vpn`, `area:installer`, `area:site`
- Prioritas: `p0` (darurat), `p1`, `p2`, `p3`
- Fase: `phase:0` … `phase:5`

**Issue yang baik** berisi: masalah atau kebutuhan, perilaku yang diharapkan, kriteria selesai, dan dokumen terkait.

## Keputusan

- Keputusan teknis penting → [ADR](docs/adr/README.md).
- Keputusan desain visual → PR berlabel `design` dengan tangkapan layar light & dark, disetujui owner.
- Keputusan produk → dicatat di [00-overview](docs/00-overview.md#keputusan) atau roadmap.

## Developer Certificate of Origin (DCO)

Setiap commit wajib memiliki baris `Signed-off-by: Nama <email>` (`git commit -s`). Dengan itu kontributor menyatakan berhak menyumbangkan kode tersebut di bawah AGPL-3.0 ([developercertificate.org](https://developercertificate.org/)). Commit yang dibuat Claude Code atas nama owner ditandatangani oleh owner dan menyertakan `Co-Authored-By` untuk Claude.

Kode yang disalin dari sumber lain wajib memiliki lisensi yang kompatibel dengan AGPL-3.0 dan dicantumkan sumbernya.

## Keamanan

Jangan melaporkan kerentanan lewat issue publik. Ikuti [SECURITY.md](SECURITY.md): GitHub Security Advisories atau `security@rakitra.app`.

## Perilaku

Diskusi berfokus pada kode dan keputusan, bukan pada orang. Kritik disertai alasan dan saran. Perbedaan pendapat diselesaikan dengan data (benchmark, test, referensi), dan bila tetap buntu, owner memutuskan.
