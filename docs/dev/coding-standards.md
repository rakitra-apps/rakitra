# Standar kode

Aturan ini **wajib**. Lint dan CI menegakkan sebanyak mungkin aturan secara otomatis; sisanya diperiksa saat code review. Pengecualian hanya lewat ADR yang disetujui owner.

## Prinsip umum

1. **Benar, aman, lalu ringan, baru cepat.** Urutannya tidak bisa ditukar.
2. **Sederhana dan konkret.** Jangan membuat abstraksi sebelum ada kasus nyata kedua (`anti-over-abstraction`). Trait yang sudah ditetapkan di `docs/` (`RuntimeDriver`, `ServiceManager`, `DnsProvider`, …) adalah pengecualian karena kebutuhannya sudah jelas.
3. **Parse, jangan validasi.** Input dari luar (HTTP, IPC, file config, env, argumen CLI, respons API pihak ketiga) di-parse sekali di batas sistem menjadi tipe yang sudah tervalidasi. Kode di dalam hanya menerima tipe tervalidasi.
4. **Gagal dengan jelas.** Error menyebut apa yang gagal, konteksnya, dan (bila bisa) cara memperbaikinya. Tidak ada kegagalan yang diam-diam.
5. **Tidak ada kode mati, TODO tanpa issue, atau kode yang dikomentari.** `todo!()`, `unimplemented!()`, dan `dbg!()` dilarang di branch yang di-merge.
6. **Ukuran**: fungsi idealnya ≤ 50 baris, file ≤ 400 baris (di luar test). Lebih dari itu harus ada alasan di review.

## Rust

### Toolchain & workspace

- Edition 2024, `resolver = "3"`. Toolchain dipin di `rust-toolchain.toml`; `rust-version` (MSRV) dideklarasikan di workspace (minimal 1.100, agar dependency cooldown tersedia).
- Dependensi dideklarasikan sekali di `[workspace.dependencies]`; crate anggota memakai `dep.workspace = true`.
- `Cargo.lock` di-commit; CI selalu memakai `--locked`.
- Profil release: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"` untuk binary server, `strip = true`, dan `overflow-checks = true`, sehingga integer yang meluap menghentikan proses alih-alih membungkus diam-diam. `opt-level` (`3`, `"s"`, atau `"z"`) dipilih per binary berdasarkan benchmark RSS + latensi. Binary yang menyimpang dari `3` punya profil sendiri (`release-<nama>`, mewarisi `release`), dan keputusannya dicatat di tabel ini:

  | Binary | Profil | `opt-level` | Alasan (build musl statis, x86_64) |
  |---|---|---|---|
  | `rakitra-helper` | `release-helper` | `"z"` | Hanya melayani request jarang, jadi kecepatan tidak penting. Dibanding `3`: binary 1.058 → 874 KB, RSS idle 1.140 → 904 kB (dengan `overflow-checks`). Diukur 2026-12-10. |
  | `rakitrad` | `release` | `3` | Build musl x86_64 di CI 2026-12-10: binary 3385 KiB, RSS idle 3740 KiB, puncak 3980 KiB. Setelah login (2.5a, 2026-12-12): binary 4258 KiB. `"s"` memberi 2881 KiB, tetapi Argon2id ~20 % lebih lambat (override `opt-level` per package tidak berlaku di bawah `lto = "fat"`), jadi tetap `3` dan anggaran binary naik ke 5 MiB (keputusan owner). Setelah mesin deploy dan `rakitra-runtime` (3.3b, 2026-12-12): binary 5422 KiB, `"s"` 3686 KiB; owner kembali memilih `3` dan anggaran naik ke 6 MiB. Setelah upload (3.5a, 2026-12-14): binary 6222 KiB karena gzip dan tar ikut masuk; anggaran naik ke 7 MiB (keputusan owner). Setelah klien ACME (5.4d, 2026-12-20): binary 11576 KiB karena `instant-acme`, verifier sertifikat platform, dan `rcgen` ikut masuk; anggaran naik ke 12 MiB (keputusan owner). Akhir fase 1 (2026-12-25): binary 14401 KiB setelah worker dan DNS-01; `"s"` memberi 9317 KiB. Mengikuti pilihan owner sebelumnya, tetap `3` dan anggaran naik ke 15 MiB (diputuskan Claude atas delegasi owner). Anggaran RSS 25 MiB. |
  | `rakitra-proxy` | – | – | Diputuskan saat binary-nya ada, dengan benchmark latensi. |

### Lint workspace

Konfigurasi minimal di `Cargo.toml` root:

```toml
[workspace.lints.rust]
unsafe_code = "forbid"
missing_docs = "warn"
unreachable_pub = "warn"
unused_must_use = "deny"
unexpected_cfgs = "deny"

[workspace.lints.clippy]
correctness = { level = "deny", priority = -1 }
suspicious  = { level = "warn", priority = -1 }
style       = { level = "warn", priority = -1 }
complexity  = { level = "warn", priority = -1 }
perf        = { level = "warn", priority = -1 }
pedantic    = { level = "warn", priority = -1 }
# pedantic yang terlalu bising dimatikan satu per satu dengan alasan, bukan seluruh grup
unwrap_used = "deny"
expect_used = "warn"            # boleh hanya untuk invariant, dengan pesan yang menjelaskannya
panic = "deny"
todo = "deny"
unimplemented = "deny"
dbg_macro = "deny"
print_stdout = "deny"           # binary CLI memakai modul output khusus
print_stderr = "deny"
indexing_slicing = "deny"       # pakai .get() / iterator
arithmetic_side_effects = "warn" # deny di crate parser, auth, crypto, ipc, proxy
as_conversions = "warn"         # pakai From / TryFrom
mem_forget = "deny"
exit = "deny"                   # hanya main() boleh menentukan exit code
large_futures = "warn"
await_holding_lock = "deny"
```

- CI menjalankan dengan `CARGO_BUILD_WARNINGS=deny`, jadi semua warning = gagal.
- Mematikan lint untuk satu item memakai `#[expect(lint, reason = "...")]`, **bukan** `#[allow]`. `#[allow]` tanpa alasan ditolak di review.
- Di modul test (`#[cfg(test)]`), `unwrap_used`, `expect_used`, `panic`, dan `indexing_slicing` boleh dilonggarkan lewat `clippy.toml` (`allow-unwrap-in-tests = true`, dst.).

### Error handling

- Crate di `crates/`: error bertipe dengan `thiserror`, satu enum error per domain, varian yang spesifik. Sumber error disimpan (`#[source]`).
- Binary di `bins/`: boleh `anyhow` di lapisan paling luar, dengan `.context()` di setiap `?` yang melewati batas I/O.
- Dilarang: `unwrap()` di kode produksi, `expect()` untuk error yang bisa terjadi (I/O, jaringan, input), membuang error dengan `let _ =` tanpa komentar alasan, `panic!` untuk input pengguna.
- Pesan error huruf kecil, tanpa titik di akhir, dan tidak memuat secret.
- Error yang dikirim ke klien API tidak membocorkan detail internal (path, query SQL, stack). Detail lengkap hanya di log server dengan request ID yang sama.

### Tipe

- ID dibungkus newtype (`AppId`, `UserId`, `ServerId`), tidak pernah `String`/`Uuid` mentah di API internal.
- Nilai dengan aturan (domain, port, nama app, ukuran memori, durasi) memakai newtype yang hanya bisa dibuat lewat konstruktor yang memvalidasi (`TryFrom`/`FromStr`).
- State yang saling eksklusif memakai enum, bukan beberapa `bool`.
- `match` pada enum milik sendiri harus exhaustive, tanpa `_ =>`.
- Struct untuk config, IPC, dan request API: `#[serde(deny_unknown_fields)]` dan validasi lewat `#[serde(try_from = "...")]`.
- Aritmetika yang bisa overflow memakai `checked_*`/`saturating_*` secara eksplisit.

### Async & konkurensi

- Runtime Tokio. Untuk server kecil: `current_thread` atau multi-thread dengan jumlah worker kecil, dipilih per binary lewat benchmark.
- Lock (`Mutex`/`RwLock`) tidak boleh dipegang melewati `.await`.
- Semua channel **bounded**. Antrian tanpa batas dilarang.
- Setiap task yang di-spawn punya pemilik (`JoinSet`/`TaskTracker`) dan berhenti lewat `CancellationToken` saat shutdown.
- Pekerjaan CPU berat atau I/O blocking memakai `spawn_blocking`.
- Setiap operasi jaringan dan I/O eksternal punya **timeout**.
- Future di `select!` harus cancel-safe; kalau tidak, didokumentasikan dan ditangani.

### Keamanan dalam kode

- Secret dibungkus `secrecy::SecretString`/`SecretBox`; tidak pernah di-`Debug`, di-log, atau masuk pesan error.
- Perbandingan token/hash memakai constant-time (`ctutils` dari RustCrypto).
- Tidak ada kriptografi buatan sendiri. Hanya RustCrypto/`aws-lc-rs`/`rustls` dan crate yang disetujui owner (lewat ADR atau rencana langkah). Yang sudah disetujui:
  - untuk secret ([ADR 0008](../adr/0008-secret-encryption.md)): `chacha20poly1305`, `hkdf`, `sha2`, `zeroize`, `secrecy`, dan `getrandom`, dipakai di `rakitra-crypto`;
  - untuk login (langkah 2.1, disetujui owner 2026-12-11): `argon2` (beserta `blake2` dan `base64ct` yang ditariknya; `blake2` dicantumkan langsung hanya untuk menyalakan fitur `zeroize`), `hmac`, `sha1`, `ctutils`, dan `unicode-normalization` (NFKC untuk password, beserta `tinyvec` yang ditariknya), dipakai di `rakitra-auth`, bersama `sha2`, `zeroize`, `secrecy`, dan `getrandom` dari daftar di atas. TOTP ditulis di atas HMAC-SHA1 RustCrypto mengikuti RFC 4226/6238 dan dites dengan vektor uji kedua RFC itu;
  - untuk TLS ([ADR 0018](../adr/0018-proxy-tls.md)): `rustls` dengan `aws-lc-rs`, `tokio-rustls`, dan `rustls-webpki` (sudah ditarik `rustls`, dicantumkan langsung untuk memeriksa nama di sertifikat), dipakai di `rakitra-proxy`. `rcgen` hanya untuk test dan `rakitra-budget`. `x509-parser` (disetujui owner 2026-12-20) membaca nama dan kunci sertifikat tantangan TLS-ALPN-01 di `rakitra-proxy`: ekstensi `acmeIdentifier` bersifat *critical* (RFC 8737) dan `rustls-webpki` menolaknya. Jangan diganti dengan `rustls-webpki` lagi.
- Angka acak untuk keamanan hanya dari CSPRNG OS (`getrandom`/`OsRng`).
- **Tidak ada shell.** Proses eksternal dijalankan dengan `Command` + argumen terpisah, path absolut, environment yang dibersihkan. Interpolasi string ke perintah dilarang.
- Path dari input harus dinormalisasi dan dicek tetap berada di direktori yang diizinkan (cegah `..`, symlink, null byte). Operasi file sensitif memakai pola `openat`/`O_NOFOLLOW` untuk mencegah race TOCTOU.
- File berisi secret dibuat dengan mode 0600 sejak awal (bukan dibuat lalu di-`chmod`).
- SQL hanya lewat konstanta di `rakitra-db/src/sql.rs` dengan parameter `?N` (`rusqlite`, [ADR 0003](../adr/0003-rusqlite.md)), dan setiap konstanta di-`prepare` oleh test terhadap skema hasil migrasi.
- `rakitra-helper` menerima hanya enum request yang didefinisikan, memvalidasi ulang setiap field, dan tidak memiliki akses jaringan.

### Logging & observability

- `tracing` dengan field terstruktur (`info!(app_id = %id, "deploy started")`), bukan nilai yang diinterpolasi ke pesan.
- Library tidak memasang subscriber; hanya binary.
- Setiap request/operasi punya span dengan request ID.
- Error dicatat sekali, di tempat ia ditangani, lengkap dengan rantai sumbernya.
- Level: `error` = butuh tindakan, `warn` = anomali yang ditangani, `info` = peristiwa penting siklus hidup, `debug`/`trace` = diagnosis.

### Memori & performa

- Anggaran RAM di [02-runtime](../02-runtime.md#anggaran-resource) adalah requirement, bukan harapan.
- Pakai `&str`/`&[T]` di parameter, hindari `clone()` untuk menyenangkan borrow checker, alokasi dengan kapasitas bila ukurannya diketahui.
- Optimasi hanya berdasarkan profil/benchmark (`criterion`), dan hasilnya disertakan di PR.

### Dokumentasi kode

- Semua item publik punya doc comment. Kalimat pertama ≤ 15 kata, ringkasan.
- Fungsi yang bisa gagal punya bagian `# Errors`; yang bisa panic punya `# Panics`.
- Komentar menjelaskan **kenapa**, bukan apa. Ditulis dalam bahasa Inggris.

### Struktur

- `main.rs` tipis; logika di `lib.rs` agar bisa dites.
- Modul diorganisasi per fitur, bukan per jenis (`deploy/`, bukan `models/` + `services/`).
- Visibilitas sekecil mungkin: `pub(crate)` secara default.

Detail idiom Rust lainnya mengikuti skill `.claude/skills/rust-rules`. Kalau skill itu dan dokumen ini berbeda, dokumen ini yang berlaku.

## Svelte & TypeScript (web, site)

- Svelte 5 dengan runes (`$state`, `$derived`, `$effect`, `$props`). Store lama tidak dipakai untuk kode baru.
- TypeScript `strict: true`, `noUncheckedIndexedAccess: true`, `exactOptionalPropertyTypes: true`. `any` dilarang; `unknown` + narrowing.
- Client API digenerate dari OpenAPI. Tipe request/response tidak ditulis tangan.
- Data dari API divalidasi saat masuk (skema dari OpenAPI), bukan dipercaya begitu saja.
- `{@html}` dilarang. Pengecualian hanya untuk konten yang sudah disanitasi oleh fungsi yang disetujui, dengan komentar alasan.
- Tidak ada inline script/style yang melanggar CSP. Tidak ada `eval`/`new Function`.
- Warna, spasi, tipografi, dan radius hanya lewat design token ([07-web-ui-design](../07-web-ui-design.md#design-token)).
- Semua teks UI lewat katalog i18n.
- Tooling: `prettier`, `eslint` (dengan plugin svelte & aturan a11y), `svelte-check`, `stylelint`. Semua dengan nol warning.
- Package manager: `pnpm` dengan lockfile di-commit dan `--frozen-lockfile` di CI. Paket baru mengikuti cooldown 7 hari yang sama (`minimumReleaseAge`).

## Shell (installer)

- POSIX `sh` (bukan bash), karena harus jalan di Alpine.
- `set -eu`, semua variabel dikutip, lolos `shellcheck` tanpa peringatan.
- Installer hanya mengunduh, memverifikasi signature + checksum, lalu menyerahkan ke binary `rakitra`. Logika kompleks tidak ditulis di shell.
- Diuji di semua distro tier 1 & 2.

## Dependensi

Setiap dependensi baru adalah permukaan serangan dan beban memori.

- PR yang menambah dependensi wajib menjelaskan: kenapa dibutuhkan, alternatif yang dipertimbangkan, ukuran (jumlah transitive deps), lisensi, status pemeliharaan.
- `cargo deny` di CI:
  - **licenses**: hanya yang kompatibel dengan AGPL-3.0: MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib, Unicode-3.0, MPL-2.0, CC0-1.0, (OFL-1.1 untuk font). Lisensi lain butuh ADR. Satu pengecualian: NCSA untuk `libfuzzer-sys` 0.4.13, yang hanya boleh dipakai `fuzz/` ([ADR 0005](../adr/0005-fuzzing-harness.md)).
  - **advisories**: deny untuk kerentanan & crate yang tidak dipelihara.
  - **bans**: tolak duplikasi versi crate besar; `openssl` dilarang (pakai `rustls`).
  - **sources**: hanya crates.io; dependensi git dilarang.
- Dependency cooldown 7 hari (`.cargo/config.toml`: `global-min-publish-age = "7 days"`). Perbaikan keamanan boleh melewati cooldown untuk satu paket secara eksplisit.
- Fitur default crate dimatikan bila tidak dibutuhkan (`default-features = false`).
- Update dependensi dilakukan di branch tersendiri (`feature/deps-<tanggal>`), tidak dicampur dengan perubahan lain.
