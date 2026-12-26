# 0014 · GitHub and GitLab webhooks

- **Status**: Accepted
- **Date**: 2026-12-15
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-13 (step 3.6: a 256 bit secret created by Rakitra and shown once, stored sealed; `X-Hub-Signature-256` for GitHub and `X-Gitlab-Token` for GitLab, compared in constant time; delivery ids kept 7 days; endpoint `POST /v1/hooks/{app}/{github|gitlab}` without session). Other details chosen by the maintainers with the safest default.
- **Updates**: [ADR 0008](0008-secret-encryption.md#amendment-36a) (fourth purpose of the master key), [ADR 0009](0009-api-authentication.md) (one group of routes without session), [08-data](../08-data.md#git-webhooks-migration-0012)

## Context

A `git` deploy ([amendment 3.5c](0011-deployments-and-releases.md#amendment-35c)) can so far only be triggered by a logged in user. Step 3.6 adds a trigger from the Git host: every push to the watched branch queues a deploy.

Constraints:

- A webhook request comes from the internet (after the M5 proxy) without a session. The only proof of origin is a shared secret. The comparison must be constant time, and the answers for an app that does not exist, an app without webhook, and a wrong signature must be indistinguishable.
- GitHub and GitLab resend the same delivery (automatically or from a "redeliver" button). A resend may not queue a second deploy.
- The deploy queue is limited to 10 per app. A burst of pushes may not fill it.
- The secret must be readable again to verify, so it cannot be hashed like an API token.
- No new dependency: `hmac`, `sha2` and `ctutils` are already used by `rakitra-auth`.

## Options considered

### A. Where the secret comes from

1. **Created by Rakitra** (256 bit from a CSPRNG), shown once at creation, then stored sealed. Secret strength does not depend on the user.
2. **Provided by the user.** Weak secrets or secrets reused in many places.

### B. Verification

1. **Follow each host's scheme**: GitHub signs the body with HMAC-SHA256 in `X-Hub-Signature-256: sha256=<hex>`; GitLab only sends the secret in `X-Gitlab-Token`. Both are compared in constant time. Cons: the GitLab token does not bind the body, so anyone who knows the secret can send any body. This is a GitLab limit, not our choice. The effect is limited because the body is only used to choose the branch, and a deploy always takes the stored branch, not the commit from the body.
2. **GitHub only.** GitLab users are not served.

### C. Idempotency

1. **A table of delivery ids** per app and host, with a primary key that refuses duplicates, kept for 7 days. A resend is recognized even after the first deploy finished.
2. **Queue merging only.** A resend after the deploy finished runs the deploy again.

### D. Push bursts

1. **Merge into a queued Git deploy**, as long as that deploy is the last one in the app's queue. A deploy takes the branch head when it fetches, so one queued deploy already covers all pushes made before it starts. A Git deploy followed by a rollback or upload in the queue does not accept pushes, because the push would be undone by the deploy after it.
2. **One deploy per push.** The queue fills fast and the deploys in the middle are wasted.

## Decision

A1, B1, C1, D1.

### Secret

- The secret is 32 random bytes. Its text form is `rkh1_` followed by 64 lower case hex characters (69 characters), and this text is what gets pasted into the host: the HMAC key for GitHub, the token for GitLab.
- Stored sealed with key `rakitra webhook v1`, bound to the app ([ADR 0008, amendment 3.6a](0008-secret-encryption.md#amendment-36a)). A Git source has at most one webhook. The same secret is used for both hosts.
- `POST /v1/apps/{id}/git/webhook` creates or replaces the secret and shows it once (`201`). `DELETE` removes it (`204`). Permissions are the same as for the Git token. The Git source detail only says whether a webhook exists.
- Changing the Git source URL removes the webhook in the same transaction (audit `git_source.webhook_delete`), also for another repository on the same server: the old repository, and whoever manages it, still holds the secret and may no longer trigger deploys of the new repository. This is stricter than for the Git token, which is only removed when the origin changes. Changing only the branch does not affect it. A Git deploy already queued still runs, because a deploy always takes the source stored at that moment, which is the repository the owner chose. Removing the Git source or the app also removes the webhook and its delivery ids.

### Receiving endpoint

`POST /v1/hooks/{app}/github` and `POST /v1/hooks/{app}/gitlab`, without session and without CSRF. The order:

1. The body is read up to 1 MiB, more than that is `413`. The body is read completely before anything is checked, so the response time does not depend on whether the app exists.
2. The app's secret and branch are read. A missing app, an app without webhook, a missing or malformed signature header, and a wrong signature are all answered with the same `401`.
3. Only after the signature matches are the event header and JSON body read:
   - GitHub: `X-GitHub-Event` `push` is processed, `ping` answered `204`, other events `204`.
   - GitLab: `X-Gitlab-Event` `Push Hook` is processed, other events `204`.
   - `ref` must be `refs/heads/<stored branch>`. Other branches, tags and branch deletions (`deleted: true` on GitHub, a zero `after` on GitLab) are answered `204` without recording anything.
4. Delivery id: `X-GitHub-Delivery` for GitHub; `Idempotency-Key`, or `X-Gitlab-Event-UUID` when the first is absent, for GitLab. Its form is 1 to 64 ASCII alphanumeric characters and `-`. Without a valid id the answer is `400`.
5. The push is recorded in one transaction:
   - an id already recorded: nothing changes and there is no audit entry, answer `202`;
   - the last deploy in the app queue is a Git deploy: the id is recorded and the push merged into that deploy (audit `deployment.coalesce`), answer `202`;
   - otherwise: a new Git deploy is queued (audit `deployment.create`), answer `202`;
   - queue full: nothing is recorded, including the id, answer `503`, so a resend from the host can succeed.

The audit actor is `webhook` with the host name. Error messages never repeat headers, body or secret.

Implementation details (step 3.6c):

- `{app}` is the app id, as in other API paths: `POST /v1/hooks/<app id>/github`.
- A missing app is checked against a dummy secret of zeros, so its signature check is the same as for an app with a webhook. The time to read the database and open the secret (a few microseconds) can still differ. At worst that leaks whether an app id has a webhook. That id cannot be guessed (UUIDv7 with 74 random bits), but it is visible to anyone who can open the repository webhook settings, and that person already knows the webhook exists.
- A secret that cannot be opened (its key is missing) is also answered `401`. The warning is written only once until `rakitrad` restarts, because anyone who knows the app id can trigger it. The check at start counts all such secrets. Those webhooks need to be created again.
- At most 4 bodies are read at the same time; further deliveries are answered `503` at once without reading them, and the warning is written once until restart. Anyone can send without a session, so this limit holds the memory they can use at 4 MiB, within the `rakitrad` RAM budget. A slot is only held while the body is read, for at most 10 seconds (the request timeout). A slow sender filling the 4 slots can delay real deliveries. At present only local users may use the API socket, and they can already fill all 64 connections. Deliveries from outside only arrive through the proxy in M5, which brings rate limiting.
- Only JSON bodies are accepted. On GitHub the webhook *Content type* must be `application/json`, not the default `application/x-www-form-urlencoded`. Another content type is answered `415`. This is checked after the signature matches but before the event, so a misconfigured webhook fails at the first `ping`.
- A missing event header, or one sent twice, is answered `400`. A signature header sent twice counts as a wrong signature (`401`).
- `202` and `204` have no body.
- The payload belongs to a third party, so unknown fields are ignored. `ref`, `deleted` and `after` must have the types the host documents and appear at most once; otherwise the answer is `400`.
- A push is recorded if the webhook still exists when the transaction runs, without comparing its secret with the one used to check the signature. A delivery whose signature matched just before the secret was replaced can still queue one deploy of the stored source. The window is only one request long, and a deploy always takes the repository the owner chose.
- There is no rate limit on this endpoint yet. Every delivery without a valid signature stops at step 2 without writing anything. Rate limiting follows with the proxy in M5.

### Retention

Delivery ids older than 7 days are removed periodically by `rakitrad`, in batches of 5000 rows.

## Consequences

- One group of routes does not pass through the session authentication of [ADR 0009](0009-api-authentication.md). These routes can only queue a Git deploy for an app whose secret matches, and they are listed in [authorization](../api/authorization.md).
- Anyone who knows a GitLab secret can trigger a deploy. A deploy only takes the stored repository and branch, so the effect is limited to deploying again. A leaked secret is replaced with another `POST`.
- Webhooks can only be reached from the internet after the M5 proxy. Until then the endpoint only exists on the local socket.
- Master key rotation and the key check at start include webhook secrets (audit entry `git_source.webhook.rekey`).
- New tables: `git_webhooks` and `webhook_deliveries` (migration `0012`).
