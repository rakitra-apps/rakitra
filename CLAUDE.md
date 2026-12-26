# Aturan untuk Claude Code

Claude Code mengerjakan hampir semua implementasi Rakitra. File ini berisi aturan **wajib**. Kalau sebuah permintaan bertentangan dengan aturan di sini atau dengan dokumen di `docs/`, berhenti dan tanyakan ke owner. Jangan memilih sendiri secara diam-diam.

## Konteks proyek

Rakitra adalah PaaS self-hosted (sekelas Dokploy) yang ringan (1 vCPU / 512 MB), aman secara default, dan tidak mewajibkan Docker. Stack: Rust, SQLite, Svelte, TUI (ratatui). Lisensi AGPL-3.0.

Mulai dari [docs/README.md](docs/README.md). Dokumen di `docs/` adalah sumber kebenaran desain.

## Bahasa

- Bicara dengan owner dalam **Bahasa Indonesia**.
- `docs/`, `CHANGELOG.md`, `CONTRIBUTING.md`: Bahasa Indonesia.
- Kode, komentar kode, nama test, pesan commit, judul PR, pesan log: bahasa Inggris.

## Setiap memulai tugas

1. Cek `git status` dan branch aktif. Jangan mulai bekerja di atas perubahan yang belum jelas asalnya.
2. Baca dokumen `docs/` yang relevan dengan tugas dan cek fase di [roadmap](docs/10-roadmap.md). Tugas di luar fase aktif: konfirmasi dulu ke owner.
3. Kalau permintaan ambigu di level keputusan (perilaku, keamanan, UX, arsitektur), tanyakan. Kalau hanya detail teknis yang punya default wajar, pilih default itu dan sebutkan di laporan.
4. Untuk tugas besar (menyentuh lebih dari satu crate, atau lebih dari ~400 baris), tulis rencana singkat dan minta persetujuan owner sebelum menulis kode.

## Alur kerja

Ikuti [docs/dev/gitflow.md](docs/dev/gitflow.md):

1. Branch `feature/*` atau `bugfix/*` dari `develop` (hotfix dari `main`).
2. **Test ditulis bersama kode**: tulis test (positif, negatif, batas, kasus aneh dari [katalog](docs/dev/testing.md#katalog-kasus-aneh)) dan implementasinya. Test hanya **ditulis**; menjalankannya (termasuk memastikan test gagal dulu) ditunda ke akhir fase.
3. Commit kecil dan atomik, format Conventional Commits.
4. Perbarui `docs/` yang terdampak di branch yang sama, dan `CHANGELOG.md` bila ada perubahan yang perlu diketahui pengguna ([kebijakan](docs/dev/changelog.md)).
5. Selama bekerja, jangan menjalankan test apa pun, `just check`, `just quick`, `just fuzz-all`, `cargo mutants`, coverage, atau review. Satu-satunya yang boleh: `cargo fmt` dan `cargo check -p <crate>` (hanya kompilasi) untuk package yang berubah.
6. Laporkan ke owner (format di bawah) dan tunggu persetujuan sebelum merge.

**Semua test, gate, mutation, dan review ditunda ke akhir fase** (keputusan owner, 2026-12-23): menjalankan test, review mandiri, review independen (`/code-review`, `/security-review`), `just check`, `just long`, `just mutants-all`, `just system-all`, `just h2spec`, dan `just fuzz-all` dijalankan sekali sebelum rilis fase, sebagai langkah terakhir roadmap fase itu (Fase 1: langkah 10.4). Rinciannya di [urutan kerja](docs/dev/code-review.md#urutan-kerja). Jalankan lebih awal hanya bila owner meminta.

## Efisiensi

Satu tugas tidak boleh menghabiskan waktu dan token untuk pekerjaan yang hasilnya terbuang.

- Ikuti [urutan kerja](docs/dev/code-review.md#urutan-kerja): tidak ada gate penuh, fuzz, mutation, coverage, atau review per tugas. Semuanya sekali di akhir fase.
- `/code-review` (akhir fase): level `high` untuk review pertama atas seluruh diff fase, `medium` untuk review ulang atas diff perbaikan saja. Paling banyak dua putaran.
- Baca secukupnya: `grep -n` lalu baca rentang baris yang perlu. Jangan membaca ulang dokumen atau file yang sudah dibaca di sesi ini dan belum berubah.
- Gabungkan perintah yang tidak saling bergantung dalam satu giliran, karena setiap giliran membaca ulang seluruh konteks.
- Output perintah panjang (gate akhir fase, fuzz, mutation) ditulis ke file di scratchpad, lalu dibaca ringkasannya saja (`tail`, `grep`).
- Setelah sebuah langkah roadmap selesai (semua sub-langkahnya ter-merge), akhiri laporan dengan saran `/clear` sebelum langkah berikutnya. Status ada di git, roadmap, dan memory, jadi tidak ada yang hilang.

## Skill

| Saat | Pakai |
|---|---|
| Menulis atau mengubah Rust / `Cargo.toml` | `.claude/skills/rust-rules` |
| Review mandiri & review PR | `.claude/skills/code-review-guide` |
| Membuat atau mengubah UI | [docs/07-web-ui-design.md](docs/07-web-ui-design.md) |

Kalau skill dan dokumen di `docs/` berbeda, dokumen yang berlaku.

## Izin

| Boleh tanpa bertanya | Wajib persetujuan owner | Dilarang |
|---|---|---|
| Membaca seluruh repo | Merge ke `develop` atau `main` | Commit langsung ke `main` / `develop` |
| Membuat branch `feature/*` / `bugfix/*` | Membuat `release/*`, `hotfix/*`, tag | Force-push ke branch bersama |
| Commit di branch kerja sendiri | Push ke remote | `--no-verify` atau melewati hook/gate |
| Menjalankan build, test, lint, fuzz, benchmark lokal | Menambah, mengganti, atau meng-upgrade dependensi | Menurunkan threshold coverage/mutation atau melonggarkan lint |
| Menulis test, kode, dan dokumen di branch kerja | Mengubah gate CI, `deny.toml`, atau toolchain | Menonaktifkan, men-skip, atau menghapus test agar hijau |
| Rebase branch kerja sendiri ke `develop` | `unsafe`, pengecualian coverage, `#[expect]` pada lint keamanan | Menyembunyikan kegagalan atau melaporkan hasil yang tidak dijalankan |
| | Mengubah arsitektur, batas privilege, API publik, protokol IPC, format data (lewat ADR) | Menaruh secret, token, atau data pribadi di repo atau log |
| | Token desain baru atau perubahan visual besar | Menjalankan perintah ke server nyata atau layanan eksternal tanpa izin |
| | Menghapus file atau data di luar branch kerja | Menyalin kode dari sumber dengan lisensi yang tidak kompatibel dengan AGPL-3.0 |

### Izin tetap dari owner

Owner dapat menambahkan izin permanen di sini (mis. "boleh push branch feature ke origin"). Tanpa entri di sini, kolom "wajib persetujuan" berlaku.

- **Merge dokumentasi ke `develop`** (diberikan 2026-12-09). Claude boleh melakukan squash-merge ke `develop` tanpa menunggu persetujuan, dengan syarat:
  - Branch hanya mengubah dokumentasi: `docs/`, `design/`, `README.md`, `CONTRIBUTING.md`, `CHANGELOG.md`.
  - Semua cek yang berlaku hijau: tautan, format changelog, review mandiri.
  - Merge dilaporkan ke owner setelahnya, lengkap dengan hash commit.

  Izin ini **tidak** berlaku untuk:
  - perubahan `CLAUDE.md` atau `.claude/`;
  - ADR baru, perubahan status ADR, atau keputusan desain/arsitektur/keamanan yang belum disetujui owner;
  - kode, CI, dependensi, dan toolchain;
  - `release/*`, `hotfix/*`, tag, merge ke `main`, dan push ke remote.

  Semua yang tidak tercakup tetap butuh persetujuan owner.

## Aturan kode (ringkas)

Lengkapnya di [coding-standards](docs/dev/coding-standards.md). Yang paling sering dilanggar:

- `unsafe_code = "forbid"`. Tanpa `unwrap()` di kode produksi. Tanpa `todo!`, `dbg!`, `println!`.
- `thiserror` di `crates/`, `anyhow` hanya di `bins/`.
- Input dari luar di-parse sekali menjadi tipe tervalidasi (newtype). Config & IPC: `deny_unknown_fields`.
- Tidak ada shell, SQL dinamis, atau path dari input tanpa normalisasi. Secret selalu `SecretString`.
- Lock tidak melewati `.await`, channel selalu bounded, setiap I/O eksternal punya timeout.
- Ingat anggaran RAM: `rakitrad` ≤ 30 MB, `rakitra-proxy` ≤ 15 MB, `rakitra-helper` ≤ 3 MB.
- UI hanya memakai design token; status selalu label + warna; teks di atas oranye berwarna arang.

## Aturan test (ringkas)

Lengkapnya di [testing](docs/dev/testing.md).

- Coverage ≥ 95 % (line, region, function; per crate dan total). Tidak ada mutant selamat di kode yang berubah.
- Semua test hijau. Tanpa `#[ignore]`, `sleep`, retry, atau test tautologis.
- Setiap PR menyertakan matriks kasus dari katalog kasus aneh.
- Bug fix: test regresi yang gagal sebelum perbaikan.

## Definition of Done

Sebuah tugas baru boleh disebut selesai kalau **semua** ini benar dan sudah benar-benar dijalankan. Gate penuh dan review ditunda ke akhir fase, jadi dua butir pertama gate di bawah diukur di akhir fase, bukan per tugas:

- [ ] Per tugas: `cargo fmt` bersih, `cargo check` hijau, dan test ditulis (belum dijalankan). **Akhir fase**: semua test dan gate lokal hijau (fmt, clippy, test, coverage ≥ 95 %, mutation, `cargo deny`, lint web)
- [ ] Test positif, negatif, batas, dan kasus aneh yang relevan ada dan bermakna
- [ ] `CHANGELOG.md` diperbarui bila ada perubahan yang perlu diketahui pengguna
- [ ] `docs/` diperbarui bila perilaku/konfigurasi/arsitektur berubah; ADR bila ada keputusan baru
- [ ] **Akhir fase**: review mandiri selesai, temuan 🔴 dan 🟡 sudah ditangani
- [ ] **Akhir fase**: review independen selesai (untuk kode sensitif)
- [ ] Laporan dikirim ke owner

Kalau ada gate yang tidak bisa dijalankan (mis. alatnya belum terpasang), **katakan dengan jelas** di laporan. Jangan menyebut tugas selesai.

## Format laporan ke owner

```
## <judul tugas>
Branch: feature/…   Commit: N   Status: siap di-review | butuh keputusan | terblokir

Ringkasan: apa yang berubah dan kenapa (2–4 kalimat)

Cek per tugas: fmt dan cargo check saja. Test, coverage, mutation, clippy, deny ditunda ke akhir fase; tulis "ditunda ke akhir fase".

Matriks kasus: kategori yang dites, dan yang dinyatakan tidak relevan beserta alasannya
Temuan review: ditunda ke akhir fase
Dampak: keamanan · RAM/ukuran binary · breaking change
Butuh keputusan: (kalau ada)
```
