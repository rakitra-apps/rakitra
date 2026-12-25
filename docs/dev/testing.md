# Testing

## Aturan wajib

1. **Semua test hijau.** Tidak ada merge dengan test merah, test yang di-skip, atau test yang dinonaktifkan.
2. **Coverage ≥ 95 %** untuk line, region, dan function, **per crate dan total**. Untuk web: line, branch, function, dan statement ≥ 95 %.
3. **Positif + negatif + batas.** Setiap perilaku punya test kasus berhasil, kasus gagal (setiap varian error yang bisa terjadi), dan nilai batas.
4. **Kasus aneh.** Setiap PR menyertakan *matriks kasus* yang menunjukkan kategori di [katalog kasus aneh](#katalog-kasus-aneh) mana yang relevan dan sudah dites.
5. **Test harus bisa gagal.** Test yang tetap hijau saat logikanya dirusak tidak berguna. Mutation testing menjadi gate.
6. **Test dulu.** Untuk fitur dan bug: tulis test yang gagal, baru implementasi. Bug fix wajib punya test regresi yang gagal sebelum perbaikan.
7. **Flaky = rusak.** Test yang kadang gagal diperlakukan sebagai kegagalan dan diperbaiki akar masalahnya. `#[ignore]`, `retry`, dan `sleep` untuk menunggu dilarang.

Coverage tinggi tanpa assertion yang bermakna tidak dihitung. Test yang hanya mengulang implementasi (tautologis) ditolak di review.

## Lapisan test

"Setiap PR" berarti dijalankan di lokal (`just check`) sebelum merge ke `develop`, dan di CI untuk PR ke `main` ([gitflow](gitflow.md#ci-hanya-untuk-main)).

| Lapisan | Alat | Lokasi | Kapan jalan |
|---|---|---|---|
| Unit | `cargo test`, `#[tokio::test]` | `#[cfg(test)] mod tests` di setiap modul | Setiap PR |
| Property-based | `proptest` | di modul test / `tests/` | Setiap PR (256 kasus), sebelum rilis (100 000 kasus, `just long`) |
| Snapshot | `insta` | di modul test | Setiap PR |
| Integrasi crate | `cargo test` | `crates/*/tests/` | Setiap PR |
| Fuzzing | `cargo-fuzz` (libFuzzer) | `fuzz/` | PR yang menyentuh parser: 5 menit per target (`just fuzz-all`). Sebelum rilis: 1 jam per target (`just long`) |
| Mutation | `cargo-mutants` | — | Setiap PR (kode yang berubah). Sebelum rilis: seluruh workspace (`just mutants-all`) |
| Konkurensi | `loom`, `tokio::time::pause` | di modul test | Setiap PR |
| Simulasi jaringan | `turmoil` | `crates/*/tests/` | Setiap PR |
| Fault injection | `rakitra_core::failpoint` (fitur `failpoints`, hanya di build test; [cara pakai](#fault-injection)) | `tests/failpoints.rs` per crate | Setiap PR |
| ACME | Pebble + `pebble-challtestsrv` | `tests/e2e/` | Setiap PR yang menyentuh proxy/dns |
| API | Matriks otorisasi; Schemathesis (property-based dari OpenAPI) ditunda oleh owner (2026-12-12) | `bins/rakitrad/src/api/matrix.rs`, tabel di `docs/api/authorization.md` | Setiap PR |
| Proxy | `h2spec` (`just h2spec`), test request smuggling. Autobahn (WebSocket) dan `testssl.sh` dijalankan manual sekali di akhir fase (langkah 10.4), bukan gate ([ADR 0018](../adr/0018-proxy-tls.md#konsekuensi)) | `bins/rakitra-proxy/`, harness h2spec di `tools/budget/` | Setiap PR yang menyentuh proxy |
| Sistem / end-to-end | VM QEMU per distro dari cloud image resmi, 1 vCPU / 512 MB ([ADR 0006](../adr/0006-system-test-vm.md), [cara pakai](#test-sistem)) | `tools/vm/` (`just system <image>`); bukan di `tests/`, karena coverage harness-nya ikut diukur | PR yang menyentuh `rakitra-helper`, runtime, proxy, installer, atau `rakitra-run`: distro yang terdampak. Sebelum rilis: semua tier 1 (`just system-all`) |
| Anggaran resource | ukur RSS idle & under load, ukuran binary pada build release musl statis ([cara mengukur](../02-runtime.md#anggaran-resource)) | `tools/budget/` (`just budget`); bukan di `tests/`, karena `cargo llvm-cov` tidak mengukur coverage path di bawah `tests/` | Setiap PR |
| Web unit/komponen | Vitest + Testing Library | `web/src/**/*.test.ts` | Setiap PR |
| Web E2E | Playwright (light & dark, desktop & mobile) + axe | `web/tests/` | Setiap PR |
| Visual | screenshot Playwright | `web/tests/visual/` | Setiap PR yang menyentuh UI |
| Installer | `shellcheck` + jalankan di VM semua distro | `installer/tests/` | Setiap PR yang menyentuh installer |

### Coverage

- Rust, dua gate di setiap PR, keduanya ≥ 95 % per crate dan total:
  - `just shipped-coverage`: line, region, function, dan **branch** untuk **kode yang dirilis saja**. Ini gate utama. Hanya nightly yang menghitung branch dan menghormati `coverage(off)`, jadi gate ini memakai nightly yang di-pin di `fuzz/rust-toolchain.toml`.
  - `just coverage`: line, region, dan function di toolchain stable, dengan kode test ikut terhitung. Gate ini tetap ada sebagai cek tambahan.
- Kode test tidak dihitung di `just shipped-coverage`. Setiap modul `#[cfg(test)]` di `src/` diberi `#[cfg_attr(coverage_nightly, coverage(off))]`, dan crate root-nya `#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]` (tanpa `test` di crate yang juga memakainya pada kode produksi, mis. `rakitra-pki`). Kode test penuh branch satu arah (cabang "kalau test gagal") yang tidak menambah jaminan apa pun untuk kode yang dirilis. `coverage_nightly` hanya dipasang `cargo llvm-cov` di nightly, jadi build lain tidak terpengaruh. Modul test baru wajib memakai atribut yang sama. Atribut itu juga dipakai pada fungsi produksi yang hanya membungkus panggilan pustaka yang gagalnya tidak bisa dibuat test; daftarnya di `coverage-exclusions.toml`.
- Argumen log (`warn!`, `info!`, dst.) hanya dievaluasi kalau ada subscriber. Test yang melewati jalur log memakai `rakitra_testkit::log::capture()` dan memeriksa isi log-nya. Di binary test yang memakai `capture()`, setiap test lain yang menjalankan kode yang mencatat log memanggil `rakitra_testkit::log::init()` lebih dulu, biasanya lewat fixture bersama (mis. `start`). Tanpa itu, `tracing` bisa menyimpan baris log sebagai "tidak diminati" di awal proses, dan test lain yang sedang menangkap log kehilangan baris itu (flaky).
- Web: Vitest coverage (v8) dengan threshold 95 % di `vitest.config.ts`.
- Pengecualian coverage hanya boleh untuk kode yang benar-benar tidak bisa dites di proses test (mis. `main()` yang hanya memanggil `run()`). Daftarnya ada di `coverage-exclusions.toml` beserta alasan, dan setiap tambahan butuh persetujuan owner.
- Threshold tidak boleh diturunkan untuk meloloskan PR.

### Mutation testing

- `cargo mutants --in-diff` untuk setiap PR.
- **Tidak boleh ada mutant yang selamat** di kode yang berubah. Mutant yang memang ekuivalen (tidak bisa dibedakan secara perilaku) dicatat di `.cargo/mutants.toml` dengan alasan.
- Crate keamanan (`rakitra-auth`, `rakitra-crypto`, `rakitra-ipc`, `rakitra-helper`, parser di `rakitra-proxy`, `rakitra-dns`): sebelum setiap rilis dijalankan untuk seluruh crate (`just mutants-all`) dengan target 100 % mutant tertangkap.

### Fuzzing

Target fuzz wajib untuk setiap parser input yang tidak dipercaya:
- Request HTTP: Host header, path, header lain, chunked body (proxy)
- Routing table & konfigurasi proxy
- Pesan IPC (setiap enum request/response)
- `rakitra.toml`, file config server, file state worker
- Respons ACME dan respons API provider DNS
- Konfigurasi & pesan WireGuard, token join, sertifikat client
- Artefak upload (arsip): path, ukuran, symlink
- Parser argumen ukuran/durasi (`512M`, `30s`)

Korpus disimpan di repo. Setiap crash yang ditemukan diubah menjadi test regresi biasa sebelum diperbaiki.

Target fuzz ada di `fuzz/`, sebuah workspace terpisah dengan nightly bertanggal di `fuzz/rust-toolchain.toml` ([ADR 0005](../adr/0005-fuzzing-harness.md)):

| Target | Yang di-parse |
|---|---|
| `ipc_envelope`, `ipc_frame` | payload dan aliran frame IPC |
| `helper_request` | request ke `rakitra-helper` (hanya allowlist yang lolos) |
| `proxy_routes` | byte apa pun sebagai request ke `rakitra-proxy` dan sebagai tabel rute yang disimpan proxy di disk: tabel yang lolos punya paling banyak 10.000 rute tanpa host dan path prefix kembar, paling banyak 16 upstream per rute tanpa duplikat, path prefix yang terbaca kembali sama dan cocok dengan dirinya sendiri, dan ditulis kembali menjadi tabel yang sama ([ADR 0017](../adr/0017-proxy-config.md)) |
| `proxy_site_path` | byte apa pun sebagai sisa target request setelah rute situs statis: tempat yang terbaca selalu relatif di dalam rilis, tanpa nama kosong, `.`, `..`, nama berawalan titik (kecuali `.well-known`), NUL, karakter kontrol, atau `\`, dan paling banyak 1024 byte ([ADR 0020](../adr/0020-static-sites.md)) |
| `proxy_certificates` | byte apa pun sebagai pesan sertifikat ke `rakitra-proxy`: daftar yang lolos punya paling banyak 10.000 entri tanpa host kembar, rantai dan private key tidak melewati batas panjangnya, private key tidak pernah muncul di `Debug`, nama host yang menjadi nama file tidak bisa keluar dari direktori, dan pesan ditulis kembali menjadi pesan yang sama ([ADR 0018](../adr/0018-proxy-tls.md)) |
| `proxy_request` | byte apa pun dari pengunjung ke server HTTP `rakitra-proxy`, dengan app palsu yang membaca request secara ketat: setiap byte yang sampai ke app milik request yang ditulis proxy, dengan satu pembingkaian dan satu host, dan app tidak pernah menunggu sisa request (504). Debug assertion hyper ikut memeriksa urutan jawaban |
| `helper_build` | byte apa pun sebagai spec build: setiap baris `systemd-run` yang disusun helper berjalan sebagai user app di unit build app itu, tanpa `$` atau `%` di luar kuota CPU yang tetap, dan programnya hanya `rm`, `cp`, atau program dari toolchain yang disebut ([ADR 0012](../adr/0012-builds-and-toolchains.md)) |
| `helper_fetch` | byte apa pun sebagai spec fetch Git: baris `systemd-run` yang disusun helper menjalankan `git clone` sebagai user app di unit build app itu, tanpa `$` atau `%`, dengan URL `https` dan branch yang tidak pernah terbaca sebagai opsi ([ADR 0011](../adr/0011-deployments-and-releases.md#amandemen-35b)) |
| `helper_logs` | byte apa pun sebagai keluaran `journalctl`, dipotong di titik mana pun: jawaban helper muat dalam satu frame, setiap pesan dan jumlah entri tidak melebihi batasnya, dan titik potong tidak mengubah hasil ([ADR 0015](../adr/0015-env-file-and-app-logs.md)) |
| `run_inputs` | byte apa pun sebagai env file, `mountinfo`, dan `/etc/passwd`: tidak panik, nama variabel tidak kosong dan tanpa `=`, titik mount selalu absolut, akun tidak pernah uid/gid 0 ([ADR 0039](../adr/0039-rakitra-run.md)) |
| `helper_unit` | byte apa pun sebagai spec unit: unit yang ditulis helper hanya berisi baris miliknya sendiri, dan `ExecStart=` terbaca kembali per kata persis sebagai program dan argumen yang diminta ([ADR 0010](../adr/0010-native-runtime-systemd.md)) |
| `core_id` | semua ID domain (`RequestId`, `AuditEventId`, `ServerId`, `ProjectId`, `EnvironmentId`, `AppId`, `DomainId`, `UserId`, `SessionId`, `ReleaseId`) |
| `core_domain` | nilai domain: nama, hostname, wildcard, domain app, port, path di dalam rilis, argumen perintah start, nama env var, memori, CPU, URL repo Git dan nama branch ([aturan](../06-interfaces.md#aturan-nama-dan-nilai)) |
| `db_setting_key`, `db_audit_event` | nama setting dan teks audit |
| `api_answer` | jawaban API, seperti dibaca client |
| `api_request` | byte apa pun sebagai satu koneksi ke API `rakitrad`, dengan router, batas, dan tenggat produksi |
| `api_log_request` | byte apa pun sebagai permintaan log app (query dan header `Last-Event-ID`) dan sebagai entri log: jumlah baris 1 sampai 200, cursor hanya berisi yang ditulis journald, dan satu entri tetap satu event dengan satu baris data ([ADR 0015](../adr/0015-env-file-and-app-logs.md)) |
| `webhook_delivery` | byte apa pun sebagai kiriman webhook Git yang sudah ditandatangani: tidak pernah panic atau menghabiskan stack, push yang dikenali adalah JSON yang menyebut branch itu, dan ID-nya bisa disimpan `rakitrad` |
| `auth_input` | byte apa pun sebagai hash password dan secret TOTP yang tersimpan, kode TOTP dan recovery code yang diketik, dan password baru: diterima tepat bila bentuknya sesuai, tanpa panic |
| `build_archive` | byte apa pun sebagai arsip `.tar.gz` (atau tar yang di-gzip dulu): tidak ada entri yang tertulis di luar tujuan, setiap symlink yang dibuat menunjuk ke dalam, dan tidak ada file yang membawa bit setuid, setgid, atau sticky ([ADR 0012](../adr/0012-builds-and-toolchains.md)) |
| `build_config` | byte apa pun sebagai `rakitra.toml` di sumber yang berisi file penanda semua tipe: deteksi tidak pernah panic, static site tidak menjalankan proses, binary tidak di-build dan start-nya file eksekusi biasa di sumber, dan start tidak pernah punya lebih dari 64 argumen ([ADR 0013](../adr/0013-rakitra-toml.md)) |
| `cli_config` | byte apa pun sebagai file config CLI: config yang lolos ditulis kembali menjadi byte yang di-parse ke config yang sama (remote, alamat, token, dan remote default yang sama) ([ADR 0016](../adr/0016-cli.md#sesi-dan-file-config)) |
| `dns_response` | byte apa pun sebagai respons DNS dari name server: berakhir di setiap input, pointer kompresi hanya mundur, dan yang diterima tidak melebihi 4096 byte, 64 record, dan nama 253 byte ([ADR 0042](../adr/0042-dns-01.md#cek-propagasi-ke-nameserver-otoritatif)) |
| `cli_remote` | teks apa pun sebagai alamat dan nama remote: alamat yang lolos ditampilkan dalam bentuk yang di-parse ke alamat yang sama, host untuk `ssh` ada setelah `--` dan tidak diawali `-`, dan tidak ada argumen `ssh` yang kosong atau berisi spasi atau karakter kontrol ([ADR 0016](../adr/0016-cli.md#transport)) |
| `cli_request_framing` | byte apa pun sebagai stdin `rakitra bridge`: membaca utuh dan byte demi byte memberi request dan error yang sama, yang diteruskan selalu awalan dari input (seluruh input bila sukses), dan setiap head paling besar 16 KiB serta diakhiri baris kosong ([ADR 0016](../adr/0016-cli.md#amandemen-43b)) |
| `client_sse` | byte apa pun sebagai aliran event log seperti dibaca CLI: titik potong aliran tidak mengubah hasil bacaan, tidak ada event yang datanya melebihi batas, dan setiap id yang disimpan bisa dikirim kembali sebagai `Last-Event-ID` ([ADR 0016](../adr/0016-cli.md)) |
| `crypto_env` | byte apa pun sebagai nilai env var tersegel dan sebagai secret TOTP tersegel: tidak pernah terbuka tanpa key dan AAD yang benar, dan teks valid atau secret 20 byte tersegel lalu terbuka kembali utuh ([ADR 0008](../adr/0008-secret-encryption.md)) |

Butuh `cargo-fuzz` dan nightly di atas. Debug assertions wajib menyala (`--debug-assertions`), karena feature `fuzzing` milik `rakitrad` dan `rakitra-proxy` menolak build tanpanya. Resepnya:

```sh
just fuzz-build                 # build semua target (bagian dari `just check`)
just fuzz <target> [detik]      # satu target, default 300 detik
just fuzz-all [detik]           # semua target sekaligus, default 300 detik
just long [detik]               # semua target 1 jam, lalu proptest 100 000 kasus
```

Input baru masuk ke `target/fuzz-corpus/<target>`, sehingga korpus di repo hanya berisi seed pilihan. Input yang menarik ditambahkan dengan sengaja, bukan semua hasil run.

Di lokal, `just check` mem-build semua target. PR yang menyentuh yang di-parse sebuah target, `fuzz/`, atau `Cargo.lock` menjalankan `just fuzz-all` (5 menit per target, semua sekaligus, jadi sekitar 5 menit total). Sebelum rilis, `just long` menjalankan setiap target 1 jam lalu proptest dengan 100 000 kasus (`PROPTEST_CASES`). Durasi harus angka bulat di atas 0: libFuzzer membaca nilai lain sebagai 0, yang berarti tanpa batas.

Di CI (job `fuzz`, hanya untuk PR ke `main`), setiap target di-build dan dijalankan 5 menit bila PR menyentuh yang ia parse, `fuzz/`, atau `Cargo.lock`. Target baru harus masuk ke matriks job itu beserta path yang ia parse; test `ci_fuzz` di `xtask` gagal bila ada yang terlewat. Run panjang bisa juga dijalankan manual di GitHub, misalnya di branch rilis: `gh workflow run ci.yml --ref <branch> -f long=true` (fuzz 1 jam per target, proptest 100 000, dan mutation testing penuh).

### Test sistem

Kode yang butuh sistem sungguhan (init system, nftables, cgroup, user Linux, root) diuji di VM QEMU, bukan di `cargo test` ([ADR 0006](../adr/0006-system-test-vm.md)). Harness-nya `rakitra-vm` di [`tools/vm/`](../../tools/vm/README.md).

- `just system <image>` mem-build binary musl x86_64, menyalakan image yang dipin (1 vCPU / 512 MB, KVM), lalu menjalankan skenario. Image yang tersedia: `cargo run -p rakitra-vm -- list` (Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.25).
- `just system-all` menjalankan semua image tier 1, sebelum setiap rilis.
- Skenario utamanya:
  - `smoke`: kebutuhan minimum platform (kernel ≥ 5.15, init system, cgroup v2) dan binary rilis berjalan;
  - `deploy` (image systemd): daemon dipasang seperti installer, app di-deploy lewat CLI, lalu dijangkau lewat `rakitra-proxy` dengan domainnya;
  - `acme` (image systemd): `rakitrad` memesan sertifikat dari Pebble (HTTP-01 dan TLS-ALPN-01), proxy mengalihkan HTTP ke HTTPS, dan perpanjangan dini ditolak. Pebble diunduh host dengan hash terpin dan dikirim ke VM, yang tetap tanpa jaringan.
  - `units` (image systemd, terakhir): installer asli dijalankan, lalu helper, proxy, dan rakitrad harus melayani di bawah unit yang dikirim, tanpa pernah di-restart;
  - `alpine` (image OpenRC): host menyiapkan mirror apk lokal di VM (indeks dan paket dari rilis Alpine, diperiksa tanda tangannya oleh `apk` di VM), sehingga `apk add` milik installer dijalankan tanpa jaringan.

  Skenario baru ditambahkan bersama fitur yang mengujinya (helper, runtime, proxy, installer).
- Kebutuhan mesin: QEMU, `qemu-img`, OpenSSH client, `curl`, dan akses ke `/dev/kvm` (grup `kvm`). Detailnya di [README harness](../../tools/vm/README.md#kebutuhan).
- Logika harness diuji dengan `cargo test` dan ikut gate coverage dan mutation seperti crate lain. Yang menjalankan QEMU dan SSH diganti runner palsu di dalam proses; eksekusi proses sungguhan diuji dengan program sistem kecil (`true`, `false`, `cat`, `tail`).
- Gagal berarti gagal: log run terakhir ada di `target/vm/logs/<image>/` (`console.log`, `qemu.log`, `session.log`) dan disebut di laporan PR.

### Fault injection

Jalur error yang tidak bisa dipicu dengan kegagalan nyata (pragma yang ditolak SQLite, `/proc/self` yang tidak terbaca, thread yang gagal dibuat) dites lewat failpoint buatan sendiri di `rakitra_core::failpoint`. Kegagalan yang **bisa** dipicu dengan nyata (tabel yang di-`DROP`, migrasi dengan SQL rusak, peer yang menutup koneksi) dites secara nyata, bukan dengan failpoint.

- `failpoint::inject(nama, hasil, buat_error)` diletakkan di antara panggilan dan `?`-nya. Hasilnya adalah hasil asli, kecuali failpoint itu sedang dinyalakan; kalau menyala, hasilnya error dengan tipe asli operasi itu. Dengan begitu yang teruji adalah jalur `?` dan `map_err` yang sebenarnya.
- Failpoint hanya bisa dinyalakan dengan feature `failpoints` (`rakitra-core`, `rakitra-auth`, `rakitra-crypto`, `rakitra-db`, `rakitrad`), yang mati secara default. Tanpa feature, `inject` mengembalikan hasilnya apa adanya. Build release dengan feature ini ditolak `compile_error!`.
- Test crate lain yang butuh data khusus dari `rakitra-db` memakai feature `testing`, yang juga hanya untuk build test dan ditolak `compile_error!` di build release. Isinya saat ini `Database::append_audit_at`, untuk membuat entri audit bertanggal lama atau di masa depan saat menguji retensi `rakitrad`. Feature ini hanya diaktifkan lewat `[dev-dependencies]`.
- Failpoint berlaku global untuk satu proses. Karena itu test-nya berada di binary sendiri (`tests/failpoints.rs` per crate) dan setiap test memegang `failpoint::serial()`, sehingga tidak bisa saling mengganggu atau mengenai test lain.
- Nama failpoint berbentuk `<crate>.<bagian>.<titik>`, misalnya `db.writer.wal` atau `rakitrad.sigterm`.

Crate `fail` tidak dipakai, karena ia menarik `rand` 0.8, `rand_core` 0.6, dan `getrandom` 0.2. Versi itu duplikat dari yang sudah dipakai workspace, sehingga ditolak `deny.toml`.

Untuk kode di crate lain yang memakai database, `Database::fail_call(n)` (fitur `testing` di `rakitra-db`, `doc(hidden)`, tidak pernah ada di build rilis) membuat pemanggilan baca atau tulis ke-`n` gagal sekali dengan `DbError::WriterStopped`, dan `Database::calls_made()` menghitung pemanggilannya. Test menjalankan sebuah operasi berulang dengan `n = 0, 1, 2, ...` pada keadaan awal yang baru sampai `calls_made()` tidak lebih dari `n`, sehingga setiap lengan error di pemanggil tercapai tanpa failpoint per titik.

### Determinisme

- Unit test tidak boleh menyentuh jaringan nyata, jam sistem, atau filesystem di luar direktori temp.
- Waktu diinjeksi (trait `Clock`) atau memakai `tokio::time::pause()`.
- Keacakan memakai seed; seed dicetak saat test gagal.
- Regresi proptest (`proptest-regressions/`) di-commit.
- Resource test dibersihkan dengan RAII (`tempfile`, guard dengan `Drop`).

### Matriks otorisasi

Barisnya diambil dari OpenAPI: setiap operasi × jenis pemanggil → hasil yang diharapkan. Tabel hasil yang diharapkan ada di [docs/api/authorization.md](../api/authorization.md), di-commit dan di-review. Test `api::matrix` di `rakitrad` mengirim setiap sel dan membandingkan jawabannya dengan tabel. Operasi baru tanpa baris di tabel, atau baris untuk operasi yang sudah tidak ada, membuat CI gagal. Pesan gagalnya memuat baris yang sebenarnya dijawab, jadi baris baru tinggal disalin lalu diperiksa sebelum di-commit.

- Kolom saat ini: tanpa sesi, sesi kedaluwarsa, sesi dicabut, root tanpa sesi, bearer dalam dan di luar mode sudo, serta cookie dengan dan tanpa token CSRF.
- Kolom `viewer`, `developer`, `admin`, dan project lain ditambahkan bersama RBAC di fase 2.
- Sel bernilai `ok` bila pemanggil lolos pemeriksaan sesi dan izin, apa pun jawaban berikutnya (biasanya `404` atau `400`, karena id-nya dibuat baru). Selain itu, sel berisi kode error 401 atau 403-nya.

### Web UI

- Setiap komponen: render, interaksi keyboard, state loading/kosong/error, light & dark.
- Setiap halaman: axe tanpa pelanggaran, navigasi keyboard penuh, teks i18n lengkap di semua locale.
- Uji kontras token warna otomatis ([07-web-ui-design](../07-web-ui-design.md#kontras-terukur)).

## Penamaan & struktur test

- Nama test (bahasa Inggris): `<unit>_<kondisi>_<hasil>`, contoh `parse_domain_with_trailing_dot_strips_dot`, `login_with_revoked_session_returns_unauthorized`.
- Pola Arrange–Act–Assert, satu perilaku per test.
- Assertion membandingkan dengan nilai yang diketahui secara independen, bukan hasil memanggil kode yang sama.
- Assertion error memeriksa **varian** error-nya, bukan hanya `is_err()`.
- Fixture, fake, dan generator proptest bersama ada di `rakitra-testkit`. Crate ini hanya boleh menjadi dev-dependency; `just deny` gagal bila ada crate yang membutuhkannya untuk build. Isinya:
  - `PATIENCE`, `private_dir()` (direktori temp `0700` beserta uid/gid-nya), `own_uid()`;
  - `process::Process`: menjalankan binary dan membaca log-nya dengan tenggat, mengirim sinyal, menunggu exit, dan menguji log yang tidak lagi dibaca;
  - `log::init()`: memasang subscriber global penampung (sekali per proses) agar cache minat `tracing` tidak pernah salah; dipanggil fixture dan oleh `capture()`;
  - `log::capture()`: menangkap log thread itu selama test, sehingga test bisa memeriksa bahwa kegagalan memang dicatat. Tanpa subscriber, `tracing` tidak mengevaluasi argumen log sama sekali, sehingga argumen itu tidak teruji;
  - `strategy::WEIRD`, `weird_text()`, dan `around(batas)`: sampel dan generator dari katalog kasus aneh, serta teks yang panjangnya tepat di batas byte ±1.

## Katalog kasus aneh

Gunakan katalog ini saat menyusun matriks kasus. Tidak semua kategori berlaku untuk setiap fungsi, tetapi setiap kategori yang **mungkin** terjadi harus dites atau dijelaskan kenapa tidak relevan.

### Teks & string
- Kosong, hanya spasi, hanya newline
- Sangat panjang (1 KB, 1 MB, 10 MB), tepat di batas maksimum, batas + 1
- Unicode: emoji, ZWJ sequence, zero-width space, RTL override (U+202E), combining marks, NFC vs NFD, homoglyph (Cyrillic `а` vs Latin `a`)
- Null byte, karakter kontrol, CRLF (injeksi header/log), tab
- UTF-8 tidak valid, BOM
- Karakter shell & template: `` ` ``, `$()`, `;`, `|`, `&&`, `'`, `"`, `{}`, `%s`, `${VAR}`
- Percent-encoding ganda (`%252e%252e`), encoding campuran

### Angka & satuan
- 0, -1, nilai maksimum/minimum tipe, overflow, underflow
- Leading zero (`007`), notasi ilmiah (`1e3`), hex (`0x10`), spasi (` 80`), tanda `+`
- Satuan: `512M` vs `512MB` vs `512mb` vs `0.5G` vs `512` vs `512 M`, satuan tak dikenal, satuan negatif

### Domain, host, IP
- Trailing dot (`example.com.`), huruf besar, IDN/punycode, wildcard `*.`, wildcard bertingkat
- Label 63 vs 64 karakter, total 253 vs 254 karakter, label diawali/diakhiri `-`, underscore
- IP literal v4/v6 (dengan kurung siku), `localhost`, `0.0.0.0`, `::`, alamat link-local, IPv4-mapped IPv6
- Host header dengan port, Host header ganda, SNI kosong, SNI ≠ Host

### Port
- 0, 1, 1023, 1024, 65535, 65536, sudah dipakai, dipakai app lain

### Path & file
- `..`, path absolut, symlink ke `/etc`, symlink loop, hard link
- File berganti di antara cek dan pakai (TOCTOU)
- Nama berisi newline/spasi/unicode, sangat dalam, file 0 byte vs tidak ada
- Izin salah, owner salah, disk penuh, inode habis, filesystem read-only, `/tmp` noexec
- Arsip: zip slip, symlink di dalam arsip, decompression bomb, entri duplikat

### Waktu
- DST, leap second, zona waktu berbeda, jam mundur (koreksi NTP), jam maju jauh, tahun 2038
- Sertifikat/token yang kedaluwarsa tepat di detik ini, kedaluwarsa di tengah request, belum berlaku
- TTL 0, TTL negatif, TTL sangat besar

### Jaringan
- Koneksi putus di tengah, klien sangat lambat (slowloris), respons parsial
- DNS gagal / lambat / mengembalikan banyak record, server IPv6-only
- TLS handshake gagal, sertifikat upstream tidak valid, redirect loop
- Main tidak terjangkau berjam-jam lalu pulih, network partition, pesan duplikat atau tidak berurutan
- Rate limit pihak ketiga (ACME, API DNS), respons 5xx berulang

### Konkurensi
- Dua deploy app yang sama bersamaan, deploy + rollback bersamaan
- Dua admin mengubah setting yang sama, double-submit
- Resource dihapus/di-rename saat sedang dipakai
- SIGTERM / SIGHUP / SIGKILL di setiap langkah operasi multi-langkah, mati listrik (fault injection)

### Resource
- OOM, memori hampir habis, CPU 100 %, fork bomb di app, file descriptor habis
- Log sangat besar, ribuan app/domain/env var, env var berukuran 1 MB

### Data & serialisasi
- JSON dengan key duplikat, nesting sangat dalam, angka sangat besar, field tak dikenal, tipe salah, `null` vs field tidak ada
- TOML dengan tabel ganda, tipe campuran
- Database korup, migrasi gagal di tengah, file state worker korup
- Versi protokol IPC berbeda antara dua binary

### Keamanan
- Tanpa sesi, sesi kedaluwarsa/dicabut, role salah, resource milik project lain (IDOR)
- CSRF, session fixation, replay token, token dipakai dua kali, brute force, timing attack
- Request smuggling, header injection, open redirect
- SSRF lewat URL webhook/git/backup (`file://`, `http://169.254.169.254`, `http://localhost`, DNS rebinding)
- Repo git berbahaya: submodule, hook, symlink keluar repo, file sangat besar
- Path traversal pada static file serving

### Lingkungan
- Distro tidak dikenal, kernel tanpa Landlock, cgroup v1, tanpa nftables
- ufw/firewalld aktif, SELinux/AppArmor enforcing
- Locale non-UTF-8, `HOME` tidak ada, hostname aneh, tanpa swap
- x86_64 dan aarch64
