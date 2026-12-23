# 0008 · Enkripsi secret: format, master key, dan rotasi

- **Status**: Diterima
- **Tanggal**: 2026-12-11
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-11, termasuk keenam dependensi langsung dan angka default (64 KiB, 256 variabel per app, `RESTRICT`)
- **Amandemen**: disetujui owner, 2026-12-11, setelah langkah 1.4a dibangun (PR #34). Lihat [Amandemen 2026-12-11](#amandemen-2026-12-11).
- **Amandemen kedua**: disetujui owner, 2026-12-11, setelah langkah 1.4c dibangun (PR #37). Lihat [Amandemen 1.4c](#amandemen-14c).
- **Amandemen ketiga**: disetujui owner, 2026-12-11, dalam rencana langkah 2.1 (secret TOTP disegel `rakitra-crypto`). Lihat [Amandemen 2.1b](#amandemen-21b).
- **Amandemen keempat**: disetujui owner, 2026-12-14, dalam rencana langkah 3.5d (token HTTPS repo Git privat). Lihat [Amandemen 3.5d](#amandemen-35d).
- **Amandemen kelima**: disetujui owner, 2026-12-13, dalam rencana langkah 3.6 (secret webhook). Lihat [Amandemen 3.6a](#amandemen-36a).
- **Amandemen keenam**: disetujui owner, 2026-12-19, dalam rencana langkah 5.3 ([ADR 0018](0018-proxy-tls.md)) (private key sertifikat). Lihat [Amandemen 5.3d](#amandemen-53d).

## Konteks

Env var app (`DATABASE_URL`, token API, dan sejenisnya) disimpan di SQLite dan harus terenkripsi at-rest ([04-security](../04-security.md#secrets)). File database bisa bocor tanpa server ikut ditembus, misalnya lewat:
- backup pra-migrasi di direktori data;
- backup S3 (fase 2);
- disk lama;
- salinan untuk debugging.

Langkah [1.4](../roadmap/fase-1.md#m1--domain-data-dan-crypto) meminta keputusan tentang empat hal: lokasi dan pemuatan master key, rotasinya, bentuk ciphertext, dan dependensi crypto-nya.

Batasan:
- Tidak ada kriptografi buatan sendiri. Hanya crate RustCrypto/`ring`/`rustls` dan crate yang disetujui lewat ADR ([coding-standards](../dev/coding-standards.md)).
- `unsafe` dilarang di crate milik sendiri.
- RAM `rakitrad` ≤ 25 MB, dan binary-nya ≤ 4 MB (sekarang 3,5 MB).
- `rakitrad` berjalan sebagai user biasa. Hanya `rakitra-helper` yang root.
- Distro tier 1 memakai systemd (Debian, Ubuntu) dan OpenRC (Alpine, M8).
- Tanpa versi crate ganda (`deny.toml`).

## Pilihan yang dipertimbangkan

**Algoritma**
1. **XChaCha20-Poly1305** (`chacha20poly1305`, RustCrypto). Nonce 192-bit boleh acak tanpa risiko tabrakan yang berarti. Algoritma ini cepat tanpa AES-NI, cocok untuk VPS kecil dan ARM. Sudah tercatat di 04-security.
2. **AES-256-GCM.** Nonce 96-bit butuh penghitung atau batas jumlah pesan per key. Algoritma ini juga lambat dan rawan timing tanpa akselerasi hardware.

**Dari mana `rakitrad` mendapat master key**
1. **File yang bisa dibaca user `rakitrad`.** Ini cara paling sederhana. Kelemahannya, bug pembacaan file sembarang di `rakitrad`, misalnya path traversal, langsung membocorkan key.
2. **Helper membaca file milik root lalu mengirim key lewat IPC.** Cara ini seragam untuk systemd dan OpenRC. Kelemahannya, protokol IPC helper harus berubah, dan proses mana pun yang berjalan sebagai user `rakitrad` bisa meminta key yang sama.
3. **systemd credential** (`LoadCredentialEncrypted=`). Key at-rest dienkripsi dengan `systemd-creds`, terikat ke TPM2 kalau tersedia, atau ke host key milik root. systemd hanya memberikan isinya ke service `rakitrad`, lewat `$CREDENTIALS_DIRECTORY` (ramfs privat yang tidak masuk swap). Tidak ada kode helper yang dibutuhkan, dan user `rakitrad` tidak bisa membaca sumbernya di disk. Kelemahannya, cara ini hanya ada di systemd.

## Keputusan

XChaCha20-Poly1305. Untuk master key: pilihan 3 di systemd, dengan antarmuka yang netral sehingga OpenRC bisa memakai cara lain di M8.

### Crate `rakitra-crypto`

- Library murni. Input-nya byte key dan plaintext. Tidak ada I/O kecuali `getrandom` untuk nonce dan key baru. Tidak ada `unsafe`, dan lint `arithmetic_side_effects` = deny.
- Semua plaintext masuk dan keluar sebagai `secrecy::SecretString`. Key disimpan dalam `SecretBox` dan di-*zeroize* saat dilepas. Buffer sementara berisi plaintext juga di-zeroize. Tipe yang memegang key tidak punya `Debug` yang menampilkan isi, dan tidak punya `Clone`.
- Error tidak pernah memuat key, plaintext, atau ciphertext. Error hanya menyebut jenis kegagalan, misalnya `UnknownKey { id }`, `Tampered`, atau `Malformed`.

### Hierarki key

- **Master key:** 32 byte acak dari OS, diberi nomor `id` (u32, mulai 1).
- **Key per tujuan:** diturunkan dengan HKDF-SHA256 (`ikm` = master key, `info` = `"rakitra env-var v1"`). Penggunaan berikutnya, misalnya backup terenkripsi atau token, memakai `info` lain dari master yang sama, tanpa pernah memakai satu key untuk dua algoritma.

### Bentuk ciphertext (versi 1)

```
versi (1 byte, 0x01) ‖ key id (4 byte, big-endian) ‖ nonce (24 byte) ‖ ciphertext ‖ tag (16 byte)
```

- AAD berisi `header ‖ "rakitra env-var v1" ‖ 0x00 ‖ app id (36 byte teks) ‖ 0x00 ‖ nama variabel`. Ciphertext yang dipindah ke app atau ke nama variabel lain, atau header yang diubah, gagal didekripsi sebagai `Tampered`.
- Plaintext berupa UTF-8 tanpa NUL, paling panjang 64 KiB (env var Linux maksimal 128 KiB per string).
- Versi lain atau ukuran yang tidak masuk akal ditolak sebagai `Malformed` sebelum dekripsi dicoba.

### Tabel `env_vars` (migrasi `0004`)

- Kolom: `app_id`, `name`, `key_id`, `value` (BLOB ciphertext di atas), `created_at`, `updated_at`. Primary key-nya `(app_id, name)`.
- `CHECK` mengatur ukuran BLOB (paling banyak 1 + 4 + 24 + 65.536 + 16 byte) dan aturan nama yang sama dengan `EnvVarName`.
- `key_id` juga disimpan sebagai kolom, supaya rotasi bisa menghitung baris yang masih memakai key lama.
- Paling banyak 256 variabel per app.
- Menghapus app yang masih punya env var ditolak (`RESTRICT`), konsisten dengan domain.
- Setiap set dan hapus dicatat di `audit_log` dengan target nama variabelnya, **tanpa nilai**.

### Pemuatan key di `rakitrad`

- `rakitrad --key-dir <DIR>` membaca semua file `master-<id>.key` di direktori itu. Setiap file harus:
  - berukuran tepat 32 byte;
  - berupa file biasa, bukan symlink;
  - milik user proses atau root;
  - tidak bisa dibaca user lain.

  Default `--key-dir` adalah `$CREDENTIALS_DIRECTORY` kalau di-set oleh systemd.
- Installer (M6) membuat `master-1` dengan `systemd-creds encrypt` dan menulis `LoadCredentialEncrypted=master-1.key:/etc/rakitra/keys/master-1.cred` di unit `rakitrad`. Hasilnya, key at-rest terenkripsi ke TPM2 kalau ada, dan ke host key milik root kalau tidak. Cara memuat key di OpenRC diputuskan di M8. Kandidatnya: helper atau `rakitra-run` memberikan isinya lewat file descriptor saat start.
- `rakitrad` **menolak start** dalam dua keadaan: tidak ada key sama sekali, atau `env_vars` memakai key id yang tidak dimuat. Pesannya menyebut id yang hilang. Secret yang tidak bisa dibuka lebih baik ketahuan saat start daripada saat deploy.
- `rakitrad` tidak pernah menulis key ke disk, log, atau API.

### Rotasi

- Key baru mendapat id terbesar + 1 dan menjadi key **aktif**: semua enkripsi baru memakainya. Key lama tetap dipakai untuk membuka baris lama.
- Setelah key baru dimuat, `rakitrad` mengenkripsi ulang baris yang masih memakai key lama. Prosesnya berjalan per batch dalam transaksi, masing-masing dengan entri audit `env.rekey` (jumlah dan key id, tanpa nama atau nilai).
- Key lama boleh dibuang setelah tidak ada lagi baris yang memakainya. API menunjukkan jumlah baris per key id.
- Membuat dan memasang key baru butuh root, jadi dilakukan lewat installer atau CLI root (M4/M6), bukan lewat API.

### Yang dilindungi dan yang tidak

- **Dilindungi:**
  - file database dan semua salinannya (backup, salinan pra-migrasi) yang bocor tanpa key;
  - ciphertext yang ditukar antar-app atau antar-nama;
  - header yang diubah;
  - key yang terbaca lewat bug pembacaan file di `rakitrad`, karena di systemd sumber key tidak bisa dibaca user `rakitrad`.
- **Tidak dilindungi:**
  - eksekusi kode di dalam `rakitrad`. `rakitrad` memegang key di memori, karena dibutuhkan untuk menulis env file app dan menampilkan secret setelah re-auth;
  - root di server;
  - memori `rakitrad` yang masuk swap. Mitigasinya `MemorySwapMax=0` di unit, yang ditulis installer (M6). `mlock` butuh `unsafe` dan tidak dipakai.
- **Kehilangan key berarti secret hilang.** Backup database tanpa key tidak bisa memulihkan env var. Installer dan dokumentasi meminta owner menyimpan salinan key di tempat terpisah.

### Dependensi baru (butuh persetujuan owner)

Semuanya berlisensi MIT atau Apache-2.0, dan tanpa versi ganda dengan isi `Cargo.lock` sekarang (dicek di proyek percobaan).

**Langsung**

| Crate | Versi | Dari | Untuk |
|---|---|---|---|
| `chacha20poly1305` | 0.11 | RustCrypto | AEAD; `chacha20` 0.10.2 sudah ada |
| `hkdf` | 0.13 | RustCrypto | penurunan key |
| `sha2` | 0.11 | RustCrypto | penurunan key |
| `zeroize` | 1.9 | RustCrypto | menghapus isi key dan plaintext dari memori |
| `secrecy` | 0.10 | iqlusion | `SecretString` dan `SecretBox` |
| `getrandom` | 0.4 | rust-random | key dan nonce; sudah ada lewat `uuid` |

**Transitif baru** (semuanya RustCrypto): `aead`, `poly1305`, `universal-hash`, `cipher`, `inout`, `crypto-common`, `hybrid-array`, `typenum`, `digest`, `hmac`, `block-buffer`, `cmov`, `ctutils`.

## Konsekuensi

- Langkah 1.4 dibagi menjadi dua PR. Keduanya 🔒 dan wajib review independen.
  - **1.4a:** crate `rakitra-crypto`, berisi keyring, enkripsi/dekripsi env var, format v1, dan fuzz target untuk dekripsi data acak.
  - **1.4b:** migrasi `0004` (`env_vars`), repository set/baca/daftar/hapus dengan audit, pemuatan key di `rakitrad` (`--key-dir`), dan rotasi ulang (`env.rekey`).
- Test yang dibutuhkan:
  - vektor uji tetap untuk format v1;
  - tamper per byte header, nonce, ciphertext, dan tag;
  - AAD yang ditukar;
  - key id yang tidak dikenal;
  - plaintext di batas 64 KiB;
  - property test round-trip;
  - fuzz target untuk ciphertext acak.
- Dokumen yang diperbarui:
  - [04-security](../04-security.md#secrets): sumber key dan batas perlindungan;
  - [08-data](../08-data.md): tabel `env_vars`;
  - [01-architecture](../01-architecture.md): crate baru;
  - [coding-standards](../dev/coding-standards.md): daftar crate crypto yang disetujui;
  - CHANGELOG, setelah 1.4b.
- Perkiraan binary `rakitrad` bertambah sekitar 50–100 KiB. Angka ini diukur di 1.4a.
- Mengganti algoritma atau bentuk ciphertext di kemudian hari berarti versi format baru (`0x02`) dan enkripsi ulang lewat mekanisme rotasi yang sama.

## Amandemen 2026-12-11

Membangun dan me-review langkah 1.4a (PR #34) memperlihatkan bahwa jenis error untuk header yang diubah lebih rinci daripada teks di atas. Owner menyetujui perubahan ini. Bagian ini mengalahkan teks di atasnya bila keduanya berbeda.

1. **Header yang diubah tidak pernah terbuka, tetapi jenis error-nya tergantung apa yang berubah:**
   - versi bukan `0x01`, atau key id 0: `Malformed`;
   - key id yang tidak dimuat: `UnknownKey { id }`;
   - key id lain yang dimuat: `Tampered`, karena header ikut di AAD.
2. **Ukuran dicek sebelum key dicari.** Byte yang tidak mungkin berupa nilai tersegel (lebih pendek dari 45 byte atau lebih panjang dari 65.581 byte) adalah `Malformed`, key apa pun yang disebut header-nya. Jadi `UnknownKey` hanya muncul untuk nilai yang ukurannya masuk akal, dan pemanggil bisa membacanya sebagai "key ini perlu dimuat", bukan "data rusak".
3. **Langkah 1.4b dipecah dua.** 1.4b berisi migrasi `0004` dan repository di `rakitra-db`; 1.4c berisi pemuatan key di `rakitrad` (`--key-dir`), penolakan start, dan rotasi saat start. Satu batch rotasi juga dibatasi sekitar 1 MiB nilai, bukan hanya 100 baris, agar tetap dalam anggaran RAM `rakitrad`.
4. **Penghapusan key dari memori bersifat *best effort*.** Key turunan dibuat langsung di buffer milik pemanggil dan cipher disimpan di heap, sehingga memindahkannya tidak meninggalkan salinan key. Salinan yang dibuat compiler di stack tetap tidak bisa dihapus dengan Rust yang aman.

## Amandemen 1.4c

Review independen langkah 1.4c (PR #37) menghasilkan aturan yang lebih rinci daripada bagian [Pemuatan key di `rakitrad`](#pemuatan-key-di-rakitrad) dan [Rotasi](#rotasi). Owner menyetujui aturan ini pada 2026-12-11. Bagian ini mengalahkan teks di atasnya bila keduanya berbeda. Rinciannya untuk operator ada di [04-security](../04-security.md#memuat-master-key).

1. **Jalur ke key.** `--key-dir` dan `$CREDENTIALS_DIRECTORY` harus path absolut tanpa `..`. Setiap direktori di atasnya harus milik root atau `rakitrad` dan tidak bisa ditulis orang lain, kecuali ber-sticky bit, sama seperti direktori socket. File key dibuka dengan `O_NOFOLLOW | O_NONBLOCK`, lalu diperiksa ulang lewat `fstat`. Dengan begitu link atau FIFO yang ditukar setelah pemeriksaan tidak pernah dibaca.
2. **Mode file key.** Hanya 0400 atau 0600. Pengecualiannya file root:root bermode 0440 di direktori credential systemd (tepat di bawah `/run/credentials/`). Di tmpfs, systemd memberi `rakitrad` akses baca lewat ACL, dan bit grup menunjukkan *mask* ACL itu.
3. **Alasan ketiga untuk menolak start: key aktif yang salah.** Untuk setiap key yang dipakai, sampai 3 env var dibuka saat start. Kalau key aktif tidak membuka satu pun, `rakitrad` menolak start, karena nilai baru akan disegel dengan key itu. Kalau key lama yang tidak membuka satu pun, `rakitrad` hanya memberi peringatan. Setelah rotasi, key lama bisa saja hanya menyegel nilai yang rusak, dan nilai itu hanya bisa di-set ulang selama `rakitrad` berjalan.
4. **Rotasi tidak pernah tertahan oleh satu baris.** Baris yang tidak bisa dibuka atau di-decode dilewati, tetap memakai key lamanya, dan dihitung serta dicatat di log. Batch berjalan dengan cursor `(app_id, name)`. Rotasi hanya dijalankan kalau ada env var di key lama. Rotasi yang terpotong karena shutdown dicatat dengan peringatan.

## Amandemen 2.1b

Secret TOTP (langkah 2.1) harus bisa dibaca lagi untuk memverifikasi kode, jadi disimpan tersegel seperti env var. Owner memilih cara ini pada 2026-12-11. Bagian ini menambah tujuan kedua untuk master key, tanpa mengubah format atau aturan env var.

1. **Key tersendiri.** Key untuk secret TOTP diturunkan dari setiap master key dengan HKDF-SHA256, tanpa salt, dengan `info` `rakitra totp v1`. Key env var (`info` `rakitra env-var v1`) tidak pernah dipakai untuk TOTP, dan sebaliknya.
2. **Format yang sama, ukuran tetap.** Format versi 1 dipakai apa adanya: `0x01 ‖ key id ‖ nonce 24 byte ‖ ciphertext ‖ tag 16 byte`. Secret TOTP selalu 20 byte, jadi nilai tersegelnya tepat 65 byte. Ukuran lain ditolak sebagai `Malformed` sebelum key dicari.
3. **Terikat ke user.** Associated data-nya `header ‖ "rakitra totp v1" ‖ 0x00 ‖ user id`. Secret yang dipindah ke user lain, atau dibaca sebagai env var, tidak terbuka (`Tampered`).
4. **Ikut rotasi.** Kolom key id disimpan di samping nilai tersegel, seperti `env_vars`. Pemeriksaan key yang dipakai saat start dan rotasi saat start mencakup secret TOTP juga (diterapkan di 2.1c, bersama tabel `credentials`).

## Amandemen 3.5d

Repo Git privat butuh token HTTPS yang harus bisa dibaca lagi setiap kali repo diambil, jadi token itu disimpan tersegel seperti secret TOTP. Owner memilih cara ini pada 2026-12-13 dan menyetujui rinciannya pada 2026-12-14. Bagian ini menambah tujuan ketiga untuk master key, tanpa mengubah format atau aturan env var dan TOTP. Cara token dipakai ada di [ADR 0011, amandemen 3.5d](0011-deployments-and-releases.md#amandemen-35d).

1. **Key tersendiri.** Key untuk token repo diturunkan dari setiap master key dengan HKDF-SHA256, tanpa salt, dengan `info` `rakitra git-token v1`. Key env var dan key TOTP tidak pernah dipakai untuk token repo, dan sebaliknya.
2. **Format yang sama.** Format versi 1 dipakai apa adanya. Plaintext berupa 1–1024 karakter ASCII yang terlihat (`0x21`–`0x7E`), jadi nilai tersegelnya 46–1069 byte. Ukuran lain ditolak sebagai `Malformed` sebelum key dicari.
3. **Terikat ke app.** Associated data-nya `header ‖ "rakitra git-token v1" ‖ 0x00 ‖ app id`. Token yang dipindah ke app lain, atau dibaca sebagai env var atau secret TOTP, tidak terbuka (`Tampered`).
4. **Ikut rotasi.** Kolom key id disimpan di samping nilai tersegel. Pemeriksaan key yang dipakai saat start (sampai 3 nilai per key, [amandemen 1.4c](#amandemen-14c)) dan rotasi saat start mencakup token repo juga, dengan batch dan cursor seperti env var. Entri audit rotasinya `git_source.token.rekey`.
5. **Tidak pernah ditampilkan lagi.** API hanya menjawab apakah token ada. Plaintext hanya dibuka di `rakitrad` saat fetch, dikirim ke helper sebagai `SecretString`, dan tidak pernah masuk log, audit, atau pesan error.

## Amandemen 3.6a

Webhook GitHub dan GitLab ([ADR 0014](0014-webhooks.md)) memverifikasi setiap pengiriman dengan secret bersama yang harus bisa dibaca lagi, jadi secret itu disimpan tersegel seperti secret TOTP. Owner memilih cara ini pada 2026-12-13. Bagian ini menambah tujuan keempat untuk master key, tanpa mengubah format atau aturan tujuan lain.

1. **Key tersendiri.** Key untuk secret webhook diturunkan dari setiap master key dengan HKDF-SHA256, tanpa salt, dengan `info` `rakitra webhook v1`. Key env var, TOTP, dan token repo tidak pernah dipakai untuk secret webhook, dan sebaliknya.
2. **Format yang sama, ukuran tetap.** Format versi 1 dipakai apa adanya. Secret webhook selalu 32 byte, jadi nilai tersegelnya tepat 77 byte. Ukuran lain ditolak sebagai `Malformed` sebelum key dicari.
3. **Terikat ke app.** Associated data-nya `header ‖ "rakitra webhook v1" ‖ 0x00 ‖ app id`. Secret yang dipindah ke app lain, atau dibaca sebagai tujuan lain, tidak terbuka (`Tampered`).
4. **Ikut rotasi.** Kolom key id disimpan di samping nilai tersegel. Pemeriksaan key yang dipakai saat start dan rotasi saat start mencakup secret webhook juga, dengan batch dan cursor seperti token repo. Entri audit rotasinya `git_source.webhook.rekey`.
5. **Ditampilkan sekali.** Plaintext hanya ditampilkan dalam jawaban yang membuatnya. Setelah itu API hanya menjawab apakah webhook ada, dan secret hanya dibuka di `rakitrad` untuk memverifikasi pengiriman.

## Amandemen 5.3d

`rakitrad` menyimpan private key setiap sertifikat supaya bisa mengirimnya lagi ke proxy yang kehilangan file-nya ([ADR 0018](0018-proxy-tls.md)), jadi private key itu disimpan tersegel. Bagian ini menambah tujuan kelima untuk master key, tanpa mengubah format atau aturan tujuan lain.

1. **Key tersendiri.** Key untuk private key sertifikat diturunkan dari setiap master key dengan HKDF-SHA256, tanpa salt, dengan `info` `rakitra certificate-key v1`. Key untuk tujuan lain tidak pernah dipakai untuk private key sertifikat, dan sebaliknya.
2. **Format yang sama.** Format versi 1 dipakai apa adanya. Plaintext berupa PEM 1–16.384 byte, jadi nilai tersegelnya 46–16.429 byte. Ukuran lain ditolak sebagai `Malformed` sebelum key dicari.
3. **Terikat ke domain.** Associated data-nya `header ‖ "rakitra certificate-key v1" ‖ 0x00 ‖ id domain`. Private key yang dipindah ke domain lain, atau dibaca sebagai tujuan lain, tidak terbuka (`Tampered`).
4. **Ikut rotasi.** Kolom key id disimpan di samping nilai tersegel. Pemeriksaan key yang dipakai saat start dan rotasi saat start mencakup private key sertifikat juga, dengan batch dan cursor seperti token repo. Entri audit rotasinya `certificate.rekey`.
5. **Tidak pernah ditampilkan.** API tidak punya jalan untuk membacanya. Plaintext hanya dibuka di `rakitrad` saat proxy meminta sertifikat itu, lalu dikirim lewat `proxy.sock`. Di disk proxy, private key tersimpan tanpa enkripsi dengan mode `0600`; alasannya ada di ADR 0018.

## Amandemen 9.1: kredensial provider DNS

Kredensial provider DNS-01 ([ADR 0042](0042-dns-01.md)) memakai tujuan kunci #5, konteks `rakitra dns-provider v1`, dengan aturan yang sama seperti private key sertifikat:

1. **Tersegel per provider.** Plaintext 1–4.096 byte (token atau rahasia TSIG), tersimpan di `dns_providers.sealed` (46–4.141 byte). Konfigurasi yang tidak rahasia (zona, endpoint, nama key) ada di kolom `config` sebagai JSON.
2. **Terikat ke provider.** Associated data-nya `header ‖ "rakitra dns-provider v1" ‖ 0x00 ‖ id provider`. Baris yang dipindah ke provider lain tidak terbuka (`Tampered`).
3. **Ikut rotasi.** `dns_provider_key_counts`, `dns_provider_keys_that_fail`, dan `rekey_dns_providers` bekerja seperti versi lain; entri auditnya `dns_provider.rekey`. Key lama yang hilang hanya peringatan saat start: provider itu dilewati sampai ditambahkan lagi.
4. **Tidak pernah ditampilkan.** API tidak mengembalikan kredensial; hanya `rakitrad` yang membukanya saat pesanan DNS-01 berjalan.

## Amandemen 6.1: host tanpa `systemd-creds`

`systemd-creds` dan `LoadCredentialEncrypted=` baru ada sejak systemd 250, sedangkan Ubuntu 22.04 (tier 1) memakai systemd 249. Rancangan di atas tidak bisa dipasang di sana. Aturannya jadi:

1. **Systemd ≥ 250 dengan `systemd-creds`**: seperti di atas. Key di `/etc/rakitra/keys/master-1.cred` disegel ke TPM2 atau host key. Salinan tidak tersegel ditulis ke `/root/rakitra-master-1.key` (mode `0600`) hanya untuk dicadangkan, dan installer menyuruh pemiliknya memindahkannya dari server.
2. **Systemd lebih lama**: key disimpan tidak tersegel di `/etc/rakitra/keys/master-1.key`, milik root dengan mode `0600` di direktori root `0700`, dan unit memakai `LoadCredential=master-1.key:/etc/rakitra/keys/master-1.key`. `rakitrad` tetap menerimanya sebagai credential dan tidak pernah memiliki file itu, tetapi disk yang bocor membuka semua secret. Installer mengatakannya terang-terangan dan meminta key itu dicadangkan, karena itu satu-satunya salinannya.
3. Installer tidak pernah membuat key baru bila `master-1.cred` atau `master-1.key` sudah ada, karena key baru membuat semua secret tersimpan tidak terbaca.

