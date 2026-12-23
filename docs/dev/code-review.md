# Code review

Setiap perubahan, sekecil apa pun, melewati tiga lapis: **gate otomatis → review mandiri → persetujuan owner**. Kode yang menyentuh area sensitif mendapat satu lapis tambahan: review independen.

## Urutan kerja

Gate penuh dan review adalah langkah yang paling mahal. Sejak 2026-12-23 (keputusan owner) keduanya **tidak dijalankan per tugas atau per PR**, tetapi sekali di **akhir fase**, supaya pengembangan cepat dan hemat token.

1. **Selama bekerja** (setiap tugas dan PR di dalam fase): tulis test bersama kodenya, tetapi **jangan menjalankannya**. Hanya `cargo fmt` dan `cargo check -p <crate>` (kompilasi) untuk package yang berubah. Tidak ada test, `just check`, `just quick`, `just fuzz-all`, `cargo mutants`, coverage, atau review per tugas. Merge ke `develop` tidak menunggu gate penuh.
2. **Akhir fase**, sebelum rilis: jalankan semuanya sekali pada `develop` (atau branch rilis): seluruh test, review mandiri atas seluruh diff fase, review independen untuk semua kode sensitif (`/code-review` level `high`, `/security-review`), lalu `just check`, `just long`, `just mutants-all`, `just system-all`, dan `just h2spec`. Semua temuan 🔴 dan 🟡 diperbaiki sekaligus dalam satu putaran.
3. **Review ulang** hanya atas diff perbaikannya, paling banyak dua putaran. Kalau putaran kedua masih menemukan 🔴, pekerjaan berhenti dan dilaporkan ke owner.
4. **Kalau gate gagal**: perbaiki, ulangi hanya gate yang gagal (mis. `just coverage` atau `just mutants`) sampai hijau, lalu `just check` sekali lagi pada commit terakhir.
5. **Owner boleh meminta gate lebih awal** untuk satu tugas tertentu (mis. kode sensitif yang berisiko). Tanpa permintaan itu, jangan dijalankan.

Konsekuensi yang diterima owner: bug dan regresi bisa tertunda sampai akhir fase, dan perbaikannya terkumpul di satu putaran. Test yang ditulis bersama kode tetap wajib ada dan bermakna; hanya eksekusinya yang ditunda, jadi test yang salah atau gagal baru ketahuan di akhir fase.

## 1. Gate otomatis (CI)

Rilis dan PR ke `main` tidak bisa di-merge kalau salah satu gagal. Untuk PR ke `develop`, gate ini ditunda sampai akhir fase dan dijalankan di lokal dengan `just check`; CI GitHub hanya menjalankannya untuk PR ke `main` ([alasannya](gitflow.md#ci-hanya-untuk-main)).

| Gate | Perintah / alat |
|---|---|
| Format | `cargo fmt --check`, `prettier --check` |
| Lint | `cargo clippy --workspace --all-targets --all-features` (warning = gagal), `eslint`, `svelte-check`, `stylelint`, `shellcheck` |
| Build | semua binary untuk x86_64 & aarch64 musl, statis dan bisa dijalankan (`just build <arch>`) |
| Test | semua lapisan di [testing](testing.md#lapisan-test) yang relevan, juga di aarch64 |
| Coverage | ≥ 95 % (per crate dan total) |
| Mutation | tidak ada mutant selamat di kode yang berubah |
| Dependensi | `cargo deny check`, `cargo audit`, audit pnpm |
| Anggaran resource | RSS & ukuran binary dalam batas |
| HTTP/2 | `just h2spec` untuk PR yang menyentuh `rakitra-proxy`: h2spec mode ketat terhadap binary rilis. Di luar `just check` karena mengunduh h2spec (versi dan SHA-256 dikunci) |
| Test sistem | `just system <image>` untuk PR yang menyentuh `rakitra-helper`, runtime, proxy, installer, atau `rakitra-run`, di distro yang terdampak ([test sistem](testing.md#test-sistem)). Di luar `just check` karena butuh KVM dan image distro |
| Changelog | format `CHANGELOG.md` sesuai [kebijakan](changelog.md); entri bila perubahan perlu diketahui pengguna |
| Dokumentasi | `cargo doc` tanpa warning, tautan di `docs/` valid |
| Commit | format Conventional Commits, ada `Signed-off-by`; judul PR ke `develop` beserta akhiran ` (#N)` lolos aturan subjek (`cargo xtask title`) |

CI ([`.github/workflows/ci.yml`](../../.github/workflows/ci.yml)) menjalankan gate ini dengan resep `just` yang sama seperti di lokal, jadi keduanya tidak bisa berbeda. Mutation testing di PR hanya untuk kode yang berubah; seluruh workspace diuji sebelum setiap rilis (`just mutants-all`). Di CI, build musl dan test berjalan di runner x86_64 dan aarch64 (ARM asli GitHub), sehingga binary kedua arsitektur juga dijalankan, bukan hanya di-compile. Anggaran resource diukur pada build musl x86_64.

Di lokal, semua gate dijalankan dengan `just check` ([justfile](../../justfile)), sekali di akhir fase ([urutan kerja](#urutan-kerja)). Setiap gate juga bisa dijalankan sendiri, mis. `just coverage` atau `just mutants`. Pemeriksaan yang tidak tersedia sebagai alat siap pakai (coverage per crate, format commit, isi changelog, tautan dokumentasi) ada di crate `xtask` dan dipanggil lewat `cargo xtask <perintah>`.

Alat yang dibutuhkan: [`just`](https://github.com/casey/just), `cargo-llvm-cov`, `cargo-mutants`, `cargo-deny`, `cargo-audit`, dan `cargo-fuzz` (`cargo install --locked <nama>`), ditambah `musl-gcc` (paket `musl-tools`) dan target `x86_64-unknown-linux-musl` (`rustup target add`) untuk build dan uji anggaran. Test sistem juga butuh QEMU, `qemu-img`, OpenSSH client, `curl`, dan akses ke `/dev/kvm` ([tools/vm](../../tools/vm/README.md#kebutuhan)). Toolchain Rust dipin di `rust-toolchain.toml` dan `fuzz/rust-toolchain.toml`, dan dipasang otomatis oleh `rustup`.

## 2. Review mandiri

Sebelum meminta persetujuan, penulis (biasanya Claude Code) me-review diff-nya sendiri secara menyeluruh dengan skill `.claude/skills/code-review-guide` dan `.claude/skills/rust-rules`, lalu menuliskan hasilnya di deskripsi PR:

- Ringkasan perubahan dan alasannya
- Matriks kasus test ([testing](testing.md#katalog-kasus-aneh))
- Temuan review mandiri dengan label severity dan status (diperbaiki / alasan tidak diperbaiki)
- Dampak keamanan, dampak resource (RAM/ukuran binary sebelum & sesudah), breaking change
- Dokumen di `docs/` yang ikut diperbarui

### Checklist

**Kebenaran**
- [ ] Perilaku sesuai dokumen di `docs/` (atau dokumen ikut diperbarui / ADR dibuat)
- [ ] Semua jalur error ditangani dan dites
- [ ] Operasi multi-langkah aman bila terputus di tengah
- [ ] Tidak ada race condition, lock melewati `.await`, atau channel tanpa batas

**Keamanan**
- [ ] Input dari luar di-parse menjadi tipe tervalidasi di batas sistem
- [ ] Tidak ada shell, SQL dinamis, atau path dari input tanpa normalisasi
- [ ] Secret tidak bisa masuk ke log, error, atau respons API
- [ ] Otorisasi dicek di lapisan service, dan matriks otorisasi diperbarui
- [ ] Batas privilege tetap: hanya `rakitra-helper` yang root, dan helper hanya menerima operasi dari allowlist

**Test**
- [ ] Test positif, negatif, batas, dan kasus aneh yang relevan
- [ ] Test gagal tanpa perubahan ini (untuk bug fix: test regresi)
- [ ] Tidak ada test tautologis, `#[ignore]`, `sleep`, atau retry

**Kualitas**
- [ ] Mengikuti [standar kode](coding-standards.md)
- [ ] Tidak ada duplikasi yang bisa memakai kode yang sudah ada
- [ ] Nama jelas, fungsi kecil, tidak ada kode mati
- [ ] Dependensi baru sudah dijustifikasi

**Kelengkapan**
- [ ] `CHANGELOG.md` diperbarui
- [ ] `docs/` diperbarui bila perilaku, konfigurasi, atau arsitektur berubah
- [ ] Fitur tersedia di CLI, TUI, dan Web UI (atau dicatat di roadmap)

## 3. Review independen (kode sensitif)

Wajib untuk PR yang menyentuh: `rakitra-helper`, `rakitra-run`, `rakitra-auth`, `rakitra-crypto`, `rakitra-ipc`, parser dan TLS di `rakitra-proxy`, `rakitra-wg`, join/mTLS multi-server, installer, migrasi database, aturan firewall, atau sandbox.

Review dijalankan dalam konteks yang bersih (sub-agent baru atau `/code-review` dan `/security-review`), bukan oleh sesi yang menulis kodenya, agar tidak bias. Temuannya ditambahkan ke PR dan semua temuan 🔴 diperbaiki sebelum lanjut. Kapan review diulang dan seberapa luas mengikuti [urutan kerja](#urutan-kerja).

## 4. Persetujuan owner

Owner membaca ringkasan PR, temuan review, dan hasil gate, lalu memutuskan:
- ✅ **Setuju**: merge dijalankan sesuai [gitflow](gitflow.md)
- 🔄 **Minta perubahan**: kembali ke langkah sebelumnya
- ❌ **Tolak**: branch ditutup, alasannya dicatat

## Severity

| Label | Arti | Tindakan |
|---|---|---|
| 🔴 `[blocking]` | Bug, celah keamanan, test kurang, gate gagal, pelanggaran standar | Wajib diperbaiki sebelum merge |
| 🟡 `[important]` | Masalah desain atau kualitas yang berarti | Diperbaiki, atau owner menyetujui penundaan dengan issue tercatat |
| 🟢 `[nit]` | Gaya, penamaan kecil | Opsional |
| 💡 `[suggestion]` | Alternatif yang patut dipertimbangkan | Opsional |

Setiap temuan menyebut: file dan baris, masalahnya, skenario gagal yang konkret, dan perbaikannya.

## Ukuran PR

- Ideal ≤ 400 baris perubahan (di luar test, snapshot, lockfile, dan kode yang digenerate).
- PR yang lebih besar dipecah, kecuali owner menyetujui (mis. migrasi mekanis).
