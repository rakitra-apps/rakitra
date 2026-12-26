# 0009 · `rakitrad` API authentication and authorization

- **Status**: Accepted
- **Date**: 2026-12-11
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-11 (socket access for the `rakitra` group, root emergency path limited to emergency operations)
- **Updates**: [ADR 0004](0004-local-api.md), the socket access section

## Context

[ADR 0004](0004-local-api.md) limits the local API socket to the `rakitrad` uid and root, because Phase 0 had no authentication yet. Access for other users was promised "in Phase 1, together with authentication, through a new ADR". Steps 2.1 and 2.2 add login (password, TOTP, recovery codes) and server side sessions. Step 2.4 asks for three things:
- authorization in the service layer, not only in HTTP handlers;
- the local socket requires login too;
- a root emergency path, which must be able to reset a user's TOTP and recovery codes, because `rakitrad` still starts even when a TOTP secret cannot be opened (2.1c).

There are three ways to reach the API, and all three follow the same rules:
- the browser through `rakitra-proxy` (M5);
- the CLI on the server through the socket;
- the CLI on a laptop through `ssh <host> rakitra bridge`, which on the server connects to the same socket as its SSH user (M4).

## Options considered

**Who may connect to the socket**
1. **The `rakitra` group.** Socket directory `2750 rakitrad:rakitra`, socket `0660`. Every request still needs a session.
   - Pros: `rakitra bridge` and the local CLI work without `sudo`. Admins are chosen by group membership.
   - Cons: group members can try to log in through the socket, so rate limiting (2.3) applies here too.
2. **Root and the `rakitrad` uid only.** A non root CLI only works over HTTPS, and `rakitra bridge` needs `sudo`.

**What root may do without logging in**
1. **Emergency operations only**: create the first owner, list users, reset a password, reset TOTP and recovery codes, revoke sessions, panel mode.
2. **Full access equal to an owner.** More convenient, but root scripts and typos get a larger surface, and the audit log cannot tell emergency actions from ordinary work.

**How the CLI carries a session**
1. **Bearer token** (`Authorization: Bearer rks1_…`), stored by the CLI in a `0600` file. A browser never sends it automatically, so CSRF protection is not needed.
2. **Cookie** like a browser. Needs CSRF for the CLI too, without any benefit.

## Decision

**Socket access**: option 1 (owner decision).
- The installer creates the system group `rakitra`, and the directory `/run/rakitra/rakitrad/` with mode `2750`, owned by `rakitrad:rakitra` (tmpfiles.d). The setgid bit makes `api.sock` and `api.lock` inherit the `rakitra` group without `rakitrad` needing to be a member of it.
- `rakitrad` creates `api.sock` with mode `0660` and `api.lock` with mode `0600`. It refuses to start if the directory is any of these:
  - not owned by it;
  - a symlink;
  - open to other users (any "other" bit);
  - group writable;
  - group accessible without setgid.

  The rules for parent directories stay as in ADR 0004.
- The uid check before a connection gets a slot (ADR 0004) is replaced: file permissions decide who can connect. `SO_PEERCRED` is still read before a single byte is read, for the origin (`source`) and the root emergency path.
- An admin adds a user to the group with `usermod -aG rakitra <user>`. The group only grants the right to connect, not any right in the API.

**Authentication**: every request needs a valid session, except:
- `GET /v1/health` and `GET /v1/version`;
- login (`POST /v1/session`), which is guarded by the 2.3 rate limit;
- the root emergency path below.

A session is carried in one of these ways, on every transport:
- **Bearer token** (option 1) for the CLI. A request with a bearer token needs no CSRF token.
- **Cookie** `__Host-rakitra-session` (`Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`) for the browser. A request that changes state (anything but `GET`, `HEAD`, `OPTIONS`) with a cookie must send an `X-CSRF-Token` header that matches the session.

A request that carries both, or more than one session cookie, is rejected with `400`. That way there is no precedence rule that could be abused.

**Origin (`source`)**: for socket connections, `socket:uid=<uid>`. For connections from the proxy, the client IP address sent by the proxy (M5). This value goes into the audit log and is the rate limit key.

**Root emergency path**: option 1 (owner decision).
- A peer with uid `0` that carries no session acts as `root`. Only these operations are open to it:
  - create the first owner, only while there is no user at all;
  - list users;
  - reset a user's password;
  - reset a user's TOTP and recovery codes (both are removed, and the user enrols again after logging in);
  - revoke all sessions of a user;
  - change the panel mode (M5).
- Resetting a password or TOTP also revokes all sessions of that user in the same transaction.
- Every emergency operation is recorded in the audit log with actor `root` and source `socket:uid=0`.
- Root that carries a session acts as the user of that session, with the ordinary rules.
- This path is never open through the proxy, because a uid only exists on the socket.

**Authorization in the service layer**:
- Every service operation receives a `Principal` (`User(Session)` or `Root`) and checks it itself, before touching the database. HTTP handlers only translate requests into service calls. The check cannot be skipped even if a new handler forgets it.
- The MVP only has the `owner` role, which may do everything. Full RBAC arrives in Phase 2 through the same check point.
- Sensitive actions need sudo mode, meaning a login or re authentication in the last 10 minutes: changing the panel mode, reading a secret, deleting a project, managing users, managing the server. Without sudo mode the answer is `403 reauth_required`, and the client asks for the password (and TOTP) and then calls `POST /v1/session/reauth`.
- Every action that changes state is recorded in the audit log by the repository, in the same transaction as the change (in place since M1).

## Consequences

- `rakitra bridge` and the local CLI can be used by `rakitra` group members without `sudo`. Without logging in they can only use `health`, `version` and login itself.
- The tmpfiles unit from the installer (M6) becomes `d /run/rakitra/rakitrad 2750 rakitrad rakitra`, and the installer creates the `rakitra` group.
- Root loses the full access without login that it had in Phase 0. Other operations as root need `rakitra login` like any other user.
- The socket directory checks in `rakitrad` and their tests are changed in 2.4.
- Updated documents: [01-architecture](../01-architecture.md) (socket rules), [04-security](../04-security.md) (authentication and authorization), [06-interfaces](../06-interfaces.md) (CLI), and the status of ADR 0004.
- The authorization matrix ([testing](../dev/testing.md#authorization-matrix)) comes into use in 2.5, with extra rows for root without a session, bearer tokens, and a cookie without a CSRF token.
