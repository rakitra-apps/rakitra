# 07 · Desain Web UI

Sumber (di `referensi/`):

| File | Isi |
|---|---|
| `Rakitra · Panduan identitas.pdf` | Logo, tipografi, dan **peran warna shadcn/ui** (light & dark). Rujukan utama |
| `Rakitra · Foundations.pdf` | Warna status, skala tipografi, spasi, radius |
| `Rakitra · Sistem logo.pdf` | Komposisi, varian, dan pedoman pemakaian logo |

Dokumen ini mengubah ketiga referensi itu menjadi aturan implementasi. Kalau PDF diperbarui, perbarui dokumen ini di PR yang sama. Kalau dua PDF berbeda, Panduan identitas yang berlaku.

## Stack

- SvelteKit (Svelte 5, runes) + `adapter-static`, di-embed ke `rakitrad` dengan `rust-embed`, precompressed (gzip + brotli). Tidak ada runtime Node di server.
- **Komponen mengikuti shadcn/ui**, diimplementasikan dengan **shadcn-svelte** (port Svelte dari shadcn/ui, dibangun di atas bits-ui). Komponen disalin ke `web/src/lib/components/ui/` (bukan dependensi runtime), sehingga bisa diaudit dan disesuaikan.
- TypeScript `strict`, Tailwind CSS v4. Token warna memakai nama peran shadcn sebagai CSS variable, jadi komponen shadcn-svelte langsung memakai warna Rakitra tanpa diubah.
- Font di-host sendiri (woff2, subset Latin, lisensi OFL): **Inter** dan **IBM Plex Mono**. **Outfit** hanya untuk wordmark, dan wordmark dipakai sebagai SVG (teks sudah dijadikan outline), jadi panel tidak perlu memuat font Outfit. Tidak memakai CDN font, demi privasi, CSP ketat, dan agar panel tetap jalan di server tanpa akses internet.
- Content Security Policy ketat: tanpa inline script (`kit.csp` mode hash), tanpa `unsafe-eval`, `frame-ancestors 'none'`.

## Design token

Satu sumber: `design/tokens.json`. Dari file itu, `cargo xtask tokens` membuat:
- `web/src/lib/styles/tokens.css`: CSS variable dengan nama peran shadcn (`--primary`, `--background`, …) + token status, untuk `:root` dan `.dark`, ditambah `@theme inline` Tailwind v4 (warna, font, ukuran teks, spasi, radius)
- `crates/rakitra-tokens/src/lib.rs`: konstanta warna untuk TUI (lihat [TUI](#tui))

Kedua file itu tidak diedit dengan tangan. `just tokens` (juga di CI) memeriksa `design/tokens.json`: semua peran wajib ada, nama token berupa kata huruf kecil yang disambung `-`, teks `use` satu baris, nama font hanya huruf/angka/spasi/`-` (semuanya ditulis apa adanya ke CSS dan Rust), nilai berbentuk `#RRGGBB` atau `oklch(L C H)`, peran turunan (`same-as`) tidak berputar, kontras setiap pasangan memenuhi minimum WCAG, skala spasi dan radius valid. Pemeriksaan itu juga gagal kalau file hasilnya tidak sama dengan yang dibuat ulang dari `design/tokens.json`.

Komponen **dilarang** memakai nilai warna, ukuran font, spasi, atau radius secara langsung. Semuanya lewat token. Lint (stylelint + ESLint) menolak hex atau `px` mentah di komponen.

### Warna: peran shadcn/ui

Dari Panduan identitas:

| Peran | Terang | Gelap | Pemakaian |
|---|---|---|---|
| `primary` | `#FF9100` | `#FF9100` | Aksi utama (tombol primary, elemen aktif) |
| `primary-foreground` | `#1F2024` | `#1F2024` | Teks/ikon di atas `primary` |
| `background` | `#F6F7FA` | `#15161A` | Latar halaman (kanvas) |
| `foreground` | `#1F2024` | `#F4F5F8` | Teks utama |
| `card` | `#FFFFFF` | `#1F2024` | Permukaan kartu & panel |
| `muted` | `#EEF0F4` | `#292B31` | Latar sekunder: hover baris, header tabel, kode inline |
| `muted-foreground` | `#555D6D` | `#B3BAC8` | Teks sekunder: deskripsi, label kecil, metadata |
| `border` | `#D7DAE2` | `#414550` | Garis pemisah, tepi kartu |
| `ring` | `#A64B00` | `#FFAE48` | Focus ring |

Peran turunan yang dibutuhkan shadcn-svelte tetapi tidak tercantum di PDF. Nilainya dipetakan dari peran di atas, **tanpa warna baru**:

| Peran | Nilai |
|---|---|
| `card-foreground`, `popover-foreground`, `secondary-foreground`, `accent-foreground` | = `foreground` |
| `popover` | = `card` |
| `secondary`, `accent` | = `muted` |
| `input` | = `border` (konvensi shadcn/ui, lihat [standar shadcn](#standar-shadcnui)) |
| `destructive` | = `status-offline` |
| `destructive-foreground` | Terang: `#FFFFFF` · Gelap: `#1F2024` |
| `sidebar`, `sidebar-foreground`, `sidebar-primary`, `sidebar-border`, `sidebar-ring` | = `card`, `foreground`, `primary`, `border`, `ring` |
| `sidebar-primary-foreground`, `sidebar-accent`, `sidebar-accent-foreground` | = `primary-foreground`, `accent`, `accent-foreground` |

Hover, pressed, disabled, dan overlay modal mengikuti konvensi bawaan shadcn-svelte (variasi opacity dari peran di atas), bukan warna baru.

### Warna: status & merek

Dari Foundations dan Sistem logo. Bukan bagian peran shadcn, jadi ditambahkan sebagai token sendiri:

| Token | Makna | Terang | Gelap |
|---|---|---|---|
| `status-online` | Online / sehat / berhasil | `#176540` | `#86E3AC` |
| `status-warning` | Perlu perhatian | `#725900` | `#F8D975` |
| `status-offline` | Offline / gagal / destruktif | `#9D262D` | `#FFA2A7` |
| `status-info` | Informasi | `#23579B` | `#A5C9FF` |
| `brand-symbol` | Simbol logo & teks/ikon oranye pada latar tema | `#A64B00` | `#FF9100` |
| `charcoal` | Arang: latar gelap, wordmark | `#1F2024` | `#1F2024` |
| `white` | Putih: latar terang, wordmark invers | `#FFFFFF` | `#FFFFFF` |

### Aturan warna

1. **Oranye menandai aksi utama; permukaan dan teks tetap netral.** Maksimal satu tombol `primary` per area tampilan.
2. **Teks di atas `#FF9100` selalu arang** (`primary-foreground`, kontras 7,2:1). Teks putih di atas oranye (2,3:1) dilarang.
3. **Teks/link oranye di tema terang memakai `#A64B00`**, bukan `#FF9100`.
4. **Status terpisah dari oranye merek.** Oranye tidak pernah dipakai untuk menandai masalah.
5. **Status selalu memakai label**, bukan warna saja: titik/ikon + teks ("Online", "Perlu perhatian", "Offline", "Info").
6. Semua pasangan teks/latar diuji otomatis di CI terhadap WCAG 2.2 AA (`just tokens`). Pasangan yang diuji tercatat di bagian `contrast` pada `design/tokens.json`.

### Kontras terukur

Dihitung dengan rumus WCAG 2.x (target: teks ≥ 4,5:1; komponen UI ≥ 3:1).

| Pasangan | Terang | Gelap |
|---|---|---|
| `foreground` di `background` / `card` / `muted` | 15,2 / 16,3 / 14,3 | 16,6 / 14,9 / 13,0 |
| `muted-foreground` di `background` / `card` / `muted` | 6,2 / 6,6 / 5,8 | 9,3 / 8,4 / 7,3 |
| `primary-foreground` di `primary` | 7,2 | 7,2 |
| `ring` di `background` / `card` | 5,4 / 5,8 | 9,8 / 8,8 |
| Status (online / warning / offline / info) di `card` | 7,1 / 6,7 / 7,6 / 7,2 | 10,5 / 11,8 / 8,5 / 9,6 |
| `destructive-foreground` di `destructive` | 7,6 | 8,5 |
| `border` di `background` / `card` | **1,3 / 1,4** | **1,9 / 1,7** |

Semua pasangan teks lolos AA. `border` di bawah 3:1. Itu cukup untuk garis dekoratif (pemisah, tepi kartu), Untuk kontrol interaktif, Rakitra mengikuti standar shadcn/ui (lihat [standar shadcn](#standar-shadcnui)): input tetap memakai `input` = `border`, dikombinasikan dengan label yang selalu terlihat dan focus ring `ring` (≥ 5,4:1).

### Tipografi

| Token | Pemakaian | Font · ukuran/line-height |
|---|---|---|
| `type-title` | Judul halaman ("Ringkasan server") | Inter Semibold · 32/40 |
| `type-section` | Judul bagian ("Status infrastruktur") | Inter Semibold · 22/28 |
| `type-body` | Teks isi | Inter Regular · 14/20 |
| `type-label` | Tombol, label aksi ("Tambah server") | Inter Semibold · 14 |
| `type-mono` | Data teknis: IP, hostname, port, hash, ID, path, potongan log (`10.24.8.16 / prod-jkt-01`) | IBM Plex Mono Regular · 12/16 |
| — | Wordmark | Outfit (hanya di dalam file logo) |

Nilai teknis yang bisa disalin (IP, token ID, perintah) selalu memakai `type-mono` dan punya tombol salin.

### Spasi & radius

- Skala spasi: `4 · 8 · 12 · 16 · 20 · 24 · 32 · 40 · 48` (px). Nilai di luar skala tidak boleh dipakai.
- Radius: **8** kontrol (tombol, input), **12** kartu, **16** panel, **999** badge. Variabel `--radius` shadcn diset ke 8 px, dan turunannya disesuaikan agar kartu 12 dan panel 16.

## Logo

| Varian | Kapan dipakai |
|---|---|
| Horizontal · latar gelap: simbol `#FF9100` + wordmark putih | Dashboard tema gelap, layar masuk |
| Horizontal · latar terang: simbol `#A64B00` + wordmark arang | Header tema terang, dokumen |
| Vertikal | Ruang sempit atau komposisi terpusat |
| Wordmark saja | Saat nama perlu tampil tanpa simbol |
| Ikon aplikasi (simbol arang di bidang oranye, sudut membulat) | Ikon aplikasi, favicon, navigasi ringkas |
| Di atas oranye | Logo arang |
| Monokrom hitam | Cetak satu warna, stempel |
| Monokrom putih | Latar gelap atau foto yang tenang |

**Pedoman**
- Ruang aman: minimal ¼ tinggi simbol di semua sisi.
- Di latar foto yang ramai, beri logo bidang arang atau putih.
- Favicon & ikon ringkas (16, 24, 32 px): pakai ikon aplikasi, dan uji di tab browser pada ukuran 16 px.
- Daftar lengkap file SVG yang dibutuhkan, beserta aturan teknisnya, ada di [design/brand/README.md](../design/brand/README.md). File disimpan di `design/brand/` dan disalin ke `web/static/brand/` saat build; PNG/ICO digenerate otomatis.

## Tata letak & komponen

- **Shell**: sidebar kiri (bisa diciutkan ke ikon saja), top bar dengan pemilih server (multi-server) dan pemilih project, command palette `⌘K` / `Ctrl+K`.
- **Kepadatan**: dioptimalkan untuk layar laptop 1366 px; tabel padat. Di mobile, fokus pada pemantauan (status, log, rollback), bukan konfigurasi lengkap.
- **Komponen inti** (dari shadcn-svelte bila tersedia): Button (default/secondary/outline/ghost/destructive), Input, Select, Switch, Badge status, Card, Table, Dialog, Sheet, Tabs, Tooltip, Toast (Sonner), Command (palette), Skeleton. Komponen khusus Rakitra: StatusBadge, LogViewer (mono, virtualized, auto-scroll yang bisa dijeda), CodeBlock dengan tombol salin, EmptyState.
- **Aksi destruktif** memakai varian `destructive` dan selalu butuh konfirmasi (untuk penghapusan: mengetik nama resource).
- **Realtime**: status & log lewat SSE/WebSocket; indikator koneksi terlihat jelas saat stream terputus.
- **Footer**: versi Rakitra + tautan "Source" (kewajiban AGPL-3.0 pasal 13).

## Aksesibilitas

- Target WCAG 2.2 AA.
- Semua fungsi bisa dipakai dengan keyboard; urutan fokus logis; focus ring (`ring`) selalu terlihat.
- Hormati `prefers-reduced-motion` dan `prefers-color-scheme` (default mengikuti sistem, bisa diubah manual).
- Diuji otomatis dengan axe di Playwright untuk setiap halaman ([dev/testing](dev/testing.md#web-ui)).

## i18n

Semua teks UI lewat katalog terjemahan (Indonesia & Inggris sejak awal). Tidak ada teks hard-coded di komponen. Format angka, tanggal, dan ukuran (MB/GB) mengikuti locale.

## TUI

TUI memakai token semantik yang sama:

| Token | Truecolor | Fallback 16 warna |
|---|---|---|
| `primary` | `#FF9100` | kuning terang |
| `muted-foreground` | nilai gelap | abu-abu |
| `status-online` | nilai gelap | hijau |
| `status-warning` | nilai gelap | kuning |
| `status-offline` | nilai gelap | merah |
| `status-info` | nilai gelap | biru |

Status selalu ditulis sebagai teks (`● online`), sehingga tetap terbaca dengan `NO_COLOR=1` atau terminal monokrom.

Konstanta ini ada di crate `rakitra-tokens` (dibuat oleh `cargo xtask tokens`): setiap token berupa `Color { rgb, ansi }`, misalnya `rakitra_tokens::STATUS_ONLINE`. Pemetaan fallback 16 warna ada di bagian `terminal` pada `design/tokens.json`.

## Standar shadcn/ui

Keputusan owner: **UI mengikuti standar shadcn/ui + Tailwind CSS.** Yang ditetapkan Rakitra hanyalah nilai peran warna di Panduan identitas, token status, tipografi, spasi, dan radius. Selebihnya memakai bawaan shadcn-svelte tanpa diubah:

- **Input**: `input` = `border`, sesuai konvensi shadcn. Agar tetap aksesibel, setiap input wajib punya label yang terlihat (bukan hanya placeholder), dan focus ring tidak boleh dihilangkan.
- **Warna grafik**: `chart-1` … `chart-5` memakai nilai bawaan tema shadcn-svelte untuk light & dark, apa adanya. Nilainya diambil dari [dokumentasi theming shadcn-svelte](https://www.shadcn-svelte.com/docs/theming) (dibaca 2026-12-10; sama untuk setiap base color), lalu dicatat di `design/tokens.json` dalam bentuk `oklch(…)`. Karena bukan pasangan teks/latar, warna grafik tidak masuk uji kontras. Grafik tidak pernah menjadi satu-satunya penanda status: status tetap ditampilkan lewat StatusBadge berlabel.
- **Varian komponen, hover, disabled, overlay, animasi**: bawaan shadcn-svelte.
- Menyimpang dari bawaan shadcn hanya lewat PR berlabel `design` yang disetujui owner.

## Hal terbuka

1. **File SVG logo** belum ada di repo. Spesifikasi 26 file yang dibutuhkan: [design/brand/README.md](../design/brand/README.md) (sedang disiapkan owner).
