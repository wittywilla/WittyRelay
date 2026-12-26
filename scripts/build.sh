#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 WittyWilla and contributors
# Builds the wittyrelay that is given to people, for one kind of computer: scripts/build.sh <target> [build|zigbuild]
# Compilers write the folders they work in into a program, for the messages of a failure, and a home folder's path is a
# person's name. Here they are told other names, and a program that still holds one is refused.
set -eu
target=$1
native() { if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else printf '%s' "$1"; fi; }
cd "$(dirname "$0")/.."
sep=$(printf '\037')
flags=$(printf '%s' "${RUSTFLAGS:-}" | tr ' ' "$sep")
c=
# The last that fits counts, so the home folder, which may hold the others, comes first.
hide() {
  from=$(native "$1")
  flags="${flags:+$flags$sep}--remap-path-prefix=$from=$2"
  # The C parts (ring). A path with a space can't be given to them.
  case "$from" in
    *' '*) ;;
    *) case "$target" in *msvc) ;; *) c="$c -ffile-prefix-map=$from=$2" ;; esac ;;
  esac
}
hide "$HOME" /home
hide "$(rustc --print sysroot)" /rust
hide "${CARGO_HOME:-$HOME/.cargo}" /cargo
hide "$(pwd)" /wittyrelay
unset RUSTFLAGS
export CARGO_ENCODED_RUSTFLAGS="$flags" CFLAGS="${CFLAGS:-}$c"
cargo "${2:-build}" --release --locked --target "$target" --bin wittyrelay
