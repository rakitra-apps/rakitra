#!/bin/sh
# Lays a Rakitra release out on a systemd or OpenRC (Alpine) host: the
# binaries, the users, the directories, the master key and the services (docs/roadmap/fase-1.md,
# step 6.1). It does not download or verify anything: install.sh (6.2) does
# that first, and runs this on the verified, unpacked release.
#
#   install-files.sh [--release DIR] [--root DIR] [--init systemd|openrc]
#                    [--role main|worker] [--containers] [--no-start]
#
#   --release DIR  the unpacked release (default: the directory above this
#                  script's own, which is how the release archive is laid out)
#   --root DIR     only copy files under DIR, with made-up ids: nothing on the
#                  host changes. For the packaging check (packaging/check.sh)
#   --init INIT    the init system to lay the services out for. Without it the
#                  host decides (/run/systemd/system or /run/openrc); with
#                  --root it defaults to systemd, because the host is not
#                  the target
#   --role ROLE    main (default): rakitrad with its master key; worker: the
#                  agent instead, no master key (ADR 0037)
#   --containers   also install what container apps need: rootless Podman
#                  and its helpers (ADR 0045)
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
role=''
init=''
containers=no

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
    --init)
        [ $# -ge 2 ] || die "--init needs systemd or openrc"
        init=$2
        case $init in
        systemd | openrc) ;;
        *) die "--init must be systemd or openrc" ;;
        esac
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
    --containers)
        containers=yes
        shift
        ;;
    --no-start)
        start=no
        shift
        ;;
    *) die "unknown argument: $1" ;;
    esac
done

if [ -z "$init" ]; then
    if [ -n "$root" ]; then
        init=systemd
    elif [ -d /run/systemd/system ]; then
        init=systemd
    elif [ -d /run/openrc ]; then
        init=openrc
    else
        die "this host runs neither systemd nor OpenRC"
    fi
fi

libexec=$root/usr/local/libexec/rakitra
bindir=$root/usr/local/bin
units=$root/etc/systemd/system
sysusers=$root/usr/lib/sysusers.d
tmpfiles=$root/usr/lib/tmpfiles.d
keys=$root/etc/rakitra/keys

# Without --role an installed host keeps the one it has: an upgrade must not
# give a worker a rakitrad and a master key of its own.
# The role is written down at install, because with --no-start no service is
# enabled yet to tell it by.
role_file=$root/etc/rakitra/role
worker_host() {
    if [ -f "$role_file" ]; then
        [ "$(cat -- "$role_file")" = worker ]
        return
    fi
    [ -z "$root" ] || return 1
    if [ "$init" = systemd ]; then
        systemctl is-enabled --quiet rakitra-agent.service 2>/dev/null &&
            ! systemctl is-enabled --quiet rakitrad.service 2>/dev/null
    else
        [ -e /etc/runlevels/default/rakitra-agent ] && [ ! -e /etc/runlevels/default/rakitrad ]
    fi
}
if worker_host; then
    [ "$role" != main ] || die "this host is a worker and does not become a main server"
    role=worker
fi
role=${role:-main}

for file in rakitrad rakitra-helper rakitra-proxy rakitra; do
    [ -f "$release/$file" ] || die "$release/$file is missing: not an unpacked release"
done
if [ "$init" = systemd ]; then
    for file in \
        packaging/sysusers.d/rakitra.conf packaging/tmpfiles.d/rakitra.conf \
        packaging/systemd/rakitra-helper.service packaging/systemd/rakitra-proxy.service \
        packaging/systemd/rakitrad.service packaging/systemd/rakitra-agent.service \
        packaging/systemd/rakitra-firewall.service \
        packaging/systemd/rakitra-connections.service; do
        [ -f "$release/$file" ] || die "$release/$file is missing: not an unpacked release"
    done
else
    [ -f "$release/rakitra-run" ] || die "$release/rakitra-run is missing: not an unpacked release"
    for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent rakitra-firewall rakitra-connections; do
        [ -f "$release/packaging/openrc/$name" ] || die "$release/packaging/openrc/$name is missing: not an unpacked release"
    done
fi

if [ -z "$root" ]; then
    [ "$(id -u)" -eq 0 ] || die "run this as root"
    # The init system runs the services as PID 1; a container would install
    # fine and then never start.
    if [ "$init" = systemd ]; then
        [ -d /run/systemd/system ] || die "this host does not run systemd"
        for tool in systemd-sysusers systemd-tmpfiles systemctl; do
            command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
        done
        # What Rakitra needs from the distro: git for the apps' sources, nft
        # for the firewall, and libatomic for the Node toolchain (25 and up).
        # A clean server image of Debian has none of them. Without the network
        # the install goes on: only the features that need them would fail.
        if command -v apt-get >/dev/null 2>&1; then
            missing=''
            command -v git >/dev/null 2>&1 || missing="git"
            command -v nft >/dev/null 2>&1 || missing="$missing nftables"
            ldconfig -p | grep -q 'libatomic\.so\.1' || missing="$missing libatomic1"
            if [ -n "$missing" ]; then
                echo "installing $missing"
                export DEBIAN_FRONTEND=noninteractive
                # shellcheck disable=SC2086  # one word per package
                apt-get install -y --no-install-recommends $missing >/dev/null 2>&1 ||
                    { apt-get update >/dev/null 2>&1 &&
                        apt-get install -y --no-install-recommends $missing >/dev/null 2>&1; } ||
                    echo "warning: could not install $missing; install it before deploying apps" >&2
            fi
        fi
        # Asked for by name, so failing to install it stops here. Recommended
        # packages are kept: Podman expects them.
        if [ "$containers" = yes ]; then
            command -v apt-get >/dev/null 2>&1 || die "--containers needs apt-get"
            echo "installing podman uidmap slirp4netns catatonit"
            export DEBIAN_FRONTEND=noninteractive
            apt-get update >/dev/null 2>&1 || echo "warning: apt-get update failed" >&2
            apt-get install -y podman uidmap slirp4netns catatonit >/dev/null 2>&1 ||
                die "could not install Podman"
        fi
        # One host is one role: a main server does not become a worker by
        # running this again, because its database and keys would be left behind.
        if [ "$role" = worker ] && systemctl is-enabled --quiet rakitrad.service 2>/dev/null; then
            die "this host runs rakitrad (a main server) and cannot become a worker"
        fi
    else
        [ -d /run/openrc ] || die "this host does not run OpenRC"
        # What Rakitra needs from the distro: git for the apps' sources, nft
        # for the firewall, setcap for the proxy's ports, su-exec for join, and
        # useradd (shadow) for the users of the apps.
        for tool in git nft setcap su-exec useradd; do
            command -v "$tool" >/dev/null 2>&1 || {
                echo "installing git nftables libcap-utils su-exec shadow"
                apk add --no-cache git nftables libcap-utils su-exec shadow >/dev/null || die "apk add failed"
                break
            }
        done
        for tool in rc-service rc-update addgroup adduser setcap nft su-exec git; do
            command -v "$tool" >/dev/null 2>&1 || die "$tool is not installed"
        done
        # rakitra-run needs cgroup v2 at /sys/fs/cgroup, and OpenRC mounts
        # the hybrid layout by default (ADR 0041).
        if grep -q '^[[:space:]]*rc_cgroup_mode=' /etc/rc.conf; then
            sed -i 's|^[[:space:]]*rc_cgroup_mode=.*|rc_cgroup_mode="unified"|' /etc/rc.conf
        else
            printf '\nrc_cgroup_mode="unified"\n' >>/etc/rc.conf
        fi
        # The setting is read by the `cgroups` service, which not every image
        # has in a runlevel.
        rc-update add cgroups sysinit >/dev/null || die "cannot enable the cgroups service"
        # /proc/mounts, because busybox `stat` has no name for cgroup2.
        if ! grep -q ' /sys/fs/cgroup cgroup2 ' /proc/mounts; then
            echo "  /etc/rc.conf now sets rc_cgroup_mode=\"unified\"; REBOOT this host once so that"
            echo "  apps can start (rakitra-run needs cgroup v2 at /sys/fs/cgroup)."
        fi
        # Podman and what a rootless container needs on Alpine: subordinate
        # ids, pasta for its network, and catatonit for a Compose pod.
        if [ "$containers" = yes ]; then
            echo "installing podman shadow-subids shadow-uidmap passt catatonit"
            apk add --no-cache podman shadow-subids shadow-uidmap passt catatonit >/dev/null ||
                die "could not install Podman"
            # pasta opens /dev/net/tun, which needs the module now and at boot.
            grep -qx tun /etc/modules 2>/dev/null || echo tun >>/etc/modules
            modprobe tun || echo "warning: cannot load the tun module; reboot before deploying" >&2
        fi
        if [ "$role" = worker ] && [ -e /etc/runlevels/default/rakitrad ]; then
            die "this host runs rakitrad (a main server) and cannot become a worker"
        fi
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
# Only OpenRC starts apps through the launcher; systemd does it in the units.
[ "$init" != openrc ] || put "$release/rakitra-run" "$libexec/rakitra-run" 0755

echo "users and directories"
if [ "$init" = systemd ]; then
    put "$release/packaging/sysusers.d/rakitra.conf" "$sysusers/rakitra.conf" 0644
    put "$release/packaging/tmpfiles.d/rakitra.conf" "$tmpfiles/rakitra.conf" 0644
    if [ -z "$root" ]; then
        systemd-sysusers rakitra.conf
        systemd-tmpfiles --create rakitra.conf
    fi
else
    # busybox has no sysusers or tmpfiles: the same users and directories as
    # packaging/sysusers.d and tmpfiles.d, made here. The directories under
    # /run are made by rakitra-helper's script at every boot.
    if [ -z "$root" ]; then
        group_exists() { grep -q "^$1:" /etc/group; }
        user_exists() { grep -q "^$1:" /etc/passwd; }
        group_exists rakitra || addgroup -S rakitra
        group_exists rakitrad || addgroup -S rakitrad
        group_exists rakitra-proxy || addgroup -S rakitra-proxy
        user_exists rakitrad || adduser -S -D -H -h /nonexistent -s /sbin/nologin -G rakitrad -g "Rakitra daemon" rakitrad
        user_exists rakitra-proxy || adduser -S -D -H -h /nonexistent -s /sbin/nologin -G rakitra-proxy -g "Rakitra proxy" rakitra-proxy
        owner_rakitrad=rakitrad:rakitrad
        owner_proxy=rakitra-proxy:rakitra-proxy
        owner_proxy_parent=root:rakitra-proxy
    else
        owner_rakitrad=''
        owner_proxy=''
        owner_proxy_parent=''
    fi
    # dir MODE OWNER PATH
    dir() {
        mkdir -p -- "$3"
        chmod "$1" "$3"
        [ -z "$2" ] || chown "$2" "$3"
    }
    dir 0755 '' "$root/etc/rakitra"
    dir 0700 '' "$root/etc/rakitra/env"
    dir 0755 '' "$root/srv/rakitra"
    dir 0755 "$owner_rakitrad" "$root/srv/rakitra/apps"
    dir 0755 "$owner_rakitrad" "$root/srv/rakitra/toolchains"
    dir 0700 "$owner_rakitrad" "$root/var/lib/rakitra"
    # Root's parent, so that no other local user reaches what the proxy wrote.
    dir 0750 "$owner_proxy_parent" "$root/var/lib/rakitra-proxy"
    dir 0700 "$owner_proxy" "$root/var/lib/rakitra-proxy/state"
    dir 0700 "$owner_rakitrad" "$root/var/lib/rakitra-agent"
fi

mkdir -p -- "$root/etc/rakitra"
printf '%s\n' "$role" >"$role_file"
chmod 0644 "$role_file"

# The master key (ADR 0008). It is made once and never replaced: a new one
# would make every secret already stored unreadable.
credential=''
if [ "$role" = main ]; then
    mkdir -p -- "$keys"
    chmod 0700 "$keys"
    # OpenRC hands rakitrad no credential: it reads the key itself, so the
    # directory and the key are its own (ADR 0041). Systemd keeps them root's.
    if [ "$init" = openrc ] && [ -z "$root" ]; then
        chown rakitrad:rakitrad "$keys"
    fi
fi
if [ "$role" = worker ]; then
    # A worker holds no master key: its secrets are sealed to its own box key.
    :
elif [ "$init" = openrc ]; then
    if [ ! -e "$keys/master-1.key" ]; then
        echo "master key"
        (
            umask 077
            head -c 32 /dev/urandom >"$keys/master-1.key"
        )
        if [ -z "$root" ]; then
            chown rakitrad:rakitrad "$keys/master-1.key"
        fi
        chmod 0400 "$keys/master-1.key"
        echo "  stored as /etc/rakitra/keys/master-1.key (rakitrad only, mode 0400)."
        echo "  OpenRC cannot seal it to this host; BACK IT UP somewhere off this"
        echo "  server: it is the only copy."
    fi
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
# The helper installs env files from where its caller stages them: rakitrad's
# data directory, or on a worker the agent's state directory.
env_staging=/var/lib/rakitra/env-staging
[ "$role" != worker ] || env_staging=/var/lib/rakitra-agent/env-staging
if [ -z "$root" ]; then
    rakitrad_uid=$(id -u rakitrad)
    rakitrad_gid=$(id -g rakitrad)
    proxy_uid=$(id -u rakitra-proxy)
else
    rakitrad_uid=990
    rakitrad_gid=990
    proxy_uid=991
fi
if [ "$init" = openrc ]; then
    scripts=$root/etc/init.d
    mkdir -p -- "$scripts"
    for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent rakitra-firewall rakitra-connections; do
        sed \
            -e "s|@RAKITRAD_UID@|$rakitrad_uid|g" \
            -e "s|@RAKITRAD_GID@|$rakitrad_gid|g" \
            -e "s|@PROXY_UID@|$proxy_uid|g" \
            -e "s|@ENV_STAGING_DIR@|$env_staging|g" \
            "$release/packaging/openrc/$name" >"$scripts/$name.new"
        chmod 0755 "$scripts/$name.new"
        mv -f -- "$scripts/$name.new" "$scripts/$name"
    done
fi
for name in rakitra-helper rakitra-proxy rakitrad rakitra-agent rakitra-firewall rakitra-connections; do
    [ "$init" = systemd ] || break
    mkdir -p -- "$units"
    sed \
        -e "s|@RAKITRAD_UID@|$rakitrad_uid|g" \
        -e "s|@RAKITRAD_GID@|$rakitrad_gid|g" \
        -e "s|@PROXY_UID@|$proxy_uid|g" \
        -e "s|@MASTER_KEY_CREDENTIAL@|$credential|g" \
        -e "s|@ENV_STAGING_DIR@|$env_staging|g" \
        "$release/packaging/systemd/$name.service" >"$units/$name.service.new"
    chmod 0644 "$units/$name.service.new"
    mv -f -- "$units/$name.service.new" "$units/$name.service"
done

if [ -z "$root" ] && [ "$init" = openrc ]; then
    # The proxy binds ports 80 and 443 without root: a file capability, which
    # a replaced binary loses, so it is set every time.
    setcap cap_net_bind_service=+ep /usr/local/libexec/rakitra/rakitra-proxy
    # The swap file the hardening step makes is turned on at boot from fstab.
    rc-update add swap boot >/dev/null 2>&1 || true
    if [ "$start" = yes ]; then
        if [ -f /etc/rakitra/firewall.nft ]; then
            rc-update add rakitra-firewall default >/dev/null
        fi
        # It does nothing until the helper has saved rules.
        rc-update add rakitra-connections default >/dev/null
        rc-update add rakitra-helper default >/dev/null
        rc-update add rakitra-proxy default >/dev/null
        # Stopping the helper stops the services that need it, and waits for
        # them; `restart` would start those again in the background, where
        # the next command collides with them.
        if [ "$role" = worker ]; then
            rc-update add rakitra-agent default >/dev/null
            agent=no
            if rc-service rakitra-agent status >/dev/null 2>&1; then
                agent=yes
            fi
            rc-service rakitra-helper stop
            rc-service rakitra-helper start
            rc-service rakitra-proxy start
            if [ "$agent" = yes ]; then
                rc-service rakitra-agent start
            fi
            echo "rakitra-helper and rakitra-proxy are running; rakitra-agent starts after the join"
        else
            rc-update add rakitrad default >/dev/null
            rc-service rakitra-helper stop
            rc-service rakitra-helper start
            rc-service rakitra-proxy start
            rc-service rakitrad start
            echo "rakitra-helper, rakitra-proxy and rakitrad are running"
        fi
    fi
elif [ -z "$root" ]; then
    systemctl daemon-reload
    if [ "$start" = yes ]; then
        # It does nothing until the helper has saved rules.
        systemctl enable rakitra-connections.service
    fi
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
