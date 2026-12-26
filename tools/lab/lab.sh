#!/usr/bin/env bash
# Benchmark and resilience lab (roadmap M10, step 10.0b).
#
# Isolated bridge `rklab0` (10.77.0.0/24, no forwarding, no NAT unless
# `nat-on`), KVM guests from the images `rakitra-vm fetch` verified, each
# pinned to its own host cores. Load generators run on the host, on other
# cores. Needs qemu, ip (root through sudo), ssh. Everything lives in
# target/lab/.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
lab="$root/target/lab"
images="$root/target/vm/images"
bridge=rklab0
subnet=10.77.0
key="$lab/id_ed25519"
ssh_opts=(-i "$key" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null
    -o LogLevel=ERROR -o ConnectTimeout=5 -o BatchMode=yes
    -o ServerAliveInterval=15 -o ServerAliveCountMax=4)

die() { echo "lab: $*" >&2; exit 1; }

image_file() {
    case "$1" in
    debian-12) ls "$images"/debian-12-*.qcow2 ;;
    debian-13) ls "$images"/debian-13-*.qcow2 ;;
    ubuntu-22.04) ls "$images"/ubuntu-22.04-*.img ;;
    ubuntu-24.04) ls "$images"/ubuntu-24.04-*.img ;;
    alpine-3.25) ls "$images"/alpine-3.25*.qcow2 ;;
    *) die "unknown image $1" ;;
    esac | head -n1
}

# The VM number (1-99) is the last octet of its address and of its MAC.
vm_ip() { echo "$subnet.$1"; }
vm_mac() { printf '52:54:00:77:00:%02x' "$1"; }

cmd_net_up() {
    mkdir -p "$lab"
    if ! ip link show "$bridge" >/dev/null 2>&1; then
        sudo ip link add "$bridge" type bridge
        sudo ip addr add "$subnet.1/24" dev "$bridge"
        sudo ip link set "$bridge" up
    fi
    [ -f "$key" ] || ssh-keygen -q -t ed25519 -N '' -C rakitra-lab -f "$key"
}

cmd_net_down() {
    for pid in "$lab"/vm-*.pid; do
        [ -e "$pid" ] || continue
        cmd_stop "$(basename "$pid" .pid | sed 's/^vm-//')" || true
    done
    sudo ip link del "$bridge" 2>/dev/null || true
    cmd_nat off
}

# Guests reach the internet only on request (Docker pulls for the competitor
# runs, F in the plan); the default lab is cut off.
cmd_nat() {
    case "${1:-}" in
    on)
        sudo nft add table ip rklab
        sudo nft add chain ip rklab post '{ type nat hook postrouting priority 100 ; }'
        sudo nft add rule ip rklab post ip saddr "$subnet.0/24" oifname != "$bridge" masquerade
        sudo nft add table inet rklabf
        sudo nft add chain inet rklabf through '{ type filter hook forward priority 0 ; }'
        sudo nft add rule inet rklabf through iifname "$bridge" accept
        sudo nft add rule inet rklabf through oifname "$bridge" ct state established,related accept
        sudo sysctl -q -w net.ipv4.ip_forward=1
        # Docker's FORWARD chain drops everything else; open it for the lab
        # bridge only. `nat off` takes the two rules out again.
        if sudo iptables -nL DOCKER-USER >/dev/null 2>&1; then
            sudo iptables -I DOCKER-USER -i "$bridge" -j ACCEPT
            sudo iptables -I DOCKER-USER -o "$bridge" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
        fi
        ;;
    off)
        sudo nft delete table ip rklab 2>/dev/null || true
        sudo nft delete table inet rklabf 2>/dev/null || true
        sudo iptables -D DOCKER-USER -i "$bridge" -j ACCEPT 2>/dev/null || true
        sudo iptables -D DOCKER-USER -o "$bridge" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT 2>/dev/null || true
        ;;
    *) die "nat on|off" ;;
    esac
}

# start <name> <image> <number> <cpu-list> [memory-mib] [vcpus]
# `resume` takes the same and boots the disk already there.
cmd_start() {
    local name=$1 image=$2 num=$3 cpus=$4 mem=${5:-512} vcpus=${6:-1}
    local dir="$lab/$name" base ip mac tap
    [ -f "$lab/vm-$name.pid" ] && die "$name already running"
    ip="$(vm_ip "$num")" mac="$(vm_mac "$num")" tap="rkl$num"
    ip link show "$bridge" >/dev/null 2>&1 || cmd_net_up
    if [ -n "${LAB_KEEP:-}" ]; then
        [ -f "$dir/disk.qcow2" ] || die "$name has no disk to resume"
    else
        base="$(image_file "$image")" || die "image $image not fetched: cargo run -p rakitra-vm -- fetch"
        rm -rf "$dir"; mkdir -p "$dir/seed"
        qemu-img create -q -f qcow2 -F "$(qemu-img info --output=json "$base" | python3 -c 'import json,sys;print(json.load(sys.stdin)["format"])')" \
            -b "$base" "$dir/disk.qcow2" "${LAB_DISK:-8G}"
        cat >"$dir/seed/meta-data" <<META
instance-id: $name
local-hostname: $name
META
        cat >"$dir/seed/user-data" <<USER
#cloud-config
disable_root: false
ssh_pwauth: false
ssh_genkeytypes: [ed25519]
users:
  - name: root
    lock_passwd: false
    hashed_passwd: "*"
    ssh_authorized_keys:
      - $(cat "$key.pub")
USER
        cat >"$dir/seed/network-config" <<NET
version: 2
ethernets:
  lab0:
    match: { macaddress: "$mac" }
    addresses: [$ip/24]
    routes: [{ to: default, via: $subnet.1 }]
    nameservers: { addresses: [$subnet.1] }
NET
    fi
    sudo ip tuntap add dev "$tap" mode tap user "$USER"
    sudo ip link set "$tap" master "$bridge" up
    # Pinned: the QEMU process (vCPU and I/O threads alike) runs only on `cpus`.
    taskset -c "$cpus" qemu-system-x86_64 -name "$name" -daemonize \
        -pidfile "$lab/vm-$name.pid" -machine q35,accel=kvm -cpu host \
        -smp "$vcpus" -m "$mem" -nodefaults -no-user-config -display none -vga std \
        -serial "file:$dir/console.log" \
        -drive "if=virtio,format=qcow2,file=$dir/disk.qcow2" \
        -drive "if=virtio,format=raw,readonly=on,file.driver=vvfat,file.dir=$dir/seed,file.label=cidata" \
        -netdev "tap,id=n0,ifname=$tap,script=no,downscript=no" \
        -device "virtio-net-pci,netdev=n0,mac=$mac" -device virtio-rng-pci
    echo "$ip" >"$lab/vm-$name.ip"
    echo "$tap" >"$lab/vm-$name.tap"
}

cmd_wait() {
    local ip; ip="$(cat "$lab/vm-$1.ip")"
    for _ in $(seq 1 90); do
        ssh "${ssh_opts[@]}" "root@$ip" true 2>/dev/null && { echo "$1 up at $ip"; return 0; }
        sleep 2
    done
    die "$1 did not come up; see $lab/$1/console.log"
}

cmd_stop() {
    local name=$1
    [ -f "$lab/vm-$name.pid" ] && { kill "$(cat "$lab/vm-$name.pid")" 2>/dev/null || true; }
    [ -f "$lab/vm-$name.tap" ] && sudo ip link del "$(cat "$lab/vm-$name.tap")" 2>/dev/null || true
    rm -f "$lab/vm-$name".{pid,ip,tap}
}

cmd_ssh() { local n=$1; shift; ssh "${ssh_opts[@]}" "root@$(cat "$lab/vm-$n.ip")" -- "$@"; }

# Host fingerprint for the report: the numbers mean nothing without it.
cmd_info() {
    echo "date: $(date -u +%FT%TZ)"
    echo "kernel: $(uname -r)"
    echo "cpu: $(lscpu | sed -n 's/^Model name: *//p')"
    echo "cores: $(nproc) (cpu0-5 P-core 3.7 GHz, cpu6-13 E-core 3.3 GHz)"
    echo "governor: $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo n/a)"
    echo "memory: $(free -h | awk '/^Mem:/{print $2}')"
    echo "qemu: $(qemu-system-x86_64 --version | head -n1)"
    echo "oha: $(oha --version) / wrk: $(wrk --version 2>&1 | head -n1) / h2load: $(h2load --version)"
}

# Performance governor while measuring; restored by `governor restore`.
cmd_governor() {
    case "${1:-}" in
    performance)
        cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor >"$lab/governor.orig"
        echo performance | sudo tee /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor >/dev/null ;;
    restore)
        # shellcheck disable=SC2024  # the file read is ours; only the write needs root
        sudo tee /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor >/dev/null <"$lab/governor.orig" ;;
    *) die "governor performance|restore" ;;
    esac
}

sub=${1:-}; shift || true
case "$sub" in
net-up) cmd_net_up ;; net-down) cmd_net_down ;; nat) cmd_nat "$@" ;;
start) cmd_start "$@" ;; resume) LAB_KEEP=1 cmd_start "$@" ;; wait) cmd_wait "$@" ;; stop) cmd_stop "$@" ;;
ssh) cmd_ssh "$@" ;; info) cmd_info ;; governor) cmd_governor "$@" ;;
*) die "usage: lab.sh net-up|net-down|nat|start|resume|wait|stop|ssh|info|governor" ;;
esac
