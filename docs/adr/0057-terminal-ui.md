# 0057 · The terminal UI

- Status: Proposed
- Date: 2026-12-28
- Updates: [06-interfaces](../06-interfaces.md#tui-ratatui)

## Context

`rakitra tui` shows apps with their status, CPU and RAM, follows logs, deploys and rolls back, and manages domains, env vars, connections, the panel mode and what a server runs. It works over the local socket or any remote, like every other command.

## Decisions

1. **`ratatui` with the `crossterm` backend**, default features off. It adds no second version of any crate and every licence is compatible. The binary is a client, so no server RAM budget changes.
2. **Inside `bins/rakitra`**, with `rakitra-client` and the token, config and remote code of the CLI. Colours come from `rakitra-tokens`.
3. **One client, one thread.** The whole session runs inside one transport session, so `ssh://` asks for its passphrase once, before the screen is taken over. Keys are read by polling from the same thread, so no thread competes with `ssh` for the terminal.
4. **Logs and build output are polled**, not streamed. A stream that is left halfway makes an `ssh` byte stream unusable ([ADR 0016](0016-cli.md)), so leaving a log page would end the session. Polling behaves the same on every transport.
5. **Nothing new in the API.** The terminal UI calls the endpoints the CLI and web UI call, and rakitrad decides what is allowed.
6. **Sudo mode** asks for the password (and second factor) inside the UI, masked, and retries the action once. The new token is saved like after `rakitra` asks for it.
7. **Text from the server is cleaned where it is drawn** (control and bidi characters replaced), in one place.
8. **Status is a word with a colour.** `NO_COLOR` turns colour off; truecolour is used when `COLORTERM` says so, else the 16 standard colours. The selected row is shown in reverse video.
9. **Left to the CLI and web UI**: creating projects, apps, containers, pods and stacks, building, tagging and pushing images, registry logins, Git sources, DNS providers, certificates set by hand, users, sessions and the audit log. These are long forms or rare tasks. The container terminal is `rakitra terminal`.

## Consequences

- Polling a log costs one request every two seconds while its page is open.
- The terminal UI is not a way to script Rakitra; `--json` commands stay the way to do that. It refuses to start unless stdin and stdout are a terminal.
