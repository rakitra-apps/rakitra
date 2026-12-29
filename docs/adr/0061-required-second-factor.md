# 0061 · The second factor of owners and admins on a public panel

- **Status**: Accepted
- **Date**: 2026-12-29
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-29: instruction to finish milestone 1 of Phase 3 with the recommended options

## Context

Step 1.4 requires a second factor, TOTP or passkey, for `owner` and `admin` while the panel is public. [ADR 0022](0022-panel-mode.md) already refuses every account without one at sign-in and on each request through the panel domain, and [ADR 0060](0060-passkeys.md) counts passkeys. What is left is removal: a signed-in owner could delete their last factor while the panel is public and be left with no way in through it.

## Options considered

1. **Refuse the removal.** The account adds another factor first, or the panel goes private.
2. **Allow it and end the panel sessions.** Already what happens, and it locks the account out by one click.
3. **Make the panel private when the last owner loses their factor.** A change of credentials would silently change what the internet can reach.

## Decision

Option 1.

- Removing TOTP or a passkey is refused with `second_factor_kept` (409) when all of these hold: the panel is public, the user is an owner or holds an `admin` grant, and the removal would leave no factor the panel domain accepts. Accepted factors are TOTP and a passkey made for the panel domain. Recovery codes do not count: they run out.
- The check runs in the transaction that deletes the factor, so two removals at once cannot both pass.
- Root's reset of a user's second factor is not refused. It is the way out when the device is lost.
- Enforcement at sign-in stays as ADR 0022 has it, for every account and not only owners and admins.

## Consequences

- To move TOTP to a new authenticator app, an owner or admin on a public panel adds a passkey first, or makes the panel private for the change.
- A member who is given `admin` without a second factor cannot use the panel domain until they enroll one over the local socket or SSH, as before.

## Related

[04-security](../04-security.md#panel-modes-public-and-private).
