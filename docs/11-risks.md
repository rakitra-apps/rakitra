# 11 · Risks and mitigations

| Risk | Mitigation |
|---|---|
| Native isolation is weaker than containers | A user per app, a systemd sandbox and `SocketBindAllow`. A network namespace per app may follow in a later phase. Containers remain available for untrusted workloads |
| Native apps can reach each other on `127.0.0.1` | Phase 2 M2 ([plan](roadmap/fase-2.md)): `IPAddressDeny=localhost` with access only to declared dependencies, or Unix sockets |
| Maintaining a native builder per language is expensive | Start with a few languages (static, Node, Go, binary). Use a Dockerfile for the rest |
| Builds run out of memory on 512 MB | Local or CI builds as the main path on small servers; a queue and swap |
| Writing our own proxy adds attack surface | Rust and rustls, parser fuzzing, minimal features, integration tests with h2spec and autobahn |
| The project scope is large | Roadmap discipline: every phase must be useful on its own before the next one starts |
| `rakitra-helper` runs as root | As little code as possible, strictly typed protocol, no shell, no network, audited separately |
| The OpenRC sandbox (`rakitra-run`) is weaker than systemd's | The same isolation test suite runs on both init systems. Features that differ are shown clearly in the UI |
| Many DNS providers mean many integrations that can break | Contract tests per provider in CI (sandbox accounts), with RFC 2136 and acme-dns as fallbacks |
| Multi-server in the MVP widens the scope | Build it after single server is stable (see the order in Phase 1) |
| Most of the code has a single author, so mistakes can go unnoticed | CI gates that cannot be skipped, independent review of sensitive code, owner approval for every merge ([dev/code-review](dev/code-review.md)) |
| A 95 % coverage target invites meaningless tests | Mutation testing is a gate, tautological tests are banned, test quality is reviewed ([dev/testing](dev/testing.md)) |
| `border` and `input` contrast is below 3:1 (the shadcn default) | Input labels are always visible, a focus ring is mandatory, axe tests ([07-web-ui-design](07-web-ui-design.md#shadcnui-standard)) |
| The logo SVG files do not exist yet | The owner prepares them following the [specification](../design/brand/README.md) |
