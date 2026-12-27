#!/bin/sh
# Checks the packaging without touching the host: the shell scripts parse
# (and pass shellcheck when it is installed), the layout comes out as
# expected under a scratch root, no placeholder is left in a unit, and
# systemd accepts the units. Run by `just packaging`.
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT INT TERM

fail() {
    echo "packaging check: $*" >&2
    exit 1
}

for script in "$here/install-files.sh" "$here/check.sh"; do
    sh -n "$script" || fail "$script does not parse"
done
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck "$here/install-files.sh" "$here/check.sh"
fi

# A release as install-files.sh finds it: binaries beside packaging/.
release=$scratch/release
mkdir -p "$release"
for binary in rakitrad rakitra-helper rakitra-proxy rakitra rakitra-run; do
    printf '#!/bin/sh\n' >"$release/$binary"
done
cp -R "$here" "$release/packaging"

root=$scratch/root
"$here/install-files.sh" --release "$release" --root "$root" >/dev/null

for file in \
    usr/local/libexec/rakitra/rakitrad usr/local/libexec/rakitra/rakitra-helper \
    usr/local/libexec/rakitra/rakitra-proxy usr/local/bin/rakitra \
    usr/lib/sysusers.d/rakitra.conf usr/lib/tmpfiles.d/rakitra.conf \
    etc/rakitra/keys/master-1.key \
    etc/systemd/system/rakitra-helper.service etc/systemd/system/rakitra-proxy.service \
    etc/systemd/system/rakitrad.service etc/systemd/system/rakitra-agent.service \
    etc/systemd/system/rakitra-firewall.service \
    etc/systemd/system/rakitra-connections.service; do
    [ -f "$root/$file" ] || fail "$file was not laid out"
done
[ "$(wc -c <"$root/etc/rakitra/keys/master-1.key")" -eq 32 ] || fail "the master key is not 32 bytes"
[ "$(stat -c %a "$root/etc/rakitra/keys/master-1.key")" = 600 ] || fail "the master key is not 0600"
[ "$(stat -c %a "$root/etc/rakitra/keys")" = 700 ] || fail "the key directory is not 0700"

if grep -n '@[A-Z_]*@' "$root"/etc/systemd/system/*.service; then
    fail "a placeholder is left in a unit"
fi
grep -q '^LoadCredential=master-1.key:' "$root/etc/systemd/system/rakitrad.service" ||
    fail "rakitrad.service does not load the master key"

# A worker: the agent unit, no master key, the agent state directory made.
worker=$scratch/worker
"$here/install-files.sh" --release "$release" --root "$worker" --role worker >/dev/null
[ -f "$worker/etc/systemd/system/rakitra-agent.service" ] || fail "a worker has no agent unit"
[ ! -e "$worker/etc/rakitra/keys" ] || fail "a worker got a key directory"
grep -q -- '--role agent' "$worker/etc/systemd/system/rakitra-agent.service" ||
    fail "rakitra-agent.service does not run the agent role"
grep -q '^d /var/lib/rakitra-agent  *0700  *rakitrad ' "$here/tmpfiles.d/rakitra.conf" ||
    fail "tmpfiles.d does not make the agent's state directory"
# The helper takes env files from where the role's caller stages them.
grep -q -- '--env-staging-dir /var/lib/rakitra/env-staging$' "$root/etc/systemd/system/rakitra-helper.service" ||
    fail "a main server's helper does not read rakitrad's staged env files"
grep -q -- '--env-staging-dir /var/lib/rakitra-agent/env-staging$' "$worker/etc/systemd/system/rakitra-helper.service" ||
    fail "a worker's helper does not read the agent's staged env files"
openrc_worker=$scratch/openrc-worker
"$here/install-files.sh" --release "$release" --root "$openrc_worker" --init openrc --role worker >/dev/null
grep -q -- '--env-staging-dir /var/lib/rakitra-agent/env-staging"$' "$openrc_worker/etc/init.d/rakitra-helper" ||
    fail "an OpenRC worker's helper does not read the agent's staged env files"
# An upgrade without --role keeps it a worker, though no service was enabled.
"$here/install-files.sh" --release "$release" --root "$worker" >/dev/null
[ ! -e "$worker/etc/rakitra/keys" ] || fail "upgrading a worker without --role made it a main server"
if "$here/install-files.sh" --release "$release" --root "$worker" --role main >/dev/null 2>&1; then
    fail "a worker became a main server"
fi
if "$here/install-files.sh" --release "$release" --root "$scratch/bad" --role boss >/dev/null 2>&1; then
    fail "an unknown role was accepted"
fi

# checkpath is on PATH only inside openrc-run, so the installer must not ask
# for it: every real Alpine install would stop there.
grep -q 'for tool in .*checkpath' "$here/install-files.sh" && fail "install-files.sh looks for checkpath on PATH"

# OpenRC: scripts instead of units, no placeholder left, and the key is
# rakitrad's own file because there is no credential to hand it over.
alpine=$scratch/alpine
"$here/install-files.sh" --release "$release" --root "$alpine" --init openrc >/dev/null
for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent rakitra-firewall rakitra-connections; do
    [ -x "$alpine/etc/init.d/$name" ] || fail "etc/init.d/$name was not laid out"
    head -n 1 "$alpine/etc/init.d/$name" | grep -q '^#!/sbin/openrc-run$' || fail "$name has no openrc-run shebang"
    sh -n "$alpine/etc/init.d/$name" || fail "$name does not parse"
done
[ -x "$alpine/usr/local/libexec/rakitra/rakitra-run" ] || fail "OpenRC got no rakitra-run"
[ ! -e "$alpine/etc/systemd" ] || fail "OpenRC got systemd units"
if grep -n '@[A-Z_]*@' "$alpine"/etc/init.d/rakitra*; then
    fail "a placeholder is left in an OpenRC script"
fi
grep -q -- '--key-dir /etc/rakitra/keys' "$alpine/etc/init.d/rakitrad" || fail "rakitrad does not read the key directory"
[ "$(stat -c %a "$alpine/etc/rakitra/keys/master-1.key")" = 400 ] || fail "the OpenRC master key is not 0400"
grep -q 'checkpath -d -m 2750 -o rakitrad:rakitra /run/rakitra/rakitrad' "$alpine/etc/init.d/rakitra-helper" ||
    fail "the helper script does not make the API socket directory"
if "$here/install-files.sh" --release "$release" --root "$scratch/badinit" --init runit >/dev/null 2>&1; then
    fail "an unknown init system was accepted"
fi

# Container apps work with OpenRC too. With --root no package is installed.
"$here/install-files.sh" --release "$release" --root "$scratch/alpine-containers" --init openrc --containers >/dev/null 2>&1 ||
    fail "--containers was refused with OpenRC"

# Running it again keeps the key.
before=$(cksum <"$root/etc/rakitra/keys/master-1.key")
"$here/install-files.sh" --release "$release" --root "$root" >/dev/null
[ "$before" = "$(cksum <"$root/etc/rakitra/keys/master-1.key")" ] || fail "a second run replaced the master key"

# A truncated release is refused.
rm "$release/rakitra-proxy"
if "$here/install-files.sh" --release "$release" --root "$scratch/other" >/dev/null 2>&1; then
    fail "a release without rakitra-proxy was accepted"
fi

# The proxy's state sits below a directory of root's, which the proxy cannot
# open to other users: that is what keeps a setuid file there out of reach.
[ "$(stat -c %a "$alpine/var/lib/rakitra-proxy")" = 750 ] || fail "the proxy's state parent is not 0750"
[ "$(stat -c %a "$alpine/var/lib/rakitra-proxy/state")" = 700 ] || fail "the proxy's state is not 0700"
grep -q '^d /var/lib/rakitra-proxy  *0750  *root ' "$here/tmpfiles.d/rakitra.conf" ||
    fail "tmpfiles.d does not give the proxy's state a parent of root's"

# systemd answers openat2 with ENOSYS under RestrictSUIDSGID=, and the proxy
# opens its static sites with openat2: it would never start.
! grep -q '^RestrictSUIDSGID=' "$root/etc/systemd/system/rakitra-proxy.service" ||
    fail "rakitra-proxy.service sets RestrictSUIDSGID, which takes openat2 away"

# No Rakitra service may write a core dump, which would hold its secrets.
for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent; do
    grep -q '^LimitCORE=0$' "$here/systemd/$name.service" || fail "$name.service allows core dumps"
    grep -q '^rc_ulimit=".*-c 0"$' "$here/openrc/$name" || fail "the OpenRC $name allows core dumps"
done

if command -v systemd-analyze >/dev/null 2>&1; then
    # The binaries are only stand-ins: what is checked is the unit syntax.
    mkdir -p "$scratch/bin"
    for binary in rakitrad rakitra-helper rakitra-proxy; do
        printf '#!/bin/sh\n' >"$scratch/bin/$binary"
        chmod +x "$scratch/bin/$binary"
    done
    for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent; do
        sed -e "s|/usr/local/libexec/rakitra|$scratch/bin|" \
            "$root/etc/systemd/system/$name.service" >"$scratch/$name.service"
    done
    # Names of users this host does not have, and credentials it does not
    # hold, are not what is being checked.
    problems=$(systemd-analyze verify --man=no "$scratch"/rakitra-helper.service \
        "$scratch"/rakitra-proxy.service "$scratch"/rakitrad.service "$scratch"/rakitra-agent.service 2>&1 |
        grep -v -E 'Failed to (resolve|look up) user|User .* not found|master-1|credential' || true)
    if [ -n "$problems" ]; then
        echo "$problems" >&2
        fail "systemd-analyze rejects a unit"
    fi
fi
echo "packaging check passed"
