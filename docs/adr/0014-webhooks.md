# 0014 · Webhook GitHub dan GitLab

- **Status**: Diterima
- **Tanggal**: 2026-12-15
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-13 (langkah 3.6: secret 256 bit dibuat Rakitra dan ditampilkan sekali, disimpan tersegel; `X-Hub-Signature-256` untuk GitHub dan `X-Gitlab-Token` untuk GitLab, dibandingkan dalam waktu konstan; id pengiriman disimpan 7 hari; endpoint `POST /v1/hooks/{app}/{github|gitlab}` tanpa sesi). Rincian lain dipilih Claude Code dengan default paling aman.
- **Memperbarui**: [ADR 0008](0008-secret-encryption.md#amandemen-36a) (tujuan keempat master key), [ADR 0009](0009-api-authentication.md) (satu kelompok route tanpa sesi), [08-data](../08-data.md#webhook-git-migrasi-0012)

## Konteks

Deploy `git` ([amandemen 3.5c](0011-deployments-and-releases.md#amandemen-35c)) baru bisa dipicu oleh user yang login. Langkah 3.6 menambah pemicu dari host Git: setiap push ke branch yang dipantau mengantrekan deploy.

Batasan:

- Request webhook datang dari internet (setelah proxy M5) tanpa sesi. Satu-satunya bukti asalnya adalah secret bersama. Pembandingnya harus waktu-konstan, dan jawaban untuk app yang tidak ada, app tanpa webhook, dan signature salah tidak boleh bisa dibedakan.
- GitHub dan GitLab mengirim ulang pengiriman yang sama (otomatis atau dari tombol "redeliver"). Pengiriman ulang tidak boleh mengantrekan deploy kedua.
- Antrean deploy dibatasi 10 per app. Rentetan push tidak boleh memenuhinya.
- Secret harus bisa dibaca lagi untuk memverifikasi, jadi tidak bisa di-hash seperti token API.
- Tanpa dependensi baru: `hmac`, `sha2`, dan `ctutils` sudah dipakai `rakitra-auth`.

## Pilihan yang dipertimbangkan

### A. Asal secret

1. **Dibuat Rakitra** (256 bit dari CSPRNG), ditampilkan sekali saat dibuat, lalu disimpan tersegel. Kekuatan secret tidak bergantung pada pengguna.
2. **Diberikan pengguna.** Secret lemah atau dipakai ulang di banyak tempat.

### B. Verifikasi

1. **Sesuai skema tiap host**: GitHub menandatangani body dengan HMAC-SHA256 di `X-Hub-Signature-256: sha256=<hex>`; GitLab hanya mengirim secret di `X-Gitlab-Token`. Keduanya dibandingkan waktu-konstan. Kekurangan: token GitLab tidak mengikat body, jadi siapa pun yang tahu secret-nya bisa mengirim body apa pun. Ini batas GitLab, bukan pilihan kita. Dampaknya terbatas karena body hanya dipakai untuk memilih branch, dan deploy selalu mengambil branch yang tersimpan, bukan commit dari body.
2. **Hanya GitHub.** Pengguna GitLab tidak terlayani.

### C. Idempotensi

1. **Tabel id pengiriman** per app dan host, dengan primary key yang menolak duplikat, disimpan 7 hari. Pengiriman ulang dikenali walau deploy pertamanya sudah selesai.
2. **Hanya penggabungan antrean.** Pengiriman ulang setelah deploy selesai menjalankan deploy lagi.

### D. Rentetan push

1. **Gabungkan ke deploy Git yang masih antre**, asal deploy itu yang terakhir di antrean app. Deploy mengambil kepala branch saat fetch, jadi satu deploy antre sudah mencakup semua push sebelum ia mulai. Deploy Git yang diikuti rollback atau upload di antrean tidak menerima push, karena push itu akan dibatalkan oleh deploy sesudahnya.
2. **Satu deploy per push.** Antrean cepat penuh dan deploy di tengahnya sia-sia.

## Keputusan

Dipilih A1, B1, C1, D1.

### Secret

- Secret berupa 32 byte acak. Bentuk teksnya `rkh1_` diikuti 64 hex huruf kecil (69 karakter), dan teks inilah yang ditempel ke host: kunci HMAC untuk GitHub, token untuk GitLab.
- Disimpan tersegel dengan key `rakitra webhook v1`, terikat ke app ([ADR 0008, amandemen 3.6a](0008-secret-encryption.md#amandemen-36a)). Satu sumber Git punya paling banyak satu webhook. Secret yang sama berlaku untuk kedua host.
- `POST /v1/apps/{id}/git/webhook` membuat atau mengganti secret dan menampilkannya sekali (`201`). `DELETE` menghapusnya (`204`). Izinnya sama dengan token Git. Detail sumber Git hanya menyebut apakah webhook ada.
- Mengganti URL sumber Git menghapus webhook di transaksi yang sama (audit `git_source.webhook_delete`), juga untuk repo lain di server yang sama: repo lama, dan siapa pun yang mengelolanya, masih memegang secret-nya dan tidak boleh lagi bisa memicu deploy repo baru. Ini lebih ketat dari token Git, yang hanya dihapus bila origin berubah. Mengganti branch saja tidak mengubahnya. Deploy Git yang sudah antre tetap berjalan, karena deploy selalu mengambil sumber yang tersimpan saat itu, yaitu repo yang dipilih owner. Menghapus sumber Git atau app ikut menghapus webhook dan id pengirimannya.

### Endpoint penerima

`POST /v1/hooks/{app}/github` dan `POST /v1/hooks/{app}/gitlab`, tanpa sesi dan tanpa CSRF. Urutannya:

1. Body dibaca sampai paling besar 1 MiB, lebih dari itu `413`. Body dibaca utuh sebelum apa pun dicek, supaya waktu jawabannya tidak bergantung pada ada tidaknya app.
2. Secret dan branch app dibaca. App yang tidak ada, app tanpa webhook, header signature yang hilang atau salah bentuk, dan signature yang salah semuanya dijawab `401` yang sama.
3. Baru setelah signature cocok, header event dan body JSON dibaca:
   - GitHub: `X-GitHub-Event` `push` diproses, `ping` dijawab `204`, event lain `204`.
   - GitLab: `X-Gitlab-Event` `Push Hook` diproses, event lain `204`.
   - `ref` harus `refs/heads/<branch tersimpan>`. Branch lain, tag, dan penghapusan branch (`deleted: true` di GitHub, `after` nol di GitLab) dijawab `204` tanpa mencatat apa pun.
4. Id pengiriman: `X-GitHub-Delivery` untuk GitHub; `Idempotency-Key`, atau `X-Gitlab-Event-UUID` bila yang pertama tidak ada, untuk GitLab. Bentuknya 1–64 karakter alfanumerik ASCII dan `-`. Tanpa id yang sah, jawabannya `400`.
5. Push dicatat dalam satu transaksi:
   - id yang sudah tercatat: tidak ada yang berubah dan tidak ada entri audit, jawaban `202`;
   - deploy terakhir di antrean app adalah deploy Git: id dicatat dan push digabung ke deploy itu (audit `deployment.coalesce`), jawaban `202`;
   - selain itu: deploy Git baru diantrekan (audit `deployment.create`), jawaban `202`;
   - antrean penuh: tidak ada yang dicatat, termasuk id-nya, jawaban `503`, sehingga pengiriman ulang dari host bisa berhasil.

Pelaku di audit adalah `webhook` dengan nama host-nya. Pesan error tidak pernah mengulang header, body, atau secret.

Rincian implementasi (langkah 3.6c):

- `{app}` adalah id app, seperti di path API lainnya: `POST /v1/hooks/<id app>/github`.
- App yang tidak ada dicek terhadap secret pengganti berisi nol, supaya pemeriksaan signature-nya sama dengan app yang punya webhook. Waktu baca database dan pembukaan secret (beberapa mikrodetik) tetap bisa berbeda. Paling jauh itu membocorkan apakah sebuah id app punya webhook. Id itu tidak bisa ditebak (UUIDv7 dengan 74 bit acak), tetapi terlihat oleh siapa pun yang bisa membuka pengaturan webhook repo, dan orang itu memang sudah tahu webhook-nya ada.
- Secret yang tidak bisa dibuka (key-nya hilang) juga dijawab `401`. Peringatannya hanya ditulis sekali sampai `rakitrad` restart, karena siapa pun yang tahu id app bisa memicunya. Pemeriksaan saat start menghitung semua secret seperti itu. Webhook itu perlu dibuat ulang.
- Paling banyak 4 body dibaca bersamaan; pengiriman berikutnya langsung dijawab `503` tanpa dibaca, dan peringatannya ditulis sekali sampai restart. Siapa pun bisa mengirim tanpa sesi, jadi batas ini menahan memori yang bisa mereka pakai di 4 MiB, sesuai anggaran RAM `rakitrad`. Tempat hanya dipegang selama body dibaca, paling lama 10 detik (batas waktu request). Pengirim lambat yang memenuhi 4 tempat itu bisa menunda pengiriman asli. Saat ini hanya user lokal yang boleh memakai socket API, dan mereka sudah bisa memenuhi semua 64 koneksi. Pengiriman dari luar baru datang lewat proxy di M5, yang membawa rate limit.
- Hanya body JSON yang diterima. Di GitHub, *Content type* webhook harus `application/json`, bukan bawaan `application/x-www-form-urlencoded`. Content type lain dijawab `415`. Itu dicek setelah signature cocok tetapi sebelum event, supaya webhook yang salah atur langsung gagal saat `ping` pertama.
- Header event yang hilang atau dikirim dua kali dijawab `400`. Header signature yang dikirim dua kali dihitung sebagai signature yang salah (`401`).
- `202` dan `204` tidak punya body.
- Payload adalah milik pihak ketiga, jadi field yang tidak dikenal diabaikan. `ref`, `deleted`, dan `after` harus bertipe sesuai dokumentasi host dan muncul paling banyak sekali; kalau tidak, jawabannya `400`.
- Push dicatat bila webhook masih ada saat transaksi berjalan, tanpa membandingkan secret-nya dengan yang dipakai untuk memeriksa signature. Pengiriman yang signature-nya cocok sesaat sebelum secret diganti masih bisa mengantrekan satu deploy dari sumber yang tersimpan. Jendelanya hanya selama satu request, dan deploy selalu mengambil repo pilihan owner.
- Belum ada rate limit di endpoint ini. Setiap pengiriman tanpa signature yang sah berhenti di langkah 2 tanpa menulis apa pun. Rate limit menyusul bersama proxy di M5.

### Retensi

Id pengiriman yang lebih tua dari 7 hari dihapus berkala oleh `rakitrad`, per batch 5000 baris.

## Konsekuensi

- Satu kelompok route tidak melewati autentikasi sesi [ADR 0009](0009-api-authentication.md). Route ini hanya bisa mengantrekan deploy Git untuk app yang secret-nya cocok, dan tercatat di [authorization](../api/authorization.md).
- Siapa pun yang tahu secret GitLab bisa memicu deploy. Deploy hanya mengambil repo dan branch yang tersimpan, jadi dampaknya terbatas pada deploy ulang. Secret yang bocor diganti dengan `POST` lagi.
- Webhook baru bisa dicapai dari internet setelah proxy M5. Sampai itu, endpoint hanya ada di socket lokal.
- Rotasi master key dan pemeriksaan key saat start mencakup secret webhook (entri audit `git_source.webhook.rekey`).
- Tabel baru: `git_webhooks` dan `webhook_deliveries` (migrasi `0012`).
