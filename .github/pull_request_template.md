## Ringkasan

<!-- Apa yang berubah dan kenapa. Rujuk issue / ADR. -->

Closes #

## Jenis perubahan

- [ ] feat
- [ ] fix
- [ ] security
- [ ] refactor / perf
- [ ] docs / design
- [ ] test / ci / build / deps
- [ ] **BREAKING CHANGE** (sertakan langkah migrasi)

## Matriks kasus test

<!-- Kategori dari docs/dev/testing.md#katalog-kasus-aneh: dites atau tidak relevan (dengan alasan). -->

| Kategori | Status | Catatan |
|---|---|---|
| Positif | | |
| Negatif (semua varian error) | | |
| Batas | | |
| … | | |

## Hasil gate

- test: X lulus / 0 gagal
- coverage: line X % · region X % · function X %
- mutation: X tertangkap / 0 selamat
- clippy / fmt / deny / lint web: hijau

## Review mandiri

<!-- Temuan dengan label 🔴 🟡 🟢 💡 dan statusnya. -->

## Review independen

<!-- Wajib untuk kode sensitif (lihat docs/dev/code-review.md#3-review-independen-kode-sensitif). -->

- [ ] Tidak diperlukan
- [ ] Sudah dilakukan, temuan:

## Dampak

- Keamanan:
- RAM / ukuran binary (sebelum → sesudah):
- Kompatibilitas (API, IPC, skema DB, `rakitra.toml`):

## Checklist

- [ ] `CHANGELOG.md` diperbarui bila ada perubahan yang perlu diketahui pengguna
- [ ] `docs/` diperbarui / ADR dibuat bila perlu
- [ ] Commit berformat Conventional Commits dan punya `Signed-off-by`
- [ ] Fitur tersedia di CLI, TUI, dan Web UI (atau dicatat di roadmap)
