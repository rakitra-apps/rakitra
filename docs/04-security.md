# 04 · Security

Security is the first priority. When security and convenience conflict, the default is the safe choice, and convenience is offered as an option that has to be turned on deliberately.

Contents: [threat model](#threat-model) · [hardening profiles](#server-hardening-profiles) · [authentication](#authentication-web-ui-and-api) · [authorization](#authorization) · [secrets](#secrets) · [supply chain](#supply-chain) · [panel modes](#panel-modes-public-and-private) · [reporting](#vulnerability-reporting)

## Threat model

| Attacker | Example | Main defence |
|---|---|---|
| Anonymous internet | Scanning bots, login brute force, proxy exploits | Default-deny firewall, private panel, rate limits, scanner guard, Rust proxy with rustls |
| A compromised user app | RCE in a user's Node app | A user per app, systemd or `rakitra-run` sandbox, no access to other apps' secrets |
| A stolen panel account | Leaked password | MFA or passkey, revocable sessions, audit log, re-authentication for sensitive actions |
| A compromised `rakitrad` | A bug in the API | `rakitrad` is unprivileged; the helper accepts only allowlisted operations |
| A compromised worker | A worker server is taken over | The worker holds only its own secrets; its certificate can be revoked |
| Supply chain | Malicious dependency, forged installer | Signed releases, `cargo deny`, dependency cooldown |

## Server hardening profiles

Chosen during `rakitra setup` ([ADR 0025](adr/0025-setup-wizard.md)). The wizard never switches the panel to public on its own: a new domain has no certificate yet, so in the `standard` profile it prints `rakitra panel mode public` as the next step.

| Profile | What it does |
|---|---|
| **strict** (recommended) | Firewall: Rakitra manages its own nftables table (`inet rakitra`). If ufw or firewalld is present, the wizard offers to disable it so rules do not conflict. Inbound is denied by default; only TCP 80 and 443 are open (plus UDP 443 for WireGuard when enabled). SSH is closed to the public and reachable only through WireGuard. Panel mode **private**. Automatic security updates. |
| **standard** | Like `strict`, but SSH stays open (keys only, password login and root login disabled). Panel mode **public** with MFA required for admins. |
| **custom** | You choose each item. |

How the firewall and the items below are applied, including the automatic 60 second rollback and the refusal to disable SSH passwords without a key, is described in [ADR 0024](adr/0024-host-hardening.md). Until WireGuard exists (M7), the SSH port is always open, including in the `strict` profile.

Other hardening items: network sysctls (syncookies, rp_filter and others), an automatic swap file on servers with 1 GB or less, time synchronisation, and automatic security updates (`unattended-upgrades`, `dnf-automatic` or a `apk upgrade` cron, depending on the distribution).

> **About ports:** WireGuard needs UDP. To keep the "only 80 and 443" rule, WireGuard runs on **UDP 443**. The consequence is that HTTP/3 (QUIC, also UDP 443) cannot be active at the same time. That is acceptable for the MVP because HTTP/3 is not a priority.

> **Outbound DNS-01 traffic:** the propagation check ([ADR 0042](adr/0042-dns-01.md)) asks authoritative name servers directly over UDP and TCP port 53, without recursion. Private, loopback and link-local addresses are rejected as name servers. A firewall that restricts outbound traffic must allow port 53 to the internet when DNS-01 is used.

## Authentication (web UI and API)

### Passwords

Username and password, with Argon2id, a minimum length check and optionally a check against leaked password lists (k-anonymity, can be turned off to stay offline).

- Passwords are normalised to NFKC before checking and hashing. A new password needs at least 12 characters, counted once in NFC and again in NFKC. This way neither compatibility characters that expand (U+FDFA becomes 18 characters in NFKC) nor ones that combine (half-width katakana ｶﾞ becomes a single ガ) can fool the count. After NFKC normalisation a password is at most 1,024 bytes. There are no composition rules (NIST SP 800-63B). Raw input over 4,096 bytes is rejected before normalisation. As in PRECIS (RFC 8265), a password may not contain control characters (`Cc`, including a newline pasted by accident) or unassigned or private use characters. Invisible format characters (such as U+200B) are not rejected yet, because `rakitra-auth` has no table for them. The last kind of character is rejected because a later Unicode version could change its normalisation and make stored hashes stop matching. More than 30 combining marks in a row (counted in decomposed form, as in UAX #15) are also rejected.
- Because passwords are stored and checked in NFKC, an accented password typed on a system that composes accents differently still matches.
- The normalisation library keeps some characters in an internal buffer that is not erased, so erasing passwords from memory is *best effort* here, like the keys in [ADR 0008](adr/0008-secret-encryption.md#amendment-2026-12-11).
- Argon2id uses m = 12 MiB, t = 3, p = 1 to fit in `rakitrad`'s RAM budget. `rakitra-auth` itself guarantees that only one hash runs at a time, with at most 8 calls at once (running and waiting). More are rejected as busy, so the queue is never unbounded. A login flood can fill this limit, so the login limits (`rakitrad::throttle`, below) sit in front of it. Its 12 MiB working memory is erased after every hash, and callers run it outside the async runtime.
- A hash is stored in 49 bytes: version, 16 random salt bytes and a 32 byte tag. The version determines the parameters, so a hash modified outside Rakitra cannot force verification to use more memory or time.
- Tags are compared in constant time. `rakitra-auth` provides a dummy hash for accounts that do not exist; the login flow verifies against it so the timing is the same.

### Login

`rakitrad::login::sign_in` (step 2.1d):

- Every failure gets the same answer (`Failed`): no such user, invalid username, wrong password, wrong code or a reused code. The cost is also nearly the same: every login reads the user and password hash in one query, whatever the username, then runs one full Argon2id against the dummy hash if the username is not an account, its row is damaged or its hash cannot be read. The remaining difference is one index lookup, far smaller than Argon2id. The typed username is lowercased first, since usernames are always lowercase. `source` (for example an IP address) is validated first, so an invalid value fails the same way for right and wrong passwords.
- Only a correct password gets a different answer: an account with TOTP or a passkey needs a second factor (`SecondFactorNeeded`): a TOTP code, a passkey answer or a recovery code.
- If the TOTP secret cannot be opened or its row is damaged, only recovery codes work.
- A password-only login is checked again in the transaction that records it. If TOTP was enabled while the login waited for Argon2id, the login fails.
- The password is also checked again in that transaction: the stored hash must still equal the hash that was matched. If the password changed while a login or re-authentication waited for Argon2id, it fails, even with a correct TOTP or recovery code, and the code is not consumed.
- At most 4 logins may run or wait for Argon2id at once. The rest are answered busy (`Busy`) immediately, before using a blocking thread that the database also needs. A slot is released only after its Argon2id finishes, so a client that disconnects mid login cannot grow the queue. The limit is shared by all clients. The login limits below stop one client from filling it continually.
- A TOTP step or recovery code is consumed in the same transaction that records the login, so a code is never used up by a login that fails in the end.
- A successful login is recorded in the audit log (`user.sign_in`). A failed login is only logged, without the username, because that field may contain a mistyped password.
- A successful login opens a session in the same transaction. A new session starts in sudo mode for 10 minutes, because the login itself is a re-authentication.

### Multi-factor authentication

TOTP with recovery codes. It can be required per role.

- TOTP follows RFC 6238: HMAC-SHA1, 6 digits, 30 second steps, a random 160 bit secret. The secret is stored sealed by `rakitra-crypto` with its own key and bound to the user ([ADR 0008, amendment 2.1b](adr/0008-secret-encryption.md#amendment-21b)). Codes and recovery codes may be typed with spaces or other whitespace (`123 456`, a trailing newline from a paste). A code is accepted for one step before and after the current one, and a used step is not accepted again, so a code seen by someone else cannot be replayed.
- Single use means the last TOTP step is stored with *compare-and-set*, and the recovery code hash is deleted with a `DELETE` that must hit exactly one row, in the same step that accepts it. A request that loses that race counts as a failed login, so two requests with the same code cannot both get in.
- 10 recovery codes with 80 bits of entropy, shown once as `XXXX-XXXX-XXXX-XXXX` (Crockford base32) and stored as SHA-256 hashes. Each code works once.
- Passwords, codes and secrets are compared in constant time. The types that hold them have no `==` and are erased from memory after use.
- **Passkeys and WebAuthn** ([ADR 0060](adr/0060-passkeys.md), `webauthn-rs`): usable as the primary factor (passwordless) or the second factor. A user has at most 16. The first second factor an account gets, TOTP or passkey, comes with recovery codes and revokes its other sessions and its API tokens; removing a passkey revokes them too.
- A passkey is bound to the panel domain on the public path and to `localhost` on the local socket (the private panel through an SSH forward), so one registered on one side does not work on the other. A challenge waits 5 minutes, answers once, and is held in memory only, at most 8 per client and 256 in all. The server stores public keys only, asks the authenticator to verify the user, and refuses a signature counter that does not grow.
- **SSO:** generic OIDC (Google, Microsoft, Keycloak, Authentik, Zitadel and others) and GitHub OAuth, with group to role mapping.

### Sessions

Sessions are stored server-side in SQLite, with a `__Host-` cookie that is `Secure`, `HttpOnly` and `SameSite=Strict`, a CSRF token, idle and absolute timeouts and a list of active sessions that can be revoked.

- A session token is 256 random bits, given to the client once as `rks1_` followed by 64 hex digits: in a cookie for browsers or as a bearer token for the command line. The server keeps only its SHA-256 under its own label, so the database contents cannot be used as sessions.
- A session ends after 30 minutes without use or 12 hours after login, whichever comes first. A user has at most 16 sessions; the next login removes the least recently used. Changing the password, TOTP or recovery codes revokes all the user's other sessions.
- A request carries its session in exactly one way (`rakitrad::session`, [ADR 0009](adr/0009-api-authentication.md)):
  - `Authorization: Bearer rks1_…` for the command line. Browsers never send it on their own, so no CSRF token is needed.
  - Cookie `__Host-rakitra-session` (`Path=/; Secure; HttpOnly; SameSite=Strict`, `Max-Age` up to the absolute limit) for browsers. Requests other than `GET`, `HEAD` and `OPTIONS` that use the cookie must carry a matching `X-CSRF-Token` header exactly once.
  - A request with both, with the session cookie twice, or with two `Authorization: Bearer` headers is rejected. There is no precedence rule to abuse. An `Authorization` header with another scheme (for example `Basic` from a proxy) is ignored and never read as a session.
  - The CSRF token is checked before the session is looked up, so a rejected request does not extend the session's idle time.
  - The log stream (`GET /v1/apps/{id}/logs/stream`) re-reads its session before each round without recording use. An open stream does not extend the session's idle time, and ends as soon as the session is idle, revoked or signed out ([ADR 0015](adr/0015-env-file-and-app-logs.md#log-api)).
- Re-authentication (`rakitrad::login::reauth`) checks the password and second factor exactly like a login, then opens a 10 minute sudo window (`user.reauth`). The session token is replaced, so a token that may have leaked earlier does not gain sudo rights. The client uses the new token and CSRF token at once. Other requests still running with the old token get `401`.
- Sessions that ended more than 24 hours ago are removed when `rakitrad` starts and every 24 hours, together with audit retention. The 24 hour margin prevents the startup purge from removing valid sessions if the server clock jumped forward. While the clock is wrong, such sessions still look ended to requests and logins. Even before removal, ended sessions are never accepted.
- The CSRF token (`rkc1_` and 64 hex digits) is derived from the session token with a different label. The web UI can request it again with its cookie. The CSRF token does not open the session token and cannot be made without it. It is compared in constant time.

#### Session endpoints (step 2.5a, [OpenAPI](api/openapi.json))

- `POST /v1/session` (login) chooses the transport. With `bearer` the token is in the response body, for the command line. With `cookie` the token is sent only in `Set-Cookie`, which page scripts cannot read, and the body carries only the CSRF token.
- Login needs no session, so CSRF cannot protect it. Its protection is the required `application/json` body: a browser sends that cross-site only after a CORS preflight, and `rakitrad` never allows that preflight. So another page cannot log the victim's browser into the attacker's account.
- `GET /v1/session` shows the request's session, with the CSRF token if the session came from a cookie, so a reloaded page can ask again. Only pages on the same origin can read the response.
- `DELETE /v1/session` (logout) ends the session, and for cookies also sends a `Set-Cookie` that removes it. A session cookie that no longer holds a valid session (ended, or not a token) is also removed, still answering `401`, so the browser stops sending it. A cookie holding a valid session token is removed only together with the right CSRF token. A request without a session cookie never gets a `Set-Cookie`.
- `POST /v1/session/reauth` checks the session and CSRF token before reading the body. Its transport follows the session: a new cookie or a new token in the body.
- Every logged-in user may read, re-authenticate and end their own session, whatever their role. Root without a session gets `401`, having no session.
- Request bodies containing passwords are read into hyper and axum buffers that are not erased from memory, as are response bodies carrying tokens. Inside `rakitrad` the password moves straight into a `SecretString` and responses are written directly from the token's `SecretString` without another copy. Erasure remains *best effort*, as with password normalisation above.

#### Own account endpoints (step 2.5b, [OpenAPI](api/openapi.json))

All of them act on the user of the request's session, so root without a session gets `401`. The root emergency path for other users is in 2.5c.

- `GET /v1/account/sessions` lists the user's valid sessions and the id of the current one. `DELETE /v1/account/sessions/{id}` revokes one of the user's own sessions (`session.revoke`). The id is read from the path after the caller is identified. An unreadable id (including one written with percent escapes), another user's session and an ended session (idle or past the absolute limit, even if not yet removed) all get `404`, so the response does not reveal whether someone else's session exists. Revoking the current cookie session also removes the cookie. These two endpoints need only a session, not sudo mode.
- Changing credentials needs sudo mode (login or re-authentication within the last 10 minutes), and the session and sudo mode are checked before the body is read. There is no old password field: re-authentication already checked it and the second factor. Every credential change revokes all the user's other sessions in the same transaction, while the current session stays. That transaction also checks again, with a clock read inside it, that the session still exists and is still in sudo mode. A request that waited for its body, the Argon2id queue or the database write queue until sudo mode ended, or whose session was revoked meanwhile, gets `403 reauth_required` and changes nothing. So a stolen, already revoked session cannot overwrite the owner's new password.
- `PUT /v1/account/password` sets a new password under the rules above. A password that breaks them gets `422` with a code naming the rule. The Argon2id hash uses the same queue as login, so a full queue gets `429` with `Retry-After: 1`.
- TOTP is enrolled in two steps and the server always generates the secret. `POST /v1/account/totp` creates a secret and shows the `otpauth://` URI once. The secret is kept only in `rakitrad` memory for that session and is lost when `rakitrad` restarts. It waits 10 minutes, or until that session's sudo mode ends if sooner, because confirmation also needs sudo mode and re-authentication gives the session a new id. Each user has one pending secret: starting again from any session replaces it. At most 64 users may be pending at once. When full, new enrolments get `429` until one ends, and another user's enrolment is never evicted. `PUT /v1/account/totp` with a code from the authenticator app stores the secret encrypted (`user.totp.set`). That code's step is recorded as used, so the same code cannot be used to log in. A wrong code gets `422 code_rejected` and the secret keeps waiting. Without a pending enrolment the answer is `409 conflict`. A secret sent by the client is never accepted, so TOTP secrets always come from the server's CSPRNG.
- When TOTP is confirmed, 10 new recovery codes are created and shown once. Secret and codes are stored in one transaction, so both are saved or neither. Old codes stop working. `POST /v1/account/recovery-codes` creates 10 new codes the same way, only for users with TOTP enabled, checked in the same transaction. Without TOTP, login never asks for a recovery code, so the answer is `409`. `DELETE /v1/account/totp` disables TOTP (`user.totp.remove`) and answers `409` if it was not enabled.

#### User endpoints (step 2.5c, [OpenAPI](api/openapi.json))

The caller and their permission are checked before the id in the path or the body is read, so a caller who is not allowed gets no hint from the response.

- `GET /v1/users` lists all users. `POST /v1/users` creates a user: a `member`, unless `"role": "owner"` is asked for. The first user is always an owner. Usernames follow the name rules (1 to 32 lowercase letters, digits and single hyphens, starting with a letter), and `root` and `rakitrad` are not allowed because Rakitra writes them as audit actors. A taken username gets `409 username_taken`.
- Root without a session uses the same endpoints for the emergency path below. `POST /v1/users` from root creates only the first owner and gets `409 conflict` once a user exists.
- `DELETE /v1/users/{id}` removes a user with their credentials and sessions. The last owner cannot be removed (`409 last_owner`), because no one could log in any more.
- `PUT /v1/users/{id}/password` and `DELETE /v1/users/{id}/second-factor` (resets TOTP and recovery codes) revoke all that user's sessions in the same transaction. `DELETE /v1/users/{id}/sessions` revokes them all. If the change ends the caller's own cookie session, the cookie is removed too.
- Except for listing users, these operations need sudo mode for logged-in users. Root without a session does not use sudo mode.

#### Project, environment, app and server endpoints (step 2.5d, [OpenAPI](api/openapi.json))

Only for logged-in users. Root without a session gets `401`, because these are not emergency operations. As with users, permission is checked before the id or body is read.

- `GET` and `POST /v1/projects`, `GET` and `DELETE /v1/projects/{id}`, `GET` and `POST /v1/projects/{id}/environments`, `GET` and `DELETE /v1/environments/{id}`, `GET` and `POST /v1/environments/{id}/apps`, `GET /v1/apps` (all apps with their project and environment, `?name=` for one app), `GET` and `DELETE /v1/apps/{id}`, and `GET /v1/servers`.
- Names and limits are parsed once into `rakitra-core` types ([name and value rules](06-interfaces.md#name-and-value-rules)). A name that breaks the rules gets `422 name_invalid`, a memory limit `memory_invalid` and a CPU limit `cpu_invalid`. A taken name gets `409 name_taken`.
- Connections between apps and strict mode ([ADR 0049](adr/0049-app-connections.md)): declaring and removing a connection and turning strict mode on need an ordinary session. A connection to an address and turning strict mode off need sudo mode, checked again when the change is written. Every change is written to the audit log (`app.connect`, `app.disconnect`, `app.strict`).
- Deleting something that still has contents (a project with environments, an environment with apps, an app with domains or env vars) gets `409 in_use`. Nothing is deleted in a cascade.
- Relaxing the defaults of a container app (`PUT /v1/apps/{id}/container`: a writable root filesystem, added capabilities) needs sudo mode, checked again when the change is written, and is recorded as `app.container_options` with the new set ([ADR 0045](adr/0045-container-runtime.md#amendment-13)).
- Deleting a project needs sudo mode, checked again when the deletion is written. Creating and deleting environments and apps needs only an ordinary session (the `Change` operation).
- An app runs on the main server unless `server_id` names another. A server that does not exist, including an unreadable id, gets `404 not_found`.

#### Audit, deployment, domain and env var endpoints

- `GET /v1/audit` (step 2.5f) returns the audit log, oldest first, one page at a time. `after` is the `seq` of the last event already read (0 for the start) and `limit` is 1 to 1,000 (default 100). Any logged-in user may read it (`Read`). A query with other parameters, a double or trailing `&`, an out of range number, signs, spaces or escapes gets `400 bad_request`.
- Deployments (step 3.3, [ADR 0011](adr/0011-deployments-and-releases.md)): `GET /v1/apps/{id}/deployments` (newest first, paged with `before` and `limit` 1 to 100, default 20), `GET /v1/deployments/{id}` and `GET /v1/apps/{id}/releases` may be read by any logged-in user (`Read`). `POST /v1/apps/{id}/deployments` with `{"kind": "rollback", "release_id": …}` is an ordinary change (`Change`, needs a CSRF token with cookies, no sudo mode), answers `202` and runs in the background. A release the app does not keep gets `404 release_not_found`, one that was never live `409 conflict`, and a queue that already holds 10 `409 deploy_queue_full`. Since step 3.5 the same endpoint accepts a `.tar.gz` archive as an `application/gzip` body ([amendment 3.5a](adr/0011-deployments-and-releases.md#amendment-35a)). The body is read only after authorization and an upload slot (at most 2 at once) are obtained, is at most 512 MiB, and is extracted without absolute paths, `..`, hard links or symlinks leaving the source, to at most 2 GiB and 200,000 entries. An unsafe archive gets `400 archive_invalid`, a too large one `413`.
- Who may call each operation is recorded in the [authorization matrix](api/authorization.md) and tested per endpoint in every pull request.
- The domain and env var endpoints (step 2.5e, [OpenAPI](api/openapi.json)) are also only for logged-in users.
  - `GET` and `POST /v1/apps/{id}/domains`, and `GET` and `DELETE /v1/domains/{id}`. `POST /v1/domains/{id}/renew` asks for a certificate order now (an ordinary change, `Change`), answered `202`; `409 certificate_not_due` or `certificate_not_orderable` when it is not due or cannot be ordered, and `429` when repeated within 10 minutes for the same domain. A domain is a hostname or wildcard (`*.example.com`), and capitals are read as lowercase. A domain already used by an app, including this one, gets `409 domain_taken`, and so does a name under the wildcard of an app the caller may not change, because the proxy prefers the exact name and would send that app's visitors elsewhere ([ADR 0058](adr/0058-rbac.md)); a value that is not a hostname gets `422 domain_invalid`. A server holds at most 2,000 domains, so the route table always fits in one `proxy.sock` frame ([ADR 0017](adr/0017-proxy-config.md#amendment-51d-1)); further domains get `409 domain_limit_reached`. `POST` accepts an optional `redirect_to`: a hostname of the same app that does not redirect elsewhere. Any other target gets `422 redirect_invalid` with the same message whether the hostname belongs to another app or does not exist. A domain that is still a redirect target cannot be deleted (`409 domain_redirect_target`).
  - `GET /v1/apps/{id}/env` lists env var names only, without values. `PUT /v1/apps/{id}/env/{name}` creates or replaces a value and `DELETE` removes it. A name that breaks the rules gets `422 env_name_invalid` when set and `404` when read or deleted. A value with NUL or over 65,536 bytes gets `422 env_value_invalid`. The request body is limited to 64 KiB, so the value that can be sent through the API is a little smaller, minus the JSON wrapper and escapes. A larger body gets `413`. An app with 256 env vars gets `409 too_many_env_vars` for a new name. All env vars of an app, counted as `name length + value length + 2` bytes per var like a process environment, are at most 1 MiB; a change that exceeds that gets `409 env_too_large`.
  - `GET /v1/apps/{id}/env/{name}` returns the value. It needs sudo mode (`ViewSecret`) and is recorded in the audit log as `env.reveal`. One transaction checks the caller's sudo mode again, reads the value, opens it and writes the audit entry. So a value is not opened for a caller whose sudo mode ended, a value that fails to open is not recorded as seen, the audit always names a value that was really shown, and no value leaves without a trace. `HEAD` on that path gets `405` with `Allow: GET, PUT, DELETE` (after the session check), so link checkers are not recorded as viewing secrets. Inside `rakitrad` the value stays a `SecretString` until serialisation, but hyper's response buffer is not erased. As with session tokens, erasure is *best effort*.

### Brute force protection

`rakitrad::throttle`: login and re-authentication pass three limits before the password is hashed. A held request is answered `Throttled` with a waiting time, is not counted and does not use the global quota. In the API this is `429 too_many_requests` with `Retry-After` in seconds (rounded up). A busy Argon2id queue also gets `429`, with `Retry-After: 1`.

- **Per username** (as typed, lowercased; names that are not accounts are recorded too, so the response does not differ): from the 5th wrong attempt on, each attempt waits 1 second, doubling up to 15 minutes. A successful login clears the count.
- **Per origin** (IPv4 address, IPv6 /64, or `socket:uid=<uid>`; an address with a port counts as the address): from the 10th attempt that did not log in, doubling up to 1 hour. A pending second factor and a busy queue count here too, so one origin cannot keep using the global quota that way. A successful login is not counted but also does not clear the count, so knowing one password does not open guessing against other accounts.
- **Global:** a token bucket of 10 attempts, refilled by one every 500 ms, so a flood from many addresses cannot exhaust the Argon2id queue.
- Attempts are counted for the username and origin when admitted, under one lock, so simultaneous attempts see each other and parallel requests cannot bypass the delay. Each attempt receives a ticket that settles it. For the username, the ticket counts it as wrong, clears the count (successful login; other attempts still running stay counted), or does not count it. The last applies to a pending second factor, a busy queue, internal damage, a correct password rejected because of a state change (session ended, code used by a twin request) and a client that disconnected midway. A ticket only settles the entry it was counted in, so entries that were removed, forgotten or evicted are not touched.
- A count is forgotten 15 minutes after the last wrong attempt, once its delay has passed and no attempt is running. The table holds at most 1,024 usernames and 4,096 origins. When full, forgettable entries are dropped first, then those with the fewest attempts. A clock that goes backwards never holds longer than the delay already earned, and a clock that jumped forward and back does not keep old counts alive.
- As a consequence, someone guessing an account's password also delays its owner, at most 15 minutes each time. The root emergency path on the server does not use login, so it is not affected. Conversely, an origin whose logins always succeed is never delayed, so a client that knows a password can still use the global quota. Each of its logins is in the audit log and opens a session.
- A failed login response is identical (content and timing) for users that exist and users that do not.

### Other authentication features

- **API tokens** ([ADR 0059](adr/0059-api-tokens.md)): 256 random bits, shown once as `rkt1_` and 64 hex digits, stored as a labelled SHA-256, sent only as a bearer token. A token belongs to a user, names one project, `read` (at most `viewer`) or `write` (at most `developer`) and an expiry, and never does more than its user may at that moment. It never takes what needs `admin`, sudo mode or an owner, has no account, session or token endpoints, and makes no webhook secret. Whatever ends all of its user's sessions deletes it.
- **Re-authentication** (sudo mode) for sensitive actions: changing panel mode, viewing secrets, restoring a database, deleting projects, relaxing container defaults, managing users, managing servers.

## Authorization

A user is an `owner`, who may do everything, or a `member`, who may do what their grants give them: `viewer`, `developer` or `admin` on a project or on one environment ([ADR 0058](adr/0058-rbac.md)). In an environment the higher of its own grant and its project's counts.

| Role | May, inside the granted scope |
|---|---|
| `viewer` | read apps, domains, env var names, releases, deployments, logs and usage |
| `developer` | also create, change and deploy apps, and manage env vars, domains, git sources, webhooks and certificate renewal |
| `admin` | also read env var values, delete apps and environments, delete the project, and create environments (the last two need a grant on the project) |

Everything else is the owner's: projects (creating them), users, servers, DNS providers, server resources, container and network relaxations, the panel, the host and the audit log. A member manages their own account, and may list the servers by id, name and role.

`GET`, `PUT` and `DELETE` on `/v1/projects/{id}/grants` and `/v1/environments/{id}/grants` list, give and take back roles; `PUT` and `DELETE` need sudo mode. An owner or an admin of that place may use them. A project admin cannot list all users: they add a member by exact username. An owner holds no grant (`409 conflict`), because their role already covers everything.

Authorization happens in the service layer (`rakitrad::access`), not only in HTTP handlers, so the local command line over the socket follows the same rules ([ADR 0009](adr/0009-api-authentication.md)). The module exists since 2.4, and endpoints that use it arrived step by step from 2.5a.

- Every service operation takes a permission (`Authorized<O>`) for that operation, which only `Caller` can give. `Caller::authorize` gives a member nothing beyond their own account; `Caller::authorize_on` looks up where the named resource is and checks the member's grant there, so a handler that forgets the scope refuses. Outside their scopes a member gets `404`, as for something that does not exist; inside them, `403` for what their role does not allow. A member's write checks the grant again inside its transaction. The permission is typed per operation, so permission to read cannot be used to delete, and the audit `Actor` comes from it.
- The limit: `Actor::new` stays public in `rakitra-db` (used by login and system actors), so code that makes its own `Actor` is not stopped by the types. Services must take the actor from the permission. Review checks this, and the authorization matrix tests it per endpoint.
- The caller is the user of the session on the request, or root on the socket without a session. Root with a session acts as that session's user. Any other uid without a valid session is rejected.
- Root without a session may use only the emergency path: create the first owner (only while no user exists, checked in the same transaction), list users, reset a password, reset TOTP and recovery codes, revoke all sessions of a user, and change the panel mode. Every other operation answers "log in first". Password and second factor resets revoke all that user's sessions in the same transaction. Everything is audited with actor `root` and source `socket:uid=0`. This path is never reachable through the proxy, because the uid exists only on the socket.
- Sensitive operations need sudo mode: deleting a project, viewing secrets, restoring a database, managing servers, managing users, changing own credentials, resetting another user's password or second factor, revoking a user's sessions and changing the panel mode. Without it the answer is "re-authenticate first". Permissions for these operations act through the caller's session (`Actor::in_sudo`): every change they write is checked again inside the transaction with a clock read there. A request that waited until sudo mode ended, or whose session was revoked meanwhile, gets `403 reauth_required` and changes nothing.
- A role this build does not know may do nothing. Every state-changing action is recorded in the **audit log** (who, what, when, from where: IP, VPN, SSH or local socket). The database refuses changes and overwrites of audit entries. It also refuses to delete entries younger than 90 days or entries that are not the oldest, so history can only be cut from the start. Deletion is done by `rakitrad` retention, which records each deletion as an `audit.purge` entry ([ADR 0007](adr/0007-audit-retention.md), [08-data](08-data.md#audit-log-retention-migration-0003)).

## Server management

Being built in Phase 2 ([ADR 0048](adr/0048-server-management-security.md)); the levels and the inventory exist, the operations that change something do not yet. Managing Docker, Podman and native services is off by default. Each server has a level that only root on that server can raise and that the helper enforces. At the `full` level, a stolen owner session or code execution in `rakitrad` is root on that server. The operations and the resources they act on are in [ADR 0050](adr/0050-server-management-operations.md): every operation is a typed request of the helper, and what Rakitra made for its apps is read only.

## Secrets

- Environment variables and credentials are encrypted at rest with XChaCha20-Poly1305 in the `rakitra-crypto` crate ([ADR 0008](adr/0008-secret-encryption.md)). Each value is bound to its app and variable name through AAD, so a value moved to another app or name cannot be opened.
- The master key (32 random bytes) is given to `rakitrad` as a systemd credential (`LoadCredentialEncrypted`): encrypted at rest to the TPM2 if present, or to the root-owned host key, and the `rakitrad` user cannot read the source on disk. Per-purpose keys are derived with HKDF-SHA256. Every ciphertext stores its key id, so keys can be rotated without making old values unreadable. How the key is loaded on OpenRC is decided in M8.
- **Limits of the protection:** a leaked database file and its copies are safe without the key, but code execution inside `rakitrad`, and root on the server, can read secrets, because `rakitrad` holds the key in memory. Losing the key means losing the secrets, so keep a copy of the key separate from database backups.
- Secrets are never shown again in full in the UI without re-authentication.
- Secrets for a worker are sealed again to that worker's X25519 public key (ephemeral ECDH, HKDF-SHA256, XChaCha20-Poly1305), bound to the worker name, app and variable name. Main sends only the secrets of apps placed on that worker, and a worker never holds the master key ([ADR 0029](adr/0029-worker-secrets.md)). The worker's private key on its disk is protected only by mode `0600`.
- Secrets reach native apps through the env file `/etc/rakitra/env/<app>.env`, owned by root with mode `0600`, which systemd reads before the app process starts, not through command line arguments. The app itself cannot read or change that file. The helper installs it, because systemd reads it as root and a path owned by `rakitrad` could be replaced by a symlink to a root file ([ADR 0010](adr/0010-native-runtime-systemd.md)).
  - Its contents are rewritten from the stored env vars every time a deployment or rollback reaches the start stage. Values are assembled in a zeroised buffer, written to a `0600` staging file in a `0700` directory owned by `rakitrad`, and the staging file is removed once the helper has installed it. A failed removal is logged; leftover staging files, also after a crash, are removed when `rakitrad` starts. An env var that cannot be opened fails the deployment before the new unit is written ([ADR 0015](adr/0015-env-file-and-app-logs.md#env-file)).
- The command line session token is stored unencrypted in `~/.config/rakitra/config.json`, like an SSH key without a passphrase ([ADR 0016](adr/0016-cli.md#sessions-and-the-config-file)). It is protected by file permissions (directory `0700`, file `0600`, written to a new file and then `rename`d), and the session on the server still expires and can be revoked. A file that is a symlink, not owned by the user, or open to group or others is rejected, not silently fixed. The session token is never printed, also not by `rakitra login --json`. `RAKITRA_TOKEN` takes an API token only, never a session token ([ADR 0059](adr/0059-api-tokens.md)). Passwords and second factors are read from a prompt without echo (`ECHO`, `ICANON` and `ISIG` are turned off and restored, also on `Ctrl-C`) or from stdin, never from arguments.
- An `ssh://` remote runs the system `ssh` without a shell and with fixed arguments (`-T -x -a -o ClearAllForwardings=yes`, host after `--`). The address is parsed strictly (hostname, IPv4, IPv6 in `[...]`, Linux username, numeric port), so no part of it is read as an `ssh` option, and the command on the server is always `rakitra bridge`. The command line never relaxes host key checking. The token is sent in request headers inside the ssh connection, not as an argument or env var ([ADR 0016](adr/0016-cli.md#transport)).
- In code, secrets are always wrapped in `secrecy::SecretString` so they cannot be logged or `Debug` printed by accident.

### Loading the master key

`rakitrad` does not start without a master key. The key is read from the directory `--key-dir <DIR>` (absolute path without `..`). Without that argument, `rakitrad` uses `$CREDENTIALS_DIRECTORY`, set by systemd. Without either, `rakitrad` exits with status 2.

With systemd (the installer sets this up):

```sh
# Once, as root: create a random 32 byte key, then encrypt it to the TPM2 or the host key.
umask 077
head -c 32 /dev/urandom > /root/master-1.key
systemd-creds encrypt --name=master-1.key /root/master-1.key /etc/rakitra/keys/master-1.cred
# Move /root/master-1.key somewhere safe off the server (see below), then delete it from the server.
```

```ini
# In the rakitrad.service unit
[Service]
LoadCredentialEncrypted=master-1.key:/etc/rakitra/keys/master-1.cred
MemorySwapMax=0
```

Rules checked at every start:

- The key directory must be a real directory (not a symlink), owned by root or the `rakitrad` user, and not writable by group or others. Every directory above it must also be owned by root or `rakitrad` and not writable by others, unless it has the sticky bit like `/tmp`. So no other user can swap the directory or key file while it is being read.
- Every file named `master-<id>.key` is a key. The id is 1 to 4294967295 without leading zeros. Names such as `master-01.key` are rejected, and files with other names are ignored.
- A key file must be a regular file (not a symlink), owned by root or `rakitrad`, contain exactly 32 bytes and have mode 0400 or 0600. Any other bit, including exec, setuid, setgid and sticky, makes the file rejected. The file is checked again after opening, so a file replaced during reading is rejected.
- The only exception is the systemd credential directory, a `$CREDENTIALS_DIRECTORY` directly under `/run/credentials/`. There, root-owned files with group root may have mode 0440. On tmpfs, systemd gives `rakitrad` read access through an ACL, and the group bit shows the ACL mask. In a `--key-dir` directory, mode 0440 is still rejected, because without an ACL it opens the key to the whole root group. So with systemd, do not set `--key-dir`; let `rakitrad` use `$CREDENTIALS_DIRECTORY`.
- The key with the highest id is the active key.
- If an env var uses a key that is not loaded, `rakitrad` refuses to start and names the key id and the number of rows of each kind. Restore the missing key file. If the missing key seals only TOTP secrets and is older than the active key, `rakitrad` starts with a warning, because refusing would lock everyone out. Affected users log in with a recovery code and enrol TOTP again. Users without recovery codes are counted in the warning (`stranded`), and root resets their TOTP through the emergency path (step 2.4). Private Git tokens are treated like TOTP secrets: a missing old key only produces a warning with the number of tokens to set again (`Git tokens are sealed with a key that is not loaded`). Until a token is set again, Git deployments of that app fail with `build_failed`. Webhook secrets are the same (`webhook secrets are sealed with a key that is not loaded`): the webhook does not work until recreated. A missing key that is newer than the active key always stops the start, because it means the key directory was restored to an older state and an old (possibly leaked) key would become active again. Certificate private keys are the same (`certificate keys are sealed with a key that is not loaded`). Certificates already on the proxy keep working but cannot be sent again until the domain gets a new certificate.
- For each key in use, up to 3 env vars, 3 TOTP secrets, 3 Git tokens, 3 webhook secrets and 3 certificate private keys are opened at startup. A single damaged value does not make the key count as wrong. If none opens, the usual cause is that `master-<id>.key` contains a different key with the same id, for example because the wrong copy was restored. It can also mean that all tried values were modified outside Rakitra.
  - If that is the active key and the values that do not open are env vars, or TOTP secrets, Git tokens, webhook secrets or certificate keys while no env var on that key proves the key right, `rakitrad` refuses to start and names the key file, because new values would be sealed with the wrong key. If the key file turns out to be correct, the values are damaged. Add a newer key so that this one becomes old, start again and set the env var, TOTP secret, Git token, webhook secret or certificate key again.
  - If it is an old key, or the values that do not open are TOTP secrets, Git tokens, webhook secrets or certificate keys on an active key that env vars prove right, `rakitrad` starts with a warning. The TOTP warning also counts users without recovery codes (`stranded`). A user whose TOTP secret does not open can still log in with a recovery code and enrol again. A Git token is set again with `PUT /v1/apps/{id}/git/token`. A webhook secret is recreated with `POST /v1/apps/{id}/git/webhook`; until then the webhook rejects every delivery. A certificate key is replaced when the domain gets a new certificate. After rotation an old key may seal only damaged values, and those can only be set again while `rakitrad` runs. It is safe to discard an old key only after no env var, TOTP secret, Git token, webhook secret or certificate key uses it, that is, after the startup log line `secrets sealed with this key` no longer names it.

**Rotation:** add `master-<highest id + 1>.key` beside the old key and restart `rakitrad`. After it is listening, `rakitrad` re-seals in the background every env var, then every TOTP secret, then every Git token, then every webhook secret, then every certificate key that still uses an old key, and logs `re-sealed secrets with the active key` (with `what="env vars"`, `what="TOTP secrets"`, `what="Git tokens"`, `what="webhook secrets"` or `what="certificate keys"`), then `rotation at start is done` if all five finish without errors and without skipped rows. If rotation stops at its limit, fails or is interrupted because `rakitrad` was stopped, a warning is logged and rotation continues at the next start. So the old key must stay until then. Values that cannot be opened are skipped with the warning `secrets that do not open with their key stay on it` and keep the old key. Set them again before discarding the old key.

Keep a copy of every key (not the `.cred` file, which opens only on that server) separate from database backups. If the raw copy has been deleted, `systemd-creds decrypt` on the same server can still extract it. Without the key, env vars, TOTP secrets, Git tokens, webhook secrets and certificate keys cannot be recovered. While any env var is sealed with a missing key, `rakitrad` refuses to start (for TOTP secrets, Git tokens, webhook secrets and certificate keys, see the exceptions above). There is no way yet to drop such env vars without the key.

## Container apps

Planned for Phase 2 ([ADR 0045](adr/0045-container-runtime.md)). **A container app has a weaker host sandbox than a native app.** Its unit cannot set `NoNewPrivileges`, so a process that escapes the container runs as `rk-<app>` and can still run set-user-ID programs on the host. What protects the host is the user namespace, the dropped capabilities and seccomp filter inside the container, and the unprivileged user.

**On Alpine (OpenRC) the host sandbox is weaker still.** Rootless Podman cannot start under `no_new_privs`, and OpenRC has no unit sandbox, so no Landlock or seccomp rule of Rakitra surrounds a container app there. The user namespace, the confinement inside the container, the unprivileged user and the cgroup limits remain ([amendment 1.7c](adr/0045-container-runtime.md#amendment-17c)).

An image built from a Dockerfile runs the `RUN` steps of the app's own source as `rk-<app>`, in the same sandbox, with the internet and without the host's loopback. The app's environment variables are never passed to the build.

A Compose file is read by Rakitra, never by a Compose tool, and only a small subset is accepted: no host paths, no published ports, no privileges ([ADR 0046](adr/0046-compose.md)). The services of an app share a network. A value written in the file ends up in a unit file that local users can read, so secrets belong in the app's env vars.

By default a container has no capabilities and a read-only root filesystem. A Podman app may turn the read-only root off or ask for a capability from a fixed list, and both are recorded in the audit log.

**A Docker app depends on the root Docker daemon** ([ADR 0047](adr/0047-docker.md)). The helper calls `docker` with fixed arguments, and the container runs as the IDs of `rk-<app>`, but the unit's `docker` client runs as root and there is no user namespace of the app's own. Docker older than 28.0 also lets machines on the same network segment reach ports published on `127.0.0.1`, so update Docker or filter forwarded traffic with a firewall.

## Connections between apps

Rules for which app may reach which ([ADR 0049](adr/0049-app-connections.md)), for native, Podman and Docker apps. Strict mode is **off by default**: without it, an app reaches every port on the server's loopback that is not a strict app's.

A strict app reaches the internet, DNS, its declared connections and its own instance ports, and nothing else on the server or on a private, link local, shared or multicast network. Its instance ports accept only the proxy, the Rakitra daemons, root, the app itself and apps with a connection to it. It does not start without its rules.

What the rules do **not** cover:

- **A flushed ruleset.** A tool that flushes all of `nftables` (`flush ruleset`, for example in `/etc/nftables.conf`) removes the rules. Until `rakitrad` restarts or a connection changes, apps that already run are not restricted.
- **Unix sockets.** File permissions separate them.
- **DNS and the internet.** A compromised app can still send data out.
- **The services of one Compose app**, which share a pod and reach each other.
- **Other servers.** A connection stays on one server.

A rootless Podman app pulls its images as its own user, so its rules apply to the pull too, once it is strict or has any connection. Public registries are not affected. A registry that listens on the server or on a private network has to be declared as a connection of the app to its address, or the next deployment fails while pulling. A declared address is therefore open to the app under its own `ip:port` as well as through the connection's port.

## Managed databases

[ADR 0062](adr/0062-managed-databases.md).

- Rakitra makes each password, stores it sealed and returns it through no API. It reaches the database through a root owned environment file and an attached app through its encrypted env var, never through a command line argument.
- Databases listen on `127.0.0.1` only. A container database runs rootless, as its own Linux user, with all capabilities dropped except those its image needs to hand the data to its own user and to stop the server cleanly.
- **Limits of the protection:** every process on the server can connect to the port; the password is what stands in the way. A strict app reaches it only when attached. Data in the database's directory is not encrypted at rest.

## Backups

[ADR 0063](adr/0063-backups.md).

- A backup is encrypted on the server, before upload, with a key derived from the master key and a random salt per file. The storage sees only its size, its name (the database's name and an id) and when it was made. A file that was cut, reordered or changed does not open.
- Only an owner sets the storage. The secret key is sealed and returned through no API. Requests go over verified HTTPS only; redirects are refused.
- The helper writes a dump into a root owned directory that `rakitrad` can only read. It is removed once it is encrypted. The encrypted copy waits for its upload in `rakitrad`'s data directory.
- A restore needs `admin` on the database's environment and sudo mode, checked again when it is recorded. A backup of another database also needs an owner, so a restore never carries data from an environment the caller may not read. It is recorded as `database.restore` and `database.restored`.
- `rakitrad open-backup` opens a downloaded backup with a key directory given on the command line, under the same rules for its files as at start. It starts no server and writes one new file with mode `0600`.
- A backup of Rakitra's own database holds everything `rakitrad` stores, with secrets still sealed under the master key. Only an owner makes or schedules it.
- A dump holds what the database's own user wrote, so it is never run with more rights than that database has: inside its container, or in the distribution's PostgreSQL signed in as the database's role, by a throwaway system user. The helper copies the staged file into a root owned one first and refuses a link, a second name or another owner.
- **Limits of the protection:** code execution inside `rakitrad` can replace what any database holds, and can delete what the access key can delete, backups included. Give the key access to one bucket only, and keep object versioning or object lock on in the storage if a compromised server must not be able to remove them.

## Supply chain

- Releases are signed and have SHA-256 checksums. The `release.yml` workflow builds static musl binaries from a tag on `main`, writes `SHA256SUMS`, then signs it with keyless cosign: the certificate names the workflow and tag that made it, so there is no private key to protect. To verify release `vX.Y.Z` (cosign 2.4 or newer):

  ```sh
  cosign verify-blob --bundle SHA256SUMS.sigstore.json \
    --certificate-identity https://github.com/rakitra-apps/rakitra/.github/workflows/release.yml@refs/tags/vX.Y.Z \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com \
    SHA256SUMS
  sha256sum --check --ignore-missing SHA256SUMS
  ```

  `installer/install.sh` performs the same checks before installing, in this order: the signature of `SHA256SUMS` (the identity must be `release.yml` at the tag of the version being installed), then the archive hash against `SHA256SUMS`, then the archive contents (no path leaving its directory). Nothing from the archive runs before all pass, and a host that cannot verify is rejected, not installed without verification. The installer downloads cosign itself with a SHA-256 pinned in the script (v3.1.6, the same as the workflow), so the host does not need it. The script itself arrives over HTTPS from `get.rakitra.app`; the cautious can download and read it before running it.
- Reproducible builds in CI, SBOMs included, `cargo audit` and `cargo deny` in CI.
- `unsafe` is forbidden in every first-party crate (`unsafe_code = "forbid"`); an exception needs an ADR.
- Following AGPL-3.0 section 13, users who interact over a network can see a link to the source code of the running version. In Phase 1 (command line focus) this is `rakitra version`, which shows a "Source" link; the web UI shows it from Phase 2.

## Panel modes: public and private

The panel (web UI and API) has two modes. Both are fully supported, chosen at `rakitra setup`, and **can be changed at any time**. The mode applies only to the panel; your applications stay public on ports 80 and 443.

| Mode | Behaviour | Default in profile |
|---|---|---|
| **public** | The panel is reachable at `https://<panel-domain>` from the internet. MFA or passkey is required for the `owner` and `admin` roles. Optional IP allowlist | standard |
| **private** | The panel domain does not answer from the internet (the proxy refuses at TLS and route level). The panel is reachable only through an SSH tunnel or WireGuard | strict |

**Changing the mode**

```bash
rakitra panel mode private      # or: public
rakitra panel status            # current mode and available access paths
```

Also available in the terminal UI and web UI (Settings, Panel access).

**The second factor on a public panel** ([ADR 0061](adr/0061-required-second-factor.md))

The panel domain serves no account without a second factor. While the panel is public, an `owner` or `admin` cannot remove the last factor it accepts from them (TOTP, or a passkey made for the panel domain): the answer is `second_factor_kept`. To replace it, add another factor first or make the panel private. Root's reset of a user's second factor is never refused.

**Safeguards against locking yourself out**

- Changing the mode requires **re-authentication** (password and MFA or passkey) and is recorded in the audit log.
- When switching to **private**, Rakitra first checks that at least one private path works (a registered SSH tunnel or an active VPN device). If not, the change is refused with instructions for setting one up.
- **Confirmation with automatic revert:** after switching, you must open the panel through the new path within 5 minutes. Without confirmation the mode reverts (like confirming a screen resolution change).
- **Emergency path:** `sudo rakitra panel mode public` on the server (from the VPS console) always works, because it uses the local socket without crossing the network.

Details are in [ADR 0022](adr/0022-panel-mode.md). In private mode, webhooks from the internet do not arrive, because the whole panel domain does not answer.

**Availability by phase:** in the MVP, private mode uses an SSH tunnel. Access through WireGuard (`rakitra-vpn`) is added in Phase 4.

## Vulnerability reporting

[`SECURITY.md`](../SECURITY.md) explains how to report privately (GitHub Security Advisories and `security@rakitra.app`), the response targets and the disclosure policy. Security fixes are released from `hotfix/*` branches ([dev/gitflow](dev/gitflow.md#hotfix)).
