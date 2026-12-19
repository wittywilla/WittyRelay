#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Starts the release binary with the admin page on, lets it settle, and prints its
# resident memory (RSS) in MiB, and (on Linux) how often the process was scheduled in a
# 10 second idle window. Fails above a budget (default 25 MiB, MAX_MIB to change; 10 switches in the
# window, MAX_SWITCHES to change). The relay's own timer wakeups must be exactly 0.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked --bin wittyrelay >&2
bin="${CARGO_TARGET_DIR:-target}/release/wittyrelay"
dir="$(mktemp -d)"
trap 'kill "$pid" 2>/dev/null || true; rm -rf "$dir"' EXIT
WITTYRELAY_DATA_DIR="$dir" WITTYRELAY_PORT=14001 WITTYRELAY_HTTP=127.0.0.1:18080 \
  WITTYRELAY_ADMIN=127.0.0.1:18081 WITTYRELAY_KEYS="idle-memory-test-key-0123456789" \
  "$bin" >/dev/null 2>&1 &
pid=$!
for _ in $(seq 1 50); do
  curl -fs http://127.0.0.1:18080/readyz >/dev/null 2>&1 && break
  sleep 0.2
done
sleep 5
switches() { # voluntary + involuntary context switches over every thread
  cat /proc/"$pid"/task/*/status 2>/dev/null | awk '/ctxt_switches/ {n += $2} END {print n + 0}'
}
if [ -r /proc/"$pid"/status ]; then
  s0=$(switches)
  sleep 10
  s1=$(switches)
  echo "idle context switches in 10 s: $((s1 - s0))"
  [ $((s1 - s0)) -le "${MAX_SWITCHES:-10}" ] || { echo "too many wakeups at idle" >&2; exit 1; }
fi
wake=$(curl -fs http://127.0.0.1:18080/metrics | awk '/^wittyrelay_timer_wakeups_total/ {print $2}')
echo "timer wakeups since start: ${wake:-unknown}"
[ "${wake:-0}" = "0" ] || { echo "a housekeeping timer fired at idle" >&2; exit 1; }
kb=$(ps -o rss= -p "$pid" | tr -d ' ')
mib=$(awk -v k="$kb" 'BEGIN{printf "%.1f", k/1024}')
echo "idle RSS: ${mib} MiB"
awk -v m="$mib" -v max="${MAX_MIB:-25}" 'BEGIN{exit !(m+0 <= max+0)}' || { echo "over budget" >&2; exit 1; }
