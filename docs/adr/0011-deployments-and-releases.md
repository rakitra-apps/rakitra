# 0011 · Deployments, releases and instances: data, state machine and recovery

- **Status**: Accepted
- **Date**: 2026-12-12
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-12 (an interrupted deploy is failed and cleaned up, a second deploy is queued, the last 5 releases are kept, asynchronous API with rollback in 3.3)
- **Updates**: [08-data](../08-data.md) (new tables), [02-runtime](../02-runtime.md) (zero downtime and recovery)

## Context

Step 3.3 needs three things that are not yet designed in `docs/`:

1. **A data schema** for deployments, releases and a port per instance.
2. **A deploy state machine**: the order of steps, and what happens if `rakitrad` dies halfway. 02-runtime asks that an interrupted deploy is "resumed or rolled back, never left half done".
3. **Deployment API endpoints**, moved from 2.5 to 3.3.

Constraints:

- Deploy sources (upload, Git) only arrive in 3.5, and builds in 3.4. So in 3.3 there is no way yet to create a new release from outside.
- Zero downtime (new instance on a new port, health check, proxy switches over) is step 5.6. The data and state machine should already support it now, so no second migration is needed.
- Units and paths are written by the helper per instance (`rakitra-<app>--<port>.service`, [ADR 0010](0010-native-runtime-systemd.md)). The working directory of an instance is its own `releases/<id>`, not `current`.
- The database is the only source of truth. Disk and systemd are adjusted to the database, not the other way round.

## Options considered

### A. An interrupted deploy

1. **Resume it.** `rakitrad` remembers the last step and continues it at start.
   - Pros: an almost finished deploy does not have to be repeated.
   - Cons: every step must be resumable from any point. An interrupted build cannot be resumed at all, only repeated. The code is much more complex, with more places for bugs.
2. **Fail it and clean up.** A deploy that has not reached the switch point is marked `failed` with reason `interrupted`. Half done instances and release directories are removed. The previously live release stays live, because it was never replaced.
   - Pros: one recovery path, simple and easy to test. The result is always the same as "deploy failed".
   - Cons: the user has to repeat an interrupted deploy.

### B. A second deploy while the first is still running

1. **Reject it** with `409 deploy_in_progress`.
2. **Queue it** behind the first.
3. **Cancel** the first.

Queueing and cancelling add state and edge cases. The global build queue (3.4) is a different thing: it is about one build at a time for the whole server.

### C. How many old releases to keep

1. **All of them.** The disk slowly fills.
2. **The last 5 releases that were ever live, plus the live one.** Instant rollback to the previous 5 releases, and older releases are removed from disk and database after a successful deploy.
3. **Configurable per app.** Needs a new setting; can be added later on top of option 2.

## Decision

Options **A2, B2 and C2**. Details follow.

### Data (migration `0007`)

| Table | Columns | Rules |
|---|---|---|
| `releases` | `id`, `app_id`, `program_kind`, `program`, `args`, `created_at`, `live_at` | One build that never changes again, in `/srv/rakitra/apps/<app>/releases/<id>`. `program_kind` is `release` or `toolchain`, `program` is a relative path following the `ReleasePath` rules, and `args` is a JSON array of arguments (`CommandArg`, at most 64). `live_at` is set when the release first becomes live. |
| `deployments` | `id`, `app_id`, `release_id`, `kind`, `state`, `failure`, `actor`, `created_at`, `finished_at` | `kind` is `rollback` (since 3.3), `upload` or `git` (since 3.5). `release_id` may be `NULL` while the build runs. `state` and `failure` are explained below. |
| `instances` | `id`, `app_id`, `release_id`, `port`, `role`, `created_at` | `port` is unique across the server (20000 to 29999). `role` is `live` or `next`, with at most one `live` and one `next` per app (partial unique index). |

- Every `CHECK` writes down the rules of the types in `rakitra-core`, like earlier migrations.
- Deletion stays `RESTRICT`: an app that still has releases, deployments or instances cannot be deleted.
- **A queue per app (B2).** A deploy that arrives while another deploy of the same app is running goes into state `queued` and is processed in order of creation. One deployment in progress per app is enforced by a partial unique index on `deployments(app_id) WHERE state IN ('building', 'starting', 'switching')`, so the rule also holds for queries outside the Rust code.
- The queue is bounded: at most 10 `queued` deployments per app. The next one is rejected with `409 deploy_queue_full`, and nothing is stored.

### State machine

```
queued → building → starting → switching → live
   └─────────┴──────────┴───────────→ failed
```

| State | What happens | If `rakitrad` dies here |
|---|---|---|
| `queued` | waiting for its turn in the app queue | stays `queued`, and the queue continues after start, because nothing has changed yet |
| `building` | build into `releases/<id>` (3.4); a rollback jumps straight to `starting` | `failed`; the half done release directory is removed |
| `starting` | a port is allocated, instance `next` is written and started through the helper, then checked to be alive | `failed`; instance `next` is removed (unit, port), the release stays if it is complete |
| `switching` | one transaction: `next` becomes `live`, the old `live` is removed from the table, the deployment becomes `live`; then the `current` symlink is replaced and the old instance is stopped | carried through to the end, because the database has already decided |
| `live` | done | |
| `failed` | done, with `failure`: `interrupted`, `build_failed`, `start_failed`, `helper_failed` | |

- **The switch point is one database transaction.** Before that transaction, an interrupted deploy is always failed (A2). After it, recovery finishes the rest (replacing `current`, stopping and removing the old instance), because those steps are idempotent and the database has already set the outcome. So there is no "half live" case.
- **Recovery at start**, before the API socket is opened:
  1. Deployments in `building` or `starting` become `failed` (`interrupted`), recorded in the audit log as `deployment.fail`. Deployments in `switching` are completed. `queued` deployments stay in the queue.
  2. `next` instances without an active deployment are removed through the helper.
  3. `rakitra-<app>--<port>.service` units on disk without an `instances` row are removed through the helper, and the other way round.
  4. The `current` symlink of every app is matched to the release of the `live` instance.
  5. Directories in `releases/` without a `releases` row are removed.
- **"Checked to be alive" in 3.3** means the unit is `active` according to `systemctl show` within 30 seconds. HTTP/TCP health checks arrive in 5.6.
- **Replacing `current`** is done with a new symlink under a temporary name followed by `rename`, so a reader always sees either the old or the new target.
- In 3.3 the old instance is stopped after the switch, not after the proxy moves and connections drain. The full zero downtime sequence waits for 5.6, on top of the same states.

### Port allocation

- The lowest port in 20000 to 29999 that is not in `instances`, chosen in the same transaction that creates instance `next`. The unique index rejects two concurrent allocations.
- A port used by another process on the server cannot be seen from the database. Such an instance fails to start (`SocketBindAllow` allows no other port), the deploy becomes `failed` (`start_failed`), and the next attempt uses another port because the failed one is released again.

### Release retention (C2)

- After a successful deploy, releases that are not live and not among the 5 most recently live ones (latest `live_at`) are removed: the rows in the same transaction, the directories afterwards. A release that was never live (failed deploy) is removed together with its deploy.

### API (step 3.3)

| Endpoint | Content | Authorization |
|---|---|---|
| `GET /v1/apps/{id}/deployments` | deployments of an app, newest first, paged (`before`, `limit`) | session |
| `GET /v1/deployments/{id}` | one deployment | session |
| `GET /v1/apps/{id}/releases` | releases kept, with the live one marked | session |
| `POST /v1/apps/{id}/deployments` | body `{"kind": "rollback", "release_id": …}`. The answer is `202` with a `queued` deployment, and the deploy runs in the background, after other deploys of the app are done (B2). | session; `409 deploy_queue_full` when 10 are already waiting |

- New error codes: `deploy_queue_full` (409) and `release_not_found` (404, for a release of another app or one already removed).
- Other kinds (`upload`, `git`) are added in 3.5 on the same endpoint ([amendment 3.5a](#amendment-35a), [amendment 3.5c](#amendment-35c)).
- Every change is recorded in the audit log: `deployment.create`, `deployment.live`, `deployment.fail`, `release.prune`.

## Consequences

- **Easier**:
  - One recovery path for every failure before the switch, and one idempotent step after it.
  - Zero downtime (5.6) only changes what happens in `starting` and `switching`, not the schema.
- **Harder**:
  - The user has to repeat an interrupted deploy.
  - The queue adds one waiting state. The limit of 10 per app bounds its size, and a waiting deploy holds no resources.
  - Rolling back further than 5 releases needs a new deploy from the source.
- **Documents updated**: 08-data (migration 0007), 02-runtime (recovery, release retention), 04-security and `docs/api/authorization.md` (rows for the new endpoints), openapi.json, roadmap 3.3, CHANGELOG.
- **Tests**:
  - Recovery is tested for every state with a failpoint at each step, including right before and after the switch transaction.
  - A property test for port allocation: there is never a duplicate port, and it is always the lowest free one.
  - System tests in the VM for real instances follow with 3.4/3.5, when there are releases to run.

## Amendment 3.3a

Clarifications made during implementation, without changing the decision:

- Start arguments are stored in the table `release_args` (one row per argument), not as a JSON array. `rakitra-db` uses no JSON parser, and every argument can then have its own `CHECK`.
- `instances` uses `port` as the key, without an `id` column: a port is already unique across the server and names its unit.
- The `actor` column in `deployments` follows the audit text rules (1 to 256 bytes). The part of the rules that can be written in SQL is checked by `CHECK`, the rest by `Actor::new`.
- In 3.3 the switch transaction takes a deployment straight from `starting` to `live`. State `switching` is reserved for 5.6, when the proxy moves upstream between those two steps.
- The steps after the switch transaction (replacing `current`, stopping the old instance, removing pruned release directories) are done by the deploy engine, and once more by recovery at start, which matches disk and systemd to the database.
- Deleting an app (which has no instances and unfinished deployments left) also deletes its deployments and releases in the same transaction, explicitly rather than by cascade. The release directories are removed by recovery at start.
- A rollback may only target a release that was live. A release that was never live belongs only to the build deployment that made it, and is removed with it if that deployment fails.
- `live_at` holds the last time the release was live, so a release restored by rollback counts as the newest. Retention keeps 5 releases besides those used by instances, and never removes a release referenced by an unfinished deployment.
- A finished build stores its release through `release_built`, in the same transaction that records the release on the deployment, then moves the deployment from `building` to `starting`. Only a rollback names a release when it is queued.
- A deployment in `switching` is not failed by 3.3 recovery: that state is only used in 5.6, which defines its recovery, because the proxy may already point at instance `next`.
- The audit entry `deployment.live` names the release, and `deployment.fail` names the reason, because the deployment row is deleted along with the app.

## Amendment 3.3b

- "Checked to be alive" means `active`, then staying `active` without a restart for 3 seconds, all within 30 seconds. A `Type=simple` service is `active` as soon as its process is created, including an app that crashes on boot. `inactive` or `deactivating` after start counts as failure right away.
- Before a new instance unit is written, a leftover unit of the same app on that port is removed. Such a unit can be left behind when removing an earlier instance failed after the database released its port.
- The parts of recovery that touch the helper and disk run in the deploy engine task, after the API socket is ready and before the queue is processed, so a slow helper does not delay `rakitrad` startup. A failed recovery step is logged, and the other steps still run.
- Recovery only touches apps the database knows. Units and directories of other apps are left alone with a warning, so a new database or one from another installation never deletes a real app. The directory of an app deleted through the API is cleaned up at deletion (step 3.3c).
- Recording a deploy failure is retried up to 5 times with doubling delays. If it still fails, that app's queue waits for recovery at the next start.
- The env file is staged at `<data-dir>/env-staging/<app>.env`, matching the helper's `--env-staging-dir` default. In 3.3 the file is empty; its content arrives in 3.7.
- The `rakitrad` binary budget goes from 5 MiB to 6 MiB (owner decision, 2026-12-12). The deploy engine and crate `rakitra-runtime` bring the x86_64 musl build to 5422 KiB. `opt-level = "s"` would give 3686 KiB, but under `lto = "fat"` the per package override does not apply, so Argon2id would slow down too. The owner chose to keep `opt-level = 3`.

## Amendment 3.3c

- `GET /v1/apps/{id}/deployments` reads pages with `before` (id of the last deployment already read) and `limit` (1 to 100, default 20). A query with other parameters, a repeated parameter, an empty value, or a `limit` that is not a plain decimal number is answered with `400 bad_request`.
- A rollback to a release that was never live is answered `409 conflict`, while a release the app does not keep (including text that is not an id) is answered `404 release_not_found`.
- `GET /v1/apps/{id}/releases` marks the live release with `"live": true`.
- Deleting an app (`DELETE /v1/apps/{id}`) also deletes its instances from the database, so an app that was once live can be deleted. Only unfinished deployments block it.
- The name of a deleted app is recorded in table `app_cleanups` (migration `0008`), in the same transaction as the deletion. The deploy engine, when woken and at start, removes the app's units, data, env file and user through the helper, its directory, and the staged env file. The row is only deleted (recorded as `app.cleanup`) when every step succeeded. A failed step is retried, also after a restart.
- While the name is still in `app_cleanups`, a new app cannot use it (`409 name_taken`), so cleanup never hits a new app with the same name. The instance ports are recorded in `cleanup_ports` and not given to new instances until cleanup is done, because their units may still use them.
- The deploy engine handles the deploy queue first, then cleanups, so a helper stuck on one cleanup does not hold up deploys. A failed cleanup is retried every 60 seconds, or sooner when the engine is woken.
- The enums `DeploymentKind`, `DeploymentState` and `DeploymentFailure` in `rakitra-db` (an internal crate) are no longer `non_exhaustive`, so their mapping to the API is checked by the compiler: a new variant that is not mapped fails the build instead of becoming a `500` at runtime.

## Amendment 3.5a

Artifact upload as a deploy source (step 3.5, owner decision 2026-12-13):

- `POST /v1/apps/{id}/deployments` with `Content-Type: application/gzip` carries a `.tar.gz` archive as the body. A JSON body is still used for rollback. Authorization is the same (`Change`, CSRF token for cookies, no sudo mode), and the body is only read after the caller is allowed to deploy.
- Limits:
  - body at most 512 MiB (a larger `Content-Length` is answered `413` without reading, a chunked body is cut off at that limit);
  - archive content at most 2 GiB and 200,000 entries, the same as the release copy limits;
  - at most 2 uploads received at the same time across `rakitrad`. A third upload is answered `503 unavailable` without reading it;
  - a body silent for 60 seconds, or an upload not finished within 15 minutes, is stopped.
- The request timeout (30 seconds) and the connection timeout are extended to 15 minutes 30 seconds only after authorization and an upload slot are obtained. An extension never shortens a timeout.
- The upload is queued **before** the body is read, with a row in table `receiving_uploads` (migration `0009`). While that row exists, the deploy engine does not take the deployment, and a trigger refuses to move it out of `queued`. The queue limit of 10 per app applies to uploads too. Other deploys queued afterwards may run first while the upload is still being received.
- The archive is extracted with `rakitra-build` (absolute paths, `..`, hard links, duplicate entries, and symlinks that leave the source or are traversed are refused). A gzip may consist of several members and all of them are read. The archive must end with the tar end blocks, so an archive cut off at an entry or gzip member boundary is refused, as is a completely empty gzip (a valid empty tar still contains the end blocks). After the end of the archive only zero bytes are allowed inside the gzip stream; other data, including a second archive or padding outside the gzip, is refused so content is never silently truncated. The result is written to `sources/.<deployment-id>.part`, then moved to `sources/<deployment-id>` with one `rename`. An existing source is never replaced. After that the `receiving_uploads` row is deleted and the deploy engine is woken.
- Receiving runs in its own task, so a client that drops the connection leaves no half done upload. A failed upload first removes its `.part` directory (to free a full disk), then is failed in the database. The upload slot is released first, then that record is retried 5 times; if it still fails, the upload stays in the queue and is failed at the next start. An existing source is never removed by a failed upload:

  | Cause | Answer | `failure` |
  |---|---|---|
  | more than 512 MiB, or content beyond 2 GiB / 200,000 entries | `413 payload_too_large` | `build_failed` |
  | not a safe `.tar.gz` (new code) | `400 archive_invalid` | `build_failed` |
  | too many uploads, silent body, time out, client gone | `503 unavailable` | `interrupted` |
  | helper failed to prepare the app directory | `503 unavailable` | `helper_failed` |
  | other error | `500 internal` | `interrupted` |

- At start, before the API socket is opened, every upload still in `receiving_uploads` is failed (`interrupted`, recorded as `deployment.fail`). Source recovery also removes `.part` directories whose deployment is no longer `queued`.
- The `rakitrad` binary budget goes from 6 MiB to 7 MiB (owner decision, 2026-12-14). The upload receiver brings gzip and tar into the binary: the x86_64 musl build grows from 6014 KiB to 6222 KiB. RAM is unchanged (idle 5720 KiB, peak 6944 KiB of 25 MiB).

## Amendment 3.5b

Fetching a Git repository through the helper (step 3.5, owner decision 2026-12-13). This part covers the types and the helper request. Database, API and deploy engine follow in [3.5c](#amendment-35c), and private repository tokens in 3.5d.

- **Repository URL** (`GitUrl` in `rakitra-core`) is only `https://<hostname>[:<port>]/<path>`. The hostname follows the app domain rules: at least two labels and not an IP address, so `localhost` and `127.0.0.1` are refused. The path has 1 to 32 segments of letters, digits and `._~+@-`, without empty, `.` or `..` segments. The whole URL is at most 512 characters. Userinfo, query, fragment and percent encoding are refused, so a token is never stored in a URL and `%` or `$` never reaches `systemd-run`. The hostname is stored in lower case. A Git server on the local network with a DNS name may still be used: choosing the URL is the right of a caller who may deploy.
- **Branch** (`GitBranch`) is 1 to 255 characters of letters, digits and `._/+-`, following `git check-ref-format`: not starting with `-`, `.` or `/`, without `..` or `//`, no segment starting with `.` or ending in `.lock`, not ending in `/` or `.`, and not `HEAD`.
- **Request** `fetch_git { spec }`, where `spec` holds app, deployment id, URL and branch. A `done` answer means the repository is in `/var/cache/rakitra-build/<app>/fetch` without a `.git` directory. A failure due to the repository (not found, branch missing, authentication refused, network, time, memory or size) is answered `fetch_failed`. IPC protocol version 3 has not been released, so the version does not change. `rakitrad` waits for the answer for 10 minutes plus 150 seconds.
- **The clone** runs as `rk-<app>` in a single `systemd-run --wait --collect` with unit `rakitra-build-<app>`, the same sandbox as builds, `MemoryMax=512M` and `RuntimeMaxSec=600`. The command is fixed: `git clone --depth=1 --single-branch --no-tags --branch=<branch> -- <url> <cache>/fetch`, without submodules. The system Git (`/usr/bin/git`) is used, with no new Rust dependency.
- **Git configuration** comes only from the helper: system and global config are disabled (`GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`), there is no prompt (`GIT_TERMINAL_PROMPT=0`), and `GIT_CONFIG_*` sets `protocol.allow=never` with `protocol.https.allow=always`, `http.followRedirects=false`, `core.hooksPath=/dev/null` and `transfer.fsckObjects=true`. Redirects are off because the server could send git to a host that may not be written in a URL, such as `127.0.0.1`. As a result, a repository that was moved or renamed must be registered with its new URL. Because system and global config are not read, the LFS filter is never active and LFS files stay as pointers. `HOME` and the working directory of the clone are the unit's private `/tmp`, which is always empty, so a `.git` or `.netrc` that an app build may have left in the cache is never read by git.
- **Size** is enforced by the helper: every 2 seconds during the clone, and once more after `.git` is removed, the helper adds up file sizes in `fetch/` without following symlinks. More than 1 GiB, more than 200,000 entries, or directories nested more than 32 levels stop the unit and give `fetch_failed`. Counting stops as soon as a limit is passed. The depth limit protects helper memory: counting opens one directory per level, about 32 KiB per level, so at most about 1 MiB. The app user can swap a directory for a symlink mid count (without `unsafe` the helper cannot use `openat`); at worst the clone is cancelled, because the count is only compared with the limit. A path too long for the kernel or a component that is not a directory (`ENAMETOOLONG`, `ENOTDIR`) is repository content: whenever found, the unit is stopped and the answer is `fetch_failed`, so content underneath cannot escape the count. Other I/O errors are skipped during the clone and counting continues; in the final check such an error is treated as a host problem and answered `io`.
- **The same build slot** is held during the fetch, so a fetch never runs at the same time as a build or the removal of app data. Like a build, the helper makes sure of the app directory, stops a leftover build unit, then removes the old `fetch/` before cloning: a directory with `remove_dir_all`, any other entry (a file or symlink an app build may have left) only the entry itself, without following symlinks. After a successful clone, `fetch/.git` is removed with `remove_dir_all`. A `fetch/` or `fetch/.git` that is missing or not a directory (including a symlink) is answered `fetch_failed`. After the unit finishes there is no app user process that can write to the cache, so this check does not race with the clone.
- **The 10 minute limit** covers stopping the leftover unit, removing the old `fetch/`, the clone and removing `.git`. A clone stopped by systemd because of `RuntimeMaxSec`, or time running out while removing or checking files, is answered `fetch_failed`. A `systemd-run` or `systemctl stop` that does not finish within its own limit is a host problem and answered `timed_out`. File work cannot be interrupted midway, so when time runs out the helper tells it to stop and waits at most 60 more seconds, so an answer still arrives before `rakitrad` stops waiting. Counting stops at the next entry. A removal past those 60 seconds keeps running through directories it already opened, so the `fetch/` content of the next fetch is not touched. Its last step removes `fetch` by path; at worst a new, still empty `fetch/` is removed too, and that clone fails with `fetch_failed`. A count still running when the clone finishes is also told to stop at the next entry. If that late work finds a failure, that failure is the answer.
- **Logs**: failure details in the helper log name the deployment id, URL and branch. A URL never contains credentials. If stopping the unit fails after a size limit was passed, the size reason is still answered and the stop failure is added to the details.

## Amendment 3.5c

A Git source per app and `git` deploys (step 3.5, owner decision 2026-12-13). Private repository tokens follow in 3.5d.

- **Data (migration `0010`)**: table `git_sources` with columns `app_id` (primary key, `RESTRICT` to `apps`), `url`, `branch`, `created_at` and `updated_at`. An app has at most one Git source. URL and branch are validated in Rust as `GitUrl` and `GitBranch` ([amendment 3.5b](#amendment-35b)). The schema guards length and the `https://` prefix. A row that does not parse when read is reported as `Corrupt`. A Git source is deleted with its app in the `app.delete` transaction, because nothing on the server runs for it.
- **API**:

  | Endpoint | Content | Authorization |
  |---|---|---|
  | `GET /v1/apps/{id}/git` | the app's Git source; `404 not_found` if none | read |
  | `PUT /v1/apps/{id}/git` | body `{"url": …, "branch": …}`, creates or replaces the source; answer `200` | change |
  | `DELETE /v1/apps/{id}/git` | removes the source; `204` | change |
  | `POST /v1/apps/{id}/deployments` | body `{"kind": "git"}`; answer `202` with a `queued` deployment | change |

  - A URL or branch that breaks the rules is answered `422 git_source_invalid`.
  - A `git` deploy for an app without a Git source is answered `409 no_git_source`. This check is in the same transaction as queueing.
  - Changes are audited as `git_source.set` and `git_source.delete`, with the app name as target.
- **The source is read when fetching, not when queueing.** A `git` deploy builds the source configured when its turn comes. A source replaced while the deploy waits is used in its new form. A removed source makes the deploy fail with `build_failed`.
- **The fetch stage** in the deploy engine, for a `git` deployment that starts `building`:
  1. `prepare_app`.
  2. `fetch_git` to the helper. As with builds, an `in_use` answer is retried every 15 seconds, up to the build answer limit (30 minutes plus 150 seconds), because that single helper slot may be held by another app's build. `fetch_failed` becomes `build_failed`, because the repository content, branch or network is what failed. Other helper failures become `helper_failed`.
  3. `rakitrad` copies `/var/cache/rakitra-build/<app>/fetch` to `sources/.<deployment-id>.part` with the build output copy rules: every entry owned by the owner of `fetch/` (`rk-<app>`), symlinks only if they stay inside, at most 1 GiB and 200,000 entries.
  4. The copy is moved to `sources/<deployment-id>` with one `rename`. A failed copy is removed and the deploy fails with `build_failed`.

  `fetch/` is not removed after copying. It stays in that app's build cache (at most 1 GiB) until the next fetch replaces it, or until the app is deleted. This disk cost is accepted, like the build directory that also stays in the cache.

  After that the deploy runs like an upload: detection, build, release, and the source is removed whatever the outcome. A `.part` left behind because the process stopped is removed by source recovery, because its deployment is no longer `queued`.

## Amendment 3.5d

HTTPS tokens for private Git repositories (step 3.5, owner decision 2026-12-13, details 2026-12-14). Sealing of the token is in [ADR 0008, amendment 3.5d](0008-secret-encryption.md#amendment-35d).

- **How the token reaches git differs from the 2026-12-13 decision.** That decision named `GIT_CONFIG_*` env. The env the helper currently sets through `--property=Environment=` is a unit property, and any local user can read unit properties through `systemctl show`. So the token never becomes a unit property. The helper writes a separate env file that systemd reads as root through `EnvironmentFile=`. The file content goes into the environment of the git process, while `systemctl show` only shows its path.
- **Data (migration `0011`)**: table `git_tokens` with columns `app_id` (primary key, `RESTRICT` to `git_sources`), `username`, `sealed`, `key_id`, `created_at` and `updated_at`. A Git source has at most one token. The token is deleted in the transaction that deletes the Git source or the app.
- **Types** in `rakitra-core`:
  - `GitToken`: 1 to 1024 visible ASCII characters (`0x21` to `0x7E`), kept as `SecretString`, with a `Debug` that does not show the content.
  - `GitUsername`: 1 to 64 characters of letters, digits and `._@+-`, so no `:`. The username is not secret and stored as is. When empty, `x-access-token` is used. GitHub and GitLab accept any username with a token; Bitbucket (`x-token-auth`) and some Gitea setups need a specific username.
- **API**:

  | Endpoint | Content | Authorization |
  |---|---|---|
  | `PUT /v1/apps/{id}/git/token` | body `{"url": …, "token": …, "username": …}` (`username` optional), creates or replaces the token; `204` | change |
  | `DELETE /v1/apps/{id}/git/token` | removes the token; `204`, or `404 not_found` if none | change |
  | `GET /v1/apps/{id}/git` | the Git source plus `has_token` and `username` (`null` without token); the token value is never returned | read |

  - `url` is the Git source URL the user saw when entering the token. The token is only stored if the stored source still points to the same *origin*; otherwise the answer is `409 git_source_changed`. Without this condition, a source redirected to another server just before the token is saved would receive the token given for the first server, because the delete on origin change rule below only protects a token already stored.
  - A token for an app without a Git source is answered `409 no_git_source`. A token or username that breaks the rules is answered `422 git_token_invalid`, without naming the value. An invalid `url` is answered `422 git_source_invalid`, as in `PUT /v1/apps/{id}/git`. The body is checked before the app is looked up, so an unknown app with a bad body is still answered `422`.
  - Changes are audited as `git_source.token_set` and `git_source.token_delete`, with the app name as target. Audit details never contain the token.
- **The token is removed when the destination changes.** A `PUT /v1/apps/{id}/git` that changes the URL *origin* (hostname or port; port 443 equals no port) removes the token in the same transaction and records `git_source.token_delete`. Without this rule, a token given for one server would be sent to another server written in the new URL. Changing the path or branch on the same host does not remove the token.
- **Helper request.** `FetchSpec` gets an optional `auth` field with username and token. IPC protocol version 3 has not been released, so the version does not change. The token in the request and in helper memory is always `SecretString`, and the request `Debug` does not show it.
  - Two `auth` values are compared with `ctutils` (constant time), like other secrets in Rakitra.
  - IPC frame buffers, both sent and received, are wrapped in `Zeroizing` in `rakitra-ipc` and wiped on drop. A send buffer that needs to grow always moves to a new allocation, then the old one is wiped, so no unwiped copy is left behind.
- **In the helper**, for a fetch with `auth`:
  1. The helper makes sure the directory `/run/rakitra-helper/git` (tmpfs) exists, is owned by root, has mode `0700` and is not a symlink, up to `/run/rakitra-helper`. A directory that does not meet these conditions makes the fetch fail with `io`.
  2. The old `<app>.env` file is removed, then a new one is created with `O_CREAT | O_EXCL | O_NOFOLLOW` and mode `0600`. It holds two lines: `GIT_CONFIG_KEY_5=http.extraHeader` and `GIT_CONFIG_VALUE_5="Authorization: Basic <base64(username:token)>"`. Base64 characters never need escaping for the systemd env file parser.
  3. The clone unit gets `EnvironmentFile=<path>` and `GIT_CONFIG_COUNT=6`. If the file is missing, systemd refuses to start the unit, and if the fifth key is missing, git refuses to run. So a clone never runs with half a configuration.
  4. The file is removed after the unit finishes, whatever the result, including on time out. At start the helper removes every file in that directory that may have been left because the process stopped.

  `http.extraHeader` applies to all URLs, but redirects are already off ([amendment 3.5b](#amendment-35b)), so the header is only sent to the host in the URL. The base64 encoder is written in the helper (about 30 lines). The env file content is assembled in a `Zeroizing` buffer sized exactly from the start. The helper and `rakitra-ipc` use `zeroize`, and `rakitra-ipc` also uses `ctutils`. Both are already in the workspace, so there is no new crate (approved by the owner 2026-12-14).
- **Accepted limits.** During the clone, the token is in the environment of the git process and its children. Other processes with uid `rk-<app>`, including a running instance of the app, can read it through `/proc`. Only root and that uid can read it. The token belongs to that app, so other users and other apps remain shut out. App builds never see it, because builds run in another unit after the env file is removed. Some copies are out of reach of `zeroize` and only readable by root:
  - kernel socket buffers and Tokio internal buffers;
  - for tokens containing `"` or `\`, the `serde_json` scratch buffer used while unescaping JSON in the helper.
- **In `rakitrad`.** During a fetch, the Git source and token are read together. A token that cannot be opened (missing key or altered data) makes the deploy fail with `build_failed` before the helper is called. The deployment log asks for it to be set again, without naming the token content.
- **Keys at start.** Git tokens are checked and rotated like TOTP secrets ([04-security](../04-security.md#loading-the-master-key)). A missing old key only produces a warning with the number of tokens to set again, because only Git deploys of those apps are affected. A key newer than the active key, or an active key that opens none of the tokens while no env var proves it correct, refuses startup. Rotation at start reseals tokens after env vars and TOTP secrets.
- **Step 3.5d is split into three pull requests**: (1) types, sealing, migration and rotation in `rakitra-core`, `rakitra-crypto` and `rakitra-db`; (2) `auth` in the `fetch_git` request and the env file in the helper; (3) API, deploy, and checks and rotation at start in `rakitrad`.
