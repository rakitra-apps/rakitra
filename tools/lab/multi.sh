#!/usr/bin/env bash
# One main server and two workers in lab VMs (roadmap M10, steps 10.1c and
# 10.6e): 1 vCPU / 512 MiB each, installed from the release layout, the panel
# certified by a Pebble running on the main server.
#
#   multi.sh setup     start the VMs, install, join both workers, deploy
#   multi.sh attacks   what a stranger or a bad worker may try
#   multi.sh faults    latency, packet loss and a cut network
#   multi.sh down      stop the three VMs
#
# Needs the static release binaries (`just system-build`), `lab.sh net-up`
# and Pebble's files (`just system`, kept in target/vm/pebble/). Results go to
# target/lab/results/. The VMs are throwaway: nothing here fits a real server.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
lab="$root/tools/lab/lab.sh"
bin="$root/target/x86_64-unknown-linux-musl/release"
out="$root/target/lab/results"
pebble="$root/target/vm/pebble"
main_ip=10.77.0.21
panel=panel.test
mkdir -p "$out"

on() { local vm=$1; shift; "$lab" ssh "$vm" "$@"; }
ip_of() { case "$1" in main) echo "$main_ip" ;; w1) echo 10.77.0.22 ;; w2) echo 10.77.0.23 ;; esac; }

start_vms() {
    "$lab" net-up
    "$lab" start main debian-12 21 1
    "$lab" start w1 debian-12 22 2
    "$lab" start w2 debian-12 23 3
    local vm
    for vm in main w1 w2; do
        "$lab" wait "$vm"
        on "$vm" 'cloud-init status --wait >/dev/null 2>&1 || true'
    done
}

# vm, role (server|worker)
install_on() {
    local vm=$1 role=$2 rel
    rel=$(mktemp -d)
    cp "$bin/rakitrad" "$bin/rakitra-proxy" "$bin/rakitra" "$bin/rakitra-run" "$rel/"
    cp "$root/target/x86_64-unknown-linux-musl/release-helper/rakitra-helper" "$rel/"
    cp -R "$root/packaging" "$rel/packaging"
    cp "$bin/rakitra-vm-app" "$rel/"
    tar -C "$rel" -cf - . | on "$vm" 'mkdir -p /root/rel && tar -C /root/rel -xf -'
    rm -rf "$rel"
    if [ "$role" = worker ]; then
        on "$vm" 'sh /root/rel/packaging/install-files.sh --release /root/rel --role worker'
    else
        on "$vm" 'sh /root/rel/packaging/install-files.sh --release /root/rel'
    fi
}

pebble_on_main() {
    tar -C "$pebble" -cf - pebble-linux-amd64.tar.gz cert.pem key.pem pebble.minica.pem |
        on main 'mkdir -p /opt/pebble && tar -C /opt/pebble -xf - && cd /opt/pebble &&
            tar -xzf pebble-linux-amd64.tar.gz --strip-components=3 && chmod 0755 . pebble &&
            chmod 0644 cert.pem pebble.minica.pem && chmod 0600 key.pem'
    on main sh <<'PEBBLE'
set -eu
cat >/opt/pebble/config.json <<CONF
{"pebble":{"listenAddress":"127.0.0.1:14000","managementListenAddress":"127.0.0.1:15000",
"certificate":"/opt/pebble/cert.pem","privateKey":"/opt/pebble/key.pem",
"httpPort":80,"tlsPort":443,"ocspResponderURL":"","externalAccountBindingRequired":false}}
CONF
{
    echo "127.0.0.1 panel.test main.test"
    echo "10.77.0.22 w1app.test"
    echo "10.77.0.23 w2app.test"
} >>/etc/hosts
systemd-run --quiet --unit=lab-pebble --setenv=PEBBLE_VA_NOSLEEP=1 -- /opt/pebble/pebble -config /opt/pebble/config.json
proxy=$(id -u rakitra-proxy)
mkdir -p /etc/systemd/system/rakitrad.service.d
printf '[Service]\nExecStart=\nExecStart=/usr/local/libexec/rakitra/rakitrad --proxy-uid %s --acme-terms-agreed --acme-directory https://localhost:14000/dir --acme-ca-file /opt/pebble/pebble.minica.pem\n' "$proxy" \
    >/etc/systemd/system/rakitrad.service.d/lab.conf
systemctl daemon-reload
systemctl restart rakitrad
PEBBLE
}

wait_for() { # vm, seconds, command
    local vm=$1 seconds=$2
    shift 2
    for _ in $(seq 1 "$seconds"); do
        on "$vm" "$*" >/dev/null 2>&1 && return 0
        sleep 1
    done
    echo "multi: timed out on $vm: $*" >&2
    return 1
}

# The join token of a new server, printed by `rakitra server add`.
add_server() {
    on main "rakitra --no-input server add $1"
}

token_of() { printf '%s\n' "$1" | sed -n '/^Join token/{n;s/^ *//;p;}'; }

# worker: one app on it, `<worker>app` served at `<worker>app.test`.
deploy_app() {
    on main sh <<APP
set -eu
rk() { rakitra --no-input "\$@"; }
rk app create ${1}app -p demo -e prod --server $1
rk domain add ${1}app ${1}app.test
mkdir -p /root/${1}app
cp /root/rel/rakitra-vm-app /root/${1}app/
printf '[app]\\nbuild = "binary"\\nstart = ["rakitra-vm-app", "serve", "v1"]\\n' >/root/${1}app/rakitra.toml
rk deploy ${1}app --dir /root/${1}app
APP
}

# The status a visitor gets from the app of a worker, over HTTPS.
visit() { curl -sk -o /dev/null -m 3 -w '%{http_code}' --resolve "${1}app.test:443:$(ip_of "$1")" "https://${1}app.test/" || true; }

# Seconds until the app of a worker answers 200, at most 180.
recovery() {
    local start
    start=$(date +%s)
    for _ in $(seq 1 180); do
        if [ "$(visit "$1")" = 200 ]; then
            echo "  ${1}app.test answers 200 after $(($(date +%s) - start))s"
            return 0
        fi
        sleep 1
    done
    echo "  ${1}app.test does NOT answer: $(visit "$1")"
    return 1
}

# public|private, by root without a session on the local socket.
panel_mode() { on main "HOME=/nonexistent rakitra --no-input panel mode $1"; }

# worker, token
join() {
    printf '%s\n' "$2" | on "$1" "runuser -u rakitrad -- rakitra --no-input join https://$panel --name $1"
}

cmd_setup() {
    start_vms
    install_on main server
    install_on w1 worker
    install_on w2 worker
    pebble_on_main
    wait_for main 30 'test -S /run/rakitra/rakitrad/api.sock'
    on main sh <<'PANEL'
set -eu
umask 077
head -c 24 /dev/urandom | base64 >/root/password
rk() { rakitra --no-input "$@"; }
rk user create owner </root/password
rk login --username owner </root/password
rk panel domain panel.test
PANEL
    # A private panel does not answer the join: public for the join only. As
    # root on the local socket this needs no TOTP (ADR 0022, emergency path).
    panel_mode public
    # The workers trust the test CA the way they would trust a public one.
    on main 'curl -fsSk https://127.0.0.1:15000/roots/0' >"$out/pebble-root.pem"
    local vm
    for vm in w1 w2; do
        on "$vm" "echo '$main_ip $panel' >>/etc/hosts"
        on "$vm" 'cat >/usr/local/share/ca-certificates/pebble.crt && update-ca-certificates >/dev/null' <"$out/pebble-root.pem"
        wait_for "$vm" 90 "curl -sS -o /dev/null https://$panel/"
    done
    on main 'rakitra --no-input project create demo && rakitra --no-input environment create demo prod'
    for vm in w1 w2; do
        join "$vm" "$(token_of "$(add_server "$vm")")"
        on "$vm" 'systemctl restart rakitra-agent'
        deploy_app "$vm"
    done
    # The channel must live on while the panel is private again (ADR 0027).
    panel_mode private
    for vm in w1 w2; do
        recovery "$vm"
    done
    on main 'rakitra --no-input server list'
}

failures=0
# what was tried, what was seen, what had to be seen
expect() {
    if [ "$2" = "$3" ]; then
        echo "  PASS $1: $2"
    else
        echo "  FAIL $1: saw $2, wanted $3"
        failures=$((failures + 1))
    fi
}
# The same, for a pattern in a longer output.
expect_match() {
    if grep -Eq "$3" <<<"$2"; then
        echo "  PASS $1"
    else
        echo "  FAIL $1: $(tail -3 <<<"$2" | tr '\n' ' ')"
        failures=$((failures + 1))
    fi
}

sign_in() { on main 'rakitra --no-input login --username owner </root/password >/dev/null'; }

# The status of a join with a made-up key from w2, or 000 when TLS refuses.
join_status() { # token
    on w2 sh -s -- "$1" "$panel" <<'JOIN'
set -eu
cd "$(mktemp -d)"
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout worker.key -subj /CN=anything -out csr.pem 2>/dev/null
printf '{"token":"%s","csr_pem":"%s","box_public_key":"%s"}' "$1" \
    "$(awk '{printf "%s\\n", $0}' csr.pem)" "$(openssl rand -hex 32)" >body.json
curl -s -o answer.json -w '%{http_code}' -m 10 -H 'content-type: application/json' \
    --data-binary @body.json "https://$2/v1/agent/join" || true
grep -q certificate_pem answer.json 2>/dev/null &&
    mkdir -p /root/stolen && awk -v RS='' 1 answer.json >/root/stolen/answer.json &&
    cp worker.key /root/stolen/
true
JOIN
}

# A message as it goes on the channel, its length in front, as a printf
# format.
frame() { # JSON of fewer than 256 bytes, with no % or backslash
    printf '\\0\\0\\0\\%03o%s' "${#1}" "$1"
}

# A worker whose certificate fell into the wrong hands: it says hello like a
# real one, then sends what `$1` prints and stays for `$2` seconds. Prints
# whether main still held the channel then.
rogue_worker() { # printf format, seconds
    local hello
    hello=$(frame '{"type":"hello","version":9,"agent":"rogue"}')
    on w2 "cd /root/stolen
        start=\$(date +%s%N)
        timeout 20 openssl s_client -connect $main_ip:443 -alpn rakitra-agent/1 \
            -servername main.rakitra.internal -quiet -no_ign_eof -cert worker.pem -key worker.key \
            < <(printf '$hello'; sleep 1; printf '$1'; sleep $2) >/dev/null 2>&1 || true
        [ \$(( (\$(date +%s%N) - start) / 1000000 )) -ge $(( ($2 + 1) * 1000 - 500 )) ] && echo held || echo closed"
}

# What main does with a TLS client of the agent channel on w2: the output of
# openssl, and whether main kept the connection until the client's input ended
# after 3 s (`held`) or closed it before.
channel_probe() { # openssl s_client arguments
    on w2 "cd /root/stolen 2>/dev/null || cd /root
        start=\$(date +%s%N)
        timeout 8 openssl s_client -connect $main_ip:443 -alpn rakitra-agent/1 \
            -servername main.rakitra.internal -quiet -no_ign_eof $* < <(sleep 3) 2>&1 || true
        [ \$(( (\$(date +%s%N) - start) / 1000000 )) -ge 2500 ] && echo held || echo closed"
}

cmd_attacks() {
    failures=0
    # Forgets the failed joins of an earlier run.
    local restarted
    restarted=$(main_time)
    on main 'systemctl restart rakitrad'
    wait_for main 30 'test -S /run/rakitra/rakitrad/api.sock'
    sign_in
    echo "== join while the panel is private"
    panel_mode private
    expect "join over a private panel" "$(join_status rkj_0000)" 000

    echo "== join tokens, panel public"
    panel_mode public
    wait_for w2 60 "curl -sS -o /dev/null https://$panel/"
    expect "made-up token" "$(join_status "rkj_$(printf '0%.0s' $(seq 1 64))")" 401
    expect "malformed token" "$(join_status not-a-token)" 401
    local out token since
    out=$(add_server w3)
    token=$(token_of "$out")
    expect "a real token, first use" "$(join_status "$token")" 200
    expect "the same token again" "$(join_status "$token")" 401
    token=$(token_of "$(add_server w4)")
    on main 'timedatectl set-ntp false; date -s "+20 minutes" >/dev/null'
    expect "a token after its 15 minutes" "$(join_status "$token")" 401
    on main 'date -s "20 minutes ago" >/dev/null; timedatectl set-ntp true'

    echo "== the agent channel (ALPN rakitra-agent/1)"
    on w2 'cd /root/stolen && python3 -c "
import json
a = json.load(open(\"answer.json\"))
open(\"worker.pem\", \"w\").write(a[\"certificate_pem\"])
open(\"ca.pem\", \"w\").write(a[\"ca_pem\"])
"'
    on w2 'cd /root/stolen
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 \
            -keyout self.key -out self.pem -subj /CN=w1 2>/dev/null
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 \
            -keyout ca2.key -out ca2.pem -subj "/CN=Rakitra CA" 2>/dev/null
        openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
            -keyout forged.key -out forged.csr -subj /CN=w1 2>/dev/null
        openssl x509 -req -in forged.csr -CA ca2.pem -CAkey ca2.key -days 1 -out forged.pem 2>/dev/null'
    expect_match "no client certificate is refused" "$(channel_probe)" 'alert|closed$'
    expect_match "a self-signed certificate is refused" "$(channel_probe -cert self.pem -key self.key)" 'alert'
    expect_match "a certificate of another CA is refused" "$(channel_probe -cert forged.pem -key forged.key)" 'alert'
    expect_match "control: the certificate of w3 is accepted" \
        "$(channel_probe -cert worker.pem -key worker.key)" '^held$'
    expect_match "no early data, so nothing to replay" \
        "$(on w2 "cd /root/stolen; sleep 2 | timeout 8 openssl s_client -connect $main_ip:443 \
            -alpn rakitra-agent/1 -cert worker.pem -key worker.key -sess_out session.pem >/dev/null 2>&1 || true
            openssl sess_id -in session.pem -noout -text")" 'Max Early Data: 0'
    expect_match "TLS 1.2 is refused" "$(channel_probe -cert worker.pem -key worker.key -tls1_2)" 'alert'
    echo "== a worker that misbehaves with a good certificate"
    local seen
    seen=$(main_time)
    expect "control: it may stay" "$(rogue_worker '' 4)" held
    expect_match "control: main took its hello" \
        "$(on main "journalctl -u rakitrad --since @$seen -o cat")" 'a worker connected server=w3'
    expect "a frame of 4 GiB is refused" "$(rogue_worker '\xff\xff\xff\xff' 6)" closed
    expect "bytes that are no message end the channel" \
        "$(rogue_worker '\0\0\0\x04junk' 6)" closed
    expect "an answer to a call nobody made ends the channel" \
        "$(rogue_worker "$(frame '{"type":"reply","id":99,"outcome":{"kind":"unavailable"}}')" 6)" closed
    expect "a message only main sends ends the channel" \
        "$(rogue_worker "$(frame '{"type":"welcome","version":9,"unix_ms":0}')" 6)" closed
    local first since
    first=$(mktemp)
    since=$(main_time)
    rogue_worker '' 12 >"$first" &
    local first_probe=$!
    wait_for main 30 "journalctl -u rakitrad --since @$since | grep -q 'a worker connected server=w3'"
    expect "a second channel of the same worker may stay" "$(rogue_worker '' 4)" held
    wait "$first_probe"
    expect "and it closed the first one" "$(<"$first")" closed
    rm -f "$first"
    expect_match "main still answers" \
        "$(on main 'rakitra --no-input server list 2>&1' || true)" 'w3'
    sign_in
    on main 'rakitra --no-input server remove w3 --yes </root/password' >/dev/null
    expect_match "the certificate of the removed w3 is refused" \
        "$(channel_probe -cert worker.pem -key worker.key)" 'closed$'
    on main 'rakitra --no-input server remove w4 --yes </root/password' >/dev/null
    on w2 'rm -rf /root/stolen'

    echo "== a client that keeps guessing is made to wait"
    local status=401
    for _ in $(seq 1 40); do
        status=$(join_status "rkj_$(printf '1%.0s' $(seq 1 64))")
        [ "$status" = 401 ] || break
    done
    expect "made-up tokens in a row" "$status" 429
    panel_mode private

    echo "== removing a worker that is connected"
    out=$(on main 'rakitra --no-input server remove w2 --yes </root/password 2>&1' || true)
    expect_match "a worker with apps is not removed" "$out" 'belongs to it'
    sign_in
    # An app deleted while its worker is away is not cleaned up if the worker
    # is removed before it comes back.
    wait_for main 120 "journalctl -u rakitrad --since @$restarted | grep -q 'a worker connected server=w2'"
    on main 'rakitra --no-input domain delete w2app w2app.test --yes </root/password &&
        rakitra --no-input app delete w2app --yes </root/password' >/dev/null
    wait_for w2 90 '! systemctl list-units --no-legend "rakitra-w2app*" | grep -q . && [ ! -e /etc/rakitra/env/w2app.env ]'
    echo "  PASS the deleted app left no unit and no env file on w2"
    since=$(main_time)
    on main 'rakitra --no-input server remove w2 --yes </root/password' >/dev/null
    wait_for main 30 "journalctl -u rakitrad --since @$since | grep -q 'a worker disconnected server=w2'"
    echo "  PASS its open channel was closed"
    sleep 20
    expect "connections of the removed w2 in the 20 s after" \
        "$(on main 'journalctl -u rakitrad --since -20s | grep -c "a worker connected server=w2" || true')" 0
    echo "attacks: $failures failed"
    [ "$failures" = 0 ]
}

# Deploys w1app and says how it ended: `<state> <seconds>`, `refused` when
# rakitrad does not take the upload.
redeploy() {
    on main sh <<'DEPLOY'
set -eu
start=$(date +%s)
id=$(rakitra --no-input deploy w1app --dir /root/w1app | sed -n 's/.*rakitra deployment show //p')
if [ -z "$id" ]; then
    echo "refused $(($(date +%s) - start))"
    exit 0
fi
state=unknown
for _ in $(seq 1 120); do
    state=$(rakitra --no-input deployment show "$id" | awk '$1 == "state" { print $2 }')
    case $state in live | failed | cancelled | superseded) break ;; esac
    sleep 2
done
echo "$state $(($(date +%s) - start))"
rakitra --no-input deployment show "$id" | grep -E '^(error|reason|failure)' >&2 || true
DEPLOY
}

# Seconds until main logs a new connection of worker $1, after $2 (epoch).
reconnected() {
    local start
    start=$(date +%s)
    wait_for main 180 "journalctl -u rakitrad --since @$2 | grep -q 'a worker connected server=$1'" &&
        echo "  $1 connected again after $(($(date +%s) - start))s"
}

main_time() { on main 'date +%s'; }

# Disturbs only what w1 sends to main, so the SSH session driving the test
# from the host stays usable.
nic="dev \$(ip route get 10.77.0.1 | sed -n 's/.* dev \([^ ]*\).*/\1/p')"
netem() {
    on w1 "tc qdisc del $nic root 2>/dev/null || true
        tc qdisc add $nic root handle 1: prio bands 4
        tc qdisc add $nic parent 1:4 handle 40: netem $*
        tc filter add $nic parent 1: protocol ip u32 match ip dst $main_ip/32 flowid 1:4"
}
netem_off() { on w1 "tc qdisc del $nic root"; }

cmd_faults() {
    failures=0
    sign_in
    # A reboot must keep the lab's names: cloud-init rewrites /etc/hosts.
    local vm
    for vm in w1 w2; do
        on "$vm" 'echo "manage_etc_hosts: false" >/etc/cloud/cloud.cfg.d/99-lab.cfg'
    done
    local result since
    echo "== no fault"
    result=$(redeploy)
    echo "  deploy: $result"
    expect "deploy without a fault" "${result% *}" live

    echo "== 200 ms +-50 ms and 10 % loss on w1"
    netem delay 200ms 50ms loss 10%
    result=$(redeploy)
    echo "  deploy: $result"
    expect "deploy on a slow lossy link" "${result% *}" live
    expect "the app answers" "$(visit w1)" 200
    netem delay 500ms 100ms loss 30%
    result=$(redeploy)
    echo "  500 ms +-100 ms and 30 % loss, deploy: $result"
    expect_match "it ends, live or failed" "$result" '^(live|failed) '
    netem_off
    expect "the app answers afterwards" "$(visit w1)" 200

    echo "== w1 cut off from main"
    since=$(main_time)
    on w1 "ip route add blackhole $main_ip/32"
    expect "the app keeps answering visitors" "$(visit w1)" 200
    result=$(redeploy)
    echo "  deploy right after the cut: $result"
    expect_match "it fails or is refused" "$result" '^(failed|refused) '
    wait_for main 120 "journalctl -u rakitrad --since @$since | grep -q 'a worker disconnected server=w1'"
    echo "  main saw w1 gone at most $(($(main_time) - since))s after the cut"
    result=$(redeploy)
    echo "  deploy once main knows: $result"
    expect_match "it fails or is refused" "$result" '^(failed|refused) '
    expect "the app still answers" "$(visit w1)" 200
    since=$(main_time)
    on w1 "ip route del blackhole $main_ip/32"
    reconnected w1 "$since"
    result=$(redeploy)
    echo "  deploy: $result"
    expect "deploy after the network is back" "${result% *}" live

    echo "== rakitrad restarts"
    since=$(main_time)
    on main 'systemctl restart rakitrad'
    expect "the app answers during it" "$(visit w1)" 200
    reconnected w1 "$since"

    echo "== w1 reboots"
    since=$(main_time)
    on w1 'systemctl reboot' || true
    wait_for main 120 "journalctl -u rakitrad --since @$since | grep -q 'a worker connected server=w1'"
    recovery w1 || failures=$((failures + 1))
    echo "faults: $failures failed"
    [ "$failures" = 0 ]
}

case "${1:-}" in
setup) cmd_setup ;;
attacks) cmd_attacks ;;
faults) cmd_faults ;;
down) for vm in main w1 w2; do "$lab" stop "$vm"; done ;;
*) echo "usage: multi.sh setup|attacks|faults|down" >&2 && exit 1 ;;
esac
