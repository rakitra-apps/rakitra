# 07 · Desain Web UI

Sumber: `referensi/Rakitra · Foundations.pdf` dan `referensi/Rakitra · Sistem logo.pdf`. Dokumen ini mengubah kedua referensi itu menjadi aturan implementasi. Kalau PDF diperbarui, perbarui dokumen ini di PR yang sama.

## Stack

- SvelteKit (Svelte 5, runes) + `adapter-static`, di-embed ke `rakitrad` dengan `rust-embed`, precompressed (gzip + brotli). Tidak ada runtime Node di server.
- TypeScript `strict`, Tailwind CSS v4 (`@theme` dari design token), komponen dasar dari bits-ui.
- Font di-host sendiri (woff2, subset Latin): **Inter** dan **IBM Plex Mono** (keduanya lisensi OFL). Tidak memakai CDN font, demi privasi, CSP ketat, dan agar panel tetap jalan di server tanpa akses internet.
- Content Security Policy ketat: tanpa inline script (`kit.csp` mode hash), tanpa `unsafe-eval`, `frame-ancestors 'none'`.

## Design token

Satu sumber: `design/tokens.json`. Dari file itu digenerate:
- `web/src/lib/styles/tokens.css` (CSS custom properties + `@theme` Tailwind)
- modul Rust untuk TUI (`crates/rakitra-core/src/theme.rs` atau crate TUI)

Komponen **dilarang** memakai nilai warna, ukuran font, spasi, atau radius secara langsung. Semuanya lewat token. Lint (stylelint + aturan ESLint) menolak hex atau `px` mentah di komponen.

### Warna

| Token | Makna | Light | Dark |
|---|---|---|---|
| `color.brand` | Oranye Rakitra: aksi utama, aksen merek | `#FF9100` | `#FF9100` |
| `color.brand-symbol` | Simbol logo & teks/ikon oranye pada latar tema | `#A64B00` | `#FF9100` |
| `color.canvas` | Latar halaman | `#F6F7FA` | `#15161A` |
| `color.text` | Teks utama | `#1F2024` | `#F4F5F8` |
| `color.status.online` | Online / sehat / berhasil | `#176540` | `#86E3AC` |
| `color.status.warning` | Perlu perhatian | `#725900` | `#F8D975` |
| `color.status.offline` | Offline / gagal / destruktif | `#9D262D` | `#FFA2A7` |
| `color.status.info` | Informasi | `#23579B` | `#A5C9FF` |
| `color.charcoal` | Arang: latar gelap, wordmark | `#1F2024` | `#1F2024` |
| `color.white` | Putih: latar terang, wordmark invers | `#FFFFFF` | `#FFFFFF` |

**Aturan warna**
1. **Oranye untuk aksi utama.** Maksimal satu tombol primary per area tampilan.
2. **Status selalu memakai label, bukan warna saja.** Badge status = titik/ikon + teks ("Online", "Perlu perhatian", "Offline", "Info").
3. **Bedakan aksen merek dari status peringatan.** Oranye merek tidak pernah dipakai untuk menandai masalah; peringatan memakai `color.status.warning`.
4. **Teks di atas oranye memakai arang (`#1F2024`), bukan putih.** Kontras arang di atas `#FF9100` ≈ 7,2:1 (lolos AA). Putih di atas `#FF9100` ≈ 2,3:1 (gagal), jadi dilarang.
5. **Teks/link oranye di tema terang memakai `#A64B00`** (kontras ≈ 5,8:1 di atas putih). `#FF9100` sebagai teks di latar terang dilarang. Di tema gelap, `#FF9100` di atas `#15161A` ≈ 8:1, boleh.
6. Semua pasangan teks/latar diuji otomatis di CI terhadap WCAG 2.2 AA (≥ 4,5:1 teks normal, ≥ 3:1 teks besar & komponen UI).

**Token yang belum ada di referensi** dan perlu dilengkapi di Foundations sebelum Web UI Fase 1 dibangun: teks sekunder, border/divider, surface kartu & panel (PDF memperlihatkan putih di tema terang dan arang di tema gelap), hover/pressed, disabled, focus ring, dan overlay modal. Sampai ditetapkan, Claude Code mengusulkan nilainya lewat PR yang ditandai `design`, dan owner yang menyetujui.

### Tipografi

| Token | Pemakaian | Font · ukuran/line-height |
|---|---|---|
| `type.title` | Judul halaman ("Ringkasan server") | Inter Semibold · 32/40 |
| `type.section` | Judul bagian ("Status infrastruktur") | Inter Semibold · 22/28 |
| `type.body` | Teks isi | Inter Regular · 14/20 |
| `type.label` | Tombol, label aksi ("Tambah server") | Inter Semibold · 14 |
| `type.mono` | Nilai teknis: IP, port, hash, ID, path, potongan log | IBM Plex Mono · 12/16 |

Nilai teknis yang bisa disalin (IP, token ID, perintah) selalu memakai `type.mono` dan punya tombol salin.

### Spasi & radius

- Skala spasi: `4 · 8 · 12 · 16 · 20 · 24 · 32 · 40 · 48` (px). Nilai di luar skala tidak boleh dipakai.
- Radius: **8** kontrol (tombol, input), **12** kartu, **16** panel, **999** badge.

## Logo

| Varian | Kapan dipakai |
|---|---|
| Horizontal · latar gelap: simbol `#FF9100` + wordmark putih | Dashboard tema gelap, layar masuk |
| Horizontal · latar terang: simbol `#A64B00` + wordmark arang | Header tema terang, dokumen |
| Vertikal | Ruang sempit atau komposisi terpusat |
| Wordmark saja | Saat nama perlu tampil tanpa simbol |
| Simbol saja | Ikon aplikasi, navigasi ringkas (sidebar yang diciutkan) |
| Di atas oranye | Logo arang |
| Monokrom hitam | Cetak satu warna, stempel |
| Monokrom putih | Latar gelap atau foto yang tenang |

**Pedoman**
- Ruang aman: minimal ¼ tinggi simbol di semua sisi.
- Di latar foto yang ramai, beri logo bidang arang atau putih.
- Favicon & ikon ringkas (16, 24, 32 px): pakai **simbol saja**, di bidang oranye dengan radius, dan uji di tab browser pada ukuran 16 px.
- File sumber SVG semua varian disimpan di `design/brand/` dan disalin ke `web/static/brand/` saat build. File SVG belum ada di repo; perlu diekspor dari file desain.

## Tata letak & komponen

- **Shell**: sidebar kiri (bisa diciutkan ke simbol saja), top bar dengan pemilih server (multi-server) dan pemilih project, command palette `⌘K` / `Ctrl+K`.
- **Kepadatan**: dioptimalkan untuk layar laptop 1366 px; tabel padat. Di mobile, fokus pada pemantauan (status, log, rollback), bukan konfigurasi lengkap.
- **Komponen inti**: Button (primary/secondary/ghost/danger), Input, Select, Switch, StatusBadge, Card, Panel, Table, LogViewer (mono, virtualized, auto-scroll yang bisa dijeda), CodeBlock dengan tombol salin, Toast, Modal konfirmasi (aksi destruktif wajib mengetik nama resource), EmptyState, Skeleton.
- **Aksi destruktif** memakai `color.status.offline` dan selalu butuh konfirmasi.
- **Realtime**: status & log lewat SSE/WebSocket; indikator koneksi terlihat jelas saat stream terputus.
- **Footer**: versi Rakitra + tautan "Source" (kewajiban AGPL-3.0 pasal 13).

## Aksesibilitas

- Target WCAG 2.2 AA.
- Semua fungsi bisa dipakai dengan keyboard; urutan fokus logis; focus ring selalu terlihat.
- Hormati `prefers-reduced-motion` dan `prefers-color-scheme` (default mengikuti sistem, bisa diubah manual).
- Diuji otomatis dengan axe di Playwright untuk setiap halaman ([dev/testing](dev/testing.md#web-ui)).

## i18n

Semua teks UI lewat katalog terjemahan (Indonesia & Inggris sejak awal). Tidak ada teks hard-coded di komponen. Format angka, tanggal, dan ukuran (MB/GB) mengikuti locale.

## TUI

TUI memakai token semantik yang sama:

| Token | Truecolor | Fallback 16 warna |
|---|---|---|
| `color.brand` | `#FF9100` | kuning terang |
| `color.status.online` | nilai dark theme | hijau |
| `color.status.warning` | nilai dark theme | kuning |
| `color.status.offline` | nilai dark theme | merah |
| `color.status.info` | nilai dark theme | biru |

Status selalu ditulis sebagai teks (`● online`), sehingga tetap terbaca dengan `NO_COLOR=1` atau terminal monokrom.
