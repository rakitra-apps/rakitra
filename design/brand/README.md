# Spesifikasi file logo Rakitra

Daftar lengkap file SVG logo yang dibutuhkan Rakitra: panel (Web UI), situs `rakitra.app`, dokumentasi, favicon, ikon aplikasi, dan gambar media sosial. Desain mengikuti `referensi/Rakitra · Sistem logo.pdf` dan `referensi/Rakitra · Panduan identitas.pdf`.

Simpan semua file di folder ini (`design/brand/`) dengan **nama dan struktur persis seperti di bawah**. Format lain (PNG, ICO) tidak perlu dibuat manual karena digenerate otomatis saat build ([bagian akhir](#yang-digenerate-otomatis)).

## Warna

| Nama | Hex |
|---|---|
| Oranye utama | `#FF9100` |
| Oranye gelap | `#A64B00` |
| Arang | `#1F2024` |
| Putih | `#FFFFFF` |
| Hitam | `#000000` |

## Daftar file (26 SVG)

### 1. Simbol (`symbol/`)

Simbol saja, tanpa wordmark. Di-crop rapat ke bentuk simbol, tanpa latar.

| File | Warna simbol | Dipakai untuk |
|---|---|---|
| `symbol/symbol.svg` | `fill="currentColor"` (warna diatur CSS) | Ikon inline di panel: sidebar yang diciutkan, loading, header ringkas |
| `symbol/symbol-orange.svg` | `#FF9100` | Di atas latar gelap |
| `symbol/symbol-dark-orange.svg` | `#A64B00` | Di atas latar terang |
| `symbol/symbol-charcoal.svg` | `#1F2024` | Di atas latar oranye |
| `symbol/symbol-black.svg` | `#000000` | Cetak satu warna, stempel |
| `symbol/symbol-white.svg` | `#FFFFFF` | Di atas latar gelap/foto, monokrom |

### 2. Logo horizontal (`horizontal/`)

Simbol di kiri + wordmark di kanan. Di-crop rapat, tanpa latar.

| File | Simbol | Wordmark | Dipakai untuk |
|---|---|---|---|
| `horizontal/logo-horizontal-light.svg` | `#A64B00` | `#1F2024` | Header tema terang, dokumen, situs |
| `horizontal/logo-horizontal-dark.svg` | `#FF9100` | `#FFFFFF` | Dashboard tema gelap, layar masuk |
| `horizontal/logo-horizontal-on-orange.svg` | `#1F2024` | `#1F2024` | Di atas bidang oranye |
| `horizontal/logo-horizontal-black.svg` | `#000000` | `#000000` | Cetak satu warna |
| `horizontal/logo-horizontal-white.svg` | `#FFFFFF` | `#FFFFFF` | Latar gelap atau foto yang tenang |

### 3. Logo vertikal (`vertical/`)

Simbol di atas, wordmark di bawah, rata tengah. Di-crop rapat, tanpa latar.

| File | Simbol | Wordmark | Dipakai untuk |
|---|---|---|---|
| `vertical/logo-vertical-light.svg` | `#A64B00` | `#1F2024` | Ruang sempit, layar masuk tema terang |
| `vertical/logo-vertical-dark.svg` | `#FF9100` | `#FFFFFF` | Ruang sempit, layar masuk tema gelap |
| `vertical/logo-vertical-on-orange.svg` | `#1F2024` | `#1F2024` | Di atas bidang oranye |
| `vertical/logo-vertical-black.svg` | `#000000` | `#000000` | Cetak satu warna |
| `vertical/logo-vertical-white.svg` | `#FFFFFF` | `#FFFFFF` | Latar gelap atau foto yang tenang |

### 4. Wordmark (`wordmark/`)

Tulisan "Rakitra" (Outfit) saja. Di-crop rapat, tanpa latar.

| File | Warna | Dipakai untuk |
|---|---|---|
| `wordmark/wordmark-charcoal.svg` | `#1F2024` | Latar terang dan latar oranye |
| `wordmark/wordmark-white.svg` | `#FFFFFF` | Latar gelap |
| `wordmark/wordmark-black.svg` | `#000000` | Cetak satu warna |

### 5. Ikon aplikasi (`app-icon/`)

Simbol arang di bidang oranye `#FF9100` dengan sudut membulat, seperti di Sistem logo. Kanvas persegi.

| File | Kanvas (viewBox) | Catatan | Dipakai untuk |
|---|---|---|---|
| `app-icon/app-icon.svg` | `0 0 1024 1024` | Master. Bidang oranye dengan sudut membulat memenuhi kanvas | Sumber semua ikon PNG, favicon SVG, ikon aplikasi `rakitra-vpn` |
| `app-icon/app-icon-32.svg` | `0 0 32 32` | Versi yang disederhanakan untuk ukuran kecil: garis dipertebal, detail tipis dibuang, titik pada grid piksel utuh | Favicon 32 px, tab browser resolusi tinggi |
| `app-icon/app-icon-24.svg` | `0 0 24 24` | Sama, untuk 24 px | Ikon navigasi, toolbar |
| `app-icon/app-icon-16.svg` | `0 0 16 16` | Sama, untuk 16 px. **Wajib dicek di tab browser** | Favicon 16 px |
| `app-icon/app-icon-maskable.svg` | `0 0 1024 1024` | Bidang oranye **penuh sampai tepi, tanpa sudut membulat**. Simbol harus berada di dalam lingkaran tengah berdiameter 80 % kanvas (zona aman maskable). Sistem operasi yang memotong bentuknya | Ikon PWA / Android (maskable) |

### 6. Gambar media sosial (`social/`)

Kartu pratinjau saat tautan dibagikan. Latar arang `#1F2024` + logo horizontal versi gelap di tengah. Boleh ditambah tagline pendek bila diinginkan.

| File | Kanvas (viewBox) | Dipakai untuk |
|---|---|---|
| `social/og-image.svg` | `0 0 1200 630` | Open Graph / Twitter card untuk `rakitra.app` dan `docs.rakitra.app` |
| `social/github-social.svg` | `0 0 1280 640` | Social preview repository GitHub |

Jaga elemen penting tetap di area tengah (sekitar 80 % lebar), karena beberapa platform memotong tepinya.

## Aturan teknis untuk semua SVG

Aturan ini wajib karena file logo ikut di-embed ke panel yang memakai Content Security Policy ketat, dan akan dicek otomatis di CI.

**Bentuk**
1. Semua teks **dijadikan outline (path)**. Tidak boleh ada `<text>` atau referensi font.
2. `viewBox` wajib ada. Atribut `width`/`height` dihapus (ukuran diatur oleh CSS).
3. **Crop rapat** ke bentuk logo, tanpa ruang kosong tambahan, kecuali ikon aplikasi dan gambar sosial yang kanvasnya sudah ditentukan. Ruang aman (¼ tinggi simbol) diatur oleh layout, bukan di dalam file.
4. Warna memakai hex persis seperti tabel di atas, sebagai atribut `fill`. Tanpa gradient, shadow, blur, atau efek.
5. Simbol dan wordmark di semua varian harus memakai **path yang identik**; yang berbeda hanya warnanya. Proporsi dan jarak simbol ke wordmark sama di semua varian horizontal, begitu juga di semua varian vertikal.

**Keamanan (file ditolak CI bila melanggar)**
6. Tidak boleh ada `<script>`, atribut event (`onload`, `onclick`, …), `<foreignObject>`, atau `<a>`.
7. Tidak boleh ada gambar raster tersemat (`<image>`, data URI base64).
8. Tidak boleh ada referensi eksternal (`href="http…"`, `@import`, `url(http…)`).
9. Tidak boleh ada metadata editor (Illustrator, Figma, Inkscape: `<metadata>`, `sodipodi:*`, `inkscape:*`, `data-name`, komentar).

**Ukuran**
10. Dioptimasi (mis. SVGO, dengan `viewBox` tetap dipertahankan). Target ≤ 4 KB per file, kecuali gambar sosial.
11. Path digabung sebisa mungkin; jumlah titik seminimal mungkin tanpa mengubah bentuk.

## Sumber dan cara membuat ulang

Semua 26 SVG dibuat oleh `source/generate.py` dari geometri frame Figma *Rakitra · Sistem logo*. **Jangan mengedit SVG secara manual.** Ubah generator, lalu jalankan ulang dari root repo:

```bash
python3 -I design/brand/source/generate.py design/brand/source/wordmark-outline.txt design/brand
```

- **Simbol** disusun dari grid modul `m` dengan koordinat bulat (`viewBox 0 0 600 421`, `m = 100`). Bagian-bagiannya: bilah atas setinggi `m` dengan sudut kanan atas berjari-jari `m`, dua busur seperempat cincin (jari-jari luar `2,5m`, tebal `m`), dan dua blok kanan selebar `m` (tinggi `0,71m` dan `1,5m`). Ukurannya sama persis dengan Figma, yang memakai `m = 86/6` px.
- **Wordmark** adalah outline teks "Rakitra" (Outfit Regular) hasil ekspor Figma, disimpan di `source/wordmark-outline.txt` lalu dibulatkan ke 2 desimal.
- **Komposisi** horizontal dan vertikal memakai posisi dan skala dari Figma. Setiap file memakai path simbol dan path wordmark yang identik, ditempatkan lewat `transform`.
- **Ikon kecil** (16/24/32 px) memakai simbol yang disederhanakan agar tepat di grid piksel:

  | Kanvas | `m` | Busur (luar/dalam) | Blok atas | Ukuran simbol | Posisi | Radius bidang |
  |---|---|---|---|---|---|---|
  | 16 | 2 | 5 / 3 | 1 | 12 × 8 | (2, 4) | 4 |
  | 24 | 3 | 7 / 4 | 2 | 17 × 12 | (3, 6) | 5 |
  | 32 | 4 | 10 / 6 | 3 | 24 × 17 | (4, 8) | 7 |

  Di 24 px, busur dibulatkan ke 7 (seharusnya 7,5) agar tepi tidak jatuh di setengah piksel. Akibatnya simbol bergeser setengah piksel ke kiri.
- **Ikon maskable**: simbol berukuran sama dengan ikon master. Setengah diagonalnya 392,7 px, masih di dalam lingkaran aman berjari-jari 409,6 px.

## Yang digenerate otomatis

Kamu **tidak perlu** membuat file berikut. Semuanya dibuat oleh script build dari SVG di atas:

| Hasil | Sumber |
|---|---|
| `favicon.ico` (16, 32, 48 px) | `app-icon-16.svg`, `app-icon-32.svg`, `app-icon.svg` |
| `favicon.svg` | `app-icon.svg` |
| `apple-touch-icon.png` (180 px) | `app-icon.svg` |
| `icon-192.png`, `icon-512.png` | `app-icon.svg` |
| `icon-maskable-512.png` | `app-icon-maskable.svg` |
| `og-image.png`, `github-social.png` | `social/*.svg` |
| Ikon aplikasi `rakitra-vpn` (macOS `.icns`, Windows `.ico`) | `app-icon.svg` |

## Checklist penyerahan

- [x] 26 file SVG ada dengan nama dan folder sesuai daftar
- [x] Semua teks sudah outline, tanpa `<text>`
- [x] Ada `viewBox`, tanpa `width`/`height`
- [x] Warna sesuai tabel, tanpa efek
- [x] Bersih dari script, raster, referensi eksternal, dan metadata editor
- [ ] `app-icon-16.svg` sudah dicek terbaca di tab browser (menunggu owner)
- [x] Simbol pada `app-icon-maskable.svg` berada di dalam lingkaran 80 %
