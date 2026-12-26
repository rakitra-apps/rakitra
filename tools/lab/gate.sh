#!/usr/bin/env bash
# Runs a long gate detached and safe for the machine (roadmap 10.0c).
#
#   tools/lab/gate.sh <name> <memory-max> <command...>
#
# The command runs in a transient user scope with a memory cap and no swap,
# under systemd-inhibit so the machine does not sleep. Output goes to
# target/gates/<name>.log, the exit status to target/gates/<name>.done when it
# ends. A mutant once grew a test loop to ~29 GB and the OOM killer took the
# machine down; the cap makes the scope die instead.
set -euo pipefail
[ "$#" -ge 3 ] || { echo "usage: gate.sh <name> <memory-max> <command...>" >&2; exit 2; }
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
name=$1 cap=$2; shift 2
out="$root/target/gates"
mkdir -p "$out"
rm -f "$out/$name.done"
cd "$root"
# The command is passed as arguments, never through a shell string.
# shellcheck disable=SC2016  # the inner script expands its own variables
setsid nohup bash -c '
    out=$1 name=$2 cap=$3; shift 3
    systemd-inhibit --what=sleep:idle:handle-lid-switch --who=rakitra-gate --why="gate $name" \
        systemd-run --user --scope --quiet -p MemoryMax="$cap" -p MemorySwapMax=0 -- "$@" \
        >"$out/$name.log" 2>&1
    echo $? >"$out/$name.done"
' _ "$out" "$name" "$cap" "$@" >/dev/null 2>&1 &
echo "started $name: log $out/$name.log, status $out/$name.done"
