#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 WittyWilla and contributors
# Says no to a program that names a folder of the computer it was built on: scripts/no-paths.sh <file>...
set -eu
bad=0
[ $# -gt 0 ] || { echo 'usage: no-paths.sh <file>...' >&2; exit 2; }
for f in "$@"; do
  [ -s "$f" ] || { echo "$f isn't there" >&2; exit 2; }
  found=$(LC_ALL=C tr -c '[:print:]' '\n' <"$f" | grep -E '/home/[A-Za-z0-9._-]+/|/Users/[A-Za-z0-9._-]+/|[A-Za-z]:\\+(Users|a)\\+|/Volumes/' | grep -vE '^/home/(user|you)/' | sort -u | head -5 || true)
  if [ -n "$found" ]; then
    echo "$f names folders of this computer:" >&2
    echo "$found" | cut -c1-200 >&2
    bad=1
  fi
done
exit $bad
