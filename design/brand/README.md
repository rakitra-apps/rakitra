# Rakitra logo file specification

The complete list of SVG logo files Rakitra needs: the panel (Web UI), the `rakitra.app` website, documentation, favicon, app icons and social media images. The design follows `referensi/Rakitra · Sistem logo.pdf` (logo system) and `referensi/Rakitra · Panduan identitas.pdf` (identity guide).

Keep every file in this folder (`design/brand/`) with **exactly the names and structure below**. Other formats (PNG, ICO) do not need to be made by hand because they are generated during the build (see [Generated automatically](#generated-automatically)).

## Colours

| Name | Hex |
|---|---|
| Primary orange | `#FF9100` |
| Dark orange | `#A64B00` |
| Charcoal | `#1F2024` |
| White | `#FFFFFF` |
| Black | `#000000` |

## File list (26 SVG files)

### 1. Symbol (`symbol/`)

The symbol alone, without the wordmark. Cropped tightly to the symbol, no background.

| File | Symbol colour | Used for |
|---|---|---|
| `symbol/symbol.svg` | `fill="currentColor"` (colour set by CSS) | Inline icon in the panel: collapsed sidebar, loading, compact header |
| `symbol/symbol-orange.svg` | `#FF9100` | On dark backgrounds |
| `symbol/symbol-dark-orange.svg` | `#A64B00` | On light backgrounds |
| `symbol/symbol-charcoal.svg` | `#1F2024` | On orange backgrounds |
| `symbol/symbol-black.svg` | `#000000` | Single colour print, stamps |
| `symbol/symbol-white.svg` | `#FFFFFF` | On dark or photo backgrounds, monochrome |

### 2. Horizontal logo (`horizontal/`)

Symbol on the left, wordmark on the right. Cropped tightly, no background.

| File | Symbol | Wordmark | Used for |
|---|---|---|---|
| `horizontal/logo-horizontal-light.svg` | `#A64B00` | `#1F2024` | Light theme header, documents, website |
| `horizontal/logo-horizontal-dark.svg` | `#FF9100` | `#FFFFFF` | Dark theme dashboard, sign in screen |
| `horizontal/logo-horizontal-on-orange.svg` | `#1F2024` | `#1F2024` | On an orange area |
| `horizontal/logo-horizontal-black.svg` | `#000000` | `#000000` | Single colour print |
| `horizontal/logo-horizontal-white.svg` | `#FFFFFF` | `#FFFFFF` | Dark backgrounds or calm photos |

### 3. Vertical logo (`vertical/`)

Symbol on top, wordmark below, centred. Cropped tightly, no background.

| File | Symbol | Wordmark | Used for |
|---|---|---|---|
| `vertical/logo-vertical-light.svg` | `#A64B00` | `#1F2024` | Narrow spaces, light theme sign in screen |
| `vertical/logo-vertical-dark.svg` | `#FF9100` | `#FFFFFF` | Narrow spaces, dark theme sign in screen |
| `vertical/logo-vertical-on-orange.svg` | `#1F2024` | `#1F2024` | On an orange area |
| `vertical/logo-vertical-black.svg` | `#000000` | `#000000` | Single colour print |
| `vertical/logo-vertical-white.svg` | `#FFFFFF` | `#FFFFFF` | Dark backgrounds or calm photos |

### 4. Wordmark (`wordmark/`)

The word "Rakitra" (set in Outfit) only. Cropped tightly, no background.

| File | Colour | Used for |
|---|---|---|
| `wordmark/wordmark-charcoal.svg` | `#1F2024` | Light and orange backgrounds |
| `wordmark/wordmark-white.svg` | `#FFFFFF` | Dark backgrounds |
| `wordmark/wordmark-black.svg` | `#000000` | Single colour print |

### 5. App icon (`app-icon/`)

A charcoal symbol on an orange `#FF9100` area with rounded corners, as in the logo system. Square canvas.

| File | Canvas (viewBox) | Notes | Used for |
|---|---|---|---|
| `app-icon/app-icon.svg` | `0 0 1024 1024` | Master. The orange area with rounded corners fills the canvas | Source of all PNG icons, the SVG favicon and the `rakitra-vpn` app icon |
| `app-icon/app-icon-32.svg` | `0 0 32 32` | Simplified for small sizes: thicker strokes, thin details removed, points on whole pixels | 32 px favicon, high resolution browser tab |
| `app-icon/app-icon-24.svg` | `0 0 24 24` | Same, for 24 px | Navigation icons, toolbar |
| `app-icon/app-icon-16.svg` | `0 0 16 16` | Same, for 16 px. **Must be checked in a browser tab** | 16 px favicon |
| `app-icon/app-icon-maskable.svg` | `0 0 1024 1024` | Orange area **up to the edges, without rounded corners**. The symbol must sit inside the centre circle with a diameter of 80 % of the canvas (the maskable safe zone). The operating system cuts the shape | PWA and Android (maskable) icon |

### 6. Social media images (`social/`)

Preview cards shown when a link is shared. Charcoal `#1F2024` background with the dark version of the horizontal logo in the middle. A short tagline may be added.

| File | Canvas (viewBox) | Used for |
|---|---|---|
| `social/og-image.svg` | `0 0 1200 630` | Open Graph and Twitter card for `rakitra.app` and `docs.rakitra.app` |
| `social/github-social.svg` | `0 0 1280 640` | GitHub repository social preview |

Keep important elements in the central area (about 80 % of the width), because some platforms crop the edges.

## Technical rules for every SVG

These rules are mandatory because the logo files are also embedded in the panel, which uses a strict Content Security Policy, and they will be checked automatically in CI.

**Shape**

1. All text is **converted to outlines (paths)**. No `<text>` and no font references.
2. `viewBox` is required. The `width` and `height` attributes are removed (CSS sets the size).
3. **Crop tightly** to the logo shape with no extra space, except for app icons and social images, whose canvas is fixed. The clear space (¼ of the symbol height) is handled by the layout, not inside the file.
4. Colours use exactly the hex values above, as `fill` attributes. No gradients, shadows, blur or effects.
5. The symbol and wordmark use **identical paths** in every variant; only the colours differ. Proportions and the gap between symbol and wordmark are the same in all horizontal variants, and in all vertical variants.

**Security (CI rejects a file that breaks these)**

6. No `<script>`, event attributes (`onload`, `onclick`, …), `<foreignObject>` or `<a>`.
7. No embedded raster images (`<image>`, base64 data URIs).
8. No external references (`href="http…"`, `@import`, `url(http…)`).
9. No editor metadata (Illustrator, Figma, Inkscape: `<metadata>`, `sodipodi:*`, `inkscape:*`, `data-name`, comments).

**Size**

10. Optimized (for example with SVGO, keeping `viewBox`). Target 4 KB or less per file, except social images.
11. Paths are merged where possible, with as few points as possible without changing the shape.

## Source and regeneration

All 26 SVG files are produced by `source/generate.py` from the geometry of the Figma frame *Rakitra · Sistem logo*. **Do not edit the SVG files by hand.** Change the generator and run it again from the repository root:

```bash
python3 -I design/brand/source/generate.py design/brand/source/wordmark-outline.txt design/brand
```

- **Symbol**: built on a grid of modules `m` with integer coordinates (`viewBox 0 0 600 421`, `m = 100`). Its parts are a top bar of height `m` with a top right corner of radius `m`, two quarter ring arcs (outer radius `2.5m`, thickness `m`), and two blocks on the right of width `m` (heights `0.71m` and `1.5m`). The proportions match Figma exactly, which uses `m = 86/6` px.
- **Wordmark**: the outline of the text "Rakitra" (Outfit Regular) exported from Figma, stored in `source/wordmark-outline.txt` and rounded to 2 decimals.
- **Composition**: horizontal and vertical variants use the positions and scale from Figma. Every file uses the same symbol path and wordmark path, placed with `transform`.
- **Small icons** (16, 24 and 32 px) use a simplified symbol that lands exactly on the pixel grid:

  | Canvas | `m` | Arc (outer/inner) | Top block | Symbol size | Position | Area radius |
  |---|---|---|---|---|---|---|
  | 16 | 2 | 5 / 3 | 1 | 12 × 8 | (2, 4) | 4 |
  | 24 | 3 | 7 / 4 | 2 | 17 × 12 | (3, 6) | 5 |
  | 32 | 4 | 10 / 6 | 3 | 24 × 17 | (4, 8) | 7 |

  At 24 px the arc is rounded to 7 (it should be 7.5) so the edge does not fall on half a pixel. As a result the symbol shifts half a pixel to the left.
- **Maskable icon**: the symbol has the same size as in the master icon. Half of its diagonal is 392.7 px, still inside the safe circle of radius 409.6 px.

## Generated automatically

You do **not** need to make the following files. The build scripts create them all from the SVG files above:

| Output | Source |
|---|---|
| `favicon.ico` (16, 32, 48 px) | `app-icon-16.svg`, `app-icon-32.svg`, `app-icon.svg` |
| `favicon.svg` | `app-icon.svg` |
| `apple-touch-icon.png` (180 px) | `app-icon.svg` |
| `icon-192.png`, `icon-512.png` | `app-icon.svg` |
| `icon-maskable-512.png` | `app-icon-maskable.svg` |
| `og-image.png`, `github-social.png` | `social/*.svg` |
| `rakitra-vpn` app icons (macOS `.icns`, Windows `.ico`) | `app-icon.svg` |

## Delivery checklist

- [x] 26 SVG files exist with the listed names and folders
- [x] All text is converted to outlines, no `<text>`
- [x] `viewBox` present, no `width` or `height`
- [x] Colours match the table, no effects
- [x] No script, raster, external reference or editor metadata
- [ ] `app-icon-16.svg` checked for readability in a browser tab (waiting for the owner)
- [x] The symbol in `app-icon-maskable.svg` sits inside the 80 % circle
