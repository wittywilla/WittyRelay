#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Starts the release binary with the admin page on, lets it settle, and prints its
# resident memory (RSS) in MiB. Fails above a budget (default 25 MiB, MAX_MIB to change).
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
kb=$(ps -o rss= -p "$pid" | tr -d ' ')
mib=$(awk -v k="$kb" 'BEGIN{printf "%.1f", k/1024}')
echo "idle RSS: ${mib} MiB"
awk -v m="$mib" -v max="${MAX_MIB:-25}" 'BEGIN{exit !(m+0 <= max+0)}' || { echo "over budget" >&2; exit 1; }
