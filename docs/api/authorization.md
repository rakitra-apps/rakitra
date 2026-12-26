# Matriks otorisasi

Siapa yang boleh memanggil setiap operasi API lokal ([OpenAPI](openapi.json)). Tabel ini di-commit dan di-review seperti kode. Test `api::matrix` di `rakitrad` mengirim setiap operasi dari setiap jenis pemanggil, lalu membandingkan jawabannya dengan tabel. Operasi di dokumen OpenAPI yang tidak punya baris di sini, atau baris untuk operasi yang tidak ada, membuat test gagal ([testing](../dev/testing.md#matriks-otorisasi)).

Isi sel:

- `ok`: pemanggil lolos pemeriksaan sesi dan izin. Id di path dibuat baru dan body-nya `{}`, jadi jawabannya biasanya `404` atau `400`. Yang dinilai di sini hanya siapa yang boleh bertanya.
- `unauthorized` (401): tidak ada sesi yang masih berlaku.
- `reauth_required` (403): operasi sensitif di luar mode sudo.
- `csrf_failed` (403): request cookie yang mengubah state tanpa token CSRF.
- `forbidden` (403): role yang tidak boleh. Belum muncul selama semua user adalah owner.

Penerima webhook (`POST /v1/hooks/{id}/github` dan `/gitlab`) tidak memakai sesi sama sekali. Buktinya adalah signature dari secret webhook app ([ADR 0014](../adr/0014-webhooks.md)). Test ini tidak mengirim signature, jadi semua kolomnya `unauthorized`, termasuk untuk root dan pemanggil yang punya sesi.

Join worker (`POST /v1/agent/join`) juga tidak memakai sesi. Buktinya token join sekali pakai ([ADR 0026](../adr/0026-internal-ca-and-join.md)). Test ini mengirim body `{}`, jadi semua kolomnya `ok` (jawabannya `400`), bukan `unauthorized`.

Kolom:

- **tanpa sesi**: user selain root, tanpa token.
- **sesi kedaluwarsa**: bearer token sesi yang sudah melewati batas absolutnya.
- **sesi dicabut**: bearer token sesi yang sudah dicabut.
- **root tanpa sesi**: root di socket, tanpa token ([ADR 0009](../adr/0009-api-authentication.md)).
- **bearer**: owner dengan bearer token, dalam mode sudo.
- **bearer tanpa sudo**: owner dengan bearer token, di luar mode sudo.
- **cookie**: owner dengan cookie sesi dan token CSRF, dalam mode sudo.
- **cookie tanpa CSRF**: owner dengan cookie sesi tanpa token CSRF, dalam mode sudo.

Kolom untuk role lain (`viewer`, `developer`, `admin`) dan untuk project lain menyusul bersama RBAC di fase 2.

| Method | Path | tanpa sesi | sesi kedaluwarsa | sesi dicabut | root tanpa sesi | bearer | bearer tanpa sudo | cookie | cookie tanpa CSRF |
|---|---|---|---|---|---|---|---|---|---|
| DELETE | `/v1/account/sessions/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/account/totp` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| DELETE | `/v1/apps/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/apps/{id}/env/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/apps/{id}/git` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/apps/{id}/git/token` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/apps/{id}/git/webhook` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/dns-providers/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| DELETE | `/v1/domains/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/environments/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/projects/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| DELETE | `/v1/servers/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| DELETE | `/v1/session` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| DELETE | `/v1/users/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| DELETE | `/v1/users/{id}/second-factor` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed |
| DELETE | `/v1/users/{id}/sessions` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed |
| GET | `/v1/account/sessions` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/deployments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/domains` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/env` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/env/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | ok |
| GET | `/v1/apps/{id}/git` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/logs` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/logs/stream` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/apps/{id}/releases` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/audit` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/deployments/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/dns-providers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/domains/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/environments/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/environments/{id}/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/health` | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/panel` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/panel/domain` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/projects` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/projects/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/projects/{id}/environments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/servers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/session` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok |
| GET | `/v1/users` | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok |
| GET | `/v1/version` | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/account/recovery-codes` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| POST | `/v1/account/totp` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| POST | `/v1/agent/join` | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/apps/{id}/deployments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/apps/{id}/domains` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/apps/{id}/git/webhook` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/dns-providers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| POST | `/v1/domains/{id}/renew` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/environments/{id}/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/hooks/{id}/github` | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized |
| POST | `/v1/hooks/{id}/gitlab` | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized |
| POST | `/v1/host/firewall` | unauthorized | unauthorized | unauthorized | ok | forbidden | forbidden | forbidden | csrf_failed |
| POST | `/v1/host/firewall/confirm` | unauthorized | unauthorized | unauthorized | unavailable | forbidden | forbidden | forbidden | csrf_failed |
| POST | `/v1/host/harden` | unauthorized | unauthorized | unauthorized | ok | forbidden | forbidden | forbidden | csrf_failed |
| POST | `/v1/panel/confirm` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/projects` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/projects/{id}/environments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/servers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| POST | `/v1/session` | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/session/reauth` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| POST | `/v1/users` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed |
| PUT | `/v1/account/password` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| PUT | `/v1/account/totp` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed |
| PUT | `/v1/apps/{id}/env/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| PUT | `/v1/apps/{id}/git` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| PUT | `/v1/apps/{id}/git/token` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed |
| PUT | `/v1/panel/domain` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed |
| PUT | `/v1/panel/mode` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed |
| PUT | `/v1/users/{id}/password` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed |
