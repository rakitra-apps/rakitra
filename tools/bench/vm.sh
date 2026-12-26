#!/usr/bin/env bash
# Resilience and load profiles against a whole Rakitra server in one lab VM
# (roadmap M10, step 10.7): 1 vCPU / 512 MiB, installed from the release
# layout with packaging/install-files.sh, loaded from the host.
#
#   vm.sh setup [image]      start the VM, install, deploy a site and an app
#   vm.sh idle [seconds]     resources with no traffic, three windows in a row
#   vm.sh load               minimal, medium and extreme request profiles
#   vm.sh soak [s] [every] [rps]  load for a long time (12 h, 1000 rps each), sampled; rps 0 = unlimited
#   vm.sh chaos              kill -9, full disk, no memory, reboot
#   vm.sh builds             Go builds and a rollback under load (needs NAT)
#   vm.sh down
#
# The extreme profile is sent twice: from one address, which mostly meets the
# proxy's limit per address, and from 40 addresses (network namespaces on the
# lab bridge, root through sudo), which meets the server's own limits.
#
# Needs the static release binaries (`just system-build`), `lab.sh net-up`,
# oha and curl. Results go to target/lab/results/.
#
# `idle` and `load` also measure another platform (roadmap 10.8), already set
# up with the same two sites: BENCH_VM, BENCH_IP and BENCH_OUT name its VM,
# address and results directory. `setup` also takes BENCH_NUM, BENCH_CPUS,
# BENCH_MEM and BENCH_VCPUS for a second VM of another size.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
lab="$root/tools/lab/lab.sh"
bin="$root/target/x86_64-unknown-linux-musl/release"
out=${BENCH_OUT:-"$root/target/lab/results"}
vm=${BENCH_VM:-bench}
ip=${BENCH_IP:-10.77.0.11}
site=site.lab
app=app.lab
mkdir -p "$out"

guest() { "$lab" ssh "$vm" "$@"; }
say() { echo "$*" | tee -a "$out/$log"; }

oha_run() { # host, then oha arguments
    local host=$1
    shift
    taskset -c 8-13 oha --no-tui --output-format json -H "Host: $host" "$@" "http://$ip/" |
        python3 -c '
import json, sys
d = json.load(sys.stdin)
s, p = d["summary"], d["latencyPercentiles"]
ms = lambda x: "n/a" if x is None else "%.2f" % (x * 1e3)
print("  rps=%.0f ok=%.4f p50=%sms p95=%sms p99=%sms status=%s errors=%s" % (
    s["requestsPerSec"], s["successRate"], ms(p.get("p50")), ms(p.get("p95")), ms(p.get("p99")),
    d["statusCodeDistribution"], d["errorDistribution"]))'
}

sources=40

sources_down() {
    local i
    for i in $(seq 1 $sources); do
        sudo ip netns del "rkload$i" 2>/dev/null || true
    done
}

sources_up() {
    local i ns
    sources_down
    for i in $(seq 1 $sources); do
        ns=rkload$i
        sudo ip netns add "$ns"
        # Not rkl<n>: that is the name of a lab VM's tap.
        sudo ip link add "rkv$i" type veth peer name eth0 netns "$ns"
        sudo ip link set "rkv$i" master rklab0 up
        sudo ip -n "$ns" addr add "10.77.0.$((100 + i))/24" dev eth0
        sudo ip -n "$ns" link set eth0 up
    done
}

# host, connections in all: one oha in each namespace, summed up.
spread_run() {
    local host=$1 each=$(($2 / sources)) i dir
    dir=$(mktemp -d)
    for i in $(seq 1 $sources); do
        # The redirect is meant to be ours: the directory is.
        # shellcheck disable=SC2024
        sudo ip netns exec "rkload$i" sh -c 'ulimit -n 65536; exec setpriv --reuid="$0" --regid="$1" --clear-groups taskset -c 8-13 "$2" --no-tui --output-format json -t 10s -z 30s -c "$3" -H "Host: $4" "$5"' \
            "$(id -u)" "$(id -g)" "$(command -v oha)" "$each" "$host" "http://$ip/" >"$dir/$i.json" &
    done
    wait
    python3 -I - "$dir" <<'SUM'
import collections, glob, json, sys
rps, p50, p99 = 0.0, [], []
status, errors = collections.Counter(), collections.Counter()
for name in glob.glob(sys.argv[1] + "/*.json"):
    d = json.load(open(name))
    rps += d["summary"]["requestsPerSec"]
    status.update(d["statusCodeDistribution"])
    errors.update(d["errorDistribution"])
    for wanted, into in (("p50", p50), ("p99", p99)):
        if d["latencyPercentiles"].get(wanted) is not None:
            into.append(d["latencyPercentiles"][wanted] * 1e3)
done = sum(status.values()) + sum(errors.values()) - errors.get("aborted due to deadline", 0)
p50.sort()
print("  sources=%d rps=%.0f ok=%.4f p50=%sms (median source) p99=%sms (worst source) status=%s errors=%s" % (
    len(p50), rps, status.get("200", 0) / done if done else 0,
    "%.2f" % p50[len(p50) // 2] if p50 else "n/a",
    "%.2f" % max(p99) if p99 else "n/a", dict(status), dict(errors)))
SUM
    rm -rf "$dir"
}

# One line per Rakitra process and app, and the memory of the whole VM.
snapshot() {
    say "-- $1"
    # A server out of memory may not answer: that is a result, not the end.
    guest sh <<'SNAP' | tee -a "$out/$log" || say "  no snapshot: the server did not answer ssh"
for pid in $(pgrep -f '^(/usr/local/(bin|libexec/rakitra)/rakitra|/srv/rakitra/apps/)' || true); do
    name=$(tr '\0' ' ' <"/proc/$pid/cmdline" | cut -d' ' -f1)
    echo "  ${name##*/}: rss=$(awk '/VmRSS/{print $2}' /proc/$pid/status)KiB hwm=$(awk '/VmHWM/{print $2}' /proc/$pid/status)KiB fds=$(ls /proc/$pid/fd | wc -l) threads=$(awk '/Threads/{print $2}' /proc/$pid/status) cpu_ticks=$(awk '{print $14+$15}' /proc/$pid/stat) wakeups=$(awk '/^voluntary/{print $2}' /proc/$pid/status)"
done
awk '/MemTotal|MemAvailable|SwapTotal|SwapFree/{printf "  %s %s KiB\n",$1,$2}' /proc/meminfo
echo "  oom_kills=$(awk '/^oom_kill /{print $2}' /proc/vmstat) failed_units=$(systemctl --failed --no-legend 2>/dev/null | wc -l)"
systemctl --failed --no-legend --plain 2>/dev/null | sed 's/^/  failed: /'
# Another platform runs in containers.
if command -v docker >/dev/null 2>&1; then
    for name in dockerd containerd; do
        for pid in $(pgrep -x "$name" || true); do
            echo "  $name: rss=$(awk '/VmRSS/{print $2}' /proc/$pid/status)KiB cpu_ticks=$(awk '{print $14+$15}' /proc/$pid/stat)"
        done
    done
    docker stats --no-stream --format '  container {{.Name}} mem={{.MemUsage}} cpu={{.CPUPerc}}' || true
fi
SNAP
}

# Waits until no deployment of web is still queued or at work.
settled() {
    # shellcheck disable=SC2016  # the guest expands it
    guest 'for _ in $(seq 180); do
    list=$(rakitra --no-input deployment list web) || exit 1
    echo "$list" | grep -qE " (queued|building|starting|switching) " || exit 0
    sleep 1
done
exit 1' || say "  a deployment is still at work"
}

answers() { curl -s -o /dev/null -m 2 -w '%{http_code}' -H "Host: $1" "http://$ip/" || true; }

# Seconds until both domains answer 200 again, at most 180.
recovery() {
    local start
    start=$(date +%s.%N)
    for _ in $(seq 1 900); do
        if [ "$(answers $site)" = 200 ] && [ "$(answers $app)" = 200 ]; then
            say "  recovered in $(echo "$(date +%s.%N) - $start" | bc)s"
            return 0
        fi
        sleep 0.2
    done
    say "  NOT recovered: site=$(answers $site) app=$(answers $app)"
    return 1
}

cmd_setup() {
    log=setup.txt
    : >"$out/$log"
    local image=${1:-debian-12} rel
    "$lab" net-up
    "$lab" start "$vm" "$image" "${BENCH_NUM:-11}" "${BENCH_CPUS:-0}" "${BENCH_MEM:-512}" "${BENCH_VCPUS:-1}"
    "$lab" wait "$vm"
    rel=$(mktemp -d)
    cp "$bin/rakitrad" "$bin/rakitra-proxy" "$bin/rakitra" "$bin/rakitra-run" "$rel/"
    cp "$root/target/x86_64-unknown-linux-musl/release-helper/rakitra-helper" "$rel/"
    cp -R "$root/packaging" "$rel/packaging"
    cp "$bin/rakitra-vm-app" "$rel/"
    tar -C "$rel" -cf - . | guest 'mkdir -p /root/rel && tar -C /root/rel -xf -'
    rm -rf "$rel"
    guest 'cloud-init status --wait >/dev/null 2>&1; sh /root/rel/packaging/install-files.sh --release /root/rel' 2>&1 | tee -a "$out/$log"
    guest sh <<'DEPLOY' 2>&1 | tee -a "$out/$log"
set -eu
umask 077
head -c 24 /dev/urandom | base64 >/root/password
umask 022
for _ in $(seq 50); do [ -S /run/rakitra/rakitrad/api.sock ] && break; sleep 0.2; done
rk() { /usr/local/bin/rakitra --no-input "$@"; }
rk user create owner </root/password
rk login --username owner </root/password
rk project create demo
rk environment create demo prod
rk app create site -p demo -e prod
rk domain add site site.lab
rk app create web -p demo -e prod
rk domain add web app.lab
mkdir -p /root/site /root/web
head -c 4096 /dev/urandom | base64 >/root/site/index.html
cp /root/rel/rakitra-vm-app /root/web/
printf '[app]\nbuild = "binary"\nstart = ["rakitra-vm-app", "serve", "v1"]\n' >/root/web/rakitra.toml
rk deploy site --dir /root/site
rk deploy web --dir /root/web
DEPLOY
    recovery
    snapshot "after setup"
}

cmd_idle() {
    log=idle.txt
    : >"$out/$log"
    local seconds=${1:-3600}
    sleep 30
    snapshot "idle start"
    local window
    for window in 1 2 3; do
        sleep "$seconds"
        snapshot "idle window $window of ${seconds}s"
    done
}

cmd_load() {
    log=load.txt
    : >"$out/$log"
    snapshot "before"
    for run in 1 2 3; do
        for host in $site $app; do
            say "== minimal (100 rps, 10 conn, 30s) $host run $run"
            oha_run "$host" -q 100 -c 10 -z 30s | tee -a "$out/$log"
            snapshot "after"
        done
    done
    for run in 1 2 3; do
        for host in $site $app; do
            say "== medium (200 conn, unlimited, 30s) $host run $run"
            oha_run "$host" -c 200 -z 30s | tee -a "$out/$log"
            snapshot "after"
        done
    done
    for conns in 1000 10000; do
        for host in $site $app; do
            say "== extreme ($conns conn, 30s) $host"
            (ulimit -n 65536 && oha_run "$host" -c "$conns" -z 30s -t 10s) | tee -a "$out/$log"
            snapshot "after"
        done
    done
    trap sources_down EXIT
    sources_up
    for run in 1 2 3; do
        for conns in 1000 10000; do
            for host in $site $app; do
                say "== extreme from $sources addresses ($conns conn, 30s) $host run $run"
                spread_run "$host" "$conns" | tee -a "$out/$log"
                snapshot "after"
            done
        done
    done
    sources_down
    say "== 1 GiB request body to the app"
    # A file, not a pipe: with a Content-Length, which the test app reads by.
    truncate -s 1G "$out/body"
    curl -s -o /dev/null -m 600 -H "Host: $app" -H 'Expect:' -T "$out/body" \
        -w '  status=%{http_code} sent=%{size_upload} seconds=%{time_total}\n' "http://$ip/" |
        tee -a "$out/$log" || say "  curl failed"
    rm "$out/body"
    snapshot "after 1 GiB"
    say "== slow requests: 2000 connections holding half a header for 60s"
    python3 - "$ip" <<'SLOW' | tee -a "$out/$log" &
import resource, socket, sys, time
hard = resource.getrlimit(resource.RLIMIT_NOFILE)[1]
resource.setrlimit(resource.RLIMIT_NOFILE, (min(hard, 65536), hard))
held = []
for i in range(2000):
    try:
        s = socket.create_connection((sys.argv[1], 80), timeout=2)
        s.sendall(b"GET / HTTP/1.1\r\nHost: site.lab\r\nX-Slow: ")
        held.append(s)
    except OSError:
        pass
print("  held", len(held), flush=True)
time.sleep(60)
def open_(s):
    s.setblocking(False)
    try:
        return s.recv(1) != b""
    except BlockingIOError:
        return True
    except OSError:
        return False
print("  still open after 60s", sum(map(open_, held)))
SLOW
    sleep 15
    say "  an honest request meanwhile: $(answers $site)"
    snapshot "during slow requests"
    wait
    say "== recovery after the extremes"
    recovery || true
    oha_run $app -q 100 -c 10 -z 10s | tee -a "$out/$log"
    snapshot "end"
}

cmd_soak() {
    log=soak.txt
    : >"$out/$log"
    local seconds=${1:-43200} every=${2:-600} rate=${3:-1000}
    local limit=()
    [ "$rate" = 0 ] || limit=(-q "$rate")
    snapshot "soak start"
    local end=$(($(date +%s) + seconds)) left part host
    # In parts: oha keeps every request in memory, and an unlimited run of
    # hours outgrows the host.
    while left=$((end - $(date +%s))) && [ "$left" -gt 0 ]; do
        part=$((left < every ? left : every))
        for host in $site $app; do
            (oha_run "$host" "${limit[@]}" -c 50 -z "${part}s" | sed "s/^ /  $host:/" | tee -a "$out/$log") &
        done
        wait
        snapshot "soak $(date -u +%H:%M)"
    done
    snapshot "soak end"
}

cmd_chaos() {
    log=chaos.txt
    : >"$out/$log"
    # The session of setup has expired when an idle run came first.
    guest 'rakitra --no-input login --username owner </root/password' | tee -a "$out/$log"
    recovery
    for process in rakitra-proxy rakitrad rakitra-helper rakitra-vm-app; do
        say "== kill -9 $process"
        guest "pkill -9 -f '(^|/)$process( |\$)' || echo '  nothing killed'" | tee -a "$out/$log"
        sleep 1
        recovery || true
    done
    say "== disk full"
    # shellcheck disable=SC2016  # the guest expands it
    guest 'fallocate -l "$(df --output=avail -B1 / | tail -1)" /root/fill 2>/dev/null || dd if=/dev/zero of=/root/fill bs=1M 2>/dev/null; df -h / | tail -1' | tee -a "$out/$log"
    say "  requests with a full disk: site=$(answers $site) app=$(answers $app)"
    guest 'rakitra --no-input deploy web --dir /root/web 2>&1 | tail -3' | tee -a "$out/$log" || true
    guest 'rm /root/fill'
    recovery || true
    say "== memory exhausted"
    guest 'systemd-run --scope -q sh -c "echo 900 >/proc/self/oom_score_adj; exec tail /dev/zero" 2>&1; echo "  hog ended $?"' | tee -a "$out/$log" || true
    recovery || true
    snapshot "after oom"
    say "== restart rakitrad during a deploy"
    guest '(rakitra --no-input deploy web --dir /root/web >/root/deploy.log 2>&1 &) ; sleep 0.3; systemctl restart rakitrad; sleep 20; rakitra --no-input deploy web --dir /root/web 2>&1 | tail -3' | tee -a "$out/$log" || true
    recovery || true
    settled
    guest 'rakitra --no-input deployment list web | head -4' | tee -a "$out/$log" || true
    say "== reboot"
    guest 'systemctl reboot' || true
    sleep 5
    "$lab" wait "$vm"
    recovery || true
    snapshot "after reboot"
    say "== deploys and a rollback under load"
    (oha_run $app -q 500 -c 20 -z 90s | tee -a "$out/$log") &
    sleep 5
    for _ in 1 2 3; do
        guest "rakitra --no-input deploy web --dir /root/web 2>&1 | tail -1" | tee -a "$out/$log" || true
    done
    settled
    guest "rakitra --no-input rollback web 2>&1 | tail -1" | tee -a "$out/$log" || true
    wait
    settled
    say "  the deployments, newest first:"
    guest 'rakitra --no-input deployment list web | head -5' | tee -a "$out/$log" || true
    snapshot "end"
}

# Real compilations on the guest while the app they replace is under load.
# The guest needs the internet for the Go toolchain: `lab.sh nat on`.
cmd_builds() {
    log=builds.txt
    : >"$out/$log"
    guest 'rakitra --no-input login --username owner </root/password' | tee -a "$out/$log"
    guest sh <<'SOURCE'
set -eu
mkdir -p /root/go
printf 'module web\n\ngo 1.22\n' >/root/go/go.mod
cat >/root/go/main.go <<'GO'
package main

import (
	"io"
	"net/http"
	"os"
)

var version = "v0"

func main() {
	http.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) { io.WriteString(w, version) })
	if err := http.ListenAndServe("127.0.0.1:"+os.Getenv("PORT"), nil); err != nil {
		os.Exit(1)
	}
}
GO
SOURCE
    build() { # version
        local start
        start=$(date +%s)
        guest "sed -i 's/^var version = .*/var version = \"$1\"/' /root/go/main.go && rakitra --no-input deploy web --dir /root/go 2>&1 | tail -1" | tee -a "$out/$log"
        settled
        say "  $1 finished after $(($(date +%s) - start))s, app answers: $(curl -s -m 5 -H "Host: $app" "http://$ip/")"
    }
    say "== first build, with the toolchain download"
    build v1
    snapshot "after first build"
    say "== three builds and a rollback under load"
    guest 'rm -f /root/mem; (while :; do grep MemAvailable /proc/meminfo >>/root/mem; sleep 1; done) >/dev/null 2>&1 & echo $! >/root/mem.pid'
    rm -f "$out/builds.done"
    while [ ! -e "$out/builds.done" ]; do
        oha_run "$app" -q 500 -c 20 -z 20s | tee -a "$out/$log"
    done &
    sleep 5
    for version in v2 v3 v4; do build "$version"; done
    guest "rakitra --no-input rollback web 2>&1 | tail -1" | tee -a "$out/$log"
    settled
    say "  after the rollback the app answers: $(curl -s -m 5 -H "Host: $app" "http://$ip/")"
    touch "$out/builds.done"
    wait
    # shellcheck disable=SC2016  # the guest expands it
    guest 'kill "$(cat /root/mem.pid)"; sort -k2 -n /root/mem | head -1; rakitra --no-input deployment list web | head -6' | tee -a "$out/$log"
    snapshot "end"
}
case "${1:-}" in
setup) shift && cmd_setup "$@" ;;
idle) shift && cmd_idle "$@" ;;
load) cmd_load ;;
soak) shift && cmd_soak "$@" ;;
chaos) cmd_chaos ;;
builds) cmd_builds ;;
down) "$lab" net-down ;;
*) echo "usage: vm.sh setup|idle|load|soak|chaos|builds|down" >&2 && exit 1 ;;
esac
