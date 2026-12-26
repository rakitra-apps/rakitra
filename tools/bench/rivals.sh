#!/usr/bin/env bash
# Puts another platform with the benchmark's two sites into a lab VM (roadmap
# M10, step 10.8), to be measured with `BENCH_VM=… tools/bench/vm.sh idle|load`.
#
#   rivals.sh dokploy <name> <num> <cpus> <MiB> <vcpus>
#   rivals.sh coolify <name> <num> <cpus> <MiB> <vcpus>
#
# The VM is 10.77.0.<num>, with a 40 GiB disk. Needs `lab.sh net-up` and
# `lab.sh nat on`; the install scripts and images come from the internet.
# Throwaway VMs only: the installers run as root and are not ours.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
lab="$root/tools/lab/lab.sh"
bin="$root/target/x86_64-unknown-linux-musl/release"
dokploy_version=v0.32.0
coolify_version=4.7.13

platform=${1:?platform} vm=${2:?name}
guest() { "$lab" ssh "$vm" "$@"; }

LAB_DISK=40G "$lab" start "$vm" debian-12 "${3:?num}" "${4:?cpus}" "${5:?MiB}" "${6:?vcpus}"
"$lab" wait "$vm"
# The bridge resolves no names.
guest 'cloud-init status --wait >/dev/null 2>&1; rm -f /etc/resolv.conf && echo "nameserver 1.1.1.1" >/etc/resolv.conf; uname -r'

# The two images of the benchmark: a 4 KiB page behind nginx, the test app.
images() {
    tar -C "$bin" -cf - rakitra-vm-app | guest 'mkdir -p /root/img/app /root/img/site && tar -C /root/img/app -xf -'
    guest sh <<'IMAGES'
set -eu
cd /root/img
head -c 4096 /dev/urandom | base64 >site/index.html
printf 'FROM nginx:alpine\nCOPY index.html /usr/share/nginx/html/index.html\n' >site/Dockerfile
printf 'FROM scratch\nCOPY rakitra-vm-app /app\nENV PORT=8080\nENTRYPOINT ["/app","serve-public","v1"]\n' >app/Dockerfile
docker build -q -t lab/site:1 site
docker build -q -t lab/app:1 app
IMAGES
}

case "$platform" in
dokploy)
    guest "curl -fsSL https://github.com/Dokploy/dokploy/releases/download/$dokploy_version/install.sh -o /root/install.sh && DOKPLOY_VERSION=$dokploy_version bash /root/install.sh"
    # shellcheck disable=SC2016  # the guest expands it
    guest 'for _ in $(seq 120); do curl -s -o /dev/null -m 5 http://127.0.0.1:3000/ && exit 0; sleep 5; done; exit 1'
    images
    guest 'cat >/root/deploy.py && python3 /root/deploy.py' <"$root/tools/bench/dokploy_deploy.py"
    ;;
coolify)
    guest "curl -fsSL https://cdn.coollabs.io/coolify/install.sh -o /root/install.sh && ROOT_USERNAME=lab ROOT_USER_EMAIL=lab@rival.lab ROOT_USER_PASSWORD=\"Aa1!\$(head -c 18 /dev/urandom | base64 | tr -dc A-Za-z0-9)\" AUTOUPDATE=false bash /root/install.sh $coolify_version"
    images
    guest 'cat >/root/deploy.py && python3 /root/deploy.py' <"$root/tools/bench/coolify_deploy.py"
    ;;
*)
    echo "unknown platform $platform" >&2
    exit 2
    ;;
esac
guest 'docker ps --format "{{.Names}} {{.Status}}"; grep MemAvailable /proc/meminfo; grep "^oom_kill " /proc/vmstat'
