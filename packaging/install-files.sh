#!/bin/sh
# Lays a Rakitra release out on a systemd host: the binaries, the users, the
# directories, the master key and the three services (docs/roadmap/fase-1.md,
# step 6.1). It does not download or verify anything: install.sh (6.2) does
# that first, and runs this on the verified, unpacked release.
#
#   install-files.sh [--release DIR] [--root DIR] [--role main|worker] [--no-start]
#
#   --release DIR  the unpacked release (default: the directory above this
#                  script's own, which is how the release archive is laid out)
#   --root DIR     only copy files under DIR, with made-up ids: nothing on the
#                  host changes. For the packaging check (packaging/check.sh)
#   --role ROLE    main (default): rakitrad with its master key; worker: the
#                  agent instead, no master key (ADR 0037)
#   --no-start     lay everything out but do not enable or start the services
#
# It can be run again: users, directories and the master key that exist are
# kept, and binaries and units are replaced.
set -eu

umask 022

die() {
    echo "install-files.sh: $*" >&2
    exit 1
}

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
release=$(dirname -- "$here")
root=''
start=yes
role=main

while [ $# -gt 0 ]; do
    case $1 in
    --release)
        [ $# -ge 2 ] || die "--release needs a directory"
        release=$2
        shift 2
        ;;
    --root)
        [ $# -ge 2 ] || die "--root needs a directory"
        root=$2
        shift 2
        ;;
    --role)
        [ $# -ge 2 ] || die "--role needs main or worker"
        role=$2
        case $role in
        main | worker) ;;
        *) die "--role must be main or worker" ;;
        esac
        shift 2
        ;;
    --no-start)
        start=no
        shift
        ;;
    *) die "unknown argument: $1" ;;
    esac
done

libexec=$root/usr/local/libexec/rakitra
bindir=$root/usr/local/bin
units=$root/etc/systemd/system
sysusers=$root/usr/lib/sysusers.d
tmpfiles=$root/usr/lib/tmpfiles.d
keys=$root/etc/rakitra/keys

for file in rakitrad rakitra-helper rakitra-proxy rakitra; do
    [ -f "$release/$file" ] || die "$release/$file is missing: not an unpacked release"
done
for file in \
    packaging/sysusers.d/rakitra.conf packaging/tmpfiles.d/rakitra.conf \
    packaging/systemd/rakitra-helper.service packaging/systemd/rakitra-proxy.service \
    packaging/systemd/rakitrad.service packaging/systemd/rakitra-agent.service \
    packaging/systemd/rakitra-firewall.service; do
    [ -f "$release/$file" ] || die "$release/$file is missing: not an unpacked release"
done

if [ -z "$root" ]; then
    [ "$(id -u)" -eq 0 ] || die "run this as root"
    # systemd runs the services as PID 1; a container or an OpenRC host would
    # install fine and then never start.
    [ -d /run/systemd/system ] || die "this host does not run systemd (OpenRC hosts come with Alpine support)"
    for tool in systemd-sysusers systemd-tmpfiles systemctl; do
        command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
    done
    # One host is one role: a main server does not become a worker by
    # running this again, because its database and keys would be left behind.
    if [ "$role" = worker ] && systemctl is-enabled --quiet rakitrad.service 2>/dev/null; then
        die "this host runs rakitrad (a main server) and cannot become a worker"
    fi
fi

# Puts $1 at $2 with mode $3, through a temporary name: a running binary
# cannot be written to, but it can be replaced.
put() {
    mkdir -p -- "$(dirname -- "$2")"
    cp -- "$1" "$2.new"
    chmod "$3" "$2.new"
    mv -f -- "$2.new" "$2"
}

echo "binaries"
put "$release/rakitrad" "$libexec/rakitrad" 0755
put "$release/rakitra-helper" "$libexec/rakitra-helper" 0755
put "$release/rakitra-proxy" "$libexec/rakitra-proxy" 0755
put "$release/rakitra" "$bindir/rakitra" 0755

echo "users and directories"
put "$release/packaging/sysusers.d/rakitra.conf" "$sysusers/rakitra.conf" 0644
put "$release/packaging/tmpfiles.d/rakitra.conf" "$tmpfiles/rakitra.conf" 0644
if [ -z "$root" ]; then
    systemd-sysusers rakitra.conf
    systemd-tmpfiles --create rakitra.conf
fi

# The master key (ADR 0008). It is made once and never replaced: a new one
# would make every secret already stored unreadable.
credential=''
if [ "$role" = main ]; then
    mkdir -p -- "$keys"
    chmod 0700 "$keys"
fi
if [ "$role" = worker ]; then
    # A worker holds no master key: its secrets are sealed to its own box key.
    :
elif [ -e "$keys/master-1.cred" ]; then
    credential='LoadCredentialEncrypted=master-1.key:/etc/rakitra/keys/master-1.cred'
elif [ -e "$keys/master-1.key" ]; then
    credential='LoadCredential=master-1.key:/etc/rakitra/keys/master-1.key'
else
    echo "master key"
    (
        umask 077
        if [ -n "$root" ]; then
            head -c 32 /dev/urandom >"$keys/master-1.key"
        elif command -v systemd-creds >/dev/null 2>&1; then
            # Sealed to the TPM2 or the host key; the unsealed copy is only
            # for the owner's backup.
            backup=/root/rakitra-master-1.key
            head -c 32 /dev/urandom >"$backup"
            systemd-creds encrypt --name=master-1.key "$backup" "$keys/master-1.cred"
        else
            head -c 32 /dev/urandom >"$keys/master-1.key"
        fi
    )
    if [ -e "$keys/master-1.cred" ]; then
        credential='LoadCredentialEncrypted=master-1.key:/etc/rakitra/keys/master-1.cred'
        echo "  sealed to this host: /etc/rakitra/keys/master-1.cred"
        echo "  BACK UP /root/rakitra-master-1.key somewhere off this server, then delete it:"
        echo "  without it a disk you cannot unseal on a new host loses every secret."
    else
        credential='LoadCredential=master-1.key:/etc/rakitra/keys/master-1.key'
        echo "  stored as /etc/rakitra/keys/master-1.key (root only, mode 0600)."
        echo "  This systemd cannot seal it (systemd-creds needs systemd 250); BACK IT UP"
        echo "  somewhere off this server: it is the only copy."
    fi
fi

echo "services"
if [ -z "$root" ]; then
    rakitrad_uid=$(id -u rakitrad)
    rakitrad_gid=$(id -g rakitrad)
    proxy_uid=$(id -u rakitra-proxy)
else
    rakitrad_uid=990
    rakitrad_gid=990
    proxy_uid=991
fi
for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent rakitra-firewall; do
    mkdir -p -- "$units"
    sed \
        -e "s|@RAKITRAD_UID@|$rakitrad_uid|g" \
        -e "s|@RAKITRAD_GID@|$rakitrad_gid|g" \
        -e "s|@PROXY_UID@|$proxy_uid|g" \
        -e "s|@MASTER_KEY_CREDENTIAL@|$credential|g" \
        "$release/packaging/systemd/$name.service" >"$units/$name.service.new"
    chmod 0644 "$units/$name.service.new"
    mv -f -- "$units/$name.service.new" "$units/$name.service"
done

if [ -z "$root" ]; then
    systemctl daemon-reload
    if [ "$start" = yes ] && [ "$role" = worker ]; then
        # The agent starts once `rakitra join` has written `main`.
        systemctl enable rakitra-helper.service rakitra-proxy.service rakitra-agent.service
        systemctl restart rakitra-helper.service rakitra-proxy.service
        echo "rakitra-helper and rakitra-proxy are running; rakitra-agent starts after the join"
    elif [ "$start" = yes ]; then
        systemctl enable rakitra-helper.service rakitra-proxy.service rakitrad.service
        systemctl restart rakitra-helper.service rakitra-proxy.service rakitrad.service
        echo "rakitra-helper, rakitra-proxy and rakitrad are running"
    fi
fi
