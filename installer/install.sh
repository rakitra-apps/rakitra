#!/bin/sh
# Installs Rakitra on a Debian or Ubuntu host with systemd, or on Alpine with OpenRC, as the one line
#
#   curl -fsSL https://get.rakitra.app | sh
#
# or, to pick a version or keep the services stopped,
#
#   curl -fsSL https://get.rakitra.app | sh -s -- --version 0.2.0 --no-start
#
# What it does, in this order, and stops at the first step that fails:
#
#   1. checks the host: root, systemd, a supported distro and CPU;
#   2. downloads the release archive, SHA256SUMS and its cosign bundle;
#   3. verifies SHA256SUMS against the signature the release workflow made
#      (cosign, keyless: the certificate must name this repository's
#      release.yml at the tag), then the archive against SHA256SUMS;
#   4. unpacks the archive after checking that no path leaves it;
#   5. runs packaging/install-files.sh from the verified archive.
#
# Nothing from the archive runs before step 3 has passed, and a host where
# step 3 cannot be done is refused, never installed unverified. cosign is
# downloaded here too, against the SHA-256 pinned below, so the host needs
# none of its own.
#
# To make a host a worker of an existing installation, run on that host
#
#   curl -fsSL https://get.rakitra.app | sh -s -- join https://panel.example.com --name worker-a
#
# It does the five steps above for a worker (no master key, rakitra-agent
# instead of rakitrad), then asks for the token `rakitra server add` printed,
# without echo, and runs `rakitra join` as the user of the agent. The token
# can also be given as RAKITRA_JOIN_TOKEN, for scripts; it is never an
# argument, so no process list shows it. --no-start lays the files out and
# neither joins nor starts anything.
#
# --containers also installs rootless Podman, for apps that run in a
# container (on Alpine also the tun module). Docker is never installed.
#
# For tests and air-gapped hosts only (they change what is trusted, so set
# them only as root and on purpose):
#   RAKITRA_BASE_URL    where releases are (default: GitHub); needs --version
#   RAKITRA_COSIGN      a cosign binary to use instead of the pinned download
#   RAKITRA_OS_RELEASE  the os-release file to read (default /etc/os-release)
#   --root DIR          lay the files out under DIR, changing nothing else
set -eu

umask 022

repo=rakitra-apps/rakitra
default_base=https://github.com/$repo/releases/download
issuer=https://token.actions.githubusercontent.com
cosign_version=v3.1.6
# sha256 of cosign-linux-<arch> in cosign's own cosign_checksums.txt.
cosign_sha256_amd64=318a99ade4156a0c4113aa983b46c0a0830fa7896a096c63121ee47b610a94c6
cosign_sha256_arm64=bbb2ebc765f483cf9fac42da8763dddc2b55b350ee12ea0c44a520a6d6d52334

say() {
    echo "rakitra: $*"
}

die() {
    echo "rakitra: $*" >&2
    exit 1
}

version=''
root=''
start=''
containers=''
action=install
address=''
join_name=''

while [ $# -gt 0 ]; do
    case $1 in
    install) action=install; shift ;;
    join) action='join'; shift ;;
    --version)
        [ $# -ge 2 ] || die "--version needs a version, such as 0.2.0"
        version=$2
        shift 2
        ;;
    --root)
        [ $# -ge 2 ] || die "--root needs a directory"
        root=$2
        shift 2
        ;;
    --containers)
        containers=--containers
        shift
        ;;
    --no-start)
        start=--no-start
        shift
        ;;
    --name)
        [ $# -ge 2 ] || die "--name needs the name given to 'rakitra server add'"
        join_name=$2
        shift 2
        ;;
    https://*)
        if [ "$action" != join ] || [ -n "$address" ]; then
            die "unexpected argument: $1"
        fi
        address=$1
        shift
        ;;
    *) die "unknown argument: $1" ;;
    esac
done

if [ "$action" = join ]; then
    [ -n "$address" ] || die "join needs the panel's address: join https://panel.example.com --name worker-a"
    [ -n "$join_name" ] || die "join needs --name, the name given to 'rakitra server add'"
    case $join_name in
    '' | *[!a-z0-9-]*) die "the name has lowercase letters, digits and hyphens only" ;;
    esac
else
    [ -z "$address$join_name" ] || die "an address and --name are for 'join'"
fi

case $version in
'' | [0-9]*.[0-9]*.[0-9]*) ;;
*) die "the version must look like 0.2.0" ;;
esac
# Digits and dots only, so the version is safe in a URL and in a file name.
case $version in
*[!0-9.]*) die "the version must look like 0.2.0" ;;
esac

# 1. The host.
if [ -z "$root" ]; then
    [ "$(id -u)" -eq 0 ] || die "run this as root (for example: curl -fsSL https://get.rakitra.app | sudo sh)"
fi

os_release=${RAKITRA_OS_RELEASE:-/etc/os-release}
[ -r "$os_release" ] || die "cannot read $os_release: the distro is unknown"
# Read the two fields as text; the file is never run as a script.
field() {
    sed -n "s/^$1=//p" "$os_release" | head -n 1 | tr -d "\"'"
}
distro=$(field ID)
distro_version=$(field VERSION_ID)
case "$distro $distro_version" in
"debian 12" | "debian 13" | "ubuntu 22.04" | "ubuntu 24.04") init=systemd ;;
"alpine 3.25" | "alpine 3.25."*) init=openrc ;;
*) die "unsupported distro '$distro $distro_version': Debian 12 and 13, Ubuntu 22.04 and 24.04 and Alpine 3.25 are supported" ;;
esac
# The init system the distro uses must be the one running, or the services
# would install fine and never start.
if [ -z "$root" ]; then
    if [ "$init" = systemd ]; then
        [ -d /run/systemd/system ] || die "this host does not run systemd"
    else
        [ -d /run/openrc ] || die "this host does not run OpenRC"
    fi
fi

case $(uname -m) in
x86_64 | amd64)
    arch=x86_64
    cosign_arch=amd64
    cosign_sha256=$cosign_sha256_amd64
    ;;
aarch64 | arm64)
    arch=aarch64
    cosign_arch=arm64
    cosign_sha256=$cosign_sha256_arm64
    ;;
*) die "unsupported CPU $(uname -m): x86_64 and aarch64 are supported" ;;
esac

for tool in curl tar sha256sum mktemp awk grep; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is needed and not installed"
done

base=${RAKITRA_BASE_URL:-$default_base}

# Downloads $1 to $2, over HTTPS only (redirects too), at most $3 bytes.
fetch() {
    proto='=https'
    case $1 in
    file://*) proto='=file' ;;
    esac
    curl --fail --silent --show-error --location \
        --proto "$proto" --proto-redir '=https' --tlsv1.2 \
        --connect-timeout 20 --max-time 600 --max-filesize "$3" \
        --retry 5 --retry-delay 3 --retry-all-errors \
        --output "$2" -- "$1" || die "cannot download $1"
}

# Without a version, the latest release.
if [ -z "$version" ]; then
    [ -z "${RAKITRA_BASE_URL:-}" ] || die "--version is needed with RAKITRA_BASE_URL"
    latest=$(curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
        --connect-timeout 20 --max-time 60 --output /dev/null \
        --retry 5 --retry-delay 3 --retry-all-errors \
        --write-out '%{url_effective}' -- "https://github.com/$repo/releases/latest") ||
        die "cannot find the latest release"
    version=${latest##*/v}
    case $version in
    '' | *[!0-9.]* | .* | *.) die "cannot read a version from $latest" ;;
    esac
fi

name=rakitra-$version-$arch-linux-musl
work=$(mktemp -d "${TMPDIR:-/tmp}/rakitra-install.XXXXXX")
cleanup() {
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP

# 2. The downloads.
say "installing Rakitra $version for $arch on $distro $distro_version"
release_url=$base/v$version
fetch "$release_url/SHA256SUMS" "$work/SHA256SUMS" 1048576
fetch "$release_url/SHA256SUMS.sigstore.json" "$work/SHA256SUMS.sigstore.json" 1048576
fetch "$release_url/$name.tar.gz" "$work/$name.tar.gz" 209715200

# 3. The signature, then the archive.
if [ -n "${RAKITRA_COSIGN:-}" ]; then
    cosign=$RAKITRA_COSIGN
    [ -x "$cosign" ] || die "$cosign is not an executable"
else
    cosign=$work/cosign
    fetch "https://github.com/sigstore/cosign/releases/download/$cosign_version/cosign-linux-$cosign_arch" \
        "$cosign" 268435456
    [ "$(sha256sum <"$cosign" | awk '{print $1}')" = "$cosign_sha256" ] ||
        die "the cosign download does not match its pinned checksum"
    chmod 0755 "$cosign"
fi

identity=https://github.com/$repo/.github/workflows/release.yml@refs/tags/v$version
"$cosign" verify-blob \
    --bundle "$work/SHA256SUMS.sigstore.json" \
    --certificate-identity "$identity" \
    --certificate-oidc-issuer "$issuer" \
    "$work/SHA256SUMS" >/dev/null 2>&1 ||
    die "the signature of SHA256SUMS is not valid for release v$version: nothing was installed"

# The line for the archive, exactly one, and its hash.
expected=$(awk -v file="$name.tar.gz" '$2 == file { print $1 }' "$work/SHA256SUMS")
case $expected in
*[!0-9a-f]* | '') die "SHA256SUMS does not list $name.tar.gz once" ;;
esac
[ "${#expected}" -eq 64 ] || die "SHA256SUMS does not list $name.tar.gz once"
actual=$(sha256sum <"$work/$name.tar.gz" | awk '{print $1}')
[ "$actual" = "$expected" ] || die "$name.tar.gz does not match SHA256SUMS: nothing was installed"
say "signature and checksum verified"

# 4. The unpacking: only paths inside the archive's own directory.
tar -tzf "$work/$name.tar.gz" >"$work/list" || die "$name.tar.gz is not a readable archive"
while IFS= read -r path; do
    case $path in
    "$name"/* | "$name/") ;;
    *) die "the archive holds a path outside $name/: $path" ;;
    esac
    case /$path/ in
    */../*) die "the archive holds a path with '..': $path" ;;
    esac
done <"$work/list"
mkdir "$work/release"
tar -xzf "$work/$name.tar.gz" -C "$work/release" --no-same-owner ||
    die "cannot unpack $name.tar.gz"

# 5. The files, services and master key.
set -- --release "$work/release/$name" --init "$init"
[ -z "$root" ] || set -- "$@" --root "$root"
[ -z "$start" ] || set -- "$@" "$start"
[ -z "$containers" ] || set -- "$@" "$containers"
[ "$action" != join ] || set -- "$@" --role worker
sh "$work/release/$name/packaging/install-files.sh" "$@"

# 6. For a worker: the token, the join, and the agent.
if [ "$action" = join ] && [ -z "$root" ] && [ -z "$start" ]; then
    token=${RAKITRA_JOIN_TOKEN:-}
    if [ -z "$token" ]; then
        { : </dev/tty; } 2>/dev/null || die "no terminal to ask the token on: set RAKITRA_JOIN_TOKEN"
        # The echo comes back and the work directory goes, however this ends
        # (the INT/TERM/HUP trap above turns a signal into an exit).
        trap 'stty echo </dev/tty 2>/dev/null || true; cleanup' EXIT
        printf 'Join token: ' >/dev/tty
        stty -echo </dev/tty
        IFS= read -r token </dev/tty || token=''
        stty echo </dev/tty
        echo >/dev/tty
        trap cleanup EXIT
    fi
    [ -n "$token" ] || die "no token given"
    say "joining $address as $join_name"
    if [ "$init" = openrc ]; then
        as_rakitrad='su-exec rakitrad:rakitrad'
    else
        as_rakitrad='runuser -u rakitrad --'
    fi
    # shellcheck disable=SC2086 # the two commands above are word lists
    printf '%s\n' "$token" |
        $as_rakitrad /usr/local/bin/rakitra join "$address" --name "$join_name" --no-input ||
        die "the join failed; the files stay installed, run the same command again with a new token"
    unset token
    if [ "$init" = openrc ]; then
        rc-service rakitra-agent restart
    else
        systemctl restart rakitra-agent.service
    fi
    say "rakitra-agent is running"
fi
say "done"
