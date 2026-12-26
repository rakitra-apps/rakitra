# 0008 · Secret encryption: format, master key and rotation

- **Status**: Accepted
- **Date**: 2026-12-11
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-11, including all six direct dependencies and the default numbers (64 KiB, 256 variables per app, `RESTRICT`)
- **Amendment**: approved by the owner, 2026-12-11, after step 1.4a was built (PR #34). See [Amendment 2026-12-11](#amendment-2026-12-11).
- **Second amendment**: approved by the owner, 2026-12-11, after step 1.4c was built (PR #37). See [Amendment 1.4c](#amendment-14c).
- **Third amendment**: approved by the owner, 2026-12-11, in the step 2.1 plan (TOTP secrets sealed by `rakitra-crypto`). See [Amendment 2.1b](#amendment-21b).
- **Fourth amendment**: approved by the owner, 2026-12-14, in the step 3.5d plan (HTTPS token for private Git repositories). See [Amendment 3.5d](#amendment-35d).
- **Fifth amendment**: approved by the owner, 2026-12-13, in the step 3.6 plan (webhook secrets). See [Amendment 3.6a](#amendment-36a).
- **Sixth amendment**: approved by the owner, 2026-12-19, in the step 5.3 plan ([ADR 0018](0018-proxy-tls.md)) (certificate private keys). See [Amendment 5.3d](#amendment-53d).

## Context

App env vars (`DATABASE_URL`, API tokens and the like) are stored in SQLite and must be encrypted at rest ([04-security](../04-security.md#secrets)). The database file can leak without the server being broken into, for example through:
- pre migration backups in the data directory;
- S3 backups (Phase 2);
- an old disk;
- a copy made for debugging.

Step [1.4](../roadmap/fase-1.md#m1--domain-data-dan-crypto) asks for decisions on four things: where the master key lives and how it is loaded, how it is rotated, the shape of the ciphertext, and the cryptography dependencies.

Constraints:
- No homegrown cryptography. Only RustCrypto, `ring` or `rustls` crates and crates approved through an ADR ([coding-standards](../dev/coding-standards.md)).
- `unsafe` is forbidden in our own crates.
- `rakitrad` RAM at most 25 MB, and its binary at most 4 MB (currently 3.5 MB).
- `rakitrad` runs as an ordinary user. Only `rakitra-helper` is root.
- Tier 1 distributions use systemd (Debian, Ubuntu) and OpenRC (Alpine, M8).
- No duplicate crate versions (`deny.toml`).

## Options considered

**Algorithm**
1. **XChaCha20-Poly1305** (`chacha20poly1305`, RustCrypto). A 192 bit nonce may be random without meaningful collision risk. It is fast without AES-NI, which suits small VPSes and ARM. Already noted in 04-security.
2. **AES-256-GCM.** A 96 bit nonce needs a counter or a limit on messages per key. It is also slow and prone to timing leaks without hardware acceleration.

**Where `rakitrad` gets the master key**
1. **A file readable by the `rakitrad` user.** The simplest way. The weakness: an arbitrary file read bug in `rakitrad`, such as path traversal, leaks the key at once.
2. **The helper reads a root owned file and sends the key over IPC.** Uniform for systemd and OpenRC. The weakness: the helper IPC protocol must change, and any process running as the `rakitrad` user could ask for the same key.
3. **systemd credentials** (`LoadCredentialEncrypted=`). The key at rest is encrypted with `systemd-creds`, bound to TPM2 when available, or to the root owned host key. systemd gives its content only to the `rakitrad` service, through `$CREDENTIALS_DIRECTORY` (a private ramfs that is not swapped). No helper code is needed, and the `rakitrad` user cannot read the source on disk. The weakness: it only exists on systemd.

## Decision

XChaCha20-Poly1305. For the master key: option 3 on systemd, behind a neutral interface so OpenRC can use another way in M8.

### Crate `rakitra-crypto`

- A pure library. Its input is key bytes and plaintext. No I/O except `getrandom` for nonces and new keys. No `unsafe`, and the `arithmetic_side_effects` lint is deny.
- All plaintext goes in and out as `secrecy::SecretString`. Keys are kept in `SecretBox` and zeroized when dropped. Temporary buffers holding plaintext are zeroized too. Types that hold keys have no `Debug` that shows content, and no `Clone`.
- Errors never carry keys, plaintext or ciphertext. An error only names the kind of failure, such as `UnknownKey { id }`, `Tampered` or `Malformed`.

### Key hierarchy

- **Master key:** 32 random bytes from the OS, numbered with an `id` (u32, starting at 1).
- **Key per purpose:** derived with HKDF-SHA256 (`ikm` = master key, `info` = `"rakitra env-var v1"`). Later uses, such as encrypted backups or tokens, use another `info` from the same master, never one key for two algorithms.

### Ciphertext shape (version 1)

```
version (1 byte, 0x01) ‖ key id (4 bytes, big endian) ‖ nonce (24 bytes) ‖ ciphertext ‖ tag (16 bytes)
```

- The AAD is `header ‖ "rakitra env-var v1" ‖ 0x00 ‖ app id (36 bytes of text) ‖ 0x00 ‖ variable name`. A ciphertext moved to another app or variable name, or with a changed header, fails to decrypt as `Tampered`.
- Plaintext is UTF-8 without NUL, at most 64 KiB (Linux env vars are at most 128 KiB per string).
- Another version or an implausible size is rejected as `Malformed` before decryption is attempted.

### Table `env_vars` (migration `0004`)

- Columns: `app_id`, `name`, `key_id`, `value` (the ciphertext BLOB above), `created_at`, `updated_at`. The primary key is `(app_id, name)`.
- `CHECK` constrains the BLOB size (at most 1 + 4 + 24 + 65,536 + 16 bytes) and the same name rules as `EnvVarName`.
- `key_id` is also stored as a column, so rotation can count rows still using an old key.
- At most 256 variables per app.
- Deleting an app that still has env vars is refused (`RESTRICT`), consistent with domains.
- Every set and delete is recorded in `audit_log` with the variable name as target, **without the value**.

### Loading keys in `rakitrad`

- `rakitrad --key-dir <DIR>` reads all `master-<id>.key` files in that directory. Each file must:
  - be exactly 32 bytes;
  - be a regular file, not a symlink;
  - be owned by the process user or root;
  - not be readable by other users.

  The default `--key-dir` is `$CREDENTIALS_DIRECTORY` when systemd sets it.
- The installer (M6) creates `master-1` with `systemd-creds encrypt` and writes `LoadCredentialEncrypted=master-1.key:/etc/rakitra/keys/master-1.cred` in the `rakitrad` unit. So the key at rest is encrypted to TPM2 when present, and to the root owned host key otherwise. How to load keys on OpenRC is decided in M8. Candidates: the helper or `rakitra-run` passes the content through a file descriptor at start.
- `rakitrad` **refuses to start** in two situations: there is no key at all, or `env_vars` uses a key id that is not loaded. The message names the missing id. A secret that cannot be opened is better discovered at start than at deploy time.
- `rakitrad` never writes a key to disk, logs or the API.

### Rotation

- A new key gets the largest id + 1 and becomes the **active** key: all new encryption uses it. Old keys are still used to open old rows.
- After the new key is loaded, `rakitrad` re encrypts the rows still using an old key. This runs in batches in transactions, each with an `env.rekey` audit entry (count and key id, without names or values).
- An old key may be discarded once no row uses it. The API shows the number of rows per key id.
- Creating and installing a new key needs root, so it is done through the installer or a root CLI (M4/M6), not through the API.

### What is and is not protected

- **Protected:**
  - the database file and all its copies (backups, pre migration copies) leaking without the key;
  - ciphertext swapped between apps or names;
  - a changed header;
  - a key read through a file read bug in `rakitrad`, because on systemd the `rakitrad` user cannot read the key source.
- **Not protected:**
  - code execution inside `rakitrad`. `rakitrad` holds the key in memory, because it needs it to write app env files and show secrets after reauthentication;
  - root on the server;
  - `rakitrad` memory that goes to swap. Mitigation: `MemorySwapMax=0` in the unit, written by the installer (M6). `mlock` needs `unsafe` and is not used.
- **Losing the key means losing the secrets.** A database backup without the key cannot restore env vars. The installer and documentation ask the owner to keep a copy of the key in a separate place.

### New dependencies (needs owner approval)

All are licensed MIT or Apache-2.0, without duplicate versions with the current content of `Cargo.lock` (checked in a trial project).

**Direct**

| Crate | Version | From | For |
|---|---|---|---|
| `chacha20poly1305` | 0.11 | RustCrypto | AEAD; `chacha20` 0.10.2 is already present |
| `hkdf` | 0.13 | RustCrypto | key derivation |
| `sha2` | 0.11 | RustCrypto | key derivation |
| `zeroize` | 1.9 | RustCrypto | wiping keys and plaintext from memory |
| `secrecy` | 0.10 | iqlusion | `SecretString` and `SecretBox` |
| `getrandom` | 0.4 | rust-random | keys and nonces; already present through `uuid` |

**New transitive** (all RustCrypto): `aead`, `poly1305`, `universal-hash`, `cipher`, `inout`, `crypto-common`, `hybrid-array`, `typenum`, `digest`, `hmac`, `block-buffer`, `cmov`, `ctutils`.

## Consequences

- Step 1.4 is split into two pull requests. Both are 🔒 and require independent review.
  - **1.4a:** crate `rakitra-crypto` with the keyring, env var encryption and decryption, format v1, and a fuzz target for decrypting random data.
  - **1.4b:** migration `0004` (`env_vars`), a repository to set, read, list and delete with audit, key loading in `rakitrad` (`--key-dir`) and re encryption (`env.rekey`).
- Required tests:
  - fixed test vectors for format v1;
  - tampering with each byte of header, nonce, ciphertext and tag;
  - swapped AAD;
  - unknown key id;
  - plaintext at the 64 KiB limit;
  - a round trip property test;
  - a fuzz target for random ciphertext.
- Updated documents:
  - [04-security](../04-security.md#secrets): key source and limits of protection;
  - [08-data](../08-data.md): table `env_vars`;
  - [01-architecture](../01-architecture.md): the new crate;
  - [coding-standards](../dev/coding-standards.md): the list of approved cryptography crates;
  - CHANGELOG, after 1.4b.
- The `rakitrad` binary is expected to grow by about 50 to 100 KiB. This is measured in 1.4a.
- Changing the algorithm or ciphertext shape later means a new format version (`0x02`) and re encryption through the same rotation mechanism.

## Amendment 2026-12-11

Building and reviewing step 1.4a (PR #34) showed that the error for a changed header is more detailed than the text above. The owner approved these changes. This section overrides the text above where they differ.

1. **A changed header never opens, but the error depends on what changed:**
   - version not `0x01`, or key id 0: `Malformed`;
   - a key id that is not loaded: `UnknownKey { id }`;
   - another loaded key id: `Tampered`, because the header is part of the AAD.
2. **Size is checked before the key is looked up.** Bytes that cannot be a sealed value (shorter than 45 bytes or longer than 65,581 bytes) are `Malformed`, whatever key the header names. So `UnknownKey` only appears for a value of plausible size, and the caller can read it as "this key must be loaded", not "the data is broken".
3. **Step 1.4b is split in two.** 1.4b holds migration `0004` and the repository in `rakitra-db`; 1.4c holds key loading in `rakitrad` (`--key-dir`), refusing to start and rotation at start. A rotation batch is also limited to about 1 MiB of values, not just 100 rows, to stay within the `rakitrad` RAM budget.
4. **Wiping keys from memory is *best effort*.** Derived keys are written directly into the caller's buffer and the cipher is kept on the heap, so moving it leaves no copy of the key. Copies the compiler makes on the stack still cannot be erased in safe Rust.

## Amendment 1.4c

The independent review of step 1.4c (PR #37) produced rules more detailed than [Loading keys in `rakitrad`](#loading-keys-in-rakitrad) and [Rotation](#rotation). The owner approved these rules on 2026-12-11. This section overrides the text above where they differ. Operator details are in [04-security](../04-security.md#loading-the-master-key).

1. **Path to the key.** `--key-dir` and `$CREDENTIALS_DIRECTORY` must be absolute paths without `..`. Every directory above them must be owned by root or `rakitrad` and not writable by others, unless it has the sticky bit, as for the socket directory. A key file is opened with `O_NOFOLLOW | O_NONBLOCK`, then checked again through `fstat`. So a link or FIFO swapped in after the check is never read.
2. **Key file mode.** Only 0400 or 0600. The exception is a root:root file with mode 0440 in the systemd credential directory (directly under `/run/credentials/`). On tmpfs, systemd gives `rakitrad` read access through an ACL, and the group bits show the ACL *mask*.
3. **A third reason to refuse to start: the wrong active key.** For each key in use, up to 3 env vars are opened at start. If the active key opens none of them, `rakitrad` refuses to start, because new values would be sealed with that key. If an old key opens none, `rakitrad` only warns. After rotation an old key may only seal broken values, and those can only be set again while `rakitrad` runs.
4. **Rotation is never held up by one row.** A row that cannot be opened or decoded is skipped, keeps its old key, and is counted and logged. Batches run with a cursor `(app_id, name)`. Rotation only runs when there are env vars on an old key. A rotation cut off by shutdown is logged with a warning.

## Amendment 2.1b

TOTP secrets (step 2.1) must be readable again to verify codes, so they are stored sealed like env vars. The owner chose this on 2026-12-11. This section adds a second purpose for the master key, without changing the env var format or rules.

1. **A separate key.** The key for TOTP secrets is derived from each master key with HKDF-SHA256, without salt, with `info` `rakitra totp v1`. The env var key (`info` `rakitra env-var v1`) is never used for TOTP, and the other way round.
2. **The same format, fixed size.** Format version 1 is used as is: `0x01 ‖ key id ‖ 24 byte nonce ‖ ciphertext ‖ 16 byte tag`. A TOTP secret is always 20 bytes, so the sealed value is exactly 65 bytes. Other sizes are rejected as `Malformed` before the key is looked up.
3. **Bound to the user.** The associated data is `header ‖ "rakitra totp v1" ‖ 0x00 ‖ user id`. A secret moved to another user, or read as an env var, does not open (`Tampered`).
4. **Included in rotation.** The key id column is stored next to the sealed value, as in `env_vars`. The check of keys in use at start and rotation at start cover TOTP secrets too (implemented in 2.1c, with the `credentials` table).

## Amendment 3.5d

A private Git repository needs an HTTPS token that must be readable again every time the repository is fetched, so the token is stored sealed like a TOTP secret. The owner chose this on 2026-12-13 and approved the details on 2026-12-14. This section adds a third purpose for the master key, without changing the format or the rules for env vars and TOTP. How the token is used is in [ADR 0011, amendment 3.5d](0011-deployments-and-releases.md#amendment-35d).

1. **A separate key.** The key for repository tokens is derived from each master key with HKDF-SHA256, without salt, with `info` `rakitra git-token v1`. The env var and TOTP keys are never used for repository tokens, and the other way round.
2. **The same format.** Format version 1 is used as is. Plaintext is 1 to 1024 visible ASCII characters (`0x21` to `0x7E`), so the sealed value is 46 to 1069 bytes. Other sizes are rejected as `Malformed` before the key is looked up.
3. **Bound to the app.** The associated data is `header ‖ "rakitra git-token v1" ‖ 0x00 ‖ app id`. A token moved to another app, or read as an env var or TOTP secret, does not open (`Tampered`).
4. **Included in rotation.** The key id column is stored next to the sealed value. The check of keys in use at start (up to 3 values per key, [amendment 1.4c](#amendment-14c)) and rotation at start cover repository tokens too, with batches and a cursor as for env vars. The rotation audit entry is `git_source.token.rekey`.
5. **Never shown again.** The API only answers whether a token exists. The plaintext is only opened in `rakitrad` during a fetch, sent to the helper as `SecretString`, and never appears in logs, audit or error messages.

## Amendment 3.6a

GitHub and GitLab webhooks ([ADR 0014](0014-webhooks.md)) verify every delivery with a shared secret that must be readable again, so the secret is stored sealed like a TOTP secret. The owner chose this on 2026-12-13. This section adds a fourth purpose for the master key, without changing the format or the rules of the other purposes.

1. **A separate key.** The key for webhook secrets is derived from each master key with HKDF-SHA256, without salt, with `info` `rakitra webhook v1`. The env var, TOTP and repository token keys are never used for webhook secrets, and the other way round.
2. **The same format, fixed size.** Format version 1 is used as is. A webhook secret is always 32 bytes, so the sealed value is exactly 77 bytes. Other sizes are rejected as `Malformed` before the key is looked up.
3. **Bound to the app.** The associated data is `header ‖ "rakitra webhook v1" ‖ 0x00 ‖ app id`. A secret moved to another app, or read for another purpose, does not open (`Tampered`).
4. **Included in rotation.** The key id column is stored next to the sealed value. The check of keys in use at start and rotation at start cover webhook secrets too, with batches and a cursor as for repository tokens. The rotation audit entry is `git_source.webhook.rekey`.
5. **Shown once.** The plaintext is only shown in the answer that creates it. After that the API only answers whether a webhook exists, and the secret is only opened in `rakitrad` to verify deliveries.

## Amendment 5.3d

`rakitrad` keeps the private key of every certificate so it can send it again to a proxy that lost its file ([ADR 0018](0018-proxy-tls.md)), so the private key is stored sealed. This section adds a fifth purpose for the master key, without changing the format or the rules of the other purposes.

1. **A separate key.** The key for certificate private keys is derived from each master key with HKDF-SHA256, without salt, with `info` `rakitra certificate-key v1`. Keys for other purposes are never used for certificate private keys, and the other way round.
2. **The same format.** Format version 1 is used as is. Plaintext is PEM of 1 to 16,384 bytes, so the sealed value is 46 to 16,429 bytes. Other sizes are rejected as `Malformed` before the key is looked up.
3. **Bound to the domain.** The associated data is `header ‖ "rakitra certificate-key v1" ‖ 0x00 ‖ domain id`. A private key moved to another domain, or read for another purpose, does not open (`Tampered`).
4. **Included in rotation.** The key id column is stored next to the sealed value. The check of keys in use at start and rotation at start cover certificate private keys too, with batches and a cursor as for repository tokens. The rotation audit entry is `certificate.rekey`.
5. **Never shown.** The API has no way to read it. The plaintext is only opened in `rakitrad` when the proxy asks for that certificate, then sent over `proxy.sock`. On the proxy's disk the private key is stored unencrypted with mode `0600`; the reason is in ADR 0018.

## Amendment 9.1: DNS provider credentials

DNS-01 provider credentials ([ADR 0042](0042-dns-01.md)) use key purpose number 5, context `rakitra dns-provider v1`, under the same rules as certificate private keys:

1. **Sealed per provider.** Plaintext of 1 to 4,096 bytes (a token or TSIG secret), stored in `dns_providers.sealed` (46 to 4,141 bytes). Configuration that is not secret (zone, endpoint, key name) is in the `config` column as JSON.
2. **Bound to the provider.** The associated data is `header ‖ "rakitra dns-provider v1" ‖ 0x00 ‖ provider id`. A row moved to another provider does not open (`Tampered`).
3. **Included in rotation.** `dns_provider_key_counts`, `dns_provider_keys_that_fail` and `rekey_dns_providers` work like the other variants; the audit entry is `dns_provider.rekey`. A missing old key is only a warning at start: that provider is skipped until it is added again.
4. **Never shown.** The API does not return the credential; only `rakitrad` opens it while a DNS-01 order runs.

## Amendment 6.1: hosts without `systemd-creds`

`systemd-creds` and `LoadCredentialEncrypted=` only exist since systemd 250, while Ubuntu 22.04 (tier 1) uses systemd 249. The design above cannot be installed there. So the rule is:

1. **systemd 250 or later with `systemd-creds`**: as above. The key in `/etc/rakitra/keys/master-1.cred` is sealed to TPM2 or the host key. An unsealed copy is written to `/root/rakitra-master-1.key` (mode `0600`) only for backup, and the installer tells the owner to move it off the server.
2. **Older systemd**: the key is stored unsealed in `/etc/rakitra/keys/master-1.key`, owned by root with mode `0600` in a root owned `0700` directory, and the unit uses `LoadCredential=master-1.key:/etc/rakitra/keys/master-1.key`. `rakitrad` still receives it as a credential and never owns the file, but a leaked disk opens every secret. The installer says so plainly and asks for the key to be backed up, because it is the only copy.
3. The installer never creates a new key when `master-1.cred` or `master-1.key` already exists, because a new key makes all stored secrets unreadable.
