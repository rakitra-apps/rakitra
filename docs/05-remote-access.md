# 05 · Remote access

There are three ways to reach a server. All of them use the same identity and the same role-based access control. SSH tunnel access exists today; HTTPS sign-in with a device flow and the WireGuard client belong to later phases.

| Mode | How it works | Public port needed |
|---|---|---|
| **HTTPS** | CLI, TUI and web talk to the API through the panel domain. The CLI signs in with an OAuth device flow (open a browser, use SSO or a passkey, receive a token bound to the device) | TCP 443 |
| **SSH tunnel** | `rakitra login ssh://user@host --as prod`. The CLI opens a key-based SSH session and forwards to `api.sock`. The API never has to be exposed | SSH (can also go over WireGuard) |
| **WireGuard** | `rakitra-vpn up`, sign in with the browser (SSO, passkey, MFA), and the server creates an **ephemeral** peer (TTL of, for example, 12 hours). The panel and SSH become reachable on private addresses | UDP 443 |

HTTPS is available only when the panel is in **public** mode. In **private** mode the CLI uses an SSH tunnel or WireGuard ([04-security](04-security.md#panel-modes-public-and-private)).

## SSH tunnel

- Uses the SSH server that is already on the machine, with public key authentication.
- The CLI runs `ssh <host> rakitra bridge`, which forwards stdin and stdout to `api.sock`. There is no TCP port forwarding, so no local port exists that another process could reach.
- The SSH user must be a member of the `rakitra-cli` group. A Rakitra login is still required after connecting: the SSH identity alone is not enough.

## rakitra-vpn

- **Server:** the `wg-rakitra` interface is managed by `rakitra-helper` (kernel WireGuard over netlink, with userspace `boringtun` as a fallback).
- **Client:** the private key is generated on the device and never sent. Only the public key is sent, signed by the login session.
- **Revocation:** a peer is removed automatically when its TTL ends, the user is disabled, or the session is revoked.
- **Identity based policy:** each VPN address is mapped to a user, so the proxy and firewall know *who* is connecting and can restrict access by role (for example, `viewer` reaches only the panel and `admin` reaches the panel and SSH).
- **Client platforms:** Linux and macOS first, Windows later.
