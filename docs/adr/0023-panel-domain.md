# 0023 · The panel domain as a `domains` row without an app

- **Status**: Accepted
- **Date**: 2026-12-22
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-22 (`app_id` may be empty)
- **Updates**: [ADR 0022](0022-panel-mode.md) (where the panel domain is stored) and [ADR 0019](0019-acme.md) (the panel domain certificate)

## Context

[ADR 0022](0022-panel-mode.md) sets one panel domain with an ACME certificate, and that domain may not equal any app domain. The schema up to migration 0019 ties every `domains` row to an app (`app_id NOT NULL`), and `certificates`, `certificate_attempts` and `acme_orders` refer to `domains.id`.

## Options considered

1. **A `domains` row with an empty `app_id`.** Certificates, the ACME schedule, the domain count limit and host uniqueness use the same code. The risk: code that assumes every domain has an app.
2. **A separate table for the panel domain.** No `NULL` in `domains`, but host uniqueness across two tables must be maintained by hand, and ACME and the certificate tables must know two kinds of reference.
3. **A `panel.domain` setting without a row.** The certificate has no place keyed to the host.

## Decision

Option 1.

- Migration 0020 rebuilds `domains` with a nullable `app_id`. All existing rows, redirects and certificate attempts stay. The rebuild runs with `foreign_keys` off outside a transaction, and `PRAGMA foreign_key_check` runs before commit: if any key is broken, nothing changes.
- `CHECK (app_id IS NOT NULL OR (wildcard = 0 AND redirect_to IS NULL))`: the panel domain is an exact host and does not redirect.
- A unique index `domains_one_panel ON domains ((1)) WHERE app_id IS NULL`: at most one panel domain.
- The panel domain counts toward `MAX_DOMAINS`, and the uniqueness of `(host, wildcard)` forbids an app using the same host, and the reverse.
- Changing the panel domain removes the old row and its certificate, in one transaction with the audit entry `panel.domain`. Setting the same domain changes neither the row nor the certificate, but is still recorded in the audit log.
- The app domain paths (`GET`/`DELETE /v1/domains/{id}`, renewal, app domain list) answer `404` for the panel row. The panel domain is only reached through `/v1/panel/domain` and `rakitra panel domain`.
- The panel domain can only be changed in private mode (`409 panel_is_public`), and the change needs sudo mode. There is no root emergency path for this.
- The panel route and certificate are only sent to the proxy in public mode. The certificate is still issued in private mode, as in ADR 0022.

## Consequences

- The schema rises to 20 and the IPC protocol to 12 (upstream `panel`).
- `Domain.app_id` has type `Option<AppId>`. Code that reads domains per app never sees the panel row, because all its queries filter on `app_id`.
