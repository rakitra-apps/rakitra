#!/usr/bin/env bash
# usage: proxy.sh outfile workdir
# workdir holds the upstream binary built from upstream/main.go as `goup`,
# and key.pem and cert.pem for pentest.test.
R=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$(realpath "${1:?usage: proxy.sh outfile workdir}")
P=$HOME/rk-bench; rm -rf $P; mkdir -m700 $P; mkdir -m700 $P/s $P/st
cd "${2:?usage: proxy.sh outfile workdir}"
: > "$OUT"
log(){ echo "$*" | tee -a $OUT; }
taskset -c 4,5 ./goup & UP=$!
systemd-run --user --scope -q -p MemoryMax=512M taskset -c 0 $R/target/release/rakitra-proxy --allowed-uid=$(id -u) --socket-dir=$P/s --state-dir=$P/st --listen=127.0.0.1:18080 --listen-tls=127.0.0.1:18443 >$P/proxy.log 2>&1 &
sleep 2; PID=$(pgrep -u $(id -u) -f "release/rakitra-proxy" | head -1)
python3 "$R/tools/bench/up.py" $P/s/proxy.sock pentest.test >/dev/null 2>&1
SOCK=proxy.sock; log "socket=$SOCK pid=$PID"
snap(){ log "  $1 rss=$(awk '/VmRSS/{print $2}' /proc/$PID/status)KiB hwm=$(awk '/VmHWM/{print $2}' /proc/$PID/status)KiB fds=$(ls /proc/$PID/fd|wc -l) threads=$(awk '/Threads/{print $2}' /proc/$PID/status) cpu_ticks=$(awk '{print $14+$15}' /proc/$PID/stat) vol_ctx=$(awk '/^voluntary/{print $2}' /proc/$PID/status)"; }
OHA="taskset -c 8-13 oha --no-tui --insecure --connect-to pentest.test:18443:127.0.0.1:18443 --output-format json"
sm(){ python3 -c "
import json,sys
d=json.load(sys.stdin);s=d['summary'];p=d['latencyPercentiles']
f=lambda x:'n/a' if x is None else '%.2fms'%(x*1e3)
print('rps=%.0f ok=%.4f p50=%s p95=%s p99=%s'%(s['requestsPerSec'],s['successRate'],f(p.get('p50')),f(p.get('p95')),f(p.get('p99'))),'status',d['statusCodeDistribution'],'errors',d['errorDistribution'])"; }
log "== idle 120s"; snap before; sleep 5; snap after
for run in 1 2 3; do
 log "== minimal (100 rps, 10 conn, 30s) run $run"; $OHA -q 100 -c 10 -z 30s https://pentest.test:18443/ | sm | tee -a $OUT; snap after
done
for run in 1 2 3; do
 log "== medium (200 conn, unlimited, 30s) run $run"; $OHA -c 200 -z 30s https://pentest.test:18443/ | sm | tee -a $OUT; snap after
done
log "== extreme (10000 conn, 30s)"; ( ulimit -n 65536; $OHA -c 10000 -z 30s https://pentest.test:18443/ | sm | tee -a $OUT ); snap after
log "== extreme (20000 conn, 30s)"; ( ulimit -n 65536; $OHA -c 20000 -z 30s https://pentest.test:18443/ | sm | tee -a $OUT ); snap after
log "== recovery"; sleep 5; snap idle; $OHA -q 100 -c 10 -z 10s https://pentest.test:18443/ | sm | tee -a $OUT
kill $PID $UP; wait 2>/dev/null; rm -rf $P; log done
