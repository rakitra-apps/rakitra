# 07 · Web UI design

The web UI is planned for Phase 2 and does not exist yet. This page is the design it will follow. The design tokens already exist and are already used by the tooling.

Sources (in `referensi/`, written in Indonesian):

| File | Contents |
|---|---|
| `Rakitra · Panduan identitas.pdf` | Identity guide: logo, typography and **shadcn/ui colour roles** (light and dark). The main reference |
| `Rakitra · Foundations.pdf` | Status colours, type scale, spacing, radius |
| `Rakitra · Sistem logo.pdf` | Logo system: composition, variants and usage guidelines |

This document turns those three references into implementation rules. If a PDF changes, update this document in the same pull request. If two PDFs disagree, the identity guide wins.

## Stack

- SvelteKit (Svelte 5, runes) with `adapter-static`, embedded into `rakitrad` with `rust-embed`, precompressed (gzip and brotli). No Node runtime on the server.
- **Components follow shadcn/ui**, implemented with **shadcn-svelte** (the Svelte port of shadcn/ui, built on bits-ui). Components are copied into `web/src/lib/components/ui/` (not a runtime dependency), so they can be audited and adjusted.
- TypeScript `strict`, Tailwind CSS v4. Colour tokens use shadcn role names as CSS variables, so shadcn-svelte components use Rakitra's colours without changes.
- Self-hosted fonts (woff2, Latin subset, OFL licence): **Inter** and **IBM Plex Mono**. **Outfit** is only for the wordmark, which is used as SVG (text converted to outlines), so the panel does not need to load Outfit. No font CDN, for privacy, a strict CSP, and so the panel works on a server without internet access.
- Strict Content Security Policy: no inline scripts (`kit.csp` hash mode), no `unsafe-eval`, `frame-ancestors 'none'`.

## Design token

There is one source: `design/tokens.json`. From it, `cargo xtask tokens` generates:

- `web/src/lib/styles/tokens.css`: CSS variables with shadcn role names (`--primary`, `--background`, …) plus status tokens, for `:root` and `.dark`, and a Tailwind v4 `@theme inline` block (colours, fonts, text sizes, spacing, radius);
- `crates/rakitra-tokens/src/lib.rs`: colour constants for the TUI (see [TUI](#tui)).

Neither file is edited by hand. `just tokens` (also in CI) checks `design/tokens.json`: all required roles exist, token names are lowercase words joined by `-`, `use` texts are one line, font names contain only letters, digits, spaces and `-` (they are all written into CSS and Rust as they are), values are `#RRGGBB` or `oklch(L C H)`, derived roles (`same-as`) have no cycles, the contrast of every pair meets the WCAG minimum, and the spacing and radius scales are valid. The check also fails if the generated files differ from a fresh generation from `design/tokens.json`.

Components **may not** use colour, font size, spacing or radius values directly. Everything goes through tokens. Lint (stylelint and ESLint) rejects raw hex or `px` values in components.

### Colour: shadcn/ui roles

From the identity guide:

| Role | Light | Dark | Use |
|---|---|---|---|
| `primary` | `#FF9100` | `#FF9100` | Primary actions (primary button, active element) |
| `primary-foreground` | `#1F2024` | `#1F2024` | Text and icons on `primary` |
| `background` | `#F6F7FA` | `#15161A` | Page background (canvas) |
| `foreground` | `#1F2024` | `#F4F5F8` | Main text |
| `card` | `#FFFFFF` | `#1F2024` | Card and panel surfaces |
| `muted` | `#EEF0F4` | `#292B31` | Secondary background: row hover, table header, inline code |
| `muted-foreground` | `#555D6D` | `#B3BAC8` | Secondary text: descriptions, small labels, metadata |
| `border` | `#D7DAE2` | `#414550` | Dividers, card edges |
| `ring` | `#A64B00` | `#FFAE48` | Focus ring |

Derived roles that shadcn-svelte needs but the PDF does not list. Their values map to the roles above, **without new colours**:

| Role | Value |
|---|---|
| `card-foreground`, `popover-foreground`, `secondary-foreground`, `accent-foreground` | = `foreground` |
| `popover` | = `card` |
| `secondary`, `accent` | = `muted` |
| `input` | = `border` (shadcn/ui convention, see [shadcn standard](#shadcnui-standard)) |
| `destructive` | = `status-offline` |
| `destructive-foreground` | Light: `#FFFFFF` · Dark: `#1F2024` |
| `sidebar`, `sidebar-foreground`, `sidebar-primary`, `sidebar-border`, `sidebar-ring` | = `card`, `foreground`, `primary`, `border`, `ring` |
| `sidebar-primary-foreground`, `sidebar-accent`, `sidebar-accent-foreground` | = `primary-foreground`, `accent`, `accent-foreground` |

Hover, pressed, disabled and modal overlay states follow the shadcn-svelte defaults (opacity variations of the roles above), not new colours.

### Colour: status and brand

From the Foundations and logo system documents. These are not shadcn roles, so they are separate tokens:

| Token | Meaning | Light | Dark |
|---|---|---|---|
| `status-online` | Online, healthy, succeeded | `#176540` | `#86E3AC` |
| `status-warning` | Needs attention | `#725900` | `#F8D975` |
| `status-offline` | Offline, failed, destructive | `#9D262D` | `#FFA2A7` |
| `status-info` | Information | `#23579B` | `#A5C9FF` |
| `brand-symbol` | Logo symbol, and orange text or icons on theme backgrounds | `#A64B00` | `#FF9100` |
| `charcoal` | Charcoal: dark background, wordmark | `#1F2024` | `#1F2024` |
| `white` | White: light background, inverted wordmark | `#FFFFFF` | `#FFFFFF` |

### Colour rules

1. **Orange marks the primary action; surfaces and text stay neutral.** At most one `primary` button per view area.
2. **Text on `#FF9100` is always charcoal** (`primary-foreground`, contrast 7.2:1). White text on orange (2.3:1) is forbidden.
3. **Orange text and links in the light theme use `#A64B00`**, not `#FF9100`.
4. **Status is separate from brand orange.** Orange is never used to mark a problem.
5. **Status always has a label**, not only colour: a dot or icon plus text ("Online", "Needs attention", "Offline", "Info").
6. Every text and background pair is tested against WCAG 2.2 AA in CI (`just tokens`). The tested pairs are listed under `contrast` in `design/tokens.json`.

### Kontras terukur

Measured contrast, calculated with the WCAG 2.x formula (target: text ≥ 4.5:1; UI components ≥ 3:1).

| Pair | Light | Dark |
|---|---|---|
| `foreground` on `background` / `card` / `muted` | 15.2 / 16.3 / 14.3 | 16.6 / 14.9 / 13.0 |
| `muted-foreground` on `background` / `card` / `muted` | 6.2 / 6.6 / 5.8 | 9.3 / 8.4 / 7.3 |
| `primary-foreground` on `primary` | 7.2 | 7.2 |
| `ring` on `background` / `card` | 5.4 / 5.8 | 9.8 / 8.8 |
| Status (online / warning / offline / info) on `card` | 7.1 / 6.7 / 7.6 / 7.2 | 10.5 / 11.8 / 8.5 / 9.6 |
| `destructive-foreground` on `destructive` | 7.6 | 8.5 |
| `border` on `background` / `card` | **1.3 / 1.4** | **1.9 / 1.7** |

All text pairs pass AA. `border` is below 3:1. That is enough for decorative lines (dividers, card edges). For interactive controls, Rakitra follows the [shadcn/ui standard](#shadcnui-standard): inputs keep `input` = `border`, combined with an always visible label and the `ring` focus ring (≥ 5.4:1).

### Typography

| Token | Use | Font · size/line height |
|---|---|---|
| `type-title` | Page title ("Server overview") | Inter Semibold · 32/40 |
| `type-section` | Section title ("Infrastructure status") | Inter Semibold · 22/28 |
| `type-body` | Body text | Inter Regular · 14/20 |
| `type-label` | Buttons, action labels ("Add server") | Inter Semibold · 14 |
| `type-mono` | Technical data: IP, hostname, port, hash, ID, path, log excerpts (`10.24.8.16 / prod-jkt-01`) | IBM Plex Mono Regular · 12/16 |
| none | Wordmark | Outfit (inside the logo files only) |

Technical values that can be copied (IPs, token ids, commands) always use `type-mono` and have a copy button.

### Spacing and radius

- Spacing scale: `4 · 8 · 12 · 16 · 20 · 24 · 32 · 40 · 48` (px). Values outside the scale may not be used.
- Radius: **8** controls (buttons, inputs), **12** cards, **16** panels, **999** badges. shadcn's `--radius` variable is 8 px, and derived values are adjusted so cards are 12 and panels 16.

## Logo

| Variant | When to use |
|---|---|
| Horizontal, on dark: `#FF9100` symbol with white wordmark | Dark theme dashboard, login screen |
| Horizontal, on light: `#A64B00` symbol with charcoal wordmark | Light theme header, documents |
| Vertical | Narrow space or centred composition |
| Wordmark only | When the name must appear without the symbol |
| App icon (charcoal symbol on an orange rounded square) | App icon, favicon, compact navigation |
| On orange | Charcoal logo |
| Monochrome black | Single colour print, stamps |
| Monochrome white | Dark backgrounds or calm photos |

**Guidelines**

- Clear space: at least ¼ of the symbol height on all sides.
- On busy photo backgrounds, place the logo on a charcoal or white field.
- Favicon and small icons (16, 24, 32 px): use the app icon, and test it in a browser tab at 16 px.
- The full list of SVG files needed, with their technical rules, is in [design/brand/README.md](../design/brand/README.md). Files are kept in `design/brand/` and copied to `web/static/brand/` at build time; PNG and ICO are generated automatically.

## Layout and components

- **Shell**: left sidebar (collapsible to icons), top bar with a server picker (multi-server) and project picker, command palette `⌘K` / `Ctrl+K`.
- **Density**: optimised for 1366 px laptop screens; compact tables. On mobile the focus is monitoring (status, logs, rollback), not full configuration.
- **Core components** (from shadcn-svelte where available): Button (default, secondary, outline, ghost, destructive), Input, Select, Switch, status Badge, Card, Table, Dialog, Sheet, Tabs, Tooltip, Toast (Sonner), Command (palette), Skeleton. Rakitra components: StatusBadge, LogViewer (mono, virtualised, pausable auto-scroll), CodeBlock with copy button, EmptyState.
- **Destructive actions** use the `destructive` variant and always need confirmation (for deletion: typing the resource name).
- **Realtime**: status and logs over SSE or WebSocket; a clearly visible connection indicator when the stream drops.
- **Footer**: Rakitra version and a "Source" link (AGPL-3.0 section 13 obligation).

## Accessibility

- Target WCAG 2.2 AA.
- Everything works with the keyboard; logical focus order; the focus ring (`ring`) is always visible.
- Respect `prefers-reduced-motion` and `prefers-color-scheme` (follows the system by default, can be changed manually).
- Tested automatically with axe in Playwright for every page ([dev/testing](dev/testing.md#web-ui)).

## i18n

All UI text goes through a translation catalogue. No hard-coded text in components. Numbers, dates and sizes (MB, GB) are formatted for the locale. English is the source language of the catalogue; other locales are optional translations.

## TUI

The TUI uses the same semantic tokens:

| Token | Truecolor | 16 colour fallback |
|---|---|---|
| `primary` | `#FF9100` | bright yellow |
| `muted-foreground` | dark value | gray |
| `status-online` | dark value | green |
| `status-warning` | dark value | yellow |
| `status-offline` | dark value | red |
| `status-info` | dark value | blue |

Status is always written as text (`● online`), so it stays readable with `NO_COLOR=1` or on a monochrome terminal.

These constants are in the `rakitra-tokens` crate (generated by `cargo xtask tokens`): each token is a `Color { rgb, ansi }`, for example `rakitra_tokens::STATUS_ONLINE`. The 16 colour fallback mapping is under `terminal` in `design/tokens.json`.

## shadcn/ui standard

Owner decision: **the UI follows the shadcn/ui and Tailwind CSS standard.** Rakitra fixes only the colour role values from the identity guide, the status tokens, typography, spacing and radius. Everything else uses the unmodified shadcn-svelte defaults:

- **Input**: `input` = `border`, following the shadcn convention. To stay accessible, every input must have a visible label (not only a placeholder), and the focus ring may not be removed.
- **Chart colours**: `chart-1` to `chart-5` use the default shadcn-svelte theme values for light and dark, as they are. They come from the [shadcn-svelte theming documentation](https://www.shadcn-svelte.com/docs/theming) (read 2026-12-10; the same for every base color) and are recorded in `design/tokens.json` as `oklch(…)`. They are not text and background pairs, so they are not part of the contrast test. A chart is never the only indicator of status: status is still shown by a labelled StatusBadge.
- **Component variants, hover, disabled, overlay, animation**: shadcn-svelte defaults.
- Departing from the shadcn defaults requires a pull request labelled `design`, approved by the owner.

## Open items

1. **Logo SVG files** are not in the repository yet. The specification for the 26 files needed is in [design/brand/README.md](../design/brand/README.md) (being prepared by the owner).
