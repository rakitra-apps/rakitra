# 0025 · The `rakitra setup` wizard: through rakitrad, not straight to the helper

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M6 plan, step 6.4)
- **Updates**: [ADR 0009](0009-api-authentication.md) (the root emergency path), [ADR 0022](0022-panel-mode.md) (panel domain), [ADR 0024](0024-host-hardening.md)

## Context

`rakitra setup` runs as root on a new server and has to use the helper hardening requests ([ADR 0024](0024-host-hardening.md)). But the helper socket only accepts the `rakitrad` UID ([ADR 0010](0010-native-runtime-systemd.md)): even root is refused. The first user does not exist yet either, so there is no session.

## Decision

1. **The wizard goes through `rakitrad`.** Three new routes, `POST /v1/host/firewall`, `/v1/host/firewall/confirm` and `/v1/host/harden`, only for root on the local socket without a session (the emergency path). The `HardenHost` operation is **root only**: users, and root carrying a session, get 403, so a stolen account cannot change the firewall. Every change goes to the audit log (`host.firewall`, `host.firewall.confirm`, `host.harden`).
2. **`PUT /v1/panel/domain` joins the emergency path** (root without a session, without sudo), so the wizard can set the domain before any user exists. The other rules do not change: only while the panel is private, one exact hostname.
3. **Profiles.** `strict` and `standard` run all five steps (swap only when memory is 1.5 GiB or less); `custom` runs `--steps` or asks per step. The two differ in the panel: strict keeps it private; standard sets the domain and **prints** `rakitra panel mode public` as the next step. The wizard never switches to public by itself, because a new domain does not have a valid certificate yet ([ADR 0022](0022-panel-mode.md)). Until WireGuard exists (M7), SSH stays open in all profiles.
4. **A person confirms the firewall.** After loading, the wizard asks the person to open a **new** SSH session within 60 seconds and press Enter. Without a terminal, `--confirm-firewall` is required and states that the person accepts without that check; without the flag the wizard stops before changing anything. A late confirmation (409) means the rules were already reverted: run it again.
5. **TOTP through a personal sign in.** Root cannot enrol TOTP for someone else, so in a terminal the wizard signs in as the new owner (with the password just typed or asked for), starts enrolment, shows the `otpauth://` URI, asks for a code, prints the recovery codes, then **ends the session**. Without a terminal this step is skipped and the wizard says what has to be done.
6. **Idempotent.** An existing user is skipped, the same domain is skipped, and the helper steps are already idempotent. Running it again does not change what is done.
7. **A helper refusal becomes 409.** There are no new error codes: FirewallPending, NothingPending, NoSshKey and NotInstalled become `conflict`; the CLI explains the cause (for example SSH without a key in `authorized_keys`). An unreachable helper becomes 503.

## Consequences

- The root only surface grows by three routes; all are closed to any session and recorded in the audit log.
- `rakitra setup` has not been tested on a real VM yet (10.2).
