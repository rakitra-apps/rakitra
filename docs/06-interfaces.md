# 06 · Interfaces

The CLI, the terminal UI (TUI) and the web UI use the same API. A new feature is not finished until it is available in all three, unless the roadmap says that one of them follows later. **Today only the CLI and the API exist**; the TUI and web UI are planned ([roadmap](10-roadmap.md)).

Contents: [CLI](#cli) · [name and value rules](#name-and-value-rules) · [TUI](#tui-ratatui) · [web UI](#web-ui) · [config as code](#config-as-code-optional)

## CLI

On the server, the CLI uses `rakitrad`'s local socket. Members of the `rakitra` group use it without `sudo`, after `rakitra login`, the same as from a laptop. Root without a login has only the emergency path: create the first owner, list users, reset a password or second factor, revoke sessions and change the panel mode ([ADR 0009](adr/0009-api-authentication.md)).

```bash
# Install (one line)
curl -fsSL https://get.rakitra.app | sh

# Setup wizard: hardening profile, first admin and TOTP, panel domain. Safe to run again.
sudo rakitra setup [--profile strict|standard|custom] [--steps ...] [--ssh-port N]
                   [--admin NAME] [--panel-domain HOST] [--confirm-firewall]

# From a laptop
rakitra login https://panel.example.com
rakitra app create web --project shop --environment prod --git https://github.com/me/web
rakitra domain add web app.example.com
rakitra env set web DATABASE_URL                # asks for the value, stored encrypted
rakitra deploy web                              # or: git push, through a webhook
rakitra logs web -f
rakitra rollback web
rakitra server add worker-a                     # join token for a new server
rakitra app create api --server worker-a …      # run it on that worker
rakitra dns add cf --kind cloudflare            # DNS-01 provider (credentials are prompted)
rakitra dns list                                # never shows credentials
rakitra dns remove cf
rakitra panel mode private                      # or: public
```

Planned, not available yet: SSO. A passkey is registered and used in the browser; the command line manages them with `rakitra passkey list|delete <name>`. It cannot answer with one, so an account whose only second factor is a passkey logs in there with a recovery code.

### Principles

- Short, consistent commands: `rakitra <resource> <action>`.
- Tables for people, `--json` for scripts. The JSON format is a public API: a change that breaks it is a breaking change.
- Missing arguments are prompted for, unless `--no-input` is given or stdin is not a TTY.
- `--json` prints the API response body as it is, one JSON document per command on stdout, including fields this CLI version does not know yet. With `--json`, errors are printed to stderr in the API's `ErrorBody` shape (`{"error":{"code":…,"message":…}}`). Errors from the CLI itself use the codes `invalid_argument`, `transport_failed`, `config_invalid`, `config_busy`, `interrupted` or `cancelled`; an API code this CLI version does not know is written as `unknown`.
- Text from the server is cleaned before it is printed for people: control characters and bidi characters (U+061C, U+200E, U+200F, U+202A to U+202E, U+2066 to U+2069) are replaced with `U+FFFD`, so a name or message cannot smuggle terminal escapes.
- `rakitra --version` shows the CLI version. `rakitra version` asks the server for the versions of `rakitrad`, the API, IPC and the database schema. Both also print a "Source" link to the source code of the running version (AGPL-3.0 section 13).
- Secrets are never taken from arguments, which end up in shell history, when this can be avoided: `--from-file` and stdin are supported.
- Exit codes are consistent ([ADR 0016](adr/0016-cli.md#output-and-exit-codes)):

  | Code | Meaning | From |
  |---|---|---|
  | 0 | success | `2xx`, `--help`, `--version` |
  | 1 | other error | `409`, `429`, `5xx`, transport, config, stdout that cannot be written |
  | 2 | bad argument | argument parsing in the CLI, `400`, `413`, `422` |
  | 3 | not authenticated | `401` |
  | 4 | not allowed | `403` |
  | 5 | not found | `404` |
  | 130 | stopped with `Ctrl-C` at a prompt (CLI code `interrupted`) | prompt |

### Login and CLI sessions

[ADR 0016](adr/0016-cli.md#sessions-and-the-config-file)

- `rakitra login [--username <name>]` logs in with `transport: "bearer"`. The username is prompted for if not given. The password, then a TOTP or recovery code when the server answers `second_factor_required`, are read without echo. Six digits are sent as a TOTP code, also when they contain spaces as authenticator apps show them (`123 456`); only the digits are sent. Anything else is sent as it is, as a recovery code. If there is already a token, the old session is ended (`DELETE /v1/session`) after the new token has been saved. If that fails (other than `401`), the login still succeeds (exit code 0) and the CLI warns on stderr that the old session may still be alive. With `--json`, that warning has the shape of an ordinary error body.
- Without a terminal, or with `--no-input`, `--username` is required and secrets are read from stdin, one line each: the password, then the second factor if asked. For example: `printf '%s\n' "$PASS" | rakitra login --username ana --no-input`.
- Prompts appear only when stdin and stderr are both terminals. At a prompt without echo, arrow keys, Home, End and other control keys do not become part of the answer. `Ctrl-C` or `Ctrl-\` stops the command with code 130 (both count as cancelling) after the terminal mode has been restored.
- The session token is stored in `$XDG_CONFIG_HOME/rakitra/config.json` (default `~/.config/rakitra/config.json`): directory `0700`, file `0600`, written to a new file and then `rename`d. A file that is a symlink, not owned by the user, open to group or others, larger than 64 KiB, or containing unknown fields is rejected with code `config_invalid` and instructions for fixing it, before the password is asked for.
- `login`, `logout`, `remote use`, `remote remove` and re-authentication (sudo mode) lock the config directory from before the config is read until after it is saved, so two commands running at once do not overwrite each other. The second command waits at most 1 second, then fails with code `config_busy` (exit 1), because the first may be waiting for a password. `logout` and `remote remove` do not create the config directory if it does not exist.
- `rakitra login --json` prints the sign-in response without the `token` field. The token exists only in the config file.
- `rakitra logout` calls `DELETE /v1/session`, then removes the token from the config even if the server is unreachable or refuses. If the session on the server could not be ended (other than `401`, which means it has already ended), the CLI exits with an error code and says the session may still be alive. Without a token, `logout` prints `Not signed in to local.` and exits 0. With `--json`, a successful `logout` prints nothing on stdout.
- `login`, `logout` and the other commands use the default remote (chosen with `rakitra remote use`, initially `local`), or the remote named with `--remote <name>`. A name that is not in the list is a bad argument (code 2). `rakitra bridge` ignores `--remote`, because it always uses the socket of the server it runs on.

### Remotes

[ADR 0016](adr/0016-cli.md#transport)

- `local` (the socket on this server) always exists and cannot be removed. Other remotes have an address:
  - `ssh://[user@]host[:port]`: the host is a hostname (lowercase, including a single label alias from `~/.ssh/config`), IPv4, or IPv6 in `[...]`; the user follows Linux username rules; the port is 1 to 65535. Paths, queries, fragments and passwords are rejected.
  - `https://host[:port]`: the panel domain, reached over TLS. `http://` is rejected, because passwords and tokens never travel over an unencrypted connection. An `https://` address may not contain a user, password, path, query or fragment. Error messages do not repeat a rejected address.
- `https://` remotes: the CLI connects directly to the panel domain's port (443 if not given) and verifies the certificate against the operating system's root CAs (`rustls-native-certs`). There is no option to skip verification, and an untrusted certificate fails the command before any request is sent. The `Host` header contains the panel domain so the proxy can select it. Every request uses its own connection. `rakitra login https://<domain>` uses the same sign-in, token and config flow as `ssh://` remotes; the default remote name is the hostname (an IP needs `--as`). A session over this path works only while the panel is public ([ADR 0022](adr/0022-panel-mode.md)).
- For `ssh://`, the CLI runs `ssh` from `PATH` without a shell: `ssh -T -x -a -o ClearAllForwardings=yes [-l user] [-p port] -- <host> rakitra bridge`. With `--no-input`, `-o BatchMode=yes` is added, so `ssh` fails instead of asking. Host keys, the agent and authentication are handled by `ssh` and `~/.ssh/config`. Messages and prompts from `ssh` appear on stderr.
- The 30 second time limit per request includes `ssh` authentication, so passphrase prompts and host key confirmations must be answered within that time. After the response has been received, `ssh` gets 5 seconds to finish before it is stopped; the terminal mode (`/dev/tty`) is then restored. Requests in one step of a command (for example a name lookup followed by the request) share one `ssh` connection; logging in to an account with a second factor opens two. If `ssh` fails (exit status 255), the CLI message says so; other statuses mean `rakitra bridge` on the server failed (127: `rakitra` is not installed there). The original message is above the CLI's message.
- `rakitra login <address> [--as <name>]` logs in to the server at that address, then saves the remote and its token. Without `--as`, the name is the hostname of the address. An IP address must be named with `--as`. Logging in again with the same name and address replaces the token; a name already used by another address is rejected. `rakitra login local` is the same as `rakitra login --remote local`. An address and `--remote` cannot be used together. Login does not change the default remote; the CLI explains how to use the new one.
- `rakitra remote list` lists `local` first, then the other remotes by name, with `*` on the default and whether each is logged in. With `--json`: `{"current":"<name>","remotes":[{"name":…,"address":…,"signed_in":true|false}]}`.
- `rakitra remote use <name>` makes that remote the default for commands without `--remote`.
- `rakitra remote remove <name>` ends its session on the server (if there is a token), then removes the remote from the config even if the server is unreachable. If the session could not be ended (other than `401`), the CLI exits with an error code and says the session may still be alive. If it was the default, the default goes back to `local`. With `--json`, successful `remote use` and `remote remove` print nothing.
- Config file contents: `{"current":"prod","remotes":{"prod":{"address":"ssh://ana@prod.example","token":"rks1_…"},"local":{"token":"rks1_…"}}}`. `current` and `token` are optional, `local` has no `address`, and other remotes must have an `ssh://` or `https://` address.

### Projects, environments and apps

[ADR 0016](adr/0016-cli.md#command-structure)

- `rakitra project list|create <name>|delete <name>`, `rakitra environment list <project>|create <project> <name>|delete <project> <name>`, and `rakitra app list|show <app>|create <name>|delete <app>`.
- `rakitra app create <name> --project <p> --environment <e> [--memory 512M] [--cpu 50%]` creates an app in that environment. Without `--memory` or `--cpu` the app has no limit of its own. `--project` and `--environment` are prompted for if not given; without a terminal or with `--no-input`, both are required (short forms `-p` and `-e`).
- `rakitra app create <name> … --image <image> --port <port>` creates an app that runs in a rootless Podman container ([ADR 0045](adr/0045-container-runtime.md#amendment-12)). `--image` needs `--port` and cannot be combined with `--git`. The image names its registry, such as `docker.io/library/nginx:1.27`, and is at most 255 characters; the port, 1 to 65535, is the one the app listens on inside the container. The API takes them as `"container": {"image": …, "port": …}` and reports `runtime` (`native` or `podman`) and, for a container app, `container`. A rule broken gets `422 container_image_invalid` or `container_port_invalid`.
- The runtime cannot be changed later. A container app can run on the main server or on a worker. When it has an image, it takes no upload or Git source (`409 container_app`).
- `rakitra app create <name> … --container --port <port>` creates a container app without an image. It is built from the Dockerfile of its source and deployed like a native app, with `rakitra deploy` or a Git push ([amendment 1.4](adr/0045-container-runtime.md#amendment-14)). The API takes `"container": {"port": …}`. It takes no `--image` later (`409 built_from_source`).
- `--engine docker` with `--image` or `--container` runs the app with the Docker already installed on the server, not with Podman; `--compose` and `rakitra app container` do not work for it ([ADR 0047](adr/0047-docker.md)). The API takes `"engine": "docker"` inside `container` and reports `runtime: "docker"`. Asking for what Docker cannot do, or for an unknown engine, gets `422 container_engine_unsupported`.
- `rakitra app create <name> … --container --compose --port <port>` creates an app that runs the services of the Compose file of its source ([ADR 0046](adr/0046-compose.md), which lists the accepted keys). The API takes `"container": {"compose": true, "port": …}` and no `image`. It is deployed like an app built from a Dockerfile. `rakitra app delete` says that the volumes go with the app.
- A container app is deployed from its image ([ADR 0045](adr/0045-container-runtime.md#amendment-13)): `POST /v1/apps/{id}/deployments` with `{"kind": "image"}`, or `{"kind": "image", "image": …}` to run another image from now on. `rakitra deploy <app>` sends the first, `rakitra deploy <app> --image <image>` the second. The deployment pulls the image, records it by digest as the release, and switches instances like any other deployment; a rollback runs exactly the image of its release, without pulling a newer one. Any other app gets `409 not_container_app`.
- A container app has Podman's env reserved: a deployment fails while the app has an env var named `PATH`, `HOME`, `TMPDIR`, or one that steers Podman or the dynamic loader (such as `LD_*` or `PODMAN_*`). `PORT` is set to the container port. Without a health check path, the check passes once the published port keeps a connection open.
- A container app starts with a read-only root filesystem and no capability. `rakitra app container <app> [--writable-root] [--cap <CAP>]…` replaces that set, and without flags restores the defaults. The API takes the same as `PUT /v1/apps/{id}/container` with `{"writable_root": …, "capabilities": […]}`, where a capability is `CHOWN`, `NET_BIND_SERVICE`, `SETGID` or `SETUID` (`422 container_capability_invalid` otherwise). It needs sudo mode, every change is written to the audit log as `app.container_options` with the new set, and it takes effect at the next deployment. A rollback also runs with the options the app has then.
- `rakitra app connect <app> <name> --to <app>` or `--address <ip:port>` declares a connection ([ADR 0049](adr/0049-app-connections.md)); `rakitra app disconnect <app> <name>` removes it, and `rakitra app connections <app>` shows strict mode and each connection with its port and target. A connection name is 1 to 32 characters following the other name rules, and an app has at most 16 connections. The source app gets `RAKITRA_CONNECT_<NAME>` at its next deployment. An address is on the server's loopback or a private IPv4 network, outside ports 20000 to 30999 (`422 connection_invalid`), and needs sudo mode. The API has `GET` and `POST /v1/apps/{id}/connections`, with `{"name": …, "app_id": …}` or `{"name": …, "address": …}`, and `DELETE /v1/apps/{id}/connections/{name}`.
- `rakitra app strict <app> on|off` (`PUT /v1/apps/{id}/strict` with `{"strict": …}`) limits an app to the internet, DNS and its connections. Turning it off needs sudo mode.
- Commands use names, while the API uses ids. The CLI looks up the id from the name with a separate request first (`GET /v1/projects`, `GET /v1/projects/{id}/environments`, `GET /v1/apps?name=`). An unknown name exits with code 5 (`not_found`) and names the command that lists them. Names are checked against the [name rules](#name-and-value-rules) before anything is sent (code 2), and ids from the server are checked to be UUIDv7 before they go into a request path.
- Tables for people: `NAME  CREATED (UTC)` for projects and environments, `NAME  PROJECT  ENVIRONMENT  RUNTIME` for apps, and `app show` prints name, project, environment, runtime, the image, port and options of a container app, memory, CPU (`none` without a limit of its own), creation time and id. Times are written in UTC to the minute (`2026-12-17 10:46`). With `--json`, `list`, `show` and `create` print the API response as it is, and a successful `delete` prints nothing.
- `delete` asks for confirmation `[y/N]` on the terminal; only `y` or `yes` (any case) deletes. Any other answer, or input that ends (`Ctrl-D`) or cannot be read, exits with code 1 and the CLI code `cancelled` without sending a request; `Ctrl-C` still exits with code 130. Without a terminal or with `--no-input`, `--yes` (`-y`) is required (code 2 if missing).
- A request that needs sudo mode (for example `project delete`) and is answered `403 reauth_required` makes the CLI ask for the password again without echo, then a TOTP or recovery code if asked, call `POST /v1/session/reauth` and repeat the request once. Re-authentication replaces the session token, so the new token is saved to the config file under the same lock as `login`. The config file is locked before the password is asked for, so the command fails with `config_busy` without sending the password if another command is changing the file, and other commands that change the config fail with `config_busy` while this password prompt is open. The token is not saved if the remote was removed or pointed elsewhere since the command started. Without a terminal or with `--no-input`, the CLI does not ask and exits with code 4 (`reauth_required`).
- A `401` answer comes with the hint `sign in with: rakitra login --remote <name>`.

### Env vars and Git sources

[ADR 0016](adr/0016-cli.md#command-structure)

- `rakitra env list <app>` lists the app's env var names (`NAME  UPDATED (UTC)`), without values. `rakitra env get <app> <NAME>` shows the value; this needs sudo mode, so the CLI asks for the password as above, and every use is recorded in the audit log as `env.reveal`. To a pipe or file, the value is written exactly as stored, without a trailing newline, so `rakitra env get web CERT > cert.pem` produces the same file. On a terminal, control characters and text direction characters are replaced with `U+FFFD`, followed by a newline.
- `rakitra env set <app> NAME=VALUE` takes the value from the argument, split at the first `=`, so a value may contain `=` and may be empty. Arguments are visible in shell history and process lists, so use this form only for values that are not secret.
  - `rakitra env set <app> NAME` without a value prompts for it without echo on a terminal. Without a terminal or with `--no-input`, the value is all of stdin minus one trailing newline (`\n` or `\r\n`).
  - `--from-file <FILE>` reads the value from a file exactly as it is, which suits multi-line values such as certificates. It cannot be combined with `NAME=VALUE`.
  - A value must be UTF-8 without NUL. `rakitrad` stores values up to 65,536 bytes, but its request (`{"value":…}` as JSON) may not exceed the 64 KiB that `rakitrad` reads, so a plain text value is at most 65,524 bytes, less with many quotes, backslashes or control characters, which are sent as 2 to 6 bytes each. A value that breaks this is rejected before sending (code 2).
  - One command sets one variable.
- `rakitra env delete <app> <NAME>` removes an env var. Env var changes apply at the next deploy or rollback.
- `rakitra git show <app>` shows the URL, branch, whether a token is set (with the username sent with it), whether a webhook exists and when it changed. Tokens and webhook secrets are never shown.
- `rakitra git set <app> <URL> [--branch <branch>]` sets the repository fetched by each Git deploy; the default branch is `main`. URL and branch are checked with the same rules as on the server before sending. A URL on another host or port removes that source's token and webhook. `rakitra git delete <app>` removes the Git source with its token and webhook.
- `rakitra git token set <app> [--username <name>] [--url <URL>] [--from-file <FILE>]` stores an HTTPS token for a private repository. The token is prompted for without echo on a terminal, with the source URL in the prompt. Without a terminal or with `--no-input`, it is read from all of stdin, or from `--from-file`, minus one trailing newline. The token is sent together with the current source URL (which the CLI reads first and checks with the same URL rules), or the URL from `--url`, so the server rejects it with `git_source_changed` (code 1) if the source has moved since. The default username is `x-access-token`. With `--json`, a successful command prints nothing. `rakitra git token delete <app>` removes the token.
- `rakitra git webhook create <app>` creates a webhook secret, or replaces it, and shows it once together with the receiving path for GitHub (`/v1/hooks/<id>/github`, content type `application/json`) and GitLab (`/v1/hooks/<id>/gitlab`). The full address uses the public panel address. `rakitra git webhook delete <app>` removes the webhook.
- `rakitra app create <name> … --git <URL> [--branch <branch>]` creates the app, then sets its Git source in a second request. URL and branch are checked before the app is created. If the app creation response cannot be read, or the second request fails, the app still exists and the CLI prints the full `rakitra git set` command with URL and branch to repeat it, with the exit code of that failure. `--branch` without `--git` is a bad argument. With `--json`, the app creation response is printed.
- Every `delete` here asks for confirmation like other deletes, and env var names are checked against the [env var name rules](#name-and-value-rules) before sending.

### Deploy, releases and rollback

[ADR 0016](adr/0016-cli.md#upload-from-a-directory)

- `rakitra deploy <app>` queues a deployment from the app's Git source (`POST /v1/apps/{id}/deployments` with `{"kind":"git"}`). An app without a Git source gets `no_git_source` (code 1).
- `rakitra deploy <app> --archive <file.tar.gz>` uploads an existing archive as `application/gzip` with `Content-Length`. Before sending anything, the CLI checks that the path is a regular file of at most 512 MiB, the limit `rakitrad` accepts (code 2 otherwise). The file is sent in 64 KiB pieces without being loaded into memory, and the CLI waits up to 16 minutes for the response: the server gives an upload 15 minutes plus 30 seconds to record the result, so its answer always arrives first. The server, not the CLI, checks the archive contents.
- `rakitra deploy <app> --dir <directory>` packs that directory into a `.tar.gz` while sending it (chunked, without a temporary file and without loading it into memory), in a form `rakitrad` extracts like an `--archive` upload. `--dir` and `--archive` cannot be combined. The rules:
  - Only regular files, directories and symlinks are packed; symlinks are sent as symlinks, not followed. These are rejected with code 2 before any request: FIFOs, sockets and devices; unreadable files; symlinks pointing outside the directory (absolute targets, or `..` climbing above the root, by the same rules `rakitrad` uses when extracting); names that are not UTF-8; paths that break the release path rules (over 1,024 bytes, components over 255 bytes, control characters); and empty directories.
  - `.git` directories at any depth are skipped.
  - Entries are ordered by name and headers are deterministic: owner 0, fixed time, mode `0755` for directories and executables, `0644` for other files. The same directory always produces the same archive.
  - An entry that changes type, shrinks or disappears between scanning and sending stops the upload (code 1), and the message names its path. A file replaced by another regular file is sent with the new contents, and a file that grows is sent only up to its size when sending started.
  - An archive over 512 MiB after packing stops the upload (code 1). The server checks the entry count and extracted size limits.
- `deploy` does not wait for the deployment to finish: it prints the queued deployment id and the command to check it, `rakitra deployment show <id>`.
- `rakitra deployment list <app> [--limit <1-100>] [--before <id>]` lists deployments, newest first (`ID  KIND  STATE  ACTOR  CREATED (UTC)  FINISHED (UTC)`); 20 per page by default, and `--before` continues from the last id of the previous page. A failed deployment shows its cause, for example `failed (build_failed)`, and an unfinished one `-`. `rakitra deployment show <id>` shows one deployment, including the release it produced (`none` if not yet).
- `rakitra release list <app>` lists the app's releases (`ID  LIVE  PROGRAM  CREATED (UTC)  LAST LIVE (UTC)`), with `live` on the running one and `never` for a release that was never live.
- `rakitra rollback <app> [<release>]` queues a rollback to that release. Without a release, the CLI picks the one before the current one: the most recently live release other than the live one. If there is none, it exits with code 5 and names `rakitra release list <app>`. A rollback asks for no confirmation, because another rollback reverses it.
- A value from the server that this CLI version does not know (a new kind, state or failure cause) is shown as `unknown`. With `--json`, all these commands print the API response as it is.
- A request answered `403 reauth_required` is repeated after the password is asked for as above; an `--archive` upload is sent again from the start, and a `--dir` directory is packed again.

### Domains

- `rakitra domain list <app>` lists the app's domains (`HOST  ID  ADDED (UTC)  CERTIFICATE  REDIRECTS TO`). The `CERTIFICATE` column shows the certificate state: `none`, `valid until <time>`, `expiring <time>`, `expired <time>`, `needs DNS-01` (a wildcard that cannot be ordered automatically) or `disabled` (a server where nobody agreed to the CA's terms, or without `--proxy-uid`; the CLI adds `(see: rakitra acme enable)`). After a failed order, `, N failed, next try <time>` is added. The API response contains a `certificate` object (`state`, `not_after_unix_ms`, `failures`, `next_attempt_unix_ms`, `last_error`), matching `not_after` and `next_attempt` in [ADR 0019](adr/0019-acme.md); the reason of the last failure (`last_error`) appears only with `--json`.
- `rakitra domain add <app> <host> [--redirect-to <host>]` adds a hostname or wildcard (`*.example.com`). The host is checked against the [hostname rules](#name-and-value-rules) before sending (code 2) and stored in lowercase; the server answers a host already in use with a conflict. `--redirect-to` sends visitors of this domain to another hostname the app already has, for example `rakitra domain add web www.example.com --redirect-to example.com`. To change the target, delete the domain and add it again.
- `rakitra domain renew <app> <host>` asks `rakitrad` to order that domain's certificate now, without waiting for the next scheduled attempt ([ADR 0019](adr/0019-acme.md)). It only ends the wait after a failed attempt; the server-wide limit of 200 orders per 3 hours still applies and failure counts are not cleared. Wildcard domains, servers that do not order certificates and certificates valid for more than 30 more days get `409` (`certificate_not_orderable`, `certificate_not_due`); a second request for the same domain within 10 minutes gets `429` with `Retry-After`. A host the app does not have exits with code 5. Check the result with `rakitra domain list <app>`.
- `rakitra domain delete <app> <host> [--yes]` deletes a domain by its host, after the `[y/N]` confirmation. The server refuses to delete a domain that is still a redirect target. A host the app does not have exits with code 5 and names `rakitra domain list <app>`.

### Certificates

[ADR 0044](adr/0044-acme-consent-from-cli.md)

- `rakitra acme status` shows whether certificates are ordered, from which CA, and whether the `rakitrad` flags set it.
- `rakitra acme enable [--email <address>] [--staging]` shows the link to Let's Encrypt's terms of service and asks `[y/N]`, then turns ordering on without a restart. Without a terminal or with `--no-input`, it needs `--acme-terms-agreed` (code 2 otherwise). `--staging` uses the test CA, whose certificates browsers do not trust. A server started with `--acme-terms-agreed` answers `409`.
- Both are for the owner, or root on the local socket, so on the server run them with `sudo`.
- Certificates that are still valid are not replaced when the CA changes. To replace one at once, delete the domain and add it again.
- `rakitra setup` asks the same question and takes `--acme-terms-agreed`, `--acme-email` and `--acme-staging`.
- On a server where nobody is signed in yet, `rakitra setup` cannot read the panel's state (that needs a session). It reports `panel: not checked` with the next command and still finishes.

### Databases

[ADR 0062](adr/0062-managed-databases.md).

- `rakitra db list` lists the databases you may see (`NAME  ENGINE  RUNTIME  STATUS  APPS`). The status is `starting`, `ready` or `failed`.
- `rakitra db create <name> --engine postgres|mariadb|valkey|mongodb --project <project> --environment <name> [--memory <size>] [--native]` creates a database. It starts in the background; `db list` shows when it is ready. The memory limit is 128M for Valkey, 512M for MongoDB and 256M for the others by default. `--native` uses the `postgresql` package of the server, which the administrator installs. A name has at most 26 characters and cannot be that of an app's identity `db-<name>`.
- `rakitra db attach <database> <app> [--env <NAME>]` writes the database's URL into the app's env var (`DATABASE_URL` by default) and adds a [connection](adr/0049-app-connections.md). The app sees both at its next deployment. The app must be in the database's environment and be native or a rootless Podman app.
- `rakitra db detach <database> <app>` removes the env var and the connection, by name: a value set over the env var after attaching is removed too.
- `rakitra db delete <database> [--yes]` deletes a database and its data. It is refused while an app is attached.
- Reading needs the `viewer` role, creating, attaching and detaching `developer` (on the database and the app), deleting `admin`.
- A database that stays `failed`, for example because `rakitrad` restarted while it was starting, is deleted and created again.

The API is under `/v1/databases` and `/v1/environments/{id}/databases` ([OpenAPI](api/openapi.json)). Databases run on the main server with systemd only.

### Backups

[ADR 0063](adr/0063-backups.md).

- `rakitra backup storage set --endpoint <url> --region <region> --bucket <bucket> --access-key-id <id> [--prefix <text>]` sets the one S3 compatible storage of the installation. The secret key is asked without echo, or read from stdin. The bucket must exist. `backup storage show` and `backup storage remove` show and forget it. Only an owner can, with a recent sign-in to change it.
- `rakitra backup run <database>` backs a database up now, in the background.
- `rakitra backup schedule <database> --every <hours> --keep <count>` backs it up on a schedule. After each stored backup, the ones beyond the newest `<count>` are deleted from storage. `backup unschedule <database>` stops.
- `rakitra backup list <database>` lists the backups of a database. Without a name, an owner sees every backup, those of deleted databases too.
- `rakitra backup restore <database> <backup-id>` replaces what the database holds with the backup, in the background. It asks first (`--yes` skips the question) and needs a recent sign-in. The backup must be of the same engine. `backup list <database>` shows how the last restore went.
- Listing needs the `viewer` role, `run` needs `developer`, the schedule and a restore need `admin`. Restoring another database's backup, a deleted one's included, needs an owner.
- Backups and restores are done one at a time. One cut short by a restart of `rakitrad` is `failed`.

The API is under `/v1/backup-storage`, `/v1/backups`, `/v1/backup-schedule` (Rakitra's own database), `/v1/databases/{id}/backups` and `/v1/databases/{id}/restore`.

### Server management

[ADR 0048](adr/0048-server-management-security.md), [ADR 0050](adr/0050-server-management-operations.md)

- `rakitra server-management` shows the level of the server it runs on: `off`, `view`, `manage` or `full`, with the time left of `full`.
- `sudo rakitra server-management <level>` sets it, on the main server or on a worker. It is the only way to raise a level. `full` ends after 1 hour, or after `--for` (such as `30m` or `2h`, at most `24h`). It does not work with `--remote`.
- `GET` and `PUT /v1/servers/{id}/management` show and lower the level of any server; a higher level is refused with `409`.
- `GET /v1/servers/{id}/inventory?source=docker|podman|app&kind=...` lists what an engine holds, from `view` up (`409` at `off`). `kind` is `containers`, `pods`, `images`, `volumes`, `networks` or `disk_use`; `source=app` also takes `app=<name>`. Pass `next` back as `offset` for the next page.
- On `/v1/servers/{id}/containers/{engine}/{name}`, with `engine` `docker` or `podman` (of root): `GET` shows chosen fields, with the names of environment variables and no values, and `host_access`, the ways it reaches the host. `GET .../usage` shows what it uses. Both need `view`.
- `GET .../logs?lines=` (1 to 500, 100 by default) answers the last lines from `manage` up. `POST .../actions` with `{"action": "start" | "stop" | "restart"}` and `DELETE` (stopped containers only, needs sudo mode) need `manage`. Starting or restarting a container that reaches the host needs `full`, and never works through the public panel. `/v1/servers/{id}/pods/{name}` does the same for Podman pods. What Rakitra made for its apps is read only (`409`).
- `POST /v1/servers/{id}/containers` creates a container and starts it, and `POST /v1/servers/{id}/pods` creates a Podman pod. Both need `manage` and sudo mode and answer `201` with `{"id": ...}`. The body is a typed spec: `engine`, `name`, `image` (with its registry), and optionally `args`, `env`, `ports`, `volumes`, `network`, `pod`, `restart` (`no`, `on_failure`, `unless_stopped`, `always`), `memory_mib`, `privileged`, `capabilities` and `host_network`. Ports listen on `127.0.0.1` unless they say otherwise. `privileged`, `capabilities`, `host_network`, a host path as a volume and a port beyond `127.0.0.1` need `full`. Names starting with `rakitra-` are refused. A missing image is pulled. `secrets` and `configs` are lists of names of Rakitra's own, at most 16 together; each is a read-only file `/run/secrets/<name>` or `/run/configs/<name>` in the container ([ADR 0052](adr/0052-server-secrets-and-configs.md)), and a name that does not exist answers `404`. `rakitrad` records which container uses which names: it writes the files again before a start or restart, and every minute puts back files that are gone, as after a reboot, then starts the container if its `restart` is `always` or `unless_stopped` and it was not stopped through Rakitra. On systemd the container logs to the journal.
- `POST /v1/servers/{id}/stacks` with `{"engine": ..., "name": ..., "compose": "..."}` creates the services of a Compose file, from `manage` up and with sudo mode, and answers `201` with `{"network": ..., "containers": [...]}`. The stack gets one network named `<name>`; each service runs as the container `<name>-<service>`, reached by the others as `<service>`, in the order of `depends_on`. A volume is named `<name>_<volume>`. The file is read as for a Compose app ([ADR 0046](adr/0046-compose.md)), and also takes `ports`, `restart`, `secrets` and `configs`; the last two name Rakitra's own items and are declared at the top with `external: true`. `build` and an environment variable without a value are refused, and a refusal says the line. Every container is checked as for `POST .../containers`. If one cannot be made, the containers and the network made so far are removed; volumes stay. A stack is not stored: manage its containers, network and volumes with the requests above.
- `/v1/servers/{id}/services` are the server's own services, at `full` only ([ADR 0053](adr/0053-native-services.md)). `GET` lists `name`, `state`, `boot` and `protected`, with `?offset=` for the next page. `POST .../{name}/actions` with `{"action": "start" | "stop" | "restart" | "enable" | "disable"}` needs sudo mode and answers `204`; Rakitra's own services are never changed, and SSH and the firewall are never stopped or disabled. `GET .../{name}/logs?lines=` answers the last journal lines; with OpenRC it answers `409`.
- `POST /v1/servers/{id}/images/{engine}/...` acts on images from `manage` up. `pull` and `push` take `{"image": ...}`, a full reference with its registry; `tag` takes `{"source": ..., "target": ...}`; `remove` takes `{"image": ...}`, a reference or an ID; `prune` removes images without a name or a container; `build` takes `{"url": "https://...", "tag": ..., "branch": ...}`, where the URL is a Git repository or an archive that the engine fetches itself (`branch` only for a URL ending in `.git`). `tag`, `push`, `remove`, `prune` and `build` need sudo mode: `tag` can change what an image name means on the server. A change answers `204`, a refusal or a failed pull or build `409`. Images of Rakitra's apps cannot be removed or overwritten.
- `GET /v1/servers/{id}/registries` lists the registries the server is logged in to, from `view` up. `PUT /v1/servers/{id}/registries/{host}` with `{"username": ..., "password": ...}` keeps a login for pulls and pushes, and `DELETE` forgets it; both need `manage` and sudo mode. A login is kept in a file only root on the server reads, at most 16 of them, and is not checked against the registry until it is used.
- `POST /v1/servers/{id}/volumes/{engine}/create` and `/remove` take `{"name": ...}`, and `POST /v1/servers/{id}/networks/{engine}/create` takes `{"name": ..., "internal": false}` (`remove` takes `{"name": ...}`). Volumes use the local driver without options and networks are bridges. `.../prune` removes, for volumes, only those without a name that no container uses, and for networks those the engine lets go of. All need `manage` and sudo mode and answer `204`, or `409` for a taken or kept name and for what a container uses. What Rakitra made for its apps is never removed.
- `/v1/servers/{id}/secrets` and `/configs` are Rakitra's own, for the containers it creates ([ADR 0052](adr/0052-server-secrets-and-configs.md)). `GET` lists names and when they were set, `PUT .../{name}` with `{"value": ...}` makes or replaces one, and `DELETE` removes it (`409` while a container uses it); changes need sudo mode. `GET /v1/servers/{id}/configs/{name}` answers the value; there is no such request for a secret.
- `rakitra terminal <SERVER> <docker|podman> <CONTAINER>` opens a shell inside a running container, from `manage` up and with sudo mode. It needs a terminal on stdin and stdout, puts it in raw mode so that `Ctrl-C` and `Ctrl-D` reach the container, and sends the size of the window when it changes. Leave the shell to end the session. It also works with `--remote`, over `ssh://` and `https://`. The API is `GET /v1/servers/{id}/containers/{engine}/{name}/terminal?rows=&cols=`, a WebSocket: binary messages carry what is typed and printed, a text message `{"rows":40,"cols":120}` resizes, and the close frame says why it ended. A request with a session cookie must send the panel's own `Origin`.
- The CLI commands of server management name the server first. `ENGINE` is `docker` or `podman` (of root); a list also takes `app:<name>`, the engine of an app. They work with `--remote` and `--json`, and what is removed or pruned is asked about first unless `--yes` is given.

  | Command | Actions |
  |---|---|
  | `rakitra server level <SERVER> [off\|view\|manage]` | show the level, or lower it |
  | `rakitra container` | `list`, `show`, `usage`, `logs`, `start`, `stop`, `restart`, `create`, `remove` |
  | `rakitra pod` | `list`, `create`, `start`, `stop`, `restart`, `remove` |
  | `rakitra image` | `list`, `disk-use`, `pull`, `tag`, `push`, `build`, `remove`, `prune` |
  | `rakitra volume`, `rakitra network` | `list`, `create`, `remove`, `prune` |
  | `rakitra registry` | `list`, `login`, `logout` |
  | `rakitra stack` | `create <SERVER> <ENGINE> <NAME> <FILE>`, from a Compose file |
  | `rakitra service` | `list`, `start`, `stop`, `restart`, `enable`, `disable`, `logs` |
  | `rakitra secret` | `list`, `set`, `remove` |
  | `rakitra config` | `list`, `get`, `set`, `remove` |

  A secret is never an argument. The value of a secret or config and a registry password are asked without echo on a terminal, or read from stdin; `set` also takes `--from-file`. The variables of a new container come from `--env-file`, a `NAME=VALUE` per line.

### Panel

[ADR 0022](adr/0022-panel-mode.md), [ADR 0023](adr/0023-panel-domain-row.md)

- `rakitra panel domain` shows the panel domain and its certificate state (code 3 if there is none yet). `rakitra panel domain <host>` sets it: one exact hostname, not a wildcard, checked before sending. It needs sudo mode and is accepted only while the panel is private (`panel_is_public`, code 1); a host used by an app is rejected (`domain_taken`).
- `rakitra panel status` shows the mode (`private` or `public`), the panel domain, and any switch waiting for confirmation with its deadline (UTC).
- `rakitra panel mode public|private` switches mode (`PUT /v1/panel/mode`). Needs sudo mode. Switching to public needs a panel domain with a valid certificate and at least one owner with TOTP (`panel_not_ready`, code 1). Switching to private is accepted only through `api.sock` (`panel_wrong_path`, code 1). The switch must then be confirmed within 5 minutes.
- `rakitra panel confirm` confirms the switch (`POST /v1/panel/confirm`) and is accepted only through the new path: the panel domain after switching to public, `api.sock` after switching to private. Without confirmation the mode reverts by itself; the deadline is stored in the database, so restarting `rakitrad` does not cancel it. Root without a session on `api.sock` switches without sudo and without confirmation (the emergency path); switching to public still needs a panel domain.

### Logs

[ADR 0015](adr/0015-env-file-and-app-logs.md#log-api)

- `rakitra logs <app> [--lines N]` shows the app's latest log entries, oldest first (`--lines` 1 to 200, default 100). One line per entry: UTC time to the second, the port of the instance that wrote it, then the message with control characters replaced. `--json` prints the API response as it is.
- `rakitra logs <app> -f` shows the last 100 entries, then every new entry as the app writes it, until `Ctrl-C`. `-f` cannot be combined with `--lines`. With `--json`, every entry is printed as one JSON line as the server sends it (JSON Lines).
- The stream has no overall time limit; 45 seconds without a byte (keep-alives arrive every 15 seconds) means the connection is broken and the command exits with code 1. A stream ended by the server (after 1 hour) is reopened a second later, from the last cursor and for the same app id, so a new app reusing the name of a deleted one is not read by mistake. An app deleted meanwhile exits with code 5, an ended session with code 3.
- If the output reader stops (`rakitra logs web -f | head`), the command stops silently with code 1, also while the app is quiet: stdout is checked every second, so the stream slot in `rakitrad` is not held.

### Users

[ADR 0009](adr/0009-api-authentication.md)

- `rakitra user list` lists users (`USERNAME  ROLE  ID`); a role this CLI version does not know is written `unknown`.
- `rakitra user create <username>` creates a user: a member, unless `--role owner`. The first user is always an owner. `rakitra user reset-password <username>` sets a new password and ends all of that user's sessions. On a terminal the new password is asked for twice without echo and must match, otherwise nothing is sent (code 2); without a terminal or with `--no-input`, it is read from one line of stdin. `rakitrad` checks the password rules (code 2 if rejected).
- `rakitra user delete <username>` deletes a user with their sessions, and `rakitra user reset-second-factor <username>` removes TOTP and recovery codes and ends all sessions; both ask for confirmation. `rakitra user revoke-sessions <username>` ends all the user's sessions without confirmation. If one of these hits the caller's own account (checked with `GET /v1/session`), `rakitrad` ends the caller's session too, so the CLI forgets its stored token and says the caller is logged out.
- Usernames are checked against the [username rules](#name-and-value-rules) before anything is asked or sent (code 2), including the names `root` and `rakitrad` that Rakitra uses itself. The CLI looks up the user id with `GET /v1/users`; an unknown username exits with code 5 and names `rakitra user list`.
- Apart from `list`, all these commands need sudo mode for a logged-in user, so the CLI asks for the caller's password again like other sensitive commands. With `--json`, `list` and `create` print the API response as it is, and the others print nothing on success.
- **Root emergency path**: on the server, root without a login can run `rakitra user list`, `user create` (first owner only, while there is no user), `user reset-password`, `user reset-second-factor` and `user revoke-sessions` through the local socket, or with `ssh root@host rakitra bridge`. The CLI sends these without a token and `rakitrad` recognises root by the socket uid. Other commands from root without a login get `401` with a `rakitra login` hint. Root with a session token in its own config acts as that session's user; `rakitra logout` returns it to the emergency path. If that token no longer works, the `401` hint of `rakitra user` also names `rakitra logout`.
- Run it as root with root's own home (`sudo -i`, or the default `sudo` of Debian and Ubuntu, which replaces `HOME`). If `HOME` still points to the home of the user running `sudo`, the config file there belongs to that user and is rejected with `config_invalid` and this hint, so root never uses another user's session. If the config does not exist yet, root also refuses to create the config directory under another user's directory (for example during `rakitra login`), with the same hint, so no root-owned file is left in that home.

### Members

[ADR 0058](adr/0058-rbac.md). What the roles allow is in [authorization](04-security.md#authorization).

- `rakitra member list <project>` lists who holds a role in the project or one of its environments (`USERNAME  ROLE  ENVIRONMENT`, `all` for the whole project). With `--environment <name>` it lists that environment's only.
- `rakitra member add <project> <username> --role viewer|developer|admin [--environment <name>]` gives the role, in place of the one held on the same place. `rakitra member remove <project> <username> [--environment <name>]` takes it back. Both need sudo mode, so the CLI asks for the caller's password again.
- These take an owner or an admin of the place. With `--json`, `list` and `add` print the API response as it is, and `remove` prints nothing.

### API tokens

[ADR 0059](adr/0059-api-tokens.md).

- `rakitra token create <name> --project <project> [--access read|write] [--expires <days>]` makes a token (`read` and 90 days by default) and prints it once. It needs sudo mode, so the CLI asks for the password again. With `--json` it prints the API response, token included.
- `rakitra token list` lists your tokens (`NAME  PROJECT  ACCESS  EXPIRES (UTC)  LAST USED (UTC)`). `rakitra token delete <name>` removes one at once.
- When `RAKITRA_TOKEN` is set and not empty, every command that calls the API sends it in place of the stored session, to the remote the command would use. A value that is not an API token is refused (code 2), never skipped in favour of the session. `login`, `logout` and `remote` do not use it.

### Sessions

[ADR 0009](adr/0009-api-authentication.md)

- `rakitra session show` shows the session stored for the remote: id, user, source, user agent (`none` if there is none), creation, last use, expiry and sudo mode limit (`never` if never), all in UTC.
- `rakitra session list` lists all the caller's valid sessions, most recently used first (`ID  CURRENT  SOURCE  LAST SEEN (UTC)  EXPIRES (UTC)`); `CURRENT` is `yes` for the session the command uses.
- `rakitra session revoke <id>` ends one of the caller's sessions without confirmation. The id is checked to be a version 7 UUID before sending (code 2); a session that does not exist or belongs to someone else exits with code 5. If the revoked session is the stored one, the CLI forgets its token and says the caller is logged out.
- Sessions belong to logged-in users: root on the emergency path has none and gets `401` with a `rakitra login` hint. With `--json`, `show` and `list` print the API response as it is, and a successful `revoke` prints nothing.

### Audit

[ADR 0009](adr/0009-api-authentication.md)

- `rakitra audit list [--after SEQ] [--limit N]` shows audit events, oldest first, starting after event number `SEQ` (default 0, from the start), at most `N` (1 to 1,000, default 100): `SEQ  TIME (UTC)  ACTOR  ACTION  TARGET  SOURCE`, with `-` for an event without a target. Values out of range exit with code 2 before anything is sent.
- `rakitra audit export [--after SEQ]` prints every event as one line of JSON, oldest first, with the fields of the API. It reads the log a page at a time and writes each page as it arrives. It takes only what retention has not removed ([ADR 0007](adr/0007-audit-retention.md)), so export more often than the retention period to keep a full copy.
- `rakitra backup run|schedule|unschedule --rakitra` backs up Rakitra's own database (owner only); `rakitra backup list` shows its schedule under the backups.
- A full page ends with a hint on stderr for the next page (`rakitra audit list --remote <remote> --after <last seq>`, plus `--limit` if given), so stdout contains only the table. With `--json`, the API response is printed as it is, without the hint.

### Bridge

[ADR 0016](adr/0016-cli.md#transport)

- `rakitra bridge` runs on the server, usually started by `ssh <host> rakitra bridge` from a laptop. It connects stdin and stdout to the API socket `/run/rakitra/rakitrad/api.sock`. It reads the boundaries of each request on stdin (head at most 16 KiB, then `Content-Length` or chunked), opens a new connection for that request and forwards it unchanged; a malformed request makes the bridge exit with code 1 ([amendment 4.3b](adr/0016-cli.md#amendment-43b)). A request that asks to switch protocols (the terminal) is the last one of a bridge: once `rakitrad` answers `101`, bytes go both ways until it closes.
- The bridge has no rights beyond those of the user who logged in through ssh, and `rakitrad` sees it as an ordinary local connection from that user: members of the `rakitra` group still have to `rakitra login`, and ssh as root gets the same root emergency path as root working on the server. The socket path is fixed and cannot be changed by argument or env var.
- The end of stdin does not cut off a response being sent. The bridge finishes when stdin ends, between requests or in the middle of one. A connection `rakitrad` closes without a response makes the bridge exit with code 1. Each piece of a response is flushed to stdout at once.
- A socket that does not exist or cannot be opened, and a closed stdout, make the bridge exit with code 1 and an error on stderr (with `--json`, error code `transport_failed`). Stdout never contains anything except bytes from `rakitrad`.

## Name and value rules

User input is checked with the same rules in the CLI, TUI, web UI, API and `rakitra.toml`, because all of them parse it with the same types in `rakitra-core`. Error messages name the broken rule but do not repeat the rejected value.

**Project, environment and app names**

- Only lowercase `a-z`, digits `0-9` and `-`. Must start with a letter, not end with `-`, and contain no `--`.
- Uppercase letters are rejected, not silently changed: `Web` is an error, not another spelling of `web`. So each name has exactly one spelling.
- Length: app names 1 to 29 characters, because an app runs as the Linux user `rk-<app>` and Linux usernames are at most 32 characters. Project and environment names 1 to 63 characters.

**Usernames** (login names)

- Same rules as project, environment and app names, with 1 to 32 characters like Linux usernames. They cannot contain `:`, so a username is safe to use as an account label in authenticator apps.
- `rakitrad` and `root` are reserved, because Rakitra uses them as actors in the audit log.

**Hostnames (app domains)**

- ASCII only. Internationalised domain names are entered in punycode (`xn--…`) and stored as they are. Rakitra does not convert Unicode, so two names that only *look* alike (homoglyphs) are never treated as the same.
- Each label is 1 to 63 letters, digits and `-`, not starting or ending with `-`. A label with `--` in the third and fourth position may only be punycode (`xn--`).
- At most 253 characters in total, at least two labels (`localhost` is rejected), and the last label may not be all digits (an IP address is not a hostname). Underscores, ports, paths and other characters are rejected.
- Uppercase is converted to lowercase and a trailing dot is removed: `Example.COM.` is stored as `example.com`.

**Wildcards**

- Only `*.` followed by a valid hostname, for example `*.example.com`. `*` stands for exactly one label and only in the leftmost position. `*.*.example.com`, `app.*.example.com` and `*.com` are rejected.
- A wildcard needs a DNS-01 challenge. That requirement is checked when the domain is added, not when the name is parsed.
- An app domain is written as a hostname or a wildcard. Text starting with `*.` is read as a wildcard, anything else as a hostname. `example.com` and `*.example.com` are different domains and can be used together.

**App ports**

- Ports Rakitra allocates to apps on `127.0.0.1` are always in the range 20000 to 29999 ([runtime](02-runtime.md#native-systemd-or-openrc)).
- Written as plain numbers: no `+` sign, spaces, leading zeros or other notation.

**Paths inside a release** (for example the build output folder of a static site)

- Relative to the release directory, not starting with `/`. Separated by `/`, without empty components (`//` or a trailing `/`) and without `.` or `..` components.
- No control characters (NUL, newline, tab and the like). Each component is at most 255 bytes, the whole path at most 1,024 bytes.
- The text is read as it is: `%2e%2e` is a file name, not `..`. Symlinks inside a release are checked when the file is opened, not from the path text.

**Start command arguments**

- Each argument is 1 to 4,096 bytes without control characters (NUL, newline, tab and the like). At most 64 arguments.
- Written literally, without a shell: `$HOME`, `~`, `*` and quotes have no special meaning.

**Env var names**

- ASCII letters, digits and `_`, not starting with a digit, 1 to 128 characters. Case sensitive: `API_KEY` and `api_key` are two variables.
- `PORT` and all names starting with `RAKITRA_` are set by Rakitra and cannot be set by users.

**Memory**

- A whole number followed by `K`, `M` or `G`, in powers of 1024 (the same as systemd), for example `256M`. Range 16M to 1024G.
- Rejected: no unit (`512`), decimals (`0.5G`), other units or lowercase (`512MB`, `512m`) and spaces (`512 M`).
- Displayed with the largest unit that fits: `1024M` is shown as `1G`.

**CPU**

- A whole percentage of one core, the same as systemd's `CPUQuota`: `50%` is half a core, `200%` two cores. Range `1%` to `10000%`.

## TUI (`ratatui`)

In development (Phase 2). `rakitra tui` runs in the terminal, on the server (over the local socket) or from a laptop (over any remote), with the same login and re-authentication as the other commands ([ADR 0057](adr/0057-terminal-ui.md)).

| Page | Opened with | Shows and does |
|---|---|---|
| Apps | start | Every app with status, CPU, memory and last deployment. `d` deploys. |
| App | `enter` on an app | Tabs for the log, deployments, releases, domains, env vars and connections. `enter` on a deployment follows its build output, on a release rolls back to it, on an env var shows its value. |
| Panel | `p` | The panel's address and whether it is public or private; switches both. |
| Databases | `b` | Every managed database with its engine, runtime, state and attached apps. `x` deletes one. |
| Backups | `enter` on a database, or `o` on Databases | The backups, the schedule and the last restore. `b` backs up now; `enter` on a stored backup of a database restores it. `o` shows every backup and Rakitra's own database (owner). |
| Members | `m` on an app | Who holds a role in the app's project or one of its environments; gives and takes roles. |
| Users | `u` | For an owner: add and remove users, set a password, sign a user out everywhere and reset a second factor. |
| Account | `a` | Your API tokens (make and delete; a new token is shown once) and passkeys (remove; they are added in the web panel). |
| Servers | `v` | Every server. |
| Server | `enter` on a server | The server management level, and tabs for containers, pods, images, volumes, networks, services, secrets and configs. `g` switches between Podman and Docker. Start, stop, restart and remove; pull and prune images; create volumes and networks; enable and disable services; set secrets and configs. `enter` on a container or service follows its log, on a config shows its value. |

The keys of the page shown are listed at the bottom. Whatever stops or removes something asks first. What the server management level does not allow is refused by the server, and the answer is shown.

Creating projects, apps, containers, pods and stacks, building and pushing images, registry logins, Git sources, DNS providers, manual certificates, your own sessions, the audit log, creating and attaching databases, backup schedules and the backup storage stay in the CLI and the web UI. A shell in a container is `rakitra terminal`.

The TUI uses the same semantic tokens as the web UI ([07-web-ui-design](07-web-ui-design.md#tui)): status is always shown as label plus colour and stays readable on a 16 colour terminal.

## Web UI

In development (Phase 2). SvelteKit with `adapter-static`, embedded in the `rakitrad` binary ([ADR 0054](adr/0054-web-ui-delivery.md)). Design details are in [07-web-ui-design](07-web-ui-design.md).

In public mode the pages are on the panel domain. While the panel is private, forward the local socket over SSH and open `http://localhost:8080`:

```
ssh -L 127.0.0.1:8080:/run/rakitra/rakitrad/api.sock user@server
```

The SSH user must be in the `rakitra` group. `api.sock` answers only to local names in `Host` and `Origin`.

The Databases page lists, creates, attaches and deletes databases, and on one database it backs up, schedules and restores. The Backups page (owner) sets the storage, backs up Rakitra's own database and lists every backup.

Pages: server overview, projects with apps and databases, deployments (live build logs), domains and SSL, env and secrets, backups, servers, users and access, VPN devices, audit log and settings.

## Config as code (optional)

`rakitra.toml` at the root of the application source. The schema in effect since step 3.4d ([ADR 0013](adr/0013-rakitra-toml.md)):

```toml
[app]
build = "auto"                        # auto (default) | node | go | binary | static
start = "node dist/server.js"         # or an array: ["bin/server", "--mode", "prod"]

[node]                                # node type only
version = "22"                        # a range like engines.node; must match a pinned version, not empty
run_build = true                      # npm run build; default: yes if there is a build script

[go]                                  # go type only
package = "cmd/api"                   # a main package; each name starts with a letter or digit, no ..
```

- All tables and keys are optional; an empty file is the same as no file.
- A container app built from its source reads only `[container] dockerfile = "docker/Dockerfile"`, a path inside the source (default `Dockerfile`). Any other table is refused for it, and `[container]` is refused for a native app. What relaxes the sandbox of a container is set through the API and CLI, never in this file.
- `start` runs without a shell. A string is split on spaces (quotes and backslashes are rejected; use an array for arguments with spaces). The programs `node` and `npm` belong to the Node toolchain; any other program is a path inside the release (put a release program named `node` in a directory, for example `bin/node`). At most 64 arguments and 8 KiB.
- The `binary` type is available only through this file: the source contains a prebuilt program that is copied into the release without a build, and `start` must name a regular executable file in the source.
- `[healthcheck] path = "/health"` makes a deployment check the app with a `GET` on that path instead of only connecting to its port ([ADR 0021](adr/0021-zero-downtime-deploy.md)). The path starts with `/`, is at most 256 bytes, and contains only letters, digits and `/ . _ - ~`. The check sends `Host: 127.0.0.1:<port>`, so an app that filters `Host` must accept that value for this path. Not used for the `static` type.

The file is parsed with `deny_unknown_fields`: a misspelled key produces an error pointing at its line and column instead of being silently ignored. Other keys from the early design (`runtime`, `port`, `[resources]`, `[[domains]]`) will be added by amending ADR 0013 in the milestone of their feature; until then they are rejected.
