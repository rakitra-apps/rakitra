# Security policy

Security is Rakitra's first priority ([security design](docs/04-security.md)). Thank you for helping keep its users safe.

## Reporting a vulnerability

**Do not report vulnerabilities in public issues, pull requests or discussions.**

Report privately through one of these channels:

1. **GitHub Security Advisories** (preferred): open the *Security* tab of the repository and choose *Report a vulnerability*.
2. **Email:** `security@rakitra.app`.

Include as much of the following as you can:

- the Rakitra version (`rakitra --version`), distribution and CPU architecture;
- the affected component (`rakitrad`, `rakitra-proxy`, `rakitra-helper`, the installer and so on);
- minimal steps to reproduce, or a proof of concept;
- the impact you expect, for example escalation to root, a leaked secret or bypassed authentication;
- whether and when you plan to publish your findings.

Do not test against servers you do not own, and do not access, change or delete data that is not yours.

## Response targets

| Stage | Target |
|---|---|
| We confirm that we received the report | within 3 business days |
| First assessment (validity and severity) | within 7 days |
| Fix for critical or high severity | within 30 days |
| Fix for medium or low severity | next scheduled release |

We send an update at least every 14 days until the report is closed.

## Disclosure

- We follow coordinated disclosure. The fix is prepared privately in a security advisory, released, and then announced with a GHSA identifier and a CVE where relevant.
- The disclosure deadline is **90 days** after we receive the report, or earlier once a fix is released. Extensions are agreed with the reporter.
- We credit reporters in the advisory and in the `Security` section of the changelog, unless they ask to stay anonymous.

## Supported versions

Before `1.0.0`, security fixes are released only for the **latest minor version** (`0.x`). The policy for `1.0` and later will be set before `1.0.0` is released.

## Scope

**In scope:** all code in this repository (binaries, crates, web UI, installer and the installed service units) and the official release artifacts (`releases.rakitra.app`, `get.rakitra.app`).

**Out of scope:** vulnerabilities in applications that users deploy with Rakitra, settings that a user deliberately loosened (the `custom` profile), and attacks that already require root on the server.
