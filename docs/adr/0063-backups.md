# 0063 · Backups and restore

- **Status**: Accepted
- **Date**: 2026-12-29
- **Proposed by**: Claude Code
- **Approved by**: the owner approved the recommended options of M2 in advance (2026-12-29); this record was not reviewed on its own
- **Updates**: [08-data](../08-data.md#backup), [04-security](../04-security.md)

## Context

Databases and Rakitra's own database need scheduled backups to S3 compatible storage, encrypted before upload, with retention and restore.

## Options considered

- **AWS SDK or `rust-s3`**: large dependency trees for three calls.
- **Signature V4 by hand** over the `hyper` and `rustls` already linked: about a hundred lines, tested against the published AWS vectors.
- **age** for encryption: a new dependency; the project already has XChaCha20-Poly1305 and HKDF.

## Decision

- One backup target per installation: an HTTPS endpoint, region, bucket, prefix and access key. The secret key is sealed. Only an owner sets it.
- Requests are signed with SigV4 by Rakitra's own code, path style. Plain HTTP and redirects are refused.
- A backup file is encrypted in 64 KiB chunks with a key derived from the master key (`rakitra backup v1`) and a random salt per file. The nonce holds the chunk number and a last-chunk flag, so truncation, reordering and splicing fail to open.
- The engine's own tool makes the dump, as a file in the database's own directory: `pg_dump -Fc`, `mariadb-dump`, `valkey-cli --rdb`, `mongodump --archive --gzip`.
- A schedule has an interval in hours and how many backups to keep. Older ones are deleted from storage after a newer one is stored.
- Rakitra's own database is backed up with `VACUUM INTO` on the same target. Restoring it is a manual step with `rakitrad` stopped; `rakitrad open-backup` decrypts the downloaded file with a copy of the key.
- Restore goes into a database of the same engine and replaces its content. It needs `admin` and sudo mode; a backup of another database also needs an owner.
  - PostgreSQL restores into a new database that takes the old one's name only when the whole dump is in it.
  - MariaDB and MongoDB are emptied first. When a restore fails, run it again.
  - Valkey gets the dump as its data file and restarts.
- The audit log can be exported as JSON lines.

## Consequences

- A backup cannot be opened without the master key. Keep a copy of the key apart from the storage.
- A single upload limits one backup to 5 GiB.
- A rotation of the master key does not rewrite stored backups. A removed key makes the backups it sealed unreadable.
