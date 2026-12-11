# 0009 · Autentikasi dan otorisasi API `rakitrad`

- **Status**: Diterima
- **Tanggal**: 2026-12-11
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-11 (akses socket untuk grup `rakitra`, jalur darurat root terbatas pada operasi darurat)
- **Memperbarui**: [ADR 0004](0004-local-api.md), bagian akses socket

## Konteks

[ADR 0004](0004-local-api.md) membatasi socket API lokal untuk uid `rakitrad` dan root, karena fase 0 belum punya autentikasi. Akses untuk user lain dijanjikan "di fase 1, bersamaan dengan autentikasi, lewat ADR baru". Langkah 2.1 dan 2.2 menambahkan login (password, TOTP, recovery code) dan sesi server-side. Langkah 2.4 meminta tiga hal:
- otorisasi di lapisan service, bukan hanya di handler HTTP;
- socket lokal juga wajib login;
- jalur darurat root, yang wajib bisa mereset TOTP dan recovery code seorang user, karena `rakitrad` tetap start walaupun secret TOTP tidak bisa dibuka (2.1c).

Ada tiga jalur ke API, dan ketiganya memakai aturan yang sama:
- browser lewat `rakitra-proxy` (M5);
- CLI di server lewat socket;
- CLI di laptop lewat `ssh <host> rakitra bridge`, yang di server menyambung ke socket yang sama sebagai user SSH-nya (M4).

## Pilihan yang dipertimbangkan

**Siapa yang boleh menyambung ke socket**
1. **Grup `rakitra`.** Direktori socket `2750 rakitrad:rakitra`, socket `0660`. Setiap request tetap wajib sesi.
   - Kelebihan: `rakitra bridge` dan CLI lokal jalan tanpa `sudo`. Admin dipilih lewat keanggotaan grup.
   - Kekurangan: anggota grup bisa mencoba login lewat socket, jadi rate limit (2.3) juga berlaku di sini.
2. **Tetap root dan uid `rakitrad`.** CLI non-root hanya lewat HTTPS, dan `rakitra bridge` butuh `sudo`.

**Apa yang boleh dilakukan root tanpa login**
1. **Operasi darurat saja**: membuat owner pertama, daftar user, reset password, reset TOTP dan recovery code, cabut sesi, mode panel.
2. **Akses penuh setara owner.** Lebih praktis, tetapi skrip root dan salah ketik mendapat permukaan yang lebih luas, dan audit tidak membedakan tindakan darurat dari kerja biasa.

**Cara CLI membawa sesi**
1. **Bearer token** (`Authorization: Bearer rks1_…`), disimpan CLI di file `0600`. Tidak dikirim otomatis oleh browser, jadi tidak butuh CSRF.
2. **Cookie** seperti browser. Butuh CSRF juga untuk CLI, tanpa manfaat.

## Keputusan

**Akses socket**: pilihan 1 (keputusan owner).
- Installer membuat grup sistem `rakitra`, dan direktori `/run/rakitra/rakitrad/` dengan mode `2750`, milik `rakitrad:rakitra` (tmpfiles.d). Bit setgid membuat `api.sock` dan `api.lock` mewarisi grup `rakitra` tanpa `rakitrad` perlu menjadi anggota grup itu.
- `rakitrad` membuat `api.sock` dengan mode `0660` dan `api.lock` dengan mode `0600`. Direktori yang bukan miliknya, berupa symlink, terbuka untuk user lain (bit "other" mana pun), punya izin tulis grup, atau punya izin grup tanpa setgid membuatnya menolak start. Aturan untuk direktori di atasnya tetap seperti ADR 0004.
- Pemeriksaan uid sebelum koneksi mendapat slot (ADR 0004) diganti: izin file yang menentukan siapa bisa menyambung. `SO_PEERCRED` tetap dibaca sebelum satu byte pun dibaca, untuk asal (`source`) dan jalur darurat root.
- Admin menambahkan user ke grup dengan `usermod -aG rakitra <user>`. Grup itu hanya memberi hak menyambung, bukan hak apa pun di API.

**Autentikasi**: setiap request wajib sesi yang masih berlaku, kecuali:
- `GET /v1/health` dan `GET /v1/version`;
- login (`POST /v1/session`), yang dijaga rate limit 2.3;
- jalur darurat root di bawah.

Sesi dibawa dengan salah satu cara berikut, di semua transport:
- **Bearer token** (pilihan 1) untuk CLI. Request dengan bearer token tidak butuh token CSRF.
- **Cookie** `__Host-rakitra-session` (`Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`) untuk browser. Request yang mengubah state (selain `GET`, `HEAD`, `OPTIONS`) dengan cookie wajib membawa header `X-CSRF-Token` yang cocok dengan sesi.

Request yang membawa keduanya, atau membawa lebih dari satu cookie sesi, ditolak `400`. Dengan begitu tidak ada aturan prioritas yang bisa disalahgunakan.

**Asal (`source`)**: untuk koneksi socket, `socket:uid=<uid>`. Untuk koneksi dari proxy, alamat IP client yang dikirim proxy (M5). Nilai ini masuk ke audit dan menjadi kunci rate limit.

**Jalur darurat root**: pilihan 1 (keputusan owner).
- Peer dengan uid `0` yang tidak membawa sesi bertindak sebagai `root`. Hanya operasi berikut yang terbuka untuknya:
  - membuat owner pertama, hanya selama belum ada user sama sekali;
  - melihat daftar user;
  - reset password seorang user;
  - reset TOTP dan recovery code seorang user (keduanya dihapus, dan user itu mendaftar ulang setelah login);
  - mencabut semua sesi seorang user;
  - mengubah mode panel (M5).
- Reset password dan reset TOTP juga mencabut semua sesi user itu dalam transaksi yang sama.
- Setiap operasi darurat dicatat di audit dengan actor `root` dan source `socket:uid=0`.
- Root yang membawa sesi bertindak sebagai user sesi itu, dengan aturan biasa.
- Jalur ini tidak pernah terbuka lewat proxy, karena uid hanya ada di socket.

**Otorisasi di lapisan service**:
- Setiap operasi service menerima `Principal` (`User(Session)` atau `Root`) dan memeriksanya sendiri, sebelum menyentuh database. Handler HTTP hanya menerjemahkan request menjadi pemanggilan service. Pemeriksaan tidak bisa terlewat walaupun handler baru lupa memeriksanya.
- MVP hanya punya role `owner`, yang boleh semua operasi. RBAC penuh datang di fase 2 lewat titik pemeriksaan yang sama.
- Aksi sensitif butuh mode sudo, yaitu login atau autentikasi ulang dalam 10 menit terakhir: ubah mode panel, lihat secret, hapus project, kelola user, kelola server. Tanpa mode sudo, jawabannya `403 reauth_required`, dan client meminta password (dan TOTP) lalu memanggil `POST /v1/session/reauth`.
- Setiap aksi yang mengubah state dicatat di audit oleh repository, dalam transaksi yang sama dengan perubahannya (sudah berlaku sejak M1).

## Konsekuensi

- `rakitra bridge` dan CLI lokal bisa dipakai anggota grup `rakitra` tanpa `sudo`. Tanpa login, mereka hanya bisa memakai `health`, `version`, dan login itu sendiri.
- Unit tmpfiles dari installer (M6) menjadi `d /run/rakitra/rakitrad 2750 rakitrad rakitra`, dan installer membuat grup `rakitra`.
- Root kehilangan akses penuh tanpa login yang ia punya di fase 0. Operasi lain sebagai root butuh `rakitra login` seperti user lain.
- Pemeriksaan direktori socket di `rakitrad` dan test-nya diubah di 2.4.
- Dokumen yang diperbarui: [01-architecture](../01-architecture.md) (aturan socket), [04-security](../04-security.md) (autentikasi dan otorisasi), [06-interfaces](../06-interfaces.md) (CLI), dan status ADR 0004.
- Matriks otorisasi ([testing](../dev/testing.md#matriks-otorisasi)) mulai dipakai di 2.5, dengan baris tambahan untuk root tanpa sesi, bearer token, dan cookie tanpa token CSRF.
