#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 WittyWilla and contributors
#
# Updates several relays one after another, from your own computer. Servers that use one go to the next meanwhile.
#
#   sh update-all.sh root@relay1.example.com root@relay2.example.com
#
# It stops at the first relay that doesn't come back, so that never more than one is away.
set -eu
line='curl -fsSL https://raw.githubusercontent.com/wittywilla/WittyRelay/main/install.sh | sh'
[ $# -gt 0 ] || { echo "Name the relays: sh update-all.sh root@relay1.example.com root@relay2.example.com" >&2; exit 2; }
for relay in "$@"; do
  printf '\n==> %s\n' "$relay"
  ssh -o ConnectTimeout=15 "$relay" "$line >/dev/null" </dev/null || { echo "The update didn't work on $relay. The others are left as they were." >&2; exit 1; }
  tries=0
  until ssh -o ConnectTimeout=15 "$relay" wittyrelay status </dev/null; do
    tries=$((tries + 1))
    [ $tries -lt 12 ] || { echo "$relay doesn't answer after its update. The others are left as they were." >&2; exit 1; }
    sleep 5
  done
  # Its servers come back within a minute, before the next one goes away.
  sleep 60
done
echo "All of them are up to date."
