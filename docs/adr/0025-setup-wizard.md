# 0025 · Wizard `rakitra setup`: lewat rakitrad, bukan langsung ke helper

- **Status**: Diterima
- **Tanggal**: 2026-12-23
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-23 (rencana M6, langkah 6.4)
- **Memperbarui**: [ADR 0009](0009-api-authentication.md) (jalur darurat root), [ADR 0022](0022-panel-mode.md) (domain panel), [ADR 0024](0024-host-hardening.md)

## Konteks

`rakitra setup` dijalankan sebagai root di server baru, dan harus memakai request hardening helper ([ADR 0024](0024-host-hardening.md)). Tetapi soket helper hanya menerima UID `rakitrad` ([ADR 0010](0010-native-runtime-systemd.md)): root pun ditolak. Pengguna pertama juga belum ada, jadi tidak ada sesi.

## Keputusan

1. **Wizard lewat `rakitrad`.** Tiga route baru, `POST /v1/host/firewall`, `/v1/host/firewall/confirm`, dan `/v1/host/harden`, hanya untuk root di soket lokal tanpa sesi (jalur darurat). Operasi `HardenHost` bersifat **root-only**: pengguna dan root yang membawa sesi mendapat 403, sehingga akun yang dicuri tidak bisa mengubah firewall. Tiap perubahan masuk audit log (`host.firewall`, `host.firewall.confirm`, `host.harden`).
2. **`PUT /v1/panel/domain` ikut jalur darurat** (root tanpa sesi, tanpa sudo), agar wizard bisa menetapkan domain sebelum ada pengguna. Aturan lain tidak berubah: hanya saat panel private, satu hostname persis.
3. **Profil.** `strict` dan `standard` menjalankan kelima langkah (swap hanya bila memori ≤ 1,5 GiB); `custom` menjalankan `--steps` atau bertanya per langkah. Keduanya berbeda di panel: strict menjaganya private; standard menetapkan domain dan **mencetak** `rakitra panel mode public` sebagai langkah berikut. Wizard tidak pernah beralih ke public sendiri, karena domain baru belum punya sertifikat yang valid ([ADR 0022](0022-panel-mode.md)). Sampai WireGuard ada (M7), SSH tetap terbuka di semua profil.
4. **Firewall dikonfirmasi orang.** Setelah dimuat, wizard meminta orang membuka sesi SSH **baru** dalam 60 detik lalu menekan Enter. Tanpa terminal, `--confirm-firewall` wajib dan menyatakan orang itu menerima tanpa pemeriksaan; tanpa flag itu wizard berhenti sebelum mengubah apa pun. Konfirmasi yang terlambat (409) berarti aturan sudah dikembalikan: jalankan ulang.
5. **TOTP lewat sign-in pribadi.** Root tidak bisa mendaftarkan TOTP untuk orang lain, jadi di terminal wizard masuk sebagai owner baru (kata sandi yang baru diketik atau ditanyakan), memulai pendaftaran, menampilkan URI `otpauth://`, meminta kode, mencetak kode pemulihan, lalu **mengakhiri sesinya**. Tanpa terminal langkah ini dilewati dan wizard menyebut apa yang harus dilakukan.
6. **Idempoten.** Pengguna yang sudah ada dilewati, domain yang sama dilewati, langkah helper sudah idempoten. Menjalankan ulang tidak mengubah yang sudah selesai.
7. **Penolakan helper menjadi 409.** Tidak ada kode error baru: FirewallPending, NothingPending, NoSshKey, dan NotInstalled menjadi `conflict`; CLI yang menjelaskan sebabnya (mis. SSH tanpa kunci di `authorized_keys`). Helper yang tidak terjangkau menjadi 503.

## Konsekuensi

- Permukaan root-only bertambah tiga route; semuanya tertutup untuk sesi mana pun dan tercatat di audit.
- `rakitra setup` belum diuji di VM sungguhan (10.2).
