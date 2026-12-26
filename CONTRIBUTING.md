# Contributing

Thank you for helping build Rakitra. This page explains who decides what, how a change travels from an idea to `develop`, and what a pull request needs before it can be merged.

## Roles

| Role | Responsibilities | Authority |
|---|---|---|
| **Owner** | Product direction, priorities, architecture and security decisions, design approval | Accepts or rejects pull requests, merges, releases, approves ADRs |
| **Contributor** | Opens issues, joins discussions, writes code, tests and documentation, reviews their own work | Works on `feature/*` and `bugfix/*` branches |

## The life of a change

```
 Issue or request
        │
        ▼
 Understand it. Unclear? Ask. Large? Write a short plan and get it approved.
        │
        ▼
 Branch feature/* → tests and code → changelog and docs
        │
        ▼
 Automated gates → self-review → independent review for sensitive code
        │
        ▼
 Pull request ──► approved → merged
              └─► changes requested → back to the branch
```

A change is large when it touches more than one crate or goes beyond roughly 400 lines.

Details: [Git workflow](docs/dev/gitflow.md), [testing](docs/dev/testing.md), [code review](docs/dev/code-review.md) and [changelog](docs/dev/changelog.md).

## Branch rules

These rules apply to contributors. The owner may commit, merge, release and hotfix directly from a local checkout.

- The default branch is `main`.
- Never commit or push directly to `main` or `develop`.
- `develop` only takes pull requests from `feature/*` and `bugfix/*` branches, never from `main`.
- `main` only takes merges from `develop`, and the owner performs them at release time.
- Contributors do not create `release/*` branches, `hotfix/*` branches or tags. If a released version needs an urgent fix, tell the owner. For a vulnerability, follow [Security](#security).

GitHub rulesets block force-pushes to and deletion of `main` and `develop`. The other rules are enforced by the owner's approval before a merge. See [branch protection](docs/dev/gitflow.md#branch-protection).

## Language and style

- Everything in the repository is written in English: documentation, code, comments, test names, commit messages, pull request titles and log messages.
- Write for a developer who is new to the project. Prefer short sentences, concrete examples and exact command names.
- Do not use em dashes.

## Communication

- **Report honestly.** State the real result of every check, with numbers. Name the steps that were skipped or failed. Do not call something done until it meets the Definition of Done.
- **Raise these early** and do not decide them alone: a request that conflicts with `docs/`, a security trade-off, a new dependency, a scope much larger than expected, or a bug found outside the task.
- **Ask one decision per question**, with short context, the options and your recommendation, so it can be answered without reading the code.
- Record decisions with a lasting effect as an ADR or in `docs/`.

## Issues

Every piece of work has an issue.

**Labels**

| Group | Labels |
|---|---|
| Type | `type:feature`, `type:bug`, `type:security`, `type:docs`, `type:chore`, `type:design` |
| Area | `area:proxy`, `area:helper`, `area:rakitrad`, `area:cli`, `area:tui`, `area:web`, `area:vpn`, `area:installer`, `area:site` |
| Priority | `p0` (emergency), `p1`, `p2`, `p3` |
| Phase | `phase:0` to `phase:5` |

A good issue states the problem, the expected behaviour, the acceptance criteria and the related documents.

## Decisions

| Kind | Where it is recorded |
|---|---|
| Significant technical decision | An [ADR](docs/adr/README.md) |
| Visual design | A pull request labelled `design`, with light and dark screenshots, approved by the owner |
| Product | [Overview](docs/00-overview.md) or the [roadmap](docs/10-roadmap.md) |

## Developer Certificate of Origin

Every commit needs a `Signed-off-by: Name <email>` line (`git commit -s`). It states that you have the right to contribute the code under AGPL-3.0. See [developercertificate.org](https://developercertificate.org/).

Code copied from elsewhere must have a license compatible with AGPL-3.0, and its source must be credited.

## Security

Do not report vulnerabilities in public issues. Follow [SECURITY.md](SECURITY.md).

## Conduct

Discuss code and decisions, not people. Give a reason and a suggestion with every criticism. Settle disagreements with data such as benchmarks, tests and references. If that fails, the owner decides.
