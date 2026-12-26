#!/bin/sh
# Tries install.sh against a release made here, with no network and no real
# cosign: a stand-in accepts only a bundle that says "valid". What is checked
# is that the installer installs a good release and refuses, before anything
# is laid out, every kind of bad one. Run by `just packaging`.
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
top=$(dirname -- "$here")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT INT TERM

fail() {
    echo "installer check: $*" >&2
    exit 1
}

sh -n "$here/install.sh" || fail "install.sh does not parse"
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck "$here/install.sh" "$here/check.sh"
fi

# The stand-in for cosign: valid only for a bundle that says so.
cat >"$scratch/cosign" <<'S'
#!/bin/sh
while [ $# -gt 0 ]; do
    case $1 in
    --bundle) bundle=$2; shift 2 ;;
    *) shift ;;
    esac
done
[ "$(cat "$bundle")" = valid ]
S
chmod +x "$scratch/cosign"

printf 'ID=debian\nVERSION_ID="12"\n' >"$scratch/os-debian"
printf 'ID=ubuntu\nVERSION_ID="22.04"\n' >"$scratch/os-ubuntu"
printf 'ID=alpine\nVERSION_ID=3.25.0\n' >"$scratch/os-alpine"
printf 'ID=alpine\nVERSION_ID=3.20.1\n' >"$scratch/os-alpine-old"
printf 'ID=debian\nVERSION_ID="11"\n' >"$scratch/os-old"
printf 'ID=fedora\nVERSION_ID=40\n' >"$scratch/os-fedora"

case $(uname -m) in
x86_64 | amd64) arch=x86_64 ;;
aarch64 | arm64) arch=aarch64 ;;
*) fail "this check runs on x86_64 or aarch64" ;;
esac

# A release: the stand-in binaries and packaging/, as release.yml makes it.
make_release() { # <version> <dir> <bundle text>
    name=rakitra-$1-$arch-linux-musl
    mkdir -p "$2/v$1" "$scratch/build/$name"
    for binary in rakitrad rakitra-helper rakitra-proxy rakitra rakitra-run; do
        printf '#!/bin/sh\n' >"$scratch/build/$name/$binary"
    done
    cp -R "$top/packaging" "$scratch/build/$name/packaging"
    rm -f "$scratch/build/$name/packaging/check.sh"
    tar -C "$scratch/build" -czf "$2/v$1/$name.tar.gz" "$name"
    (cd "$2/v$1" && sha256sum "$name.tar.gz" >SHA256SUMS)
    printf '%s' "$3" >"$2/v$1/SHA256SUMS.sigstore.json"
}

run() { # <os file> <base> <root> <arguments>...
    os=$1 base=$2 root=$3
    shift 3
    RAKITRA_OS_RELEASE=$os RAKITRA_BASE_URL=file://$base RAKITRA_COSIGN=$scratch/cosign \
        sh "$here/install.sh" --root "$root" --no-start "$@"
}

make_release 9.9.9 "$scratch/good" valid
run "$scratch/os-debian" "$scratch/good" "$scratch/root-good" --version 9.9.9 >/dev/null ||
    fail "a good release was refused"
for file in usr/local/libexec/rakitra/rakitrad usr/local/bin/rakitra etc/systemd/system/rakitrad.service; do
    [ -f "$scratch/root-good/$file" ] || fail "$file was not installed"
done
run "$scratch/os-ubuntu" "$scratch/good" "$scratch/root-ubuntu" --version 9.9.9 >/dev/null ||
    fail "Ubuntu 22.04 was refused"

# A worker: the agent instead of a master key, and nothing is joined or
# started under --root.
run "$scratch/os-debian" "$scratch/good" "$scratch/root-worker" join https://panel.example.com \
    --name edge-1 --version 9.9.9 >/dev/null || fail "a join was refused"
[ -f "$scratch/root-worker/etc/systemd/system/rakitra-agent.service" ] || fail "the agent unit was not installed"
[ ! -e "$scratch/root-worker/etc/rakitra/keys/master-1.key" ] || fail "a worker got a master key"

# Alpine 3.25: OpenRC scripts instead of units, and an OpenRC-owned key.
run "$scratch/os-alpine" "$scratch/good" "$scratch/root-alpine" --version 9.9.9 >/dev/null ||
    fail "Alpine 3.25 was refused"
[ -x "$scratch/root-alpine/etc/init.d/rakitrad" ] || fail "the OpenRC script was not installed"
[ ! -e "$scratch/root-alpine/etc/systemd" ] || fail "Alpine got systemd units"

refused() { # <what> <root> <os> <base> <arguments>...
    what=$1 root=$2 os=$3 base=$4
    shift 4
    if run "$os" "$base" "$root" "$@" >/dev/null 2>&1; then
        fail "$what was accepted"
    fi
    [ ! -e "$root" ] || fail "$what was refused after files were laid out"
}

make_release 9.9.8 "$scratch/badsig" invalid
refused "a release whose signature is not valid" "$scratch/r1" "$scratch/os-debian" "$scratch/badsig" --version 9.9.8

make_release 9.9.7 "$scratch/tampered" valid
printf 'x' >>"$scratch/tampered/v9.9.7/rakitra-9.9.7-$arch-linux-musl.tar.gz"
refused "an archive that does not match SHA256SUMS" "$scratch/r2" "$scratch/os-debian" "$scratch/tampered" --version 9.9.7

make_release 9.9.6 "$scratch/nosums" valid
: >"$scratch/nosums/v9.9.6/SHA256SUMS"
refused "SHA256SUMS without the archive" "$scratch/r3" "$scratch/os-debian" "$scratch/nosums" --version 9.9.6

# An archive whose members leave its directory, signed and listed as good.
mkdir -p "$scratch/escape/v9.9.5" "$scratch/evil/rakitra-9.9.5-$arch-linux-musl"
printf 'x' >"$scratch/evil/outside"
# The name is rewritten while packing: tar itself would drop the "..".
tar -C "$scratch/evil" -czf "$scratch/escape/v9.9.5/rakitra-9.9.5-$arch-linux-musl.tar.gz" \
    --transform "s|^outside|rakitra-9.9.5-$arch-linux-musl/../outside|" \
    "rakitra-9.9.5-$arch-linux-musl" outside
(cd "$scratch/escape/v9.9.5" && sha256sum "rakitra-9.9.5-$arch-linux-musl.tar.gz" >SHA256SUMS)
printf valid >"$scratch/escape/v9.9.5/SHA256SUMS.sigstore.json"
refused "an archive with a path that leaves it" "$scratch/r4" "$scratch/os-debian" "$scratch/escape" --version 9.9.5

refused "Alpine 3.20" "$scratch/r5" "$scratch/os-alpine-old" "$scratch/good" --version 9.9.9
refused "Debian 11" "$scratch/r6" "$scratch/os-old" "$scratch/good" --version 9.9.9
refused "Fedora" "$scratch/r7" "$scratch/os-fedora" "$scratch/good" --version 9.9.9
refused "a version with a path in it" "$scratch/r8" "$scratch/os-debian" "$scratch/good" --version ../9.9.9
refused "a version that is not numeric" "$scratch/r9" "$scratch/os-debian" "$scratch/good" --version 9.9.x
refused "no version with a custom base" "$scratch/r10" "$scratch/os-debian" "$scratch/good"
refused "an unknown argument" "$scratch/r11" "$scratch/os-debian" "$scratch/good" --version 9.9.9 --force
refused "join" "$scratch/r12" "$scratch/os-debian" "$scratch/good" join
refused "a join without a name" "$scratch/r14" "$scratch/os-debian" "$scratch/good" --version 9.9.9 \
    join https://panel.example.com
refused "a join without an address" "$scratch/r15" "$scratch/os-debian" "$scratch/good" --version 9.9.9 \
    join --name edge-1
refused "a join over http" "$scratch/r16" "$scratch/os-debian" "$scratch/good" --version 9.9.9 \
    join http://panel.example.com --name edge-1
refused "a join with a bad name" "$scratch/r17" "$scratch/os-debian" "$scratch/good" --version 9.9.9 \
    join https://panel.example.com --name 'Edge 1'
refused "an install with a join address" "$scratch/r18" "$scratch/os-debian" "$scratch/good" --version 9.9.9 \
    https://panel.example.com

# Without a working cosign nothing is installed: the check fails closed.
if RAKITRA_OS_RELEASE=$scratch/os-debian RAKITRA_BASE_URL=file://$scratch/good \
    RAKITRA_COSIGN=$scratch/missing sh "$here/install.sh" --root "$scratch/r13" \
    --no-start --version 9.9.9 >/dev/null 2>&1; then
    fail "an install without a cosign was accepted"
fi
[ ! -e "$scratch/r13" ] || fail "an install without a cosign laid files out"

# The pinned cosign is downloaded with a size limit: the limit must let the
# real file through. A stand-in curl enforces it against the size of the
# cosign release for this CPU, then hands back bytes the checksum refuses, so
# nothing is installed.
case $arch in
x86_64) cosign_bytes=147143814 ;;
aarch64) cosign_bytes=137823539 ;;
esac
mkdir -p "$scratch/fakebin"
cat >"$scratch/fakebin/curl" <<'S'
#!/bin/sh
limit='' output='' url=''
while [ $# -gt 0 ]; do
    case $1 in
    --max-filesize) limit=$2; shift 2 ;;
    --output) output=$2; shift 2 ;;
    --) url=$2; shift 2 ;;
    *) shift ;;
    esac
done
case $url in
file://*) cp "${url#file://}" "$output" ;;
*/cosign-linux-*)
    [ "$limit" -ge "$COSIGN_BYTES" ] || exit 63
    echo stand-in >"$output"
    ;;
*) exit 6 ;;
esac
S
chmod +x "$scratch/fakebin/curl"
said=$(PATH=$scratch/fakebin:$PATH COSIGN_BYTES=$cosign_bytes RAKITRA_OS_RELEASE=$scratch/os-debian \
    RAKITRA_BASE_URL=file://$scratch/good sh "$here/install.sh" --root "$scratch/r19" \
    --no-start --version 9.9.9 2>&1) && fail "a cosign with the wrong checksum was accepted"
case $said in
*"does not match its pinned checksum"*) ;;
*) fail "the pinned cosign cannot be downloaded: $said" ;;
esac
[ ! -e "$scratch/r19" ] || fail "a bad cosign was refused after files were laid out"

echo "installer check passed"
