# Authorization matrix

Who may call each operation of the local API ([OpenAPI](openapi.json)). This table is committed and reviewed like code. The `api::matrix` test in `rakitrad` sends every operation from every kind of caller, then compares the answers with the table. An operation in the OpenAPI document without a row here, or a row for an operation that does not exist, fails the test ([testing](../dev/testing.md#authorization-matrix)).

Cell values:

- `ok`: the caller passes the session and permission check. The id in the path is freshly generated and the body is `{}`, so the answer is usually `404` or `400`. Only who is allowed to ask is judged here.
- `unauthorized` (401): there is no valid session.
- `reauth_required` (403): a sensitive operation outside sudo mode.
- `csrf_failed` (403): a cookie request that changes state without a CSRF token.
- `forbidden` (403): a role that is not allowed.
- `not_found` (404): a member without any grant where the resource is. It answers as a resource that does not exist.
- `unavailable` (503): the caller passes the check, but a service the operation needs is not there, as in this test.

Webhook receivers (`POST /v1/hooks/{id}/github` and `/gitlab`) use no session at all. The proof is the signature made with the app's webhook secret ([ADR 0014](../adr/0014-webhooks.md)). This test sends no signature, so every column is `unauthorized`, including root and callers who have a session.

Worker join (`POST /v1/agent/join`) does not use a session either. The proof is a single use join token ([ADR 0026](../adr/0026-internal-ca-and-join.md)). This test sends the body `{}`, so every column is `ok` (the answer is `400`), not `unauthorized`.

`POST /v1/apps/{id}/connections` needs sudo mode when the body names an address, and `PUT /v1/apps/{id}/strict` when it turns strict mode off ([ADR 0049](../adr/0049-app-connections.md)). This test sends the body `{}`, so both rows are `ok` outside sudo mode.

No column sends an API token ([ADR 0059](../adr/0059-api-tokens.md)). A token passes only the operations on a resource in its project that a `viewer` (read) or a `developer` (write) may call, never more than its user may, except making a webhook secret; the `api::tokens` and `access` tests check this.

`GET /v1/servers/{id}/containers/{engine}/{name}/terminal` opens a WebSocket. A browser always sends `Origin` with one, so a cookie request without it is `forbidden`, as the test sends it.

Passkeys ([ADR 0060](../adr/0060-passkeys.md)): a challenge and a sign-in need no session. This test sends the body `{}`, so both rows are `ok` (the sign-in answers `400`).

Columns. The test reads the table by its header row, which is currently written in Indonesian, so the headings are listed here with their meaning:

| Column heading | Caller |
|---|---|
| `tanpa sesi` | no session: a user other than root, without a token |
| `sesi kedaluwarsa` | expired session: a bearer token of a session past its absolute limit |
| `sesi dicabut` | revoked session: a bearer token of a revoked session |
| `root tanpa sesi` | root without a session: root on the socket, without a token ([ADR 0009](../adr/0009-api-authentication.md)) |
| `bearer` | the owner with a bearer token, in sudo mode |
| `bearer tanpa sudo` | the owner with a bearer token, outside sudo mode |
| `cookie` | the owner with a session cookie and CSRF token, in sudo mode |
| `cookie tanpa CSRF` | the owner with a session cookie and no CSRF token, in sudo mode |

| `viewer` | a member holding `viewer` on the project of the resource, with a bearer token in sudo mode |
| `developer` | the same with `developer` |
| `admin` | the same with `admin` |
| `other project` | a member holding `admin`, but only on another project |

The last four columns are RBAC ([ADR 0058](../adr/0058-rbac.md)). Their ids are real: each cell gets a fresh project with what the path names in it. For a member who holds a grant there, `ok` also covers a `404` for a part that was never set up, such as an env var or a Git source. Listings answer `ok` to every member and hold only what their grants cover.

| Method | Path | tanpa sesi | sesi kedaluwarsa | sesi dicabut | root tanpa sesi | bearer | bearer tanpa sudo | cookie | cookie tanpa CSRF | viewer | developer | admin | other project |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| DELETE | `/v1/account/sessions/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | ok | ok | ok | ok |
| DELETE | `/v1/account/totp` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| DELETE | `/v1/account/passkeys/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| DELETE | `/v1/account/tokens/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | ok | ok | ok | ok |
| DELETE | `/v1/apps/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| DELETE | `/v1/apps/{id}/connections/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/apps/{id}/env/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/apps/{id}/git` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/apps/{id}/git/token` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/apps/{id}/git/webhook` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/dns-providers/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/domains/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/environments/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| DELETE | `/v1/projects/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| DELETE | `/v1/servers/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/servers/{id}/configs/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/servers/{id}/containers/{engine}/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/servers/{id}/pods/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/servers/{id}/registries/{host}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/servers/{id}/secrets/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/session` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | ok | ok | ok | ok |
| DELETE | `/v1/users/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/users/{id}/second-factor` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/users/{id}/sessions` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/projects/{id}/grants/{username}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| DELETE | `/v1/environments/{id}/grants/{username}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| DELETE | `/v1/databases/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | unavailable | not_found |
| DELETE | `/v1/databases/{id}/apps/{app_id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| DELETE | `/v1/backup-storage` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/backup-schedule` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| DELETE | `/v1/databases/{id}/backup-schedule` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| GET | `/v1/account/sessions` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/account/passkeys` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/account/tokens` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/apps/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/connections` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/deployments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/domains` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/env` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/env/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | ok | forbidden | forbidden | ok | not_found |
| GET | `/v1/apps/{id}/git` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/logs` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | unavailable | unavailable | unavailable | not_found |
| GET | `/v1/apps/{id}/logs/stream` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | unavailable | unavailable | unavailable | not_found |
| GET | `/v1/apps/{id}/releases` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/apps/{id}/usage` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | unavailable | unavailable | unavailable | not_found |
| GET | `/v1/audit` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/deployments/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/deployments/{id}/build-log` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | unavailable | unavailable | unavailable | not_found |
| GET | `/v1/dns-providers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/domains/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/environments/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/environments/{id}/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/health` | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/host/acme` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/panel` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/panel/domain` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/projects` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/projects/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/projects/{id}/environments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/servers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/servers/{id}/configs` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/configs/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/containers/{engine}/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/containers/{engine}/{name}/logs` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/containers/{engine}/{name}/terminal` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | forbidden | forbidden | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/containers/{engine}/{name}/usage` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/inventory` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/management` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/registries` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/secrets` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/usage` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/session` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/users` | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/version` | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/account/recovery-codes` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/account/totp` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/account/passkeys` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/account/passkeys/challenge` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/account/tokens` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/agent/join` | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/apps/{id}/connections` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/apps/{id}/deployments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/apps/{id}/domains` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/apps/{id}/git/webhook` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/dns-providers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/domains/{id}/renew` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/environments/{id}/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/hooks/{id}/github` | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized |
| POST | `/v1/hooks/{id}/gitlab` | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized | unauthorized |
| POST | `/v1/host/firewall` | unauthorized | unauthorized | unauthorized | ok | forbidden | forbidden | forbidden | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/host/firewall/confirm` | unauthorized | unauthorized | unauthorized | unavailable | forbidden | forbidden | forbidden | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/host/harden` | unauthorized | unauthorized | unauthorized | ok | forbidden | forbidden | forbidden | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/panel/confirm` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/projects` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/projects/{id}/environments` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| POST | `/v1/servers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/containers` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/containers/{engine}/{name}/actions` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/images/{engine}/build` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/images/{engine}/prune` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/images/{engine}/pull` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/images/{engine}/push` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/images/{engine}/remove` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/images/{engine}/tag` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/pods` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/stacks` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/services` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/services/{name}/actions` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/servers/{id}/services/{name}/logs` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/projects/{id}/grants` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | ok | not_found |
| GET | `/v1/environments/{id}/grants` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | ok | not_found |
| GET | `/v1/databases` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | ok |
| GET | `/v1/databases/{id}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| GET | `/v1/backup-storage` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/backup-schedule` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/backups` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | forbidden | forbidden | forbidden | forbidden |
| GET | `/v1/databases/{id}/backups` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | ok | ok | ok | ok | not_found |
| POST | `/v1/servers/{id}/pods/{name}/actions` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/networks/{engine}/create` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/networks/{engine}/prune` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/networks/{engine}/remove` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/volumes/{engine}/create` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/volumes/{engine}/prune` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/servers/{id}/volumes/{engine}/remove` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/session` | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/session/passkey` | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/session/passkey-challenge` | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok | ok |
| POST | `/v1/session/reauth` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/session/reauth/passkey` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | ok | ok | ok | ok |
| POST | `/v1/users` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| POST | `/v1/databases/{id}/apps` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/environments/{id}/databases` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| POST | `/v1/databases/{id}/restore` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | unavailable | not_found |
| POST | `/v1/databases/{id}/backups` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | unavailable | unavailable | not_found |
| POST | `/v1/backups` | unauthorized | unauthorized | unauthorized | unauthorized | unavailable | reauth_required | unavailable | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/account/password` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| PUT | `/v1/account/totp` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | ok | ok | ok | ok |
| PUT | `/v1/apps/{id}/container` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/apps/{id}/env/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| PUT | `/v1/apps/{id}/git` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| PUT | `/v1/apps/{id}/git/token` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| PUT | `/v1/apps/{id}/strict` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | ok | ok | not_found |
| PUT | `/v1/host/acme` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/panel/domain` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/panel/mode` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/servers/{id}/configs/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/servers/{id}/management` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/servers/{id}/registries/{host}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/servers/{id}/secrets/{name}` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/users/{id}/password` | unauthorized | unauthorized | unauthorized | ok | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/projects/{id}/grants` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| PUT | `/v1/environments/{id}/grants` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | ok | not_found |
| PUT | `/v1/backup-storage` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/backup-schedule` | unauthorized | unauthorized | unauthorized | unauthorized | ok | reauth_required | ok | csrf_failed | forbidden | forbidden | forbidden | forbidden |
| PUT | `/v1/databases/{id}/backup-schedule` | unauthorized | unauthorized | unauthorized | unauthorized | ok | ok | ok | csrf_failed | forbidden | forbidden | ok | not_found |
