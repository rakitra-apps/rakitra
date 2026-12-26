# 0044 · Turning ACME on from the CLI: the agreement is kept in the database

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-27
- **Updates**: [ADR 0019](0019-acme.md) (how ACME is turned on), [ADR 0025](0025-setup-wizard.md) (`rakitra setup` asks for the agreement)

## Context

[ADR 0019](0019-acme.md) turns ACME on only with `--acme-terms-agreed`, and expects `rakitra setup` to ask for the agreement and write the flag into the service. That was never built. Since 0.2.0 an installed server has ACME off, every domain shows `disabled`, and the only way to get HTTPS is to edit the service by hand, differently on systemd and OpenRC.

The rule of ADR 0019 stays: nobody agrees to a CA's terms on the operator's behalf.

## Options considered

1. **The installer writes the flag.** It runs as `curl | sh` without a terminal, so it would have to agree for the operator.
2. **`rakitra setup` edits the unit and restarts `rakitrad`.** Needs a new helper operation that writes service definitions, for two init systems, and an upgrade may overwrite the edit.
3. **The agreement is stored in the database and `rakitrad` reads it.** No new privilege, the same on both init systems, takes effect without a restart and survives upgrades.

## Decision

Option 3.

- The `settings` table holds `acme.consent`: the CA (`production` or `staging` of Let's Encrypt) and the optional contact address. No migration.
- `GET /v1/host/acme` reads the state, `PUT /v1/host/acme` records an agreement (`terms_agreed` must be `true`). Both are for the owner, or root on the local socket ([authorization](../api/authorization.md)). The agreement is written to the audit log as `acme.agree` with the CA, without the address.
- Through the API the CA is only Let's Encrypt, so no request can point `rakitrad` at another directory. Another CA needs the flags.
- The flags of ADR 0019 win over the stored agreement. While `--acme-terms-agreed` is set, `PUT` answers `409`.
- `rakitrad` starts or restarts its ACME scheduler as soon as the agreement changes.
- `rakitra setup` shows the link to the terms and asks `[y/N]`. Without a terminal it agrees only with `--acme-terms-agreed`; otherwise ACME stays off and setup names the next command.
- `rakitra acme enable` and `rakitra acme status` do the same after setup.
- There is no way to withdraw the agreement yet.

## Consequences

- HTTPS works after `rakitra setup` or `rakitra acme enable`, without editing services.
- Changing the CA does not replace certificates that are still valid. They are renewed by the new CA when due; to replace one at once, delete the domain and add it again.
- Documents: [03-proxy](../03-proxy.md#acme-and-certificates), [06-interfaces](../06-interfaces.md), the guides and the authorization matrix.
- The web panel has no control for this yet.
