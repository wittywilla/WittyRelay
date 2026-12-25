#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Builds the browser's half into a folder: build.sh <folder>. Needs the wasm32-unknown-unknown target and
# wasm-bindgen-cli at the version Cargo.lock has
# (WASM_BINDGEN names it when it isn't the one on the PATH).
set -eu
out=$1
cd "$(dirname "$0")"
export RUSTFLAGS="${RUSTFLAGS:-} --cfg getrandom_backend=\"wasm_js\""
cargo build --release --target wasm32-unknown-unknown ${FEATURES:+--features "$FEATURES"}
target=$(cargo metadata --format-version 1 --no-deps | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')
"${WASM_BINDGEN:-wasm-bindgen}" --target web --out-dir "$out" "$target/wasm32-unknown-unknown/release/wittyrelay_browser.wasm"
if command -v wasm-opt >/dev/null; then
  wasm-opt -Os --all-features -o "$out/small.wasm" "$out/wittyrelay_browser_bg.wasm"
  mv "$out/small.wasm" "$out/wittyrelay_browser_bg.wasm"
fi
ls -l "$out"
