# 08 · Data (SQLite)

## Konfigurasi

Akses SQLite lewat crate `rakitra-db` yang memakai `rusqlite` dengan SQLite di-bundle, sehingga versi SQLite dikunci oleh `Cargo.lock` ([ADR 0003](adr/0003-rusqlite.md)).

- File ada di `<data>/rakitra.db`. Direktori data dibuat dengan mode `0700` dan file dengan `0600` sejak awal, tanpa jeda ketika file sempat terbuka untuk user lain. File WAL dan SHM mewarisi mode `0600`.
- Path direktori data harus absolut, UTF-8, dan merupakan path aslinya: tidak boleh melewati symlink di bagian mana pun dan tidak boleh mengandung `..`. Induknya dicek sebelum direktori dibuat, sehingga tidak ada yang dibuat lewat symlink. Direktori, `rakitra.db`, dan `rakitra.lock` harus milik user proses, tidak boleh bisa diakses user lain, dan harus berupa direktori atau file biasa (bukan symlink, FIFO, atau socket). File dicek dengan `lstat` sebelum dibuka, dan file baru dibuat dengan `O_EXCL`, sehingga symlink tidak pernah diikuti. Kalau salah satu syarat itu dilanggar, database tidak dibuka dan error-nya menyebut masalahnya. SQLite juga membuka file dengan `SQLITE_OPEN_NOFOLLOW` dan tidak pernah membuat file sendiri. SQLite bawaan membaca nama berawalan `file:` sebagai URI apa pun flag-nya; karena semua path absolut, nama seperti itu tidak pernah terjadi.
- Satu proses per direktori data: `rakitra.lock` dikunci eksklusif (`flock`) sampai `Database::close` selesai, atau sampai handle terakhir dilepas. Proses kedua mendapat error `Locked`, bukan berbagi file.
- Writer: mode WAL, `synchronous=NORMAL`, `foreign_keys=ON`, `secure_delete=ON`, `recursive_triggers=ON`, `busy_timeout` 5 detik. `secure_delete` menimpa halaman yang dihapus di file utama. Data lama masih bisa tersisa di file WAL sampai checkpoint, dan di backup sebelum migrasi.
- Semua koneksi: `SQLITE_DBCONFIG_DEFENSIVE` (skema dan header file tidak bisa diubah lewat SQL), string berkutip ganda ditolak (`"x"` selalu nama kolom, jadi salah ketik langsung gagal), dan `trusted_schema=OFF`. Koneksi reader dibuka read-only dan `query_only=ON`.
- Satu thread writer menerima pekerjaan lewat channel bounded (64 antrean). Saat antrean penuh, pemanggil menunggu sehingga memori tidak tumbuh tanpa batas. Pekerjaan dijalankan berurutan. Penulisan yang sudah masuk antrean tetap dijalankan walaupun pemanggilnya berhenti menunggu.
- Bacaan memakai 4 koneksi read-only. Semaphore berisi 4 izin membatasi bacaan yang berjalan, sehingga bacaan berikutnya menunggu tanpa memakan thread blocking.
- `Database::close` menunggu bacaan yang sedang berjalan lalu menutup semua reader, menjalankan penulisan yang masih di antrean, menutup writer, dan baru setelah itu melepas `rakitra.lock`. Setelah close, lewat clone mana pun, bacaan gagal dengan `Closed` dan penulisan dengan `WriterStopped`. `rakitrad` memanggilnya saat berhenti. Membuka database bersifat blocking (I/O file, dan penyalinan sebelum migrasi).
- `Database::check` membaca versi skema lewat koneksi read-only dan membandingkannya dengan `SCHEMA_VERSION` milik build ini. Ini membuktikan database masih bisa dibaca dan belum diubah pihak lain. Versi yang berbeda menghasilkan error `SchemaChanged`. `GET /v1/health` memakai pengecekan ini ([ADR 0004](adr/0004-local-api.md)).
- Build release memakai `panic = "abort"`: panic di query menghentikan proses. Perilaku "writer berhenti" (`WriterStopped`) dan "reader gagal" (`ReaderFailed`) akibat panic hanya terjadi di build yang melakukan unwind, seperti test.
- Semua SQL adalah konstanta di `crates/rakitra-db/src/sql.rs` dengan parameter `?N`. Nilai hanya lewat parameter binding, dan tidak ada SQL yang dirangkai dari string input. Test menyiapkan (`prepare`) setiap konstanta pada skema hasil migrasi, sebagai pengganti query yang dicek saat compile.
- Error tidak memuat nilai yang tersimpan, hanya path, nama aturan, dan batas, sehingga aman dicatat di log.
- Database hanya ada di server **main**. Worker menyimpan desired state dalam file berversi, bukan SQLite.

## Migrasi

- Migrasi berversi disimpan di `crates/rakitra-db/migrations/` dan di-embed ke binary. Versi skema dicatat di `PRAGMA user_version`.
- Migrasi hanya maju (forward-only). Setiap migrasi berjalan dalam satu transaksi bersama kenaikan `user_version`, sehingga migrasi yang gagal tidak meninggalkan perubahan apa pun.
- Database dari build yang lebih baru (versi di atas yang dikenal) ditolak tanpa diubah.
- Sebelum migrasi pada database yang sudah berisi, `rakitra-db` membuat backup otomatis `<data>/rakitra-v<versi lama>-<unix ms>.db` (`VACUUM INTO`, mode `0600`). Kalau backup gagal, migrasi tidak dijalankan.
- Setelah migrasi **berhasil**, 3 backup pra-migrasi disimpan: backup yang baru dibuat, ditambah 2 terbaru lainnya (menurut milidetik di nama file, lalu versi). Sisanya dihapus ([ADR 0007](adr/0007-audit-retention.md)). Backup yang baru dibuat tidak pernah ikut terhapus, walaupun backup lama punya waktu lebih baru karena jam server pernah terlalu maju. Kalau migrasi gagal, tidak ada yang dihapus. Yang dihitung hanya file yang namanya persis `rakitra-v<angka>-<angka>.db` dan yang berupa file biasa milik user proses dengan mode privat (dicek dengan `lstat`, symlink tidak diikuti). File dengan nama seperti itu yang tidak memenuhi syarat dibiarkan dan dilaporkan. Kegagalan menghapus tidak menghentikan pembukaan database; semuanya tersedia lewat `Database::backup_problems`, dan `rakitrad` mencatat masing-masing sebagai peringatan saat start.
- Test mengunci checksum setiap migrasi yang sudah dirilis.
- Setiap migrasi punya test: skema sebelum → migrasi → data lama tetap valid dan terbaca.
- Migrasi yang sudah dirilis **tidak boleh diubah**. Koreksi dibuat sebagai migrasi baru.

## Tabel inti (sketsa)

| Kelompok | Tabel |
|---|---|
| Identitas | `users`, `credentials` (password/passkey/totp), `sessions`, `api_tokens`, `devices`, `vpn_peers` |
| Workload | `projects`, `environments`, `apps`, `deployments`, `releases`, `databases` |
| Jaringan | `domains`, `certificates` (private key terenkripsi), `dns_providers` |
| Konfigurasi | `env_vars` (terenkripsi), `git_sources`, `git_tokens` (terenkripsi), `git_webhooks` (terenkripsi), `webhook_deliveries`, `settings` (bukan untuk secret: disimpan sebagai teks biasa) |
| Infrastruktur | `servers`, `backups` |
| Jejak | `audit_log` (append-only) |

ID memakai UUIDv7 (terurut waktu) dan dibungkus newtype di Rust (`AppId`, `UserId`, …) sehingga tidak bisa tertukar. Tipe ID ada di `rakitra-core`. Bentuk teksnya hanya satu: 36 karakter heksadesimal huruf kecil dengan tanda hubung (`0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f`). Huruf besar, kurung kurawal, awalan `urn:uuid:`, tanpa tanda hubung, versi selain 7, dan varian selain RFC 9562 ditolak saat parsing, sehingga satu ID tidak punya dua ejaan.

### Yang sudah ada (migrasi 0001)

- `settings`: kunci 1–128 byte (`a-z`, `0-9`, `.`, `_`, `-`, diawali huruf kecil), nilai maksimal 64 KiB, dan `updated_at` dalam milidetik Unix.
- `audit_log`: `seq` (urutan, `AUTOINCREMENT` sehingga nomor tidak pernah dipakai ulang dan kursor paging tetap valid), `id` (UUIDv7), `at`, `actor`, `action`, `target` (opsional), dan `source`. Setiap teks 1–256 byte tanpa karakter kontrol (Cc), pemisah baris/paragraf (U+2028, U+2029), atau karakter format (Cf, termasuk karakter arah teks dan karakter tak terlihat seperti U+200B dan U+FEFF). Pengecualiannya ZWJ dan ZWNJ (U+200D, U+200C), yang dibutuhkan emoji dan beberapa aksara. Dengan begitu satu entri tidak bisa memalsukan baris tambahan, membalik urutan teks yang terlihat (*Trojan Source*), atau menyelipkan karakter tak terlihat (`own\u200Ber` tampak seperti `owner`) saat ditampilkan atau diekspor.
- Trigger menolak setiap `UPDATE` pada `audit_log`. Sejak migrasi `0003` ([ADR 0007](adr/0007-audit-retention.md)), sebuah entri hanya boleh dihapus kalau umurnya minimal 90 hari menurut jam database **dan** entri itu yang tertua yang tersisa. Jadi riwayat hanya dipotong dari awal, tidak pernah dibolongi di tengah. `INSERT` dengan `seq` atau `id` yang sudah ada ditolak, sehingga `INSERT OR REPLACE` tidak bisa menghapus entri lama lalu menaruh versi palsu di nomor yang sama. Pernyataan skema (`DROP TABLE`, `DROP TRIGGER`, `ALTER TABLE`) tidak dicegah trigger; hanya migrasi yang menjalankannya. Trigger ini melindungi dari bug dan query yang salah, bukan dari proses yang punya akses langsung ke file database.

### Retensi `audit_log` (migrasi 0003)

- `Database::purge_audit(retention)` menghapus entri yang lebih tua dari `AuditRetention` (90–3650 hari, default 365), dari yang tertua, dan berhenti di entri pertama yang masih terlalu muda. Jam yang pernah mundur hanya menunda penghapusan, tidak membuat lubang. Umur diukur dengan jam database, ekspresi yang sama dengan lantai 90 hari di trigger, sehingga keduanya tidak bisa berselisih karena pembulatan.
- Setiap batch berisi paling banyak 5.000 entri dan merupakan satu transaksi bersama entri `audit.purge` (actor `rakitrad`, source `retention`, target misalnya `1234 events, seq 1-1234`). Target itu tidak memuat isi entri yang dihapus. Kalau entri itu gagal ditulis, penghapusannya batal. Antar-batch, penulisan lain bisa berjalan. Satu pemanggilan menjalankan paling banyak 1.000 batch (5 juta entri); sisanya menunggu pemanggilan berikutnya. Tidak ada yang perlu dihapus berarti tidak ada yang ditulis.
- `rakitrad` menjalankan retensi segera setelah socket API siap, lalu setiap 24 jam selama berjalan. Start yang gagal sebelum itu tidak memangkas apa pun. Jumlah entri yang dihapus dicatat di log. Kegagalan dicatat sebagai peringatan dan tidak menghentikan `rakitrad`. Batch yang sudah selesai sebelum kegagalan tetap terhapus (masing-masing dengan entri `audit.purge`-nya), dan sisanya menunggu retensi berikutnya. Saat `rakitrad` berhenti, batch yang sudah diserahkan ke writer tetap diselesaikan sebelum database ditutup.
- Lantai 90 hari, aturan potong-dari-awal, dan larangan `UPDATE`/`REPLACE` ada di trigger, jadi berlaku untuk query apa pun. Entri `audit.purge` ditulis oleh `purge_audit`, bukan dipaksakan oleh database: `DELETE` lain yang memenuhi kedua aturan itu, misalnya dari bug, tetap bisa berjalan tanpa jejak. Karena itu tidak ada kode lain yang menghapus dari `audit_log`, dan test menyiapkan setiap konstanta SQL sehingga `DELETE` baru langsung terlihat saat review. Batas umur sebenarnya diatur dengan argumen `rakitrad --audit-retention-days <hari>` (90–3650, default 365) di unit service milik root, bukan di database, sehingga tidak bisa diubah lewat API. Nilai di luar rentang membuat `rakitrad` menolak start.
- Retensi bergantung pada jam sistem: jam yang melompat jauh ke depan membuat entri dianggap tua lebih cepat. Sebaliknya, satu entri yang ditulis saat jam terlalu maju (misalnya tahun 2099) menahan semua penghapusan di belakangnya sampai waktu itu tiba, dan log tumbuh terus. Setelah setiap retensi, `rakitrad` mencatat peringatan kalau entri tertua bertanggal lebih dari 1 hari di masa depan. Yang dicek hanya entri tertua, karena hanya entri itu yang menahan penghapusan. Akibatnya, entri bertanggal masa depan yang ada di tengah log baru dilaporkan setelah semua entri di depannya terhapus, paling lambat setelah satu masa simpan. Entri yang sudah dihapus masih ada di backup pra-migrasi sampai dirotasi, dan di file WAL sampai checkpoint.

### Migrasi 0002 (workload)

| Tabel | Kolom | Aturan |
|---|---|---|
| `servers` | `id`, `name`, `role`, `created_at` | `name` unik. `role` berisi `main` atau `worker`, dan paling banyak ada satu `main` (unique index parsial). |
| `projects` | `id`, `name`, `created_at` | `name` unik di seluruh instalasi. |
| `environments` | `id`, `project_id`, `name`, `created_at` | `name` unik per project. |
| `apps` | `id`, `environment_id`, `server_id`, `name`, `memory_bytes`, `cpu_percent`, `created_at` | `name` unik di seluruh instalasi, karena app berjalan sebagai user Linux `rk-<app>` di server mana pun. Batas memori dan CPU boleh `NULL` (tanpa batas sendiri). |
| `domains` | `id`, `app_id` (NULL untuk domain panel, [ADR 0023](adr/0023-panel-domain-row.md)), `host`, `wildcard`, `created_at`, `redirect_to` | `host` berisi hostname kanonik. Untuk wildcard, `host` berisi hostname di bawah `*.` dan `wildcard` bernilai 1. Pasangan `(host, wildcard)` unik, jadi satu host hanya milik satu app. Hostname persis dan wildcard di atasnya boleh ada bersamaan; yang persis menang saat routing. `redirect_to` berisi id domain tujuan, atau NULL ([redirect domain](#redirect-domain-migrasi-0015)). |

- Setiap `CHECK` menuliskan aturan yang sama dengan tipe di `rakitra-core` ([aturan nama dan nilai](06-interfaces.md#aturan-nama-dan-nilai)): ID UUIDv7 kanonik, nama, hostname, batas memori, dan CPU. Jadi database tetap menolak nilai yang salah walaupun ada bug di Rust. Test mencoba nilai yang sama ke keduanya, termasuk lewat property test, dan memastikan jawabannya sama. Test dijalankan di koneksi writer yang sudah di-hardening, sehingga `CHECK` terbukti berjalan dengan `trusted_schema=OFF`.
- `length(x) = length(CAST(x AS BLOB))` di `CHECK` berarti ASCII tanpa NUL: `length()` menghitung karakter sampai NUL pertama, sedangkan panjang blob menghitung setiap byte.
- Penghapusan selalu `RESTRICT`: project yang masih punya environment, environment yang masih punya app, server yang masih menjalankan app, dan app yang masih punya domain (atau, sejak migrasi `0004`, env var) tidak bisa dihapus. Tidak ada yang terhapus berantai.
- `rakitrad` mendaftarkan server tempat ia berjalan sebagai server `main` saat start pertama, sebelum socket dibuka, kalau belum ada server `main`. Pendaftaran itu dicatat di log audit sebagai `server.add` oleh `rakitrad` dari `start`. Tanpa baris itu, app tidak punya server untuk dijalankan.
- Port app disimpan per instance sejak migrasi `0007`.
- Tabel lain dibuat bersama kodenya, masing-masing dengan migrasinya sendiri ([rencana Fase 1](roadmap/fase-1.md#m1--domain-data-dan-crypto)).

### Repository workload

`rakitra-db` menyediakan operasi buat, baca, daftar, dan hapus untuk kelima tabel di atas.

- Setiap perubahan disimpan dalam **satu transaksi** bersama entri `audit_log`-nya. Kalau entri audit gagal ditulis, perubahannya ikut batal, jadi tidak ada perubahan tanpa jejak.
- Setiap perubahan butuh `Actor`: siapa yang bertindak dan lewat mana (`socket`, `ssh`, alamat IP). Aturan teksnya sama dengan `audit_log`.
- Aksi yang dicatat: `server.add`, `server.remove`, `project.create`, `project.delete`, `environment.create`, `environment.delete`, `app.create`, `app.delete`, `domain.add`, `domain.remove`. Target berisi `nama (id)`, kecuali domain yang berisi host dan app pemiliknya (`*.example.com (web)`), karena host bisa sepanjang 253 karakter sedangkan target dibatasi 256 byte. Host yang terlalu panjang untuk muat di samping nama app (lebih dari sekitar 224 karakter) dipotong dari kiri dan diawali `…`; nama app dan ujung kanan host, yang menunjukkan zonanya, selalu tercatat.
- Pengecekan yang memberi arti pada error dijalankan di dalam transaksi yang sama: induk tidak ada (`NotFound`), nama atau host sudah dipakai (`Duplicate`), atau baris masih dipakai (`InUse`, misalnya "project still has environments"). Hanya ada satu writer, jadi tidak ada yang bisa berubah di antara pengecekan dan penulisan. `UNIQUE` dan foreign key di skema tetap menjadi pengaman terakhir.
- Server `main` tidak bisa dihapus. Server `worker` hanya bisa dihapus kalau tidak ada app yang berjalan di sana.
- Setiap baris yang dibaca di-decode kembali menjadi tipe `rakitra-core`. Baris yang tidak lolos, misalnya karena file database diubah di luar Rakitra, dilaporkan sebagai `Corrupt` dan tidak diteruskan. Host domain juga harus sudah dalam bentuk kanonik, supaya dua baris tidak bisa menunjuk host yang sama.
- Daftar (`servers`, `projects`, `environments`, `apps`, `domains`) diurutkan menurut nama atau host (hostname persis sebelum wildcard di atasnya) dan belum memakai paging. Daftar anak dan pengecekan induknya dibaca dalam satu snapshot, sehingga induk yang baru dihapus dilaporkan `NotFound`, bukan daftar kosong. Jumlah baris per instalasi diperkirakan kecil; paging ditambahkan bersama API yang memakainya bila dibutuhkan.

### Env var (migrasi 0004 dan 0013)

Nilai env var disegel oleh `rakitra-crypto` ([ADR 0008](adr/0008-secret-encryption.md)) sebelum sampai ke writer, dan dibuka setelah keluar dari reader. Jadi SQLite tidak pernah menyimpan plaintext, dan `rakitra-db` tidak memegang key: setiap operasi menerima `Keyring` dari pemanggil.

| Kolom | Aturan |
|---|---|
| `app_id`, `name` | Primary key. `name` mengikuti `EnvVarName`: huruf ASCII, angka, dan `_`, tidak diawali angka, 1–128 karakter, bukan `PORT` atau `RAKITRA_*`. |
| `key_id` | 1–4294967295, dan harus sama dengan key id di header `value`. |
| `value` | Nilai tersegel versi 1: 45–65.581 byte, diawali `0x01`. |
| `created_at`, `updated_at` | Milidetik Unix. Rotasi key tidak mengubah `updated_at`. |

- Paling banyak 256 env var per app (`MAX_ENV_VARS_PER_APP`). Batas ini dicek di Rust (`Full`) dan oleh trigger. Mengganti nilai variabel yang sudah ada tetap boleh saat app penuh.
- Total env var sebuah app paling besar 1 MiB (`MAX_ENV_BYTES_PER_APP`), dihitung `panjang nama + panjang nilai + 2` per var (`env_bytes`), supaya env file selalu muat dalam 2 MiB ([ADR 0015](adr/0015-env-file-and-app-logs.md#env-file)). Panjang nilai dihitung dari nilai tersegel dikurangi 45 byte, tanpa membuka nilai. Batas ini dicek di Rust (`TooLarge`) dan oleh trigger migrasi `0013` pada `INSERT` dan `UPDATE`. Nama baru di app yang sudah punya 256 env var dijawab `Full` lebih dulu, walaupun nilainya juga melewati batas ini. Baris yang sudah melewati batas sebelum migrasi itu tetap tersimpan; nilainya boleh dikecilkan, tetapi tidak dibesarkan.
- Sebuah baris tidak pernah pindah app atau nama (trigger), karena nilainya terikat ke keduanya lewat AAD.
- App yang masih punya env var tidak bisa dihapus (`InUse`, dan `RESTRICT` di skema).
- Operasi: `set_env_var` (buat atau ganti), `env_var` (buka satu nilai), `env_vars` (daftar menurut nama, tanpa nilai), `env_values` (semua nilai terbuka menurut nama dalam satu snapshot, untuk env file saat deploy; gagal bila satu saja tidak terbuka, dan `TooLarge` tanpa membuka apa pun bila totalnya melewati 1 MiB), `delete_env_var`, `env_key_counts` (jumlah baris per key), `env_keys_that_fail` (membuka sampai 3 baris per key, untuk menemukan key yang id-nya benar tetapi isinya salah; key dianggap salah hanya kalau tidak satu pun terbuka), dan `rekey_env`.
- `env.set` dan `env.delete` dicatat di audit dengan target `NAMA (app)`, tanpa nilai. `reveal_env_var` membuka nilai untuk ditampilkan ke orang (`GET /v1/apps/{id}/env/{name}`) dan mencatat `env.reveal` dengan target yang sama. Pemeriksaan mode sudo actor, pembacaan, pembukaan nilai, dan penulisan audit terjadi dalam satu transaksi. Karena itu `Keyring` dibagi ke writer lewat `Arc`, dan nilai yang gagal dibuka membatalkan transaksinya. `env_var` membuka nilai tanpa audit, untuk dipakai `rakitrad` sendiri, misalnya saat menyuntikkan env ke app.
- `rekey_env` menyegel ulang dengan key aktif setiap baris yang masih memakai key lain. Satu batch berisi paling banyak 100 baris atau sekitar 1 MiB nilai, mana yang lebih dulu tercapai, sehingga nilai besar tidak memakan anggaran RAM `rakitrad`. Batch berikutnya mulai setelah baris terakhir batch sebelumnya, menurut `(app_id, name)`. Jadi setiap batch hanya membaca barisnya sendiri. Panjang nilai dibaca dari header record SQLite, dan isi nilai hanya dibaca untuk baris yang terpilih. Setiap batch adalah satu transaksi dengan entri `env.rekey` (misalnya `100 env vars to key 2`, tanpa nama atau nilai).
  - Baris yang nilainya diubah atau dihapus selama rotasi tidak ditimpa dengan nilai lama: baris hanya ditulis kalau nonce-nya masih sama dengan yang dibuka. Batch yang karena itu tidak mengubah apa pun tidak menulis entri audit.
  - Satu pemanggilan menjalankan paling banyak 1.000 batch. Kalau sesudahnya masih ada baris, hasilnya `complete: false`. Key lama baru boleh dibuang setelah `env_key_counts` tidak lagi menyebutnya.
  - Nilai yang tidak bisa dibuka (key hilang atau salah, atau data diubah) dilewati dan dihitung di `unopened`. Baris itu tetap memakai key lamanya, dan baris lain tetap disegel ulang. Rotasi berhenti dengan error hanya kalau penyegelan ulang atau penulisan gagal, dan batch yang sudah selesai tetap tersimpan.
  - `rakitrad` menjalankan `rekey_env` lalu `rekey_totp` sekali setiap start, di latar belakang setelah socket siap, hanya kalau ada env var atau secret TOTP yang memakai key selain key aktif. Entri auditnya ditulis dengan actor `rakitrad` dan source `rotation`. Cara memasang key baru ada di [04-security](04-security.md#memuat-master-key).
- Baris yang diubah di luar Rakitra dilaporkan sebagai `Corrupt` (nama, key id, atau key id yang tidak cocok dengan header) atau `Crypto` (nilai dipindah antar-baris atau diubah).

### Akun (migrasi 0005)

`users` menyimpan akun. `credentials` menyimpan kredensialnya dalam bentuk yang ditulis `rakitra-auth` dan `rakitra-crypto`, sehingga tidak ada kredensial yang tersimpan sebagai teks biasa ([04-security](04-security.md#autentikasi-web-ui--api)).

| Tabel | Kolom | Aturan |
|---|---|---|
| `users` | `id`, `username` | UUIDv7. Username mengikuti aturan nama, 1–32 karakter, unik. |
| `users` | `role` | Untuk MVP hanya `owner`. Role lain datang di fase 2. |
| `credentials` | `user_id`, `kind`, `slot` | Primary key. `kind` adalah `password`, `totp`, atau `recovery`. Slot 0 untuk password dan TOTP, 0–9 untuk recovery code. |
| `credentials` | `value` | Password: hash versi 1, tepat 49 byte. TOTP: secret tersegel format versi 1, tepat 65 byte. Recovery: SHA-256, 32 byte. |
| `credentials` | `key_id` | Hanya untuk TOTP, dan harus sama dengan key id di header nilai tersegel, seperti `env_vars`. |
| `credentials` | `last_step` | Langkah TOTP terakhir yang diterima. Kosong sebelum kode pertama. |
| `credentials` | `serial` | Hanya untuk TOTP: angka acak yang dibuat ulang setiap kali secret di-set, dan tidak berubah saat rotasi menyegel ulang. |

- Bentuk setiap jenis kredensial dijaga `CHECK`. Sebuah baris tidak pernah pindah user, jenis, atau slot (trigger), karena secret TOTP terikat ke user lewat AAD.
- Penghapusan `RESTRICT`: `delete_user` menghapus kredensial lalu user dalam satu transaksi. Owner terakhir tidak bisa dihapus (`InUse`), karena tanpa owner tidak ada yang bisa login lagi.
- Satu recovery code tidak bisa ada di dua slot (index `UNIQUE`, dan `set_recovery_codes` menolaknya dengan `Invalid`), karena code itu bisa dipakai dua kali.
- Operasi: `create_user` (bersama password-nya), `user`, `user_by_name`, `users`, `delete_user`, `password_hash`, `set_password`, `set_totp`, `remove_totp`, `totp`, `set_recovery_codes` (tepat 10), dan `recovery_codes`. Setiap perubahan dicatat di audit (`user.create`, `user.delete`, `user.password`, `user.totp.set`, `user.totp.remove`, `user.recovery.set`) dengan target `username (id)`, tanpa kredensial.
- `sign_in_record` membaca user dan hash password-nya dalam satu query untuk login. `sign_in_with` memakai bukti login (password saja, langkah TOTP, atau recovery code) dan mencatat `user.sign_in` dalam satu transaksi.
- Sekali pakai dijaga di SQL:
  - `use_totp_step` mengubah baris hanya kalau langkahnya lebih baru dari `last_step` dan `serial` secret-nya masih yang dibaca `totp`. Jadi kode dari secret yang diganti di tengah jalan tidak diterima, sementara rotasi di tengah jalan tidak membuat kode yang benar ditolak. Langkah di atas 63 bit ditolak, tidak disimpan;
  - `set_totp` bisa menyimpan langkah kode konfirmasi pendaftaran sebagai sudah dipakai;
  - `use_recovery_code` menghapus baris hanya kalau slot dan hash-nya masih cocok, lalu mencatat `user.recovery.use`. User yang tidak ada dijawab `false`, sama dengan jalur TOTP.

  Dari dua login dengan kode yang sama, tepat satu yang mendapat `true`.
- Rotasi key mencakup secret TOTP. `totp_key_counts`, `totp_keys_that_fail`, dan `rekey_totp` bekerja seperti versi env var-nya: batch berisi 100 baris dengan cursor, entri audit `user.totp.rekey`, dan baris yang tidak bisa dibuka dilewati. `rakitrad` memeriksa dan merotasi keduanya saat start.

### Sesi (migrasi 0006)

`sessions` menyimpan sesi login di server ([04-security](04-security.md#autentikasi-web-ui--api)). Satu baris per sesi, dan mencabut sesi berarti menghapus barisnya.

| Kolom | Aturan |
|---|---|
| `id` | UUIDv7 (`SessionId`), untuk menampilkan dan mencabut sesi. Bukan rahasia. |
| `user_id` | Pemilik sesi, `RESTRICT`. |
| `token_hash` | SHA-256 berlabel dari token sesi, tepat 32 byte, unik. Token itu sendiri tidak pernah disimpan. |
| `created_at`, `last_seen_at`, `expires_at` | Milidetik Unix. Sesi berlaku selama sekarang sebelum `expires_at` (batas absolut) dan pemakaian terakhirnya masih dalam batas idle. |
| `sudo_until` | Akhir jendela sudo, atau kosong. Kalau ada, harus setelah awal sesi dan tidak melewati `expires_at`. |
| `source` | Asal login, 1–256 byte, seperti di audit. |
| `user_agent` | `User-Agent` client, ASCII yang bisa dicetak saja, 1–256 byte, atau kosong. Karakter lain diganti `?`. |

- Batas idle dan absolut ditentukan `rakitrad` dan dikirim di setiap pemanggilan (`SessionTime`). Sesi yang sudah lewat batas tidak pernah dikembalikan, walaupun barisnya belum dihapus `purge_sessions`.
- `last_seen_at` hanya ditulis paling sering sekali per menit (`TOUCH_EVERY_MS`), jadi membaca dengan sesi tidak menulis di setiap request. Nilainya tidak pernah mundur.
- Paling banyak 16 sesi per user (trigger, dan test memastikan angkanya sama dengan `MAX_SESSIONS_PER_USER`). Login baru lebih dulu menghapus sesi user itu yang sudah lewat batas. Kalau masih ada 16, sesi yang paling lama tidak dipakai ikut dihapus, dalam transaksi login itu.
- Sebuah baris sesi tidak pernah berganti id, user, token, awal, batas absolut, asal, atau `User-Agent` (trigger). Yang boleh berubah hanya pemakaian terakhir (maju) dan jendela sudo. Autentikasi ulang mengganti token dengan menghapus baris lama dan menulis baris baru, bukan dengan mengubahnya.
- Operasi:
  - `sign_in_with` mengambil bukti login, mencatat `user.sign_in`, dan membuka sesi dalam satu transaksi. Kalau waktunya tidak cocok, tidak ada yang ditulis dan bukti login tidak terpakai.
  - `reauth_with` mengambil bukti login untuk sesi yang masih berlaku dan milik user yang dibuktikan (sesi user lain diperlakukan seperti sesi yang tidak ada), mencatat `user.reauth`, lalu membuka jendela sudo, paling jauh sampai akhir sesi. Jendela yang sudah terbuka tidak pernah diperpendek. Akhir jendela yang tidak setelah sekarang ditolak sebelum bukti login dipakai. Dalam transaksi yang sama, sesi itu diganti dengan sesi ber-id dan ber-token baru (hash token baru dikirim pemanggil). Awal, batas absolut, asal, dan `User-Agent` tetap. Token lama langsung tidak berlaku, dan sesi baru yang dikembalikan.
  - `session` (dengan hash token), `sessions` (sesi yang masih berlaku milik seorang user, yang terakhir dipakai lebih dulu), `revoke_session` (`session.revoke`), `revoke_sessions` (semua kecuali satu, `session.revoke_all`), `sign_out` (`user.sign_out`), dan `purge_sessions` (menghapus sesi yang sudah lewat batas, tanpa audit).
- `set_password`, `set_totp`, `remove_totp`, dan `set_recovery_codes` mencabut semua sesi user itu kecuali yang disebut, dan `delete_user` menghapus semua sesinya, masing-masing dalam transaksi yang sama. Dengan begitu sesi curian tidak bertahan setelah kredensial yang dipakai membukanya diganti.
- Entri audit memakai jam database, seperti entri lain. Waktu dari pemanggil hanya dipakai untuk kolom sesi.

Semua tabel memakai `STRICT`, dan batas panjang juga dicek oleh `CHECK` di skema dalam satuan byte (`length(CAST(x AS BLOB))`), sama dengan pengecekan di Rust. Test memastikan keduanya sepakat, termasuk untuk teks multi-byte.

### Deployment, rilis, dan instance (migrasi 0007)

Desainnya ada di [ADR 0011](adr/0011-deployments-and-releases.md).

| Tabel | Kolom | Aturan |
|---|---|---|
| `releases` | `id`, `app_id`, `program_kind`, `program`, `created_at`, `live_at` | `program_kind` berisi `release` atau `toolchain`. `program` adalah path relatif tanpa komponen kosong, `.`, `..`, atau NUL, paling panjang 1024 byte. `live_at` berisi saat terakhir rilis itu live. |
| `release_args` | `release_id`, `position`, `arg` | Argumen perintah start, berurutan dari posisi 0, paling banyak 64. Setiap argumen 1–4096 byte tanpa NUL. |
| `release_health` | `release_id`, `path` | Path health check HTTP sebuah rilis ([ADR 0021](adr/0021-zero-downtime-deploy.md)). Rilis tanpa baris cukup diperiksa lewat koneksi TCP. Ikut terhapus bersama rilisnya. |
| `deployments` | `id`, `app_id`, `release_id`, `kind`, `state`, `failure`, `actor`, `created_at`, `finished_at` | `kind`: `rollback`, `upload`, `git`. `state`: `queued`, `building`, `starting`, `switching`, `live`, `failed`. Hanya deployment `failed` yang punya `failure`, dan hanya yang selesai yang punya `finished_at`. `release_id` menjadi `NULL` bila retensi menghapus rilisnya. |
| `instances` | `port`, `app_id`, `release_id`, `role`, `created_at` | `port` (20000–29999) adalah kuncinya, jadi satu port hanya milik satu instance. `role` berisi `live` atau `next`, paling banyak satu dari masing-masing per app. |

- Satu deployment yang sedang dikerjakan (`building`, `starting`, `switching`) per app dijaga unique index parsial. Paling banyak 10 deployment `queued` per app dijaga trigger. Keduanya berlaku juga untuk query di luar Rust.
- Sisa aturan `ReleasePath` dan `CommandArg` (karakter kontrol Unicode, panjang per komponen) tidak bisa dituliskan sederhana di SQL. Rust memeriksanya saat menulis, dan sekali lagi saat membaca: baris yang tidak lolos dilaporkan sebagai `DbError::Corrupt`.
- Antrean diambil dari yang tertua. Rollback langsung masuk `starting`, dan hanya boleh ke rilis milik app itu yang pernah live. Yang lain tidak menyebut rilis. Deployment seperti itu masuk `building`, lalu `starting` saat build menyimpan rilisnya (`release_built`): rilis dan pencatatannya di deployment ada dalam satu transaksi, sehingga tidak ada rilis yang tersimpan tanpa deployment yang akan menjalankannya.
- Port instance baru adalah port terkecil yang bebas, dipilih di transaksi yang sama dengan pembuatan instance.
- Live adalah satu transaksi bersama entri audit `deployment.live`. Instance `next` (yang harus menjalankan rilis deployment itu) menjadi `live`, instance `live` lama keluar dari tabel, dan `live_at` rilis diisi waktu sekarang, juga untuk rollback. Rilis yang pernah live dihapus beserta argumennya, kecuali 5 yang paling baru live di luar rilis yang sedang dipakai instance. Rilis yang dirujuk deployment yang belum selesai juga tidak dihapus.
- Gagal dicatat sebagai `deployment.fail`. Instance `next` keluar dari tabel, dan rilis yang dibuat untuk deployment itu dan belum pernah live ikut dihapus. Rilis milik rollback tidak ikut dihapus, karena pernah live.
- App yang masih punya deployment yang belum selesai tidak bisa dihapus. Saat app dihapus, instance, deployment, rilis, dan argumennya ikut dihapus di transaksi yang sama, secara eksplisit dan bukan lewat cascade. Log audit tetap menyimpan jejaknya.

### Pembersihan app yang dihapus (migrasi 0008)

- `app_cleanups` (`name`, `deleted_at`, `server_id` sejak migrasi 0024, [ADR 0043](adr/0043-app-cleanup-server.md)) berisi nama app yang sudah dihapus dari database, tetapi unit, data, user, dan direktorinya di server belum dibereskan mesin deploy. Barisnya ditulis di transaksi yang menghapus app, dan dihapus (`app.cleanup`) setelah semuanya hilang.
- Selama nama itu ada di tabel, `create_app` menolaknya sebagai nama yang sudah dipakai.
- `cleanup_ports` (`port`, `name`) berisi port instance app itu. Port tersebut tidak diberikan ke instance baru sampai pembersihannya selesai, karena unit lama mungkin masih memakainya.

### Upload yang sedang diterima (migrasi 0009)

- `receiving_uploads` (`deployment_id`) berisi upload yang sudah diantrekan tetapi arsipnya belum selesai diterima ([amandemen 3.5a](adr/0011-deployments-and-releases.md#amandemen-35a)). Mesin deploy tidak mengambil deployment itu dari antrean.
- Trigger hanya menerima deployment `upload` yang `queued`, dan menolak perubahan state deployment yang masih tercatat di sini. Barisnya dihapus saat sumbernya lengkap, di transaksi yang menggagalkan upload itu, atau saat `rakitrad` start (semua yang tersisa digagalkan sebagai `interrupted`).

### Sumber Git (migrasi 0010)

- `git_sources` (`app_id`, `url`, `branch`, `created_at`, `updated_at`) menyimpan repo yang di-fetch deploy `git` untuk sebuah app ([amandemen 3.5c](adr/0011-deployments-and-releases.md#amandemen-35c)). Satu app punya paling banyak satu sumber.
- URL selalu `https://` tanpa user, password, query, atau fragment, jadi tidak pernah membawa token. Token repo privat disimpan terpisah dan tersegel (migrasi 0011, di bawah).
- Barisnya dihapus bersama app-nya. Deploy `git` hanya bisa diantrekan selama barisnya ada.

### Token Git (migrasi 0011)

- `git_tokens` (`app_id`, `username`, `sealed`, `key_id`, `created_at`, `updated_at`) menyimpan token HTTPS untuk repo privat ([amandemen 3.5d](adr/0011-deployments-and-releases.md#amandemen-35d)). Satu sumber Git punya paling banyak satu token. `app_id` merujuk ke `git_sources` dengan `RESTRICT`.
- Token hanya disimpan tersegel dengan key `rakitra git-token v1`, dengan id app di AAD ([ADR 0008, amandemen 3.5d](adr/0008-secret-encryption.md#amandemen-35d)). Token yang dipindah ke baris app lain tidak bisa dibuka. CHECK menahan bentuknya: 46–1069 byte, diawali `0x01`, dan `key_id` sama dengan key id di header. `username` tidak rahasia dan disimpan apa adanya, dengan aturan `GitUsername`.
- Operasi:
  - `set_git_token` membuat atau mengganti token. Untuk app tanpa sumber Git, hasilnya `NotFound` (`git source`). Pemanggil menyebut URL yang token-nya diberikan untuknya. Bila sumber yang tersimpan sudah menunjuk ke origin lain, hasilnya `GitOriginChanged`, dan bila URL tersimpan tidak lagi bisa dibaca, hasilnya `Corrupt`. Dalam kedua kasus tidak ada yang ditulis.
  - `delete_git_token` menghapus token, atau `NotFound` (`git token`) bila tidak ada.
  - `git_source` menyebut `token_username` (`None` tanpa token), tanpa pernah membaca isi token.
  - `git_fetch` membaca sumber dan token dalam satu snapshot, lalu membuka token untuk fetch. Token yang tidak bisa dibuka menghasilkan `Crypto`.
- Audit mencatat `git_source.token_set` dan `git_source.token_delete` dengan target `app (id)`, tanpa token.
- `set_git_source` yang mengganti origin URL (hostname atau port, dengan port 443 sama dengan tanpa port) menghapus token di transaksi yang sama dan mencatat `git_source.token_delete` sebelum `git_source.set`. URL tersimpan yang tidak lagi bisa dibaca dianggap origin lain. Menghapus sumber Git atau app-nya ikut menghapus token, tanpa entri audit terpisah.
- Rotasi key mencakup token Git. `git_token_key_counts`, `git_token_keys_that_fail`, dan `rekey_git_tokens` bekerja seperti versi TOTP-nya: batch berisi 100 baris dengan cursor, entri audit `git_source.token.rekey` (misalnya `2 Git tokens to key 2`), dan baris yang tidak bisa dibuka dilewati. `updated_at` tidak berubah oleh rotasi.

### Webhook Git (migrasi 0012)

- `git_webhooks` (`app_id`, `sealed`, `key_id`, `created_at`) menyimpan secret webhook GitHub/GitLab sebuah app ([ADR 0014](adr/0014-webhooks.md)). Satu sumber Git punya paling banyak satu webhook. `app_id` merujuk ke `git_sources` dengan `RESTRICT`.
- Secret hanya disimpan tersegel dengan key `rakitra webhook v1`, dengan id app di AAD ([ADR 0008, amandemen 3.6a](adr/0008-secret-encryption.md#amandemen-36a)). CHECK menahan bentuknya: tepat 77 byte, diawali `0x01`, dan `key_id` sama dengan key id di header.
- `webhook_deliveries` (`app_id`, `provider`, `delivery`, `received_at`, `WITHOUT ROWID`) mencatat id pengiriman yang sudah diterima, dengan primary key (`app_id`, `provider`, `delivery`). `provider` adalah `github` atau `gitlab`; `delivery` 1–64 karakter alfanumerik ASCII dan `-`.
- Operasi:
  - `set_git_webhook` membuat atau mengganti secret (audit `git_source.webhook_set`). Untuk app tanpa sumber Git, hasilnya `NotFound` (`git source`).
  - `delete_git_webhook` menghapusnya (audit `git_source.webhook_delete`), atau `NotFound` (`git webhook`) bila tidak ada.
  - `git_source` menyebut `has_webhook`, tanpa membaca secret.
  - `git_webhook` membaca branch dan membuka secret dalam satu snapshot. App tanpa webhook menghasilkan `None`; secret yang tidak bisa dibuka menghasilkan `Crypto`.
  - `record_webhook_push` mencatat push dalam satu transaksi: id yang sudah ada tidak mengubah apa pun; bila deploy terakhir di antrean app adalah deploy Git, push digabung ke deploy itu (audit `deployment.coalesce`); selain itu deploy Git baru diantrekan (audit `deployment.create`). Antrean penuh menghasilkan `Full` tanpa mencatat id-nya. Actor dalam mode sudo ditolak (`Invalid`).
  - `purge_webhook_deliveries` menghapus id yang lebih tua dari 7 hari, per batch 5000 baris. `rakitrad` memanggilnya di setiap putaran retensi (saat start dan setiap 24 jam).
- `set_git_source` yang mengganti URL (repo lain, walau di server yang sama) menghapus webhook di transaksi yang sama dan mencatat `git_source.webhook_delete` (setelah `git_source.token_delete` bila ada token) sebelum `git_source.set`. Menghapus sumber Git atau app-nya ikut menghapus webhook dan id pengirimannya, tanpa entri audit terpisah.
- Rotasi key mencakup secret webhook: `git_webhook_key_counts`, `git_webhook_keys_that_fail`, dan `rekey_git_webhooks` bekerja seperti versi token Git, dengan entri audit `git_source.webhook.rekey` (misalnya `2 webhook secrets to key 2`).

### Provider DNS (migrasi 0023)

- `dns_providers` (`id`, `name`, `kind`, `config`, `sealed`, `key_id`, `created_at`) menyimpan provider untuk DNS-01 ([ADR 0042](adr/0042-dns-01.md)). `name` unik (slug ≤ 63), `kind` slug ≤ 32, `config` objek JSON ≤ 2.048 byte tanpa rahasia. Paling banyak 32 provider.
- Kredensial hanya tersimpan tersegel ([ADR 0008, amandemen 9.1](adr/0008-secret-encryption.md#amandemen-91-kredensial-provider-dns)); CHECK menahan bentuknya (46–4.141 byte, `key_id` sama dengan header).
- Operasi: `add_dns_provider` (audit `dns_provider.add`, nama sama menghasilkan `Duplicate`, tabel penuh `Full`), `dns_providers` (tanpa kredensial), `open_dns_providers`, `remove_dns_provider` (audit `dns_provider.remove`), dan rotasi (`dns_provider.rekey`).

### Sertifikat (migrasi 0014)

- `certificates` (`domain_id`, `certificate_id`, `chain`, `sealed`, `key_id`, `not_before`, `not_after`, `created_at`) menyimpan sertifikat TLS setiap domain ([ADR 0018](adr/0018-proxy-tls.md)). Satu domain punya paling banyak satu sertifikat. Sertifikat pengganti menempati baris yang sama dengan `certificate_id` baru. Belum ada yang mengisi tabel ini sampai ACME (5.4).
- `chain` adalah rantai PEM 1–65.536 byte dan tidak rahasia. `not_before` dan `not_after` adalah masa berlakunya. Isi PEM tidak diperiksa di database; proxy memeriksanya sebelum memakai sertifikat.
- Private key hanya disimpan tersegel dengan key `rakitra certificate-key v1`, dengan id domain di AAD ([ADR 0008, amandemen 5.3d](adr/0008-secret-encryption.md#amandemen-53d)). CHECK menahan bentuknya: 46–16.429 byte, diawali `0x01`, dan `key_id` sama dengan key id di header.
- Operasi:
  - `set_certificate` membuat atau mengganti sertifikat sebuah domain (audit `certificate.set`, dengan host dan app sebagai target). Domain yang tidak ada menghasilkan `NotFound`. Siapa pun yang memanggilnya juga harus memberi tahu pengirim ke proxy, seperti perubahan domain. Ia juga mengakhiri percobaan gagal domain itu (baris `certificate_attempts`) dalam transaksi yang sama.
  - `certificates` mendaftar host dan id setiap sertifikat, termasuk yang sudah kedaluwarsa, tanpa membaca private key.
  - `certificate_key` membaca rantai dan membuka private key satu sertifikat. Sertifikat yang sudah diganti atau dihapus menghasilkan `None`; private key yang tidak bisa dibuka menghasilkan `Crypto`.
- Menghapus domain ikut menghapus sertifikatnya di transaksi yang sama, tanpa entri audit terpisah.
- Rotasi key mencakup private key sertifikat: `certificate_key_counts`, `certificate_keys_that_fail`, dan `rekey_certificates` bekerja seperti versi token Git, dengan entri audit `certificate.rekey`.

### ACME (migrasi 0016)

- `acme_accounts` (`directory`, `sealed`, `key_id`, `created_at`) menyimpan akun ACME satu per URL direktori CA ([ADR 0019](adr/0019-acme.md)). `directory` adalah URL `https://` ASCII tercetak, paling panjang 200 byte (juga target audit). Kredensial akun (JSON klien ACME, berisi kunci akun) hanya disimpan tersegel dengan key `rakitra acme-account v1`, dengan URL direktori di AAD; kredensial yang dipindah ke direktori lain tidak terbuka. CHECK menahan bentuknya seperti pada `certificates`.
- `certificate_attempts` (`domain_id`, `failures`, `next_attempt`, `last_error`, `updated_at`) menyimpan sisa order yang gagal: berapa kali gagal berturut-turut, kapan percobaan berikutnya boleh mulai (disimpan apa adanya; batasnya dijaga penjadwal, ADR 0019), dan pesan terakhir (paling panjang 512 byte, dipotong di batas karakter). Barisnya hilang bersama domainnya.
- Operasi:
  - `set_acme_account` mengganti akun sebuah direktori (audit `acme.account.set`, direktori sebagai target); `acme_account` membukanya, `Crypto` bila tidak terbuka. `rakitrad` membuat akun baru bila akun lama tidak terbuka, jadi akun tidak ikut rotasi key dan laporan pemakaian key tidak menghitungnya: key yang dilepas sementara akun masih tersegel dengannya membuat `rakitrad` mendaftarkan akun baru di CA (kontak dan pengikatan akun eksternal hilang; tidak ada data lain yang terdampak).
  - `record_certificate_failure`, `certificate_attempt`, dan `clear_certificate_attempt` adalah pembukuan klien sendiri, tanpa entri audit.
  - `acme_candidates` mendaftar hostname persis (tanpa wildcard) yang perlu order: tanpa sertifikat atau yang berakhir dalam jendela perpanjangan, dan yang waktu percobaan berikutnya sudah lewat. Yang tanpa sertifikat lebih dulu, lalu yang paling dekat kedaluwarsa.

### Static site (migrasi 0018)

Desainnya di [ADR 0020](adr/0020-static-sites.md).

- `site_releases` (`release_id`, `dir`) menandai rilis yang berupa folder untuk proxy. `release_id` merujuk `releases` dengan `ON DELETE CASCADE`. `dir` adalah folder sumber yang dilayani (NULL: akar sumber), dengan `CHECK` path yang sama dengan `releases.program`. Baris `releases` memuat program `index.html` tanpa argumen.
- `sites` (`app_id`, `release_id`, `switched_at`) adalah pengganti instance `live` untuk app static. Foreign key `RESTRICT` ke `site_releases` menahan penghapusan rilis yang sedang dilayani. Satu app punya baris `sites` atau instance `live`, tidak keduanya: `go_live` menghapus baris `sites`, dan `go_live_site` menghapus instance `live`.
- `site_built` menyimpan rilis static dan memindahkan deployment dari `building` ke `starting`. `go_live_site` dari `starting` menukar instance `live` dengan `sites`, menandai deployment `live`, dan menjalankan retensi dalam satu transaksi. Hasilnya menyebut instance yang diganti dan rilis yang dipangkas.
- `served_domains` memuat `site` (rilis yang dilayani app domain itu) di samping `live`. `app_site` dan `site_dir` membaca keduanya.
- Menghapus app menghapus baris `sites`-nya lebih dulu.

### Log order ACME (migrasi 0017)

- `acme_orders` (`started_at`) mencatat kapan setiap order ACME dimulai, untuk batas 200 order baru per 3 jam di seluruh `rakitrad` ([ADR 0019](adr/0019-acme.md)). Tanpa kunci dan tanpa entri audit: ini pembukuan server sendiri.
- `record_acme_order` mencatat order baru dan, di transaksi yang sama, melupakan yang lebih tua dari jendela yang diberikan, sehingga tabel tidak tumbuh. `acme_orders_since` menghitung order yang dimulai pada atau sesudah satu waktu.

### Redirect domain (migrasi 0015)

- `domains.redirect_to` menunjuk domain yang menjadi tujuan pengunjung ([ADR 0018](adr/0018-proxy-tls.md#redirect)). NULL berarti domain dilayani app-nya sendiri; semua domain yang sudah ada sebelum migrasi ini bernilai NULL.
- `add_redirect` menambah domain beserta tujuannya. Asalnya boleh wildcard. Tujuannya harus hostname persis yang sudah dimiliki app yang sama dan tidak punya `redirect_to` sendiri; selain itu `Invalid`, tanpa entri audit. Pemeriksaan dan penulisan terjadi di transaksi yang sama.
- Tujuan hanya ditentukan saat domain ditambahkan. Untuk mengubahnya, hapus domain lalu tambahkan lagi.
- Foreign key `ON DELETE RESTRICT` menahan penghapusan domain yang masih menjadi tujuan: `remove_domain` menghasilkan `InUse`. CHECK menolak domain yang menunjuk dirinya sendiri.

## Backup

- Backup internal: `VACUUM INTO` terjadwal + opsi upload terenkripsi ke S3-compatible. `Database::backup` hanya menerima path absolut UTF-8, membuat file tujuan baru dengan mode `0600` (file yang sudah ada tidak pernah ditimpa), dan menghapusnya lagi kalau penyalinan gagal. Selama penyalinan, penulisan lain menunggu.
- Restore diuji di CI: backup → hapus → restore → isi identik.
- `audit_log` tidak bisa diubah lewat API; penghapusan hanya lewat kebijakan retensi yang tercatat di log itu sendiri.
