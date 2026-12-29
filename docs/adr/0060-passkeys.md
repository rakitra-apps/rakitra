# 0060 · Passkeys

- **Status**: Accepted
- **Date**: 2026-12-29
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-29
- **Updates**: [04-security](../04-security.md), [06-interfaces](../06-interfaces.md), [08-data](../08-data.md), [ADR 0009](0009-first-run-and-accounts.md), [ADR 0022](0022-panel-mode.md)

## Context

An account signs in with a password, and optionally a TOTP code. Both can be typed into a page that only looks like the panel. A passkey (WebAuthn) is bound to the site's name by the browser, so it cannot. The [roadmap](../roadmap/fase-3.md) asks for passkeys as the primary or the second factor.

A browser binds a passkey to a relying party ID, which is a domain name. The web panel has two addresses ([ADR 0022](0022-panel-mode.md)): the panel domain while it is public, and `http://localhost` through an SSH forward while it is private.

## Options considered

**Library.** `webauthn-rs` is pure Rust, maintained and security reviewed, and does not need OpenSSL. Writing the verification ourselves (CBOR, COSE, several signature algorithms) is exactly the code that should not be written twice.

**Relying party.**

1. Only the panel domain. A private panel, the default, would have no passkeys.
2. The panel domain on the public path, `localhost` on the private path. A passkey works only where it was made.

**Flow.**

1. Separate flows: passwordless with discoverable credentials, and a second factor with a list of the user's credentials. The list has to be refused to anyone who has not proven the password.
2. One flow: the challenge names no user and no credential, and the authenticator offers what it holds. The same answer serves as the only factor or as the second one.

## Decision

`webauthn-rs`, relying party option 2, flow option 2.

- A request on `panel.sock` uses the panel domain as relying party ID, with the origin `https://<panel-domain>`. A request on `api.sock` uses `localhost`, with any port. Each stored passkey records its relying party ID and works only there.
- Registration asks for a discoverable credential. User verification (PIN or biometric) is always required, so a passkey is two factors on its own and may sign in without a password.
- A challenge lives in memory for 5 minutes and is used once. One source holds at most 8 and the server at most 256; the oldest goes first.
- An account with a passkey needs a second factor: a password alone no longer signs in. A passkey, a TOTP code or a recovery code completes it.
- A first second factor made with a passkey also makes recovery codes, so a lost authenticator, or the command line, which has no WebAuthn, does not lock the account out.
- Registering and removing a passkey need sudo mode. Re-authentication takes the password with its second factor, or a passkey alone.
- Turning on a first second factor, and removing a passkey, revoke the user's other sessions and API tokens, as for TOTP. A password reset by someone else and a second factor reset delete the passkeys.
- A user has at most 16 passkeys, each with a name of its own.
- For the public panel a passkey counts as the second factor that [ADR 0022](0022-panel-mode.md) asks for. To open the panel, the owner needs TOTP or a passkey made for the panel domain.
- The database keeps public keys only, so nothing in the table is sealed.

## Consequences

- A passkey made through the SSH forward does not work on the public panel, and the other way round. Changing the panel domain makes the passkeys of the old one unusable.
- An authenticator that cannot hold a discoverable credential cannot be used.
- The command line lists and removes passkeys. Registering one needs a browser.
- The command line cannot answer with a passkey. An account whose only second factor is a passkey signs in there with a recovery code, which works once, so whoever uses the command line keeps TOTP too.
- `rakitrad` gains a WebAuthn library and its certificate and signature dependencies, which makes the binary larger.
- The database gains a table, so an older Rakitra does not open it.
