#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Tries the browser's half in this Mac's own WebKit, against an answering end on 127.0.0.1. Nothing leaves the computer.
#   safari.sh <folder for what it builds> [bytes]
set -eu
here=$(cd "$(dirname "$0")" && pwd); root=$here/../..; out=$1; bytes=${2:-100000000}
mkdir -p "$out/page"
FEATURES=here sh "$root/browser/build.sh" "$out/page" >/dev/null
echo '<!doctype html><title>t</title>' >"$out/page/index.html"
swiftc -O -o "$out/safari" "$here/safari.swift"
(cd "$root" && cargo build --release --example webend)
target=$(cd "$root" && cargo metadata --format-version 1 --no-deps | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')
"$target/release/examples/webend" >"$out/at" 2>"$out/end.log" & end=$!
python3 -m http.server 18492 --bind 127.0.0.1 --directory "$out/page" >/dev/null 2>&1 & web=$!
trap 'kill $end $web' EXIT
sleep 1
read -r addr id <"$out/at"
"$out/safari" http://127.0.0.1:18492/ "$here/safari.js" "{\"addr\":\"$addr\",\"id\":\"$id\",\"bytes\":$bytes}"
