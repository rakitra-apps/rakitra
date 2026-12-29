# Terminal UI

`rakitra tui` shows your apps and servers full screen in a terminal. It runs on the server, or from your computer over a remote you signed in to with `rakitra login`.

```sh
rakitra tui
rakitra --remote prod tui
```

Set `NO_COLOR` to turn colour off. The keys of the current page are listed at the bottom.

| Key | Does |
|---|---|
| `↑` `↓` or `k` `j` | Move |
| `enter` | Open the selected row |
| `tab`, `←` `→` or a number | Change tab |
| `esc` | Go back |
| `r` | Refresh |
| `d` | Deploy the selected app |
| `p` | Open the panel page, from the app list |
| `v` | Open the server list, from the app list |
| `q` or `Ctrl-C` | Quit |

On a server page, `s`, `t` and `e` start, stop and restart a container, pod or service, `x` removes, `a` adds, `P` prunes images, volumes or networks, `g` switches between Podman and Docker, and `o` and `f` enable and disable a service at boot. Anything that stops or removes something asks first.

Creating projects, apps, containers and stacks, building and pushing images, Git sources, DNS providers, users and the audit log are done with the [command line](../06-interfaces.md#cli) or the [web UI](web-ui.md). A shell inside a container is `rakitra terminal`.
