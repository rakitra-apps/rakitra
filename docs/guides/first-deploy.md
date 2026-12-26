# First deploy

This guide takes an app from source code to a live HTTPS domain. It assumes Rakitra is [installed](installation.md) and you have run `rakitra login`.

## 1. Create a project, an environment and an app

```sh
rakitra project create shop
rakitra environment create shop production
rakitra app create web -p shop -e production --memory 256M
```

`--memory` and `--cpu` (percent of one core) are optional.

## 2. Choose the source

**From a Git repository:**

```sh
rakitra git set web https://github.com/you/shop.git --branch main
rakitra git token set web      # private repositories only; the token is never shown
rakitra deploy web
```

**From a directory on your computer** (at most 512 MiB once packed; `.git` is left out):

```sh
rakitra deploy web --dir .
```

Rakitra detects the project type (Node.js, Go, binary or static). To set it yourself, add `rakitra.toml` at the root of the source ([ADR 0013](../adr/0013-rakitra-toml.md)):

```toml
[app]
build = "node"
start = "node dist/server.js"

[healthcheck]
path = "/health"
```

Your app must listen on the port given in the `PORT` environment variable. Traffic moves to a new release only after that release is healthy.

## 3. Watch the deployment

```sh
rakitra deployment list web
rakitra deployment show <id>
rakitra logs web -f
```

## 4. Set environment variables and secrets

```sh
rakitra env set web DATABASE_URL           # prompts for the value without echo
rakitra env set web LOG_LEVEL=info
rakitra env set web TLS_KEY --from-file key.pem
rakitra env list web
rakitra deploy web                         # changes apply on the next deploy
```

> Do not pass secrets as command arguments. Arguments show up in your shell history and in the process list.

## 5. Add a domain with HTTPS

Point the domain's DNS record at the server, then:

```sh
rakitra domain add web shop.example.com
rakitra domain list web
```

The certificate is issued automatically. If the certificate column says `disabled`, run `sudo rakitra acme enable` on the server once. A wildcard domain (`*.example.com`) needs a DNS provider first:

```sh
rakitra dns add cf --kind cloudflare     # prompts for the credential without echo
rakitra domain add web '*.example.com'
```

## 6. Deploy on push, and roll back

```sh
rakitra git webhook create web       # the secret is shown only once
rakitra release list web
rakitra rollback web                 # back to the previous release that was live
```

## Next steps

- Something failed: see [troubleshooting](troubleshooting.md).
- How deployments work: see [runtime](../02-runtime.md).
