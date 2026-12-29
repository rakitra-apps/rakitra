# 0059 · API tokens

- **Status**: Accepted
- **Date**: 2026-12-29
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-29
- **Updates**: [04-security](../04-security.md#authorization), [08-data](../08-data.md), [ADR 0016](0016-cli.md)

## Context

A CI job or a script today has to sign in with a password and keeps a session that ends after 12 hours. The [roadmap](../roadmap/fase-3.md) adds API tokens "scoped per project, read or write, with an expiry, stored as hashes". A token is a long lived secret that often sits in a third party system, so what it can do when it leaks matters more than what it saves typing.

## Options considered

1. **A token is its user.** Simple, but a leaked token deletes projects and reads secrets.
2. **A token belongs to a user and is narrowed to one project and to reading or writing.** It can never do more than its user may at that moment.
3. **Service accounts with their own grants.** A second kind of account to manage, and grants already exist for people. Nothing asks for it yet.

## Decision

Option 2.

- A token is `rkt1_` and 64 hex digits (256 random bits), shown once. The server keeps its SHA-256 under its own label. It is sent as `Authorization: Bearer`, never in a cookie.
- It names one project, `read` or `write`, and an expiry of 1 to 365 days (90 by default). A user has at most 32 tokens. Names are unique per user.
- In its project, `read` acts as at most `viewer` and `write` as at most `developer`, and never more than its user holds there when the request is made. A token of a member whose grant is taken back, or of a deleted user, stops working with it.
- A token never does what takes `admin`, sudo mode or an owner: no deleting apps, environments or projects, no reading env values, no members, users, servers, DNS providers or server resources, no relaxing container or network defaults, no account or session endpoints and no tokens.
- A token does not make a webhook secret, which would keep working after the token is gone.
- Making a token needs sudo mode and a signed-in user who may see the project.
- Whatever ends all of a user's sessions also deletes their tokens: a change or reset of the password, a change or reset of the second factor, and revoking the sessions. Deleting the project deletes them too.
- On the public panel a token works only while its user has a second factor, like a session ([ADR 0022](0022-panel-mode.md)).
- The audit log names the user as the actor and `token:<name>` as part of the source.
- The command line takes a token from `RAKITRA_TOKEN`, in place of the stored session.

## Consequences

- A token in `RAKITRA_TOKEN` is visible to child processes and in `/proc/<pid>/environ`, which is why ADR 0016 refused the variable for sessions. It is accepted here because CI systems hand secrets over this way and a token is limited to one project and expires.
- One project per token: a pipeline that deploys two projects holds two tokens.
- Changing one's password breaks one's own pipelines. That is meant: the usual reason to change it is a suspected leak.
- An owner does not list other users' tokens. Revoking the user's sessions removes them all.
- The database gains a table, so an older Rakitra does not open it.
